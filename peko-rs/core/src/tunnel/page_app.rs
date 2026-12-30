//! Apps in a chat, between computers (ADR-166 D3, D4). A child module of
//! `tunnel_channel_port` so it shares the port's store and tunnel context.
//!
//! An app is kept on the computer that posted its page
//! ([`crate::page_apps`]). A reader there is answered at once
//! ([`TunnelChannelPort::page_app`]); a reader elsewhere asks it through
//! the tunnel, and [`TunnelChannelPort::on_page_app_request`] answers
//! only a person whose account is a member of the group and whose device
//! list holds the computer that signed the request. Both messages are
//! sealed (ADR-110).

use std::time::Duration;

use peko_channel::{ChannelEvent, ChannelId, ChannelPort};
use peko_subject::ActorRef;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tracing::{debug, warn};

use super::TunnelChannelPort;
use crate::page_apps::{self, Action, Person};
use crate::tunnel::roster_chain::is_person;
use crate::tunnel::tunnel_channel_signature::{jws_sign, jws_verify};
use crate::tunnel::{did_key_to_verifying_key, TunnelHandle, TunnelMessage};

const REQUEST_VERSION: &str = "peko-page-app-request/1";
const ANSWER_VERSION: &str = "peko-page-app/1";
/// How long a reader waits for the app's computer.
const WAIT: Duration = Duration::from_secs(10);
/// A statement older than this is not believed.
const FRESH_FOR_SECS: i64 = 300;

/// What a reader's computer signs.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct AppRequest {
    pub v: String,
    pub request_id: String,
    pub runtime_id: String,
    pub recipient_runtime_id: String,
    /// `user:hub:<account>`: the person asking.
    pub person: String,
    pub channel_id: String,
    pub msg_id: String,
    /// The page's SHA-256 digest, as the post names it.
    pub file: String,
    pub action: Action,
    pub iat: i64,
}

/// What the app's computer signs: `Ok` the view, `Err` why not.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct AppAnswer {
    v: String,
    request_id: String,
    runtime_id: String,
    recipient_runtime_id: String,
    outcome: Result<Value, String>,
    iat: i64,
}

/// A request waiting for its answer.
pub(super) struct PendingApp {
    host: String,
    reply: tokio::sync::oneshot::Sender<Result<Value, String>>,
}

fn fresh(iat: i64) -> bool {
    (chrono::Utc::now().timestamp() - iat).abs() <= FRESH_FOR_SECS
}

/// The signed `T` in `compact`, when `runtime` signed it.
fn signed_by<T: serde::de::DeserializeOwned>(runtime: &str, compact: &str) -> Option<T> {
    let key = did_key_to_verifying_key(runtime).ok()?;
    let (_, bytes) = jws_verify(&key, compact).ok()?;
    serde_json::from_slice(&bytes).ok()
}

impl TunnelChannelPort {
    /// This computer's person asks one thing of the app that the page
    /// `file` (its digest) in post `msg_id` of `channel` is. While the
    /// app's computer does not answer, a read gives its last answer, with
    /// `offline` set and when that was (`at`).
    ///
    /// # Errors
    ///
    /// A sentence for the person saying why not.
    pub(crate) async fn page_app(
        &self,
        channel: &ChannelId,
        msg_id: &str,
        file: &str,
        action: Action,
    ) -> Result<Value, String> {
        if !self.is_group(channel).await {
            return Err("A page can save only in a group.".into());
        }
        let request = uuid::Uuid::new_v4().to_string();
        let host = self.app_host(channel, msg_id, file).await?;
        let Some(host) = host else {
            let me = self.app_owner().await;
            return self
                .app_kept_here(channel, msg_id, file, &me, &request, action)
                .await;
        };
        let files_dir = self
            .local
            .files_dir(channel)
            .await
            .map_err(|e| e.to_string())?;
        let reading = matches!(action, Action::Read { .. });
        match self
            .ask_app(&host, channel, msg_id, file, request, action)
            .await
        {
            Some(Ok(body)) => {
                // An answer without entries says nothing changed.
                if body.get("lists").is_some() {
                    page_apps::keep_seen(&files_dir, msg_id, file, &body);
                }
                Ok(body)
            }
            Some(Err(refused)) => Err(refused),
            None if reading => {
                let seen = page_apps::last_seen(&files_dir, msg_id, file);
                let mut body = seen
                    .as_ref()
                    .map_or_else(|| json!({}), |seen| seen.body.clone());
                body["offline"] = json!(true);
                if let Some(seen) = seen {
                    body["at"] = json!(seen.at);
                }
                Ok(body)
            }
            None => Err(
                "The computer that keeps this app did not answer, so this may not be saved.".into(),
            ),
        }
    }

    /// The computer that keeps the app of `file` in post `msg_id`: the
    /// one the post was written on. `None` is this one.
    async fn app_host(
        &self,
        channel: &ChannelId,
        msg_id: &str,
        file: &str,
    ) -> Result<Option<String>, String> {
        let gone = || "This app's message is not here.".to_string();
        let (_, post) = self
            .local
            .find_post(channel, msg_id)
            .await
            .map_err(|e| e.to_string())?
            .ok_or_else(gone)?;
        let ChannelEvent::Posted {
            author,
            attachments,
            from,
            ..
        } = &post
        else {
            return Err(gone());
        };
        if !attachments
            .iter()
            .any(|a| a.sha256.as_deref() == Some(file))
        {
            return Err(gone());
        }
        let me = self
            .ctx
            .read()
            .await
            .clone()
            .map(|c| c.caller_runtime_id.clone());
        match from {
            Some(from) if Some(&from.device) == me.as_ref() => Ok(None),
            Some(from) if me.is_some() => Ok(Some(from.device.clone())),
            // Written here: by this computer's person or one of its pekos.
            _ => {
                let author = author.parse::<ActorRef>().map_err(|_| gone())?;
                let here = |id: &str| match id.split_once('@') {
                    Some((_, runtime)) => Some(runtime) == me.as_deref(),
                    None => true,
                };
                match self.local.actor_info(&author).await.local_id {
                    Some(id) if here(&id) => Ok(None),
                    _ => Err("The computer that keeps this app is not known.".into()),
                }
            }
        }
    }

    /// This computer's person, who owns every app kept here.
    async fn app_owner(&self) -> Person {
        let me = self.local.actor_info(&ActorRef::User("local".into())).await;
        Person {
            address: me.hub_address().unwrap_or(me.address),
            owner: true,
        }
    }

    /// Carry out `action` on an app kept on this computer.
    async fn app_kept_here(
        &self,
        channel: &ChannelId,
        msg_id: &str,
        file: &str,
        who: &Person,
        request: &str,
        action: Action,
    ) -> Result<Value, String> {
        let files_dir = self
            .local
            .files_dir(channel)
            .await
            .map_err(|e| e.to_string())?;
        let app = page_apps::stored_app(&files_dir, file)?;
        let view = page_apps::act(&files_dir, msg_id, file, &app, who, request, action)?;
        let mut body = page_apps::named(self.local.as_ref(), view).await;
        let owner = self.local.actor_info(&ActorRef::User("local".into())).await;
        body["owner"] = json!(owner.name);
        body["yours"] = json!(who.owner);
        Ok(body)
    }

    /// Ask `host`; `None` when it does not answer.
    async fn ask_app(
        &self,
        host: &str,
        channel: &ChannelId,
        msg_id: &str,
        file: &str,
        request_id: String,
        action: Action,
    ) -> Option<Result<Value, String>> {
        let ctx = self.ctx.read().await.clone()?;
        let handle = ctx.tunnel.read().await.clone()?;
        let person = self.app_owner().await.address;
        if !is_person(&person) {
            return Some(Err("Sign in to PekoHub to use this app.".into()));
        }
        let statement = AppRequest {
            v: REQUEST_VERSION.into(),
            request_id: request_id.clone(),
            runtime_id: ctx.caller_runtime_id.clone(),
            recipient_runtime_id: host.to_string(),
            person,
            channel_id: channel.as_str().to_string(),
            msg_id: msg_id.to_string(),
            file: file.to_string(),
            action,
            iat: chrono::Utc::now().timestamp(),
        };
        let payload = serde_json::to_vec(&statement).ok()?;
        let (reply, answer) = tokio::sync::oneshot::channel();
        self.page_app_pending.lock().unwrap().insert(
            request_id.clone(),
            PendingApp {
                host: host.to_string(),
                reply,
            },
        );
        let sent = handle.send(TunnelMessage::TunnelPageAppRequest {
            request_id: request_id.clone(),
            source_runtime_id: ctx.caller_runtime_id.clone(),
            recipient_runtime_id: host.to_string(),
            statement: jws_sign(&ctx.signing_key, &payload),
        });
        let answered = match sent {
            Ok(()) => tokio::time::timeout(WAIT, answer).await.ok(),
            Err(_) => None,
        };
        self.page_app_pending.lock().unwrap().remove(&request_id);
        answered?.ok()
    }

    /// The app's computer answered: taken only for a request of ours, from
    /// the computer asked.
    pub(crate) async fn on_page_app(&self, source: &str, compact: &str) {
        let Some(ctx) = self.ctx.read().await.clone() else {
            return;
        };
        let Some(answer) = signed_by::<AppAnswer>(source, compact).filter(|a| {
            a.v == ANSWER_VERSION
                && a.runtime_id == source
                && a.recipient_runtime_id == ctx.caller_runtime_id
                && fresh(a.iat)
        }) else {
            warn!(%source, "an app's answer failed verification; dropped");
            return;
        };
        let mut pending = self.page_app_pending.lock().unwrap();
        if pending
            .get(&answer.request_id)
            .is_none_or(|p| p.host != source)
        {
            debug!(%source, "unrequested app answer dropped");
            return;
        }
        if let Some(waiting) = pending.remove(&answer.request_id) {
            let _ = waiting.reply.send(answer.outcome);
        }
    }

    /// Another member's computer asks something of an app kept here. One
    /// that cannot prove whose computer it is, or whose person is not in
    /// the group, gets no answer.
    pub(crate) async fn on_page_app_request(
        &self,
        handle: &TunnelHandle,
        source: &str,
        compact: &str,
    ) {
        let Some(ctx) = self.ctx.read().await.clone() else {
            return;
        };
        let Some(request) = signed_by::<AppRequest>(source, compact).filter(|r| {
            r.v == REQUEST_VERSION
                && r.runtime_id == source
                && r.recipient_runtime_id == ctx.caller_runtime_id
                && fresh(r.iat)
        }) else {
            warn!(%source, "a request to an app failed verification; dropped");
            return;
        };
        let Some(outcome) = self.answer_app_request(source, &request).await else {
            debug!(%source, "a request to an app from outside its group; dropped");
            return;
        };
        let answer = AppAnswer {
            v: ANSWER_VERSION.into(),
            request_id: request.request_id.clone(),
            runtime_id: ctx.caller_runtime_id.clone(),
            recipient_runtime_id: source.to_string(),
            outcome,
            iat: chrono::Utc::now().timestamp(),
        };
        let Ok(payload) = serde_json::to_vec(&answer) else {
            return;
        };
        let _ = handle.send(TunnelMessage::TunnelPageApp {
            request_id: request.request_id,
            source_runtime_id: ctx.caller_runtime_id.clone(),
            recipient_runtime_id: source.to_string(),
            statement: jws_sign(&ctx.signing_key, &payload),
        });
    }

    async fn answer_app_request(
        &self,
        source: &str,
        request: &AppRequest,
    ) -> Option<Result<Value, String>> {
        let channel = ChannelId::parse(&request.channel_id)?;
        if !is_person(&request.person) || !self.is_group(&channel).await {
            return None;
        }
        if !self.roster(&channel).await?.is_member(&request.person) {
            return None;
        }
        // The name on an entry is the account whose device list holds the
        // computer that signed this, never one the page or PekoHub gives.
        match self.person_device_strict(&request.person, source) {
            Some(true) => {}
            Some(false) => return None,
            None => {
                self.ask_device_list(&request.person).await;
                return Some(Err("Your computer is not known here yet. Try again.".into()));
            }
        }
        match self
            .app_host(&channel, &request.msg_id, &request.file)
            .await
        {
            Ok(None) => {}
            Ok(Some(_)) => return Some(Err("This computer does not keep this app.".into())),
            Err(why) => return Some(Err(why)),
        }
        let who = Person {
            owner: request.person == self.app_owner().await.address,
            address: request.person.clone(),
        };
        Some(
            self.app_kept_here(
                &channel,
                &request.msg_id,
                &request.file,
                &who,
                &request.request_id,
                request.action.clone(),
            )
            .await,
        )
    }
}
