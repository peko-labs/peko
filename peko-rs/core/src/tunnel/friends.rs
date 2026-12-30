//! Friends (Hub ADR-021). A child module of `tunnel_channel_port`, beside
//! `person_dm`.
//!
//! PekoHub keeps one row for each side of a friendship, and two people are
//! friends while both are there. This runtime sends its person's side when
//! they ask someone to DM and when they accept a request, and takes it back
//! when they block someone or end the friendship. Nothing else sends one:
//! not a DM that followed them from another computer, not a route.
//!
//! - **Sent once it can be.** A side is written down first
//!   ([`peko_channel::ChannelStore::set_unsent_friend`]), so one said while
//!   PekoHub is out of reach goes on the next `tunnel_ready`.
//! - **People they already talk to** are offered once and sent only when
//!   the person says so ([`TunnelChannelPort::answer_contacts`]).
//! - **"Everyone can message me"** is kept on PekoHub and read when a
//!   stranger's request arrives. While it cannot be read, a request stays a
//!   request.

use super::TunnelChannelPort;
use crate::tools::builtin::hub::HubDoor;
use crate::tunnel::hub_call::{self, Method};
use anyhow::Context as _;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tracing::{debug, warn};

const LIST: &str = "/v1/me/friends";

/// How long a stranger's request may wait for PekoHub's answer on whether
/// everyone may message this person, and how long the answer holds.
const OPEN_WAIT: Duration = Duration::from_secs(10);
const OPEN_KEPT: Duration = Duration::from_mins(1);

/// Someone in a person's list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct FriendRow {
    /// Their PekoHub account ID.
    pub account: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handle: Option<String>,
}

/// A person's friends, as PekoHub has them.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct FriendsList {
    pub friends: Vec<FriendRow>,
    /// They were asked, and have not said yes.
    pub waiting: Vec<FriendRow>,
    /// Anyone may message this person without a request first.
    pub open_to_messages: bool,
    /// The people this person already talks to and was never asked about;
    /// empty once they answered.
    pub ask_about: Vec<FriendRow>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct HubFriend {
    id: String,
    handle: String,
    #[serde(default)]
    display_name: Option<String>,
}

impl From<HubFriend> for FriendRow {
    fn from(friend: HubFriend) -> Self {
        Self {
            account: friend.id,
            name: friend.display_name,
            handle: Some(friend.handle),
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct HubFriends {
    friends: Vec<HubFriend>,
    waiting: Vec<HubFriend>,
    open_to_messages: bool,
    contacts_asked: bool,
}

async fn read(door: &dyn HubDoor) -> anyhow::Result<HubFriends> {
    let answer = door.call(Method::Get, LIST, &[], None).await?;
    anyhow::ensure!(
        answer.status == 200,
        "PekoHub did not give your friends (status {})",
        answer.status
    );
    serde_json::from_str(&answer.text).context("PekoHub's answer is not a list of friends")
}

async fn change(door: &dyn HubDoor, settings: serde_json::Value) -> anyhow::Result<()> {
    let answer = door.call(Method::Patch, LIST, &[], Some(&settings)).await?;
    anyhow::ensure!(
        (200..300).contains(&answer.status),
        "PekoHub did not keep it: {}",
        answer
            .said()
            .unwrap_or_else(|| format!("status {}", answer.status))
    );
    Ok(())
}

/// One at a time, so a later decision about someone is also sent later.
static SENDING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Whether everyone may message an account, and when that was read.
static OPEN: tokio::sync::Mutex<Option<(String, Instant, bool)>> =
    tokio::sync::Mutex::const_new(None);

impl TunnelChannelPort {
    /// This runtime's person says whether `peer` (`user:hub:<account>`) is
    /// a friend. Kept until PekoHub has it.
    pub(crate) async fn say_friend(self: &Arc<Self>, account: &str, peer: &str, friend: bool) {
        if let Err(e) = self.local.set_unsent_friend(account, peer, friend).await {
            warn!("a friendship was not kept to be sent: {e}");
            return;
        }
        let port = Arc::clone(self);
        tokio::spawn(async move { port.send_friends().await });
    }

    /// Send PekoHub what it has not been told yet.
    pub(crate) async fn send_friends(&self) {
        if let Some(door) = hub_call::caller() {
            self.send_friends_through(door.as_ref()).await;
        }
    }

    pub(crate) async fn send_friends_through(&self, door: &dyn HubDoor) {
        let _one = SENDING.lock().await;
        let Some(account) = self.my_account().await else {
            return;
        };
        for (peer, friend) in self
            .local
            .unsent_friends(&account)
            .await
            .unwrap_or_default()
        {
            let Some(id) = peer.strip_prefix("user:hub:") else {
                continue;
            };
            // Blocked since, perhaps on another computer.
            let method = if friend && !self.local.is_blocked(&account, &peer).await {
                Method::Put
            } else {
                Method::Delete
            };
            match door.call(method, &format!("{LIST}/{id}"), &[], None).await {
                // Taken, or never to be: no such account, or a PekoHub
                // without friends.
                Ok(answer) if matches!(answer.status, 200..=299 | 400 | 404) => {
                    let sent = self.local.friend_sent(&account, &peer, friend).await;
                    if let Err(e) = sent {
                        warn!("a friendship that was sent is still kept: {e}");
                    }
                }
                Ok(answer) => {
                    debug!(status = answer.status, "friends not sent yet");
                    return;
                }
                Err(e) => {
                    debug!("friends not sent yet: {e:#}");
                    return;
                }
            }
        }
    }

    /// Whether anyone may message `account`, this runtime's person, without
    /// a request first. No, while PekoHub does not say.
    pub(crate) async fn open_to_messages(&self, account: &str) -> bool {
        let mut kept = OPEN.lock().await;
        if let Some((whose, at, open)) = kept.as_ref() {
            if whose == account && at.elapsed() < OPEN_KEPT {
                return *open;
            }
        }
        let Some(door) = hub_call::caller() else {
            return false;
        };
        let Ok(Ok(list)) = tokio::time::timeout(OPEN_WAIT, read(door.as_ref())).await else {
            return false;
        };
        *kept = Some((account.to_string(), Instant::now(), list.open_to_messages));
        list.open_to_messages
    }

    /// This runtime's person's friends.
    ///
    /// # Errors
    ///
    /// This runtime is not registered, or PekoHub does not answer.
    pub async fn friends(&self) -> anyhow::Result<FriendsList> {
        self.friends_through(door()?.as_ref()).await
    }

    pub(crate) async fn friends_through(&self, door: &dyn HubDoor) -> anyhow::Result<FriendsList> {
        let account = self.registered().await?;
        let kept = read(door).await?;
        let unsent = self.local.unsent_friends(&account).await?;
        let ended = |row: &FriendRow| unsent.get(&address(&row.account)) == Some(&false);
        let rows = |people: Vec<HubFriend>| -> Vec<FriendRow> {
            people
                .into_iter()
                .map(FriendRow::from)
                .filter(|row| !ended(row))
                .collect()
        };
        let mut list = FriendsList {
            friends: rows(kept.friends),
            waiting: rows(kept.waiting),
            open_to_messages: kept.open_to_messages,
            ask_about: Vec::new(),
        };
        if !kept.contacts_asked {
            let named: BTreeSet<String> = list
                .friends
                .iter()
                .chain(&list.waiting)
                .map(|row| address(&row.account))
                .collect();
            let mut talks = false;
            for dm in self.person_dm_summaries(&account).await {
                talks |= !dm.waiting;
                if !dm.waiting
                    && !named.contains(&dm.peer)
                    && !unsent.contains_key(&dm.peer)
                    && !self.local.is_blocked(&account, &dm.peer).await
                {
                    list.ask_about.push(FriendRow {
                        account: dm.peer.trim_start_matches("user:hub:").to_string(),
                        name: dm.name,
                        handle: None,
                    });
                }
            }
            // Everyone they talk to is accounted for, so the question is
            // over: a friend who ends it later must not bring it up.
            if talks && list.ask_about.is_empty() {
                if let Err(e) = change(door, json!({"contactsAsked": true})).await {
                    debug!("the question about contacts stays open: {e:#}");
                }
            }
        }
        Ok(list)
    }

    /// Make `peer_account` a friend, or end it.
    ///
    /// # Errors
    ///
    /// This runtime is not registered; `peer_account` is not an account, is
    /// the person's own, or is blocked; PekoHub does not answer (it is sent
    /// later).
    pub async fn set_friend(
        &self,
        peer_account: &str,
        friend: bool,
    ) -> anyhow::Result<FriendsList> {
        let account = self.registered().await?;
        let id = uuid::Uuid::parse_str(peer_account)
            .context("Expected a person's PekoHub account ID (a UUID)")?
            .to_string();
        anyhow::ensure!(id != account, "That is your own account");
        let peer = address(&id);
        anyhow::ensure!(
            !friend || !self.local.is_blocked(&account, &peer).await,
            "You blocked this person; unblock them first"
        );
        self.local
            .set_unsent_friend(&account, &peer, friend)
            .await?;
        self.send_friends().await;
        self.friends().await
    }

    /// Whether everyone may message this runtime's person.
    ///
    /// # Errors
    ///
    /// This runtime is not registered, or PekoHub does not keep it.
    pub async fn set_open_to_messages(&self, open: bool) -> anyhow::Result<FriendsList> {
        self.registered().await?;
        change(door()?.as_ref(), json!({ "openToMessages": open })).await?;
        *OPEN.lock().await = None;
        self.friends().await
    }

    /// The person answered which of the people they already talk to are
    /// friends: `accounts`, possibly none. PekoHub keeps that they
    /// answered, so none of their computers asks again.
    ///
    /// # Errors
    ///
    /// This runtime is not registered, or PekoHub does not answer; nothing
    /// was sent then.
    pub async fn answer_contacts(&self, accounts: &[String]) -> anyhow::Result<FriendsList> {
        self.answer_contacts_through(door()?.as_ref(), accounts)
            .await
    }

    pub(crate) async fn answer_contacts_through(
        &self,
        door: &dyn HubDoor,
        accounts: &[String],
    ) -> anyhow::Result<FriendsList> {
        let account = self.registered().await?;
        // Only people who were on the list that was shown.
        let asked = self.friends_through(door).await?.ask_about;
        change(door, json!({ "contactsAsked": true })).await?;
        for row in asked.iter().filter(|row| accounts.contains(&row.account)) {
            self.local
                .set_unsent_friend(&account, &address(&row.account), true)
                .await?;
        }
        self.send_friends_through(door).await;
        self.friends_through(door).await
    }

    async fn registered(&self) -> anyhow::Result<String> {
        self.my_account()
            .await
            .context("Register this runtime with PekoHub first (peko runtime register)")
    }
}

fn address(account: &str) -> String {
    format!("user:hub:{account}")
}

fn door() -> anyhow::Result<Arc<hub_call::HubCaller>> {
    hub_call::caller().context("This runtime has no PekoHub connection")
}
