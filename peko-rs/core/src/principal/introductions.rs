//! Introducing someone who wrote to a peko to its owner (ADR-165 D6).
//!
//! The peko files the introduction as an approval request with
//! `Channel`'s `introduce` or `create`; the owner sees who it is, what they would get and
//! the exact words. On the owner's yes the runtime carries it out: no
//! model runs, so nothing is left for one to forget or to send to the
//! wrong conversation.
//!
//! - **Once.** The request is marked decided before anything is done. An
//!   engine that stops in between does not do it again; what it reached
//!   is then unknown, and [`outcome`] says so.
//! - **It ends with a message sent, not with someone joined.** What the
//!   peko and the owner read afterwards says which of the two is true.

use std::future::Future;
use std::path::Path;

use anyhow::{Context as _, Result};
use chrono::Utc;
use peko_auth::ActorRef;
use peko_channel::{ChannelId, ChannelPort, PostMsg};
use peko_subject::PrincipalId;
use serde::{Deserialize, Serialize};

use super::owner_conversations::shown_name;
use super::policy_gate::{
    load_record, pending_records, save_record, ApprovalRecord, ApprovalStatus,
    APPROVAL_NOTICE_PREFIX, APPROVAL_TTL_HOURS, MAX_PENDING_PER_CONVERSATION,
};
use crate::security::judge::GatedCall;

/// The tool name an introduction is filed under, and its kind on the wire.
/// Requests waiting from before `Channel` filed them carry the same name.
pub(crate) const INTRODUCE_TOOL_NAME: &str = "Introduce";
pub(crate) const INTRODUCTION_KIND: &str = "introduction";

/// How an introduction's id starts, so a decision on it is told from any
/// other.
const REQUEST_ID_PREFIX: &str = "apr_intro";

/// Most characters of the message that goes with it.
pub(crate) const MAX_TEXT_CHARS: usize = 2_000;

/// How the two meet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum Meet {
    /// They get the owner's address and write to them directly.
    Chat,
    /// They get a link to a new group with the owner and the peko in it.
    Group,
}

/// An introduction, as the request holds it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Introduction {
    /// Whom it is to: their address, and what they are called.
    pub with: String,
    pub name: String,
    /// The peko's conversation with them, where the message goes.
    pub channel: String,
    pub meet: Meet,
    /// The new group's name; empty for [`Meet::Chat`].
    #[serde(default)]
    pub group: String,
    /// The owner's address, which [`Meet::Chat`] gives away.
    #[serde(default)]
    pub owner: String,
    /// The peko's words to them. The link or the address follows it.
    pub text: String,
}

/// What came of a yes, kept beside the request's own content.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Came {
    Sent,
    Failed(String),
}

/// Where [`Came`] is kept in the request's arguments.
const CAME: &str = "came";

pub(crate) fn is_introduction_id(id: &str) -> bool {
    id.starts_with(REQUEST_ID_PREFIX)
}

pub(crate) fn introduction_of(record: &ApprovalRecord) -> Option<Introduction> {
    (record.call.tool_name == INTRODUCE_TOOL_NAME)
        .then(|| serde_json::from_value(record.call.params.clone()).ok())
        .flatten()
}

/// The request in words: who, what they get, and the whole message.
pub(crate) fn summary(intro: &Introduction) -> String {
    let what = match intro.meet {
        Meet::Chat => format!(
            "Give {} ({}) your address, so they can write to you: {}",
            intro.name, intro.with, intro.owner
        ),
        Meet::Group => format!(
            "Make the group “{}” with you and your peko in it, and send {} ({}) a link to join. \
             The link lets in whoever has it",
            intro.group, intro.name, intro.with
        ),
    };
    peko_tools_core::neutralize_runtime_tags(&format!(
        "{what}\n\nYour peko writes to them:\n{}",
        intro.text
    ))
}

/// What a caller of [`prepare`] asks for.
pub(crate) struct Wanted<'a> {
    pub with: &'a str,
    pub meet: Meet,
    pub group: &'a str,
    pub text: &'a str,
}

/// Hold `wanted` as an introduction by `peko`: check that it is to a
/// person the peko has a direct conversation with.
pub(crate) async fn prepare(
    port: &dyn ChannelPort,
    peko: &PrincipalId,
    owner: &ActorRef,
    wanted: Wanted<'_>,
) -> Result<Introduction> {
    let text = wanted.text.trim();
    anyhow::ensure!(!text.is_empty(), "an introduction needs `text`");
    anyhow::ensure!(
        text.chars().count() <= MAX_TEXT_CHARS,
        "`text` has at most {MAX_TEXT_CHARS} characters"
    );
    let person = port
        .resolve_actor(wanted.with)
        .await
        .map_err(|e| anyhow::anyhow!("`with`: {e}"))?;
    let them = person.subject();
    anyhow::ensure!(
        matches!(them, ActorRef::User(_)) || person.kind == "user",
        "`with`: {} is not a person",
        person.address
    );
    anyhow::ensure!(
        port.key_of(&them) != port.key_of(owner),
        "`with`: that is your owner"
    );
    let me = port.actor_info(&ActorRef::from(peko)).await;
    let channel = peko_channel::dm_channel_id(&me.dm_key(), &person.dm_key());
    anyhow::ensure!(
        port.list_for_principal(peko).await?.contains(&channel),
        "you have no direct conversation with {} yet, and that is where the message would go",
        person.address
    );
    let group = wanted.group.trim();
    let mut to_owner = String::new();
    match wanted.meet {
        Meet::Group => anyhow::ensure!(!group.is_empty(), "a group needs `name`"),
        Meet::Chat => {
            // Not `address`: here that is `user:local:local`, which reaches
            // no one from another computer.
            to_owner = port.actor_info(owner).await.hub_address().context(
                "your owner has no PekoHub account here, so there is no address to give",
            )?;
        }
    }
    Ok(Introduction {
        name: shown_name(&person),
        with: person.address,
        channel: channel.as_str().to_string(),
        meet: wanted.meet,
        group: if wanted.meet == Meet::Group {
            group.to_string()
        } else {
            String::new()
        },
        owner: to_owner,
        text: text.to_string(),
    })
}

/// File `call`, whose arguments are an [`Introduction`], for the owner. A
/// second one to the same person takes the waiting one's place.
pub(crate) fn file(dir: &Path, call: GatedCall) -> Result<ApprovalRecord> {
    let with = call.params["with"].as_str().unwrap_or_default().to_string();
    let mut waiting = 0;
    for mut record in pending_records(dir)
        .into_iter()
        .filter(|r| r.call.stamp.compartment == call.stamp.compartment)
        .filter(|r| !super::drafts::is_owners_draft(r))
    {
        if introduction_of(&record).is_some_and(|held| held.with == with) {
            record.status = ApprovalStatus::Denied;
            save_record(dir, &record)?;
        } else {
            waiting += 1;
        }
    }
    anyhow::ensure!(
        waiting < MAX_PENDING_PER_CONVERSATION,
        "{waiting} requests from this conversation already wait for your owner; no more are taken \
         until some are decided"
    );
    let now = Utc::now();
    let record = ApprovalRecord {
        id: format!(
            "{REQUEST_ID_PREFIX}{}",
            &uuid::Uuid::new_v4().simple().to_string()[..12]
        ),
        digest: call.digest(),
        call,
        reason: String::new(),
        created_at: now,
        expires_at: now + chrono::Duration::hours(APPROVAL_TTL_HOURS),
        status: ApprovalStatus::Pending,
        grant: None,
    };
    save_record(dir, &record)?;
    Ok(record)
}

/// The note that says in the owner's conversation that one waits.
pub(crate) fn notice(record: &ApprovalRecord, intro: &Introduction) -> String {
    let peko = record.call.principal_name.as_deref().unwrap_or_default();
    format!(
        "{APPROVAL_NOTICE_PREFIX} ({id}): an introduction, not made yet. {what}\n\nAllow or \
         refuse it in the Peko app, or with `peko approve {peko} {id}` / `peko deny {peko} {id}`. \
         Expires {exp}.",
        id = record.id,
        what = summary(intro),
        exp = record.expires_at.format("%Y-%m-%d %H:%M UTC"),
    )
}

/// The owner's yes to `id`. `link` makes the group and its link, for an
/// introduction in one; the message then goes to the person from `peko`.
pub(crate) async fn carry_out<F>(
    dir: &Path,
    port: &dyn ChannelPort,
    peko: &PrincipalId,
    id: &str,
    link: impl FnOnce(Introduction) -> F,
) -> Result<ApprovalRecord>
where
    F: Future<Output = Result<String>>,
{
    // One at a time: the phone and the computer may both say yes.
    static MAKING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _one = MAKING.lock().await;
    let mut record = load_record(dir, id).with_context(|| format!("No approval request {id}."))?;
    anyhow::ensure!(
        record.status == ApprovalStatus::Pending,
        "Request {id} was already decided."
    );
    anyhow::ensure!(record.expires_at > Utc::now(), "Request {id} has expired.");
    anyhow::ensure!(
        record.digest == record.call.digest(),
        "Request {id} is not the one that was shown."
    );
    let intro =
        introduction_of(&record).with_context(|| format!("Request {id} holds no introduction."))?;
    // Before anything is done: neither PekoHub nor the other person's
    // computer would take a second one back.
    record.status = ApprovalStatus::Approved;
    save_record(dir, &record)?;
    let came = match send(port, peko, &intro, link).await {
        Ok(()) => Came::Sent,
        Err(e) => Came::Failed(format!("{e:#}")),
    };
    record.call.params[CAME] = serde_json::to_value(&came)?;
    save_record(dir, &record)?;
    Ok(record)
}

async fn send<F>(
    port: &dyn ChannelPort,
    peko: &PrincipalId,
    intro: &Introduction,
    link: impl FnOnce(Introduction) -> F,
) -> Result<()>
where
    F: Future<Output = Result<String>>,
{
    let channel = ChannelId::parse(&intro.channel).context("it names no conversation")?;
    let channel = port.forwarded(&channel).await;
    let add = match intro.meet {
        Meet::Chat => intro.owner.clone(),
        Meet::Group => link(intro.clone()).await?,
    };
    port.post(
        &channel,
        &ActorRef::from(peko),
        PostMsg::root(format!("{}\n\n{add}", intro.text)),
    )
    .await
    .map_err(|e| anyhow::anyhow!("the message to them could not be sent: {e}"))?;
    Ok(())
}

/// What the peko and its owner read once it is decided.
pub(crate) fn outcome(record: &ApprovalRecord) -> Option<String> {
    let intro = introduction_of(record)?;
    let who = peko_tools_core::neutralize_runtime_tags(&intro.name);
    let group = peko_tools_core::neutralize_runtime_tags(&intro.group);
    match record.status {
        ApprovalStatus::Pending => return None,
        ApprovalStatus::Denied => {
            return Some(format!(
                "🚫 The introduction to {who} was not made, and they were told nothing."
            ))
        }
        ApprovalStatus::Approved => {}
    }
    let came: Option<Came> = record
        .call
        .params
        .get(CAME)
        .and_then(|came| serde_json::from_value(came.clone()).ok());
    Some(match (came, intro.meet) {
        (Some(Came::Sent), Meet::Group) => format!(
            "✅ {who} was sent the link to the group “{group}”. They are not in it until they \
             open the link."
        ),
        (Some(Came::Sent), Meet::Chat) => format!(
            "✅ {who} was given your address. They have not written to you until their message \
             is in your chats."
        ),
        (Some(Came::Failed(why)), _) => format!(
            "⚠️ You allowed the introduction to {who}, but it was not finished, and they were \
             not told: {}",
            peko_tools_core::neutralize_runtime_tags(&why)
        ),
        (None, _) => format!(
            "⚠️ You allowed the introduction to {who}, but whether it was made is unknown: Peko \
             stopped in the middle of it."
        ),
    })
}
