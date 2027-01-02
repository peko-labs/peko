//! Phones on the daemon side (ADR-108): the device verbs, the person's
//! read mark between their runtimes, live events, and push; and the owner's
//! devices for IPC (ADR-111).
//!
//! A phone never names an IPC request. Each verb in [`AppState::device_verb`]
//! is carried out here as the runtime's local user; a verb that is not in
//! that table does not exist for a phone. What decides whether a device
//! message is believed at all is [`crate::tunnel::devices::DeviceGate`].

use std::collections::{HashMap, HashSet};
use std::str::FromStr as _;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, Utc};
use peko_auth::caller::CallerContext;
use peko_channel::{ChannelEvent, ChannelId, ChannelPort as _, ConversationKind, StoreSignal};
use peko_subject::ActorRef;
use serde_json::{json, Value};

use super::AppState;
use crate::ipc::packet::{RequestPacket, ResponsePacket};
use crate::tunnel::device_sync::{DeviceSync, ShownCode};
use crate::tunnel::devices::{
    seal_notification, sign_event, sign_read_mark, sign_response, verify_read_mark, DeviceGate,
    DeviceNotifyPayload, DeviceRecord, ReadMarkPayload, DEVICE_NOTIFY_VERSION, READ_MARK_VERSION,
};
use crate::tunnel::TunnelMessage;

/// Longest text a phone may post.
const MAX_POST_CHARS: usize = 32_000;
/// Most posts one `read` returns.
const MAX_READ: usize = 100;
/// Most notes one `notes` answer carries (ADR-155 D1).
const MAX_NOTES: usize = 200;
/// ADR-108 D8: the most of a file a phone is given at once.
const FILE_CHUNK_BYTES: usize = 256 * 1024;
/// The most of a file a phone sends at once: signed and encoded, it
/// still fits the 256 KB PekoHub lets a phone send.
const UPLOAD_CHUNK_BYTES: usize = 96 * 1024;
/// How long a file a phone sent waits for the post that names it.
const UPLOAD_KEPT: Duration = Duration::from_hours(1);
/// A notification waits this long; it is not sent if the person has read
/// the post by then (ADR-108 D6).
// In tests, long enough for a read to land inside it on a busy machine
// (300 ms was not, on a Windows runner: the post and the read took longer).
const NOTIFY_HOLD: Duration = if cfg!(test) {
    Duration::from_millis(1500)
} else {
    Duration::from_secs(5)
};
/// How often runs and approval requests are looked at for phones.
const POLL: Duration = if cfg!(test) {
    Duration::from_millis(50)
} else {
    Duration::from_secs(2)
};
/// Cards visitors cause, of which a peko pushes at most one per
/// `GROUP_PUSH_EVERY` (ADR-133 §5); the rest wait for one summary.
const GROUPED_KINDS: &[&str] = &["visitor_block", "access_request"];
const GROUP_PUSH_EVERY: Duration = if cfg!(test) {
    Duration::from_millis(300)
} else {
    Duration::from_hours(1)
};
/// Longest `approvals` waits for the person's other computers.
const REMOTE_APPROVALS_WAIT: Duration = Duration::from_secs(5);
/// Longest notification body.
const NOTIFY_BODY_CHARS: usize = 240;
/// What a phone may answer a message request with (ADR-095 D6).
const REQUEST_ANSWERS: &[&str] = &["accept", "decline", "block"];
/// Longest name a phone gives a person it opens a chat with.
const MAX_PERSON_NAME_CHARS: usize = 80;
/// Longest group name a phone may give (as a roster chain allows).
const MAX_GROUP_NAME_CHARS: usize = 128;

/// The most faces a group's icon shows, as on the desktop.
const GROUP_FACES: usize = 4;

/// What the daemon keeps for phones and the device list.
pub(crate) struct DeviceRuntime {
    pub(crate) gate: Arc<DeviceGate>,
    /// ADR-111: the owner's device list, kept current (made on first use).
    sync: std::sync::OnceLock<Arc<DeviceSync>>,
    /// Conversations a notification went out for and no clear has yet.
    notified: Mutex<HashSet<String>>,
    /// ADR-133 §5: per peko, when its last grouped card was pushed and
    /// how many came since without a push of their own.
    grouped: Mutex<HashMap<String, (std::time::Instant, usize)>>,
    /// ADR-153: asks the phones were told about.
    asks_pushed: Mutex<HashSet<String>>,
    /// Held from looking for a post to making it, so two tries at one
    /// post, arriving together, make it once.
    posting: tokio::sync::Mutex<()>,
    /// Held from looking at what an upload holds to adding a piece, so
    /// two tries at one piece, arriving together, add it once.
    uploading: tokio::sync::Mutex<()>,
    pump_started: AtomicBool,
}

impl DeviceRuntime {
    pub(crate) fn new(gate: DeviceGate) -> Self {
        Self {
            gate: Arc::new(gate),
            sync: std::sync::OnceLock::new(),
            notified: Mutex::new(HashSet::new()),
            grouped: Mutex::new(HashMap::new()),
            asks_pushed: Mutex::new(HashSet::new()),
            posting: tokio::sync::Mutex::new(()),
            uploading: tokio::sync::Mutex::new(()),
            pump_started: AtomicBool::new(false),
        }
    }
}

/// Collects what an IPC handler answers.
struct Collect(Mutex<Vec<ResponsePacket>>);

#[async_trait::async_trait]
impl crate::ipc::response_sink::ResponseSink for Collect {
    async fn send_bytes(&self, bytes: &[u8]) -> std::io::Result<()> {
        let packet = serde_json::from_slice(bytes).map_err(std::io::Error::other)?;
        self.0.lock().expect("collect sink").push(packet);
        Ok(())
    }
}

fn me() -> ActorRef {
    ActorRef::User("local".into())
}

pub(super) fn arg_str<'a>(args: &'a Value, key: &str) -> Result<&'a str, String> {
    args.get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("[bad_request] `{key}` is required"))
}

/// A message request as a phone is told of it: who asks and when, never
/// which computer it came from or anything they wrote.
fn request_row(request: &peko_channel::DmRequest) -> Value {
    json!({
        "channel": request.channel.as_str(),
        "from": request.from,
        "account": request.from.strip_prefix("user:hub:"),
        "name": request.name,
        "received_at": request.received_at,
    })
}

/// Set `key` in an answer when there is something to say.
fn put(out: &mut Value, key: &str, value: Option<String>) {
    if let Some(value) = value.filter(|v| !v.trim().is_empty()) {
        out[key] = json!(value);
    }
}

fn truncate(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// What a notification says of a post: its words, or what it carries when
/// it has none.
fn said(text: String, attachments: &[peko_protocol::channel::Attachment]) -> String {
    let Some(first) = attachments.first() else {
        return text;
    };
    if !text.trim().is_empty() {
        return text;
    }
    let photos = attachments.iter().all(|a| a.mime.starts_with("image/"));
    match (attachments.len(), photos) {
        (1, true) => "Photo".into(),
        (1, false) => first.name.clone(),
        (n, true) => format!("{n} photos"),
        (n, false) => format!("{n} files"),
    }
}

/// Who sits in on a conversation, as a phone reads it (ADR-155 D4).
fn sit_in_row(answer: ResponsePacket) -> Result<Value, String> {
    match answer {
        ResponsePacket::ChannelSitInResult {
            peko, on, brief, ..
        } => Ok(json!({
            "on": on,
            "peko": peko.map(|p| json!({ "id": p.local_id, "name": p.name })),
            "brief": brief,
        })),
        _ => Err("unexpected answer".into()),
    }
}

impl AppState {
    fn store(&self) -> &Arc<peko_channel::ChannelStore> {
        self.tunnel_channel_port.local()
    }

    /// The owner's phones.
    pub(crate) fn phones(&self) -> Arc<DeviceGate> {
        Arc::clone(&self.devices.gate)
    }

    async fn send_to_hub(&self, message: TunnelMessage) -> bool {
        match self.tunnel_handle_slot.read().await.as_ref() {
            Some(handle) => handle.send(message).is_ok(),
            None => false,
        }
    }

    /// Carry out one fixed IPC request as the runtime's local user and
    /// return its single answer. The request is built here, never by a
    /// phone.
    pub(super) async fn as_local_user(
        &self,
        request: RequestPacket,
    ) -> Result<ResponsePacket, String> {
        let sink = Collect(Mutex::new(Vec::new()));
        // Boxed: every verb here would otherwise carry the whole
        // dispatcher's future in its own.
        Box::pin(crate::ipc::handlers::RequestDispatcher::dispatch(
            self.clone(),
            request,
            &CallerContext::local(),
            &sink,
            &crate::ipc::server::PeerAddr::Ip(([127, 0, 0, 1], 0).into()),
        ))
        .await
        .map_err(|e| format!("{e:#}"))?;
        match sink.0.into_inner().expect("collect sink").pop() {
            Some(ResponsePacket::Error { message, .. }) => Err(message),
            Some(packet) => Ok(packet),
            None => Err("no answer".into()),
        }
    }

    // ── The device list (ADR-111) ─────────────────────────────────────

    /// What keeps the owner's device list current and runs joins.
    pub(crate) fn device_sync(&self) -> Arc<DeviceSync> {
        Arc::clone(self.devices.sync.get_or_init(|| {
            DeviceSync::new(
                Arc::clone(&self.runtime_signing_key),
                crate::tunnel::TunnelHost::runtime_display_name(self),
                Arc::clone(&self.principal_manager),
                Arc::clone(&self.devices.gate),
                Arc::clone(&self.tunnel_handle_slot),
            )
        }))
    }

    /// Remove a device from the owner's list, and audit it. `by` says who
    /// removed it (`owner`, or the phone itself).
    ///
    /// # Errors
    ///
    /// No such device, or PekoHub did not take the change.
    pub(crate) async fn device_remove(&self, device_id: &str, by: &str) -> Result<bool, String> {
        self.device_sync().remove(device_id).await?;
        // ADR-161 D6: a phone taken off stops typing at once.
        if let Some(board) = self.channel_port.answering() {
            board.stop_local_typing(Some(&format!("device:{device_id}")));
        }
        let _ = self
            .observability
            .audit_security(
                "device.removed",
                None,
                json!({ "device": device_id, "by": by }),
            )
            .await;
        Ok(true)
    }

    // ── Inbound device messages ───────────────────────────────────────

    /// A device message PekoHub relayed, or a read mark from another of
    /// the person's runtimes.
    pub(crate) async fn on_device_message(&self, message: TunnelMessage) {
        let gate = &self.devices.gate;
        match message {
            TunnelMessage::TunnelDeviceRequest {
                request_id,
                device_id,
                runtime_id,
                signature,
            } => {
                if runtime_id != gate.runtime_id() {
                    return;
                }
                let outcome =
                    match gate.verify_request(&request_id, &device_id, &runtime_id, &signature) {
                        Ok((device, request)) => {
                            self.device_verb(&device, &request.verb, &request.args)
                                .await
                        }
                        Err(refusal) => {
                            tracing::debug!(%device_id, "device request refused: {refusal}");
                            Err(refusal)
                        }
                    };
                let signature = sign_response(
                    &self.runtime_signing_key,
                    &request_id,
                    &device_id,
                    &runtime_id,
                    outcome,
                );
                self.send_to_hub(TunnelMessage::TunnelDeviceResponse {
                    request_id,
                    device_id,
                    runtime_id,
                    signature,
                })
                .await;
            }
            TunnelMessage::TunnelDeviceGone { device_id } => gate.unwatch(&device_id),
            TunnelMessage::TunnelReadMark {
                request_id,
                source_runtime_id,
                source_principal_did,
                channel_id,
                msg_id,
                signature,
            } => {
                self.on_read_mark(
                    &request_id,
                    &source_runtime_id,
                    &source_principal_did,
                    &channel_id,
                    &msg_id,
                    &signature,
                )
                .await;
            }
            _ => {}
        }
    }

    // ── Verbs ─────────────────────────────────────────────────────────

    /// ADR-108 D3: the whole of what a phone may ask.
    async fn device_verb(
        &self,
        device: &DeviceRecord,
        verb: &str,
        args: &Value,
    ) -> Result<Value, String> {
        match verb {
            "conversations" => self.verb_conversations().await,
            "read" => self.verb_read(args).await,
            "post" => self.verb_post(device, args).await,
            "react" => self.verb_react(args).await,
            "notes" => self.verb_notes(args).await,
            "note" => self.verb_note(args).await,
            "sit_in" => self.verb_sit_in(args).await,
            "file" => self.verb_file(args).await,
            "upload" => self.verb_upload(device, args).await,
            "mark_read" => {
                let channel = self.person_channel(arg_str(args, "channel")?).await?;
                let moved = self
                    .person_mark_read(&channel, arg_str(args, "msg_id")?)
                    .await?;
                Ok(json!({ "moved": moved == peko_channel::PersonMarkMove::Moved }))
            }
            "approvals" => self.verb_approvals().await,
            "secrets" => self.verb_secrets().await,
            "secret_provide" => self.verb_secret_answer(device, args, true).await,
            "secret_decline" => self.verb_secret_answer(device, args, false).await,
            "approval_decide" => self.verb_approval_decide(device, args).await,
            "access" | "access_set" | "access_undo" => self.verb_access(device, verb, args).await,
            "models" | "model_use" | "model_key" | "model_sign_in" => {
                self.verb_models(device, verb, args).await
            }
            "peko_create" => self.verb_peko_create(device, args).await,
            "limits" => self.verb_limits().await,
            "limit_set" => self.verb_limit_set(device, args).await,
            "update" => self.verb_update(device, false).await,
            "update_install" => self.verb_update(device, true).await,
            "browsers" => self.verb_browsers().await,
            "browser" => self.verb_browser(device, args).await,
            "stop" => self.verb_stop(args).await,
            "requests" => self.verb_requests().await,
            "request_answer" => self.verb_request_answer(args).await,
            "open_dm" => self.verb_open_dm(args).await,
            "person_block" => self.verb_person_block(args).await,
            "blocked" => self.verb_blocked().await,
            "friends" | "friend_set" | "open_to_messages" | "friends_answer" => {
                self.verb_friends(verb, args).await
            }
            "group_create" => self.verb_group_create(args).await,
            "group_info" => self.verb_group_info(args).await,
            "group_add" => self.verb_group_add(device, args).await,
            "group_transfer" => self.verb_group_transfer(device, args).await,
            "group_rename" => self.verb_group_rename(device, args).await,
            "group_remove" => self.verb_group_remove(device, args).await,
            "group_leave" => self.verb_group_leave(device, args).await,
            "group_link" => self.verb_group_link(device, args).await,
            "group_join" => self.verb_group_join(args).await,
            "group_wake" => self.verb_group_wake(args).await,
            "group_invitation_answer" => self.verb_group_invitation_answer(args).await,
            "profile" => self.verb_profile(args).await,
            "name_set" => self.verb_name_set(args).await,
            "board" => {
                let channel = self.person_channel(arg_str(args, "channel")?).await?;
                match self
                    .as_local_user(RequestPacket::ChannelBoard {
                        request_id: 1,
                        channel: channel.as_str().to_string(),
                        sender_name: None,
                        op: None,
                    })
                    .await?
                {
                    ResponsePacket::ChannelBoardResult { items, .. } => {
                        Ok(json!({ "items": items }))
                    }
                    _ => Err("unexpected answer".into()),
                }
            }
            // ADR-108 D19: an app in a group (ADR-166), as on the computer.
            "page_app" => {
                let channel = self.person_channel(arg_str(args, "channel")?).await?;
                let action = serde_json::from_value(args["action"].clone())
                    .map_err(|e| format!("[bad_request] `action`: {e}"))?;
                self.tunnel_channel_port
                    .page_app(
                        &channel,
                        arg_str(args, "msg_id")?,
                        arg_str(args, "file")?,
                        action,
                    )
                    .await
            }
            "watch" => {
                self.devices.gate.watch(&device.device_id);
                self.start_device_pump();
                Ok(json!({ "watching": true }))
            }
            "unwatch" => {
                self.devices.gate.unwatch(&device.device_id);
                Ok(json!({ "watching": false }))
            }
            "unpair" => {
                self.device_remove(&device.device_id, "device").await?;
                Ok(json!({ "paired": false }))
            }
            // ADR-161 D6 (amends ADR-108): who is answering and typing in
            // the person's conversations, and whether typing is shown.
            "activity" => Ok(json!({
                "answering": crate::ipc::handlers::device::DeviceHost::answering(self).await,
                "typing": self.typing_in_person_channels().await,
                "typing_enabled": self.typing_shown(),
            })),
            "typing" => {
                let channel = arg_str(args, "channel")?;
                let seq = args
                    .get("seq")
                    .and_then(Value::as_u64)
                    .ok_or_else(|| "[bad_request] `seq` is required".to_string())?;
                let typing = args
                    .get("typing")
                    .and_then(Value::as_bool)
                    .ok_or_else(|| "[bad_request] `typing` is required".to_string())?;
                let source = format!("device:{}", device.device_id);
                let accepted = self
                    .note_person_typing(&source, channel, seq, typing)
                    .await?;
                Ok(json!({ "accepted": accepted }))
            }
            other => Err(format!("[unknown_verb] a phone cannot ask for `{other}`")),
        }
    }

    /// A device verb as a paired phone's verified request reaches it, for
    /// tests that build their computers another way.
    #[cfg(test)]
    pub(crate) async fn device_verb_for_test(
        &self,
        verb: &str,
        args: Value,
    ) -> Result<Value, String> {
        let device = DeviceRecord {
            device_id: "dev_test".into(),
            name: "Test phone".into(),
            platform: String::new(),
            signing_key: String::new(),
            agreement_key: String::new(),
            paired_at: String::new(),
            last_seen: None,
        };
        self.device_verb(&device, verb, &args).await
    }

    /// The person's PekoHub address (`user:hub:<id>`), when they have one.
    async fn person_hub_address(&self) -> Option<String> {
        self.channel_port.actor_info(&me()).await.hub_address()
    }

    fn typing_setting_path(&self) -> std::path::PathBuf {
        crate::daemon::typing::setting_path(&self.path_resolver.runtime_dir())
    }

    /// ADR-161 D3: whether this computer tells others its person types.
    pub(crate) fn typing_shown(&self) -> bool {
        crate::daemon::typing::enabled(&self.typing_setting_path())
    }

    /// ADR-161 D3: keep the choice; turning it off stops every window and
    /// phone typing now (the other computers are told it stopped).
    pub(crate) fn set_typing_shown(&self, enabled: bool) -> Result<(), String> {
        crate::daemon::typing::set_enabled(&self.typing_setting_path(), enabled)
            .map_err(|e| format!("could not keep the setting: {e}"))?;
        if !enabled {
            if let Some(board) = self.channel_port.answering() {
                board.stop_local_typing(None);
            }
        }
        Ok(())
    }

    /// ADR-161 D3: a window or phone of the person says they are typing in
    /// `channel` (a conversation they are in), or stopped. A start while
    /// typing is not shown is dropped (`false`); a stop always counts.
    pub(crate) async fn note_person_typing(
        &self,
        source: &str,
        channel: &str,
        seq: u64,
        typing: bool,
    ) -> Result<bool, String> {
        let channel = self.person_channel(channel).await?;
        let shown = self.typing_shown();
        if typing && !shown {
            return Ok(false);
        }
        let Some(board) = self.channel_port.answering() else {
            return Ok(false);
        };
        let person = match self.person_hub_address().await {
            Some(address) => address,
            None => self.channel_port.actor_info(&me()).await.address,
        };
        board.local_typing(source, &person, channel.as_str(), seq, typing);
        Ok(shown)
    }

    /// ADR-161 D3: who is typing in the conversations the person is in,
    /// never the person.
    pub(crate) async fn typing_in_person_channels(&self) -> Vec<peko_channel::TypingEntry> {
        let entries = self.tunnel_channel_port.typing_now().await;
        if entries.is_empty() {
            return entries;
        }
        let mine: std::collections::HashSet<String> = self
            .store()
            .person_channels()
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|(channel, _)| channel.as_str().to_string())
            .collect();
        let me_info = self.channel_port.actor_info(&me()).await;
        let mut own = vec![me_info.address.clone()];
        own.extend(me_info.hub_address());
        entries
            .into_iter()
            .filter(|entry| mine.contains(&entry.channel) && !own.contains(&entry.actor))
            .collect()
    }

    /// A conversation the person is in, by its id.
    async fn person_channel(&self, raw: &str) -> Result<ChannelId, String> {
        let missing = || "[not_found] no such conversation".to_string();
        let channel = ChannelId::parse(raw).ok_or_else(missing)?;
        if self
            .tunnel_channel_port
            .belongs_to_another_account(&channel)
            .await
        {
            return Err(missing());
        }
        match self.channel_port.list_members(&channel).await {
            Ok(members) if members.contains(&me()) => Ok(channel),
            _ => Err(missing()),
        }
    }

    /// What an actor is called here.
    async fn display_name(&self, address: &str) -> String {
        match ActorRef::from_str(address) {
            Ok(actor) => {
                // ADR-142 D7: a peko by the name it shows.
                let info = self.channel_port.actor_info(&actor).await;
                info.display_name.or(info.name).unwrap_or(info.address)
            }
            Err(_) => address.to_string(),
        }
    }

    /// The conversations a run is working in now.
    async fn working_channels(&self) -> HashSet<String> {
        let running: HashSet<String> = self
            .streaming_runs
            .lock()
            .expect("streaming runs")
            .keys()
            .cloned()
            .collect();
        let mut out = HashSet::new();
        if running.is_empty() {
            return out;
        }
        for principal in self.principal_manager.list_all().await {
            let mut sessions = peko_session::manager::SessionManager::new()
                .with_sessions_dir_internal(principal.memory.sessions_dir());
            let Ok(metas) = sessions.list_all_sessions(false).await else {
                continue;
            };
            for meta in metas {
                if running.contains(&meta.session_id.to_string()) {
                    out.extend(meta.channel_id);
                }
            }
        }
        out
    }

    /// The conversations where a peko could not answer, as a phone says it
    /// under the last message: what went wrong last (ADR-089 D5), and when a
    /// waiting run tries again. The provider's words stay on this computer.
    async fn failures(&self) -> HashMap<String, Value> {
        let mut out: HashMap<String, (DateTime<Utc>, Value)> = HashMap::new();
        for principal in self.principal_manager.list_all().await {
            let mut last: HashMap<String, (DateTime<Utc>, String, Option<DateTime<Utc>>)> =
                principal
                    .run_failures
                    .all()
                    .into_iter()
                    .map(|(channel, failure)| (channel, (failure.at, failure.kind, None)))
                    .collect();
            for run in principal.parking.all() {
                let Some(channel) = run.conversation else {
                    continue;
                };
                let at = last.get(&channel).map_or(run.since, |(at, ..)| *at);
                last.insert(channel, (at, run.kind, Some(run.next_attempt_at)));
            }
            if last.is_empty() {
                continue;
            }
            let actor = ActorRef::from(&principal.id);
            let address = self.channel_port.actor_info(&actor).await.address;
            let name = principal.name().await;
            for (channel, (at, kind, next)) in last {
                // In a group, the newest of its pekos' failures.
                if out.get(&channel).is_some_and(|(newer, _)| *newer > at) {
                    continue;
                }
                let mut failure = json!({
                    "kind": kind,
                    "at": at.to_rfc3339(),
                    "actor": address,
                    "name": name,
                });
                if let Some(next) = next {
                    failure["next_attempt_at"] = json!(next.to_rfc3339());
                }
                out.insert(channel, (at, failure));
            }
        }
        out.into_iter()
            .map(|(channel, (_, failure))| (channel, failure))
            .collect()
    }

    /// The face of a peko hosted here, as a phone draws it (`garden:fern`).
    async fn hosted_avatar(&self, info: &peko_channel::ActorInfo) -> Option<String> {
        if info.kind != "principal" {
            return None;
        }
        let id = peko_subject::PrincipalId(info.local_id.clone()?);
        let principal = self.principal_manager.get(id).await?;
        let config = principal.config.read().await;
        config.identity.avatar.clone()
    }

    /// Whose faces make a group's icon, as the desktop picks them
    /// (`groupFaces`): the first others on its member list, and the person
    /// while a place is left. Empty when the list can't be read.
    async fn group_faces(&self, channel: &ChannelId) -> Vec<Value> {
        let asked = RequestPacket::ChannelInfo {
            request_id: 1,
            channel: channel.as_str().to_string(),
        };
        let Ok(ResponsePacket::ChannelInfoResult { mut people, .. }) =
            self.as_local_user(asked).await
        else {
            return Vec::new();
        };
        // Stable: the others keep their order.
        people.sort_by_key(|p| p.you);
        let mut faces = Vec::new();
        for person in people.into_iter().take(GROUP_FACES) {
            let mut face = json!({
                "address": person.address,
                "name": person.display_name.or(person.name),
            });
            if let Ok(actor) = ActorRef::from_str(&person.address) {
                let info = self.channel_port.actor_info(&actor).await;
                put(&mut face, "avatar", self.hosted_avatar(&info).await);
            }
            faces.push(face);
        }
        faces
    }

    async fn verb_conversations(&self) -> Result<Value, String> {
        let store = self.store();
        let working = self.working_channels().await;
        let failures = self.failures().await;
        let own = me();
        let account = store.actor_info(&own).await.hub_id;
        // ADR-095 D6: the person's DMs with other people, and whether the
        // other person has accepted yet, as the desktop is told; and whom
        // they blocked, since nothing from them arrives there any more.
        let mut person_dms: HashMap<String, (bool, bool)> = HashMap::new();
        let mut blocked = peko_channel::BlockList::default();
        if let Some(account) = account.as_deref() {
            self.tunnel_channel_port.look_at_ended(account);
            for dm in self.tunnel_channel_port.person_dm_summaries(account).await {
                person_dms.insert(dm.channel.as_str().to_string(), (dm.waiting, dm.closed));
            }
            blocked = store.block_list(account).await.unwrap_or_default();
        }
        let mut rows = Vec::new();
        for (channel, kind) in store.person_channels().await.map_err(|e| e.to_string())? {
            if self
                .tunnel_channel_port
                .belongs_to_another_account(&channel)
                .await
            {
                continue;
            }
            let read = store.person_read(&channel).await.unwrap_or_default();
            let last = match store.newest_post(&channel).await.ok().flatten() {
                Some(ChannelEvent::Posted {
                    author,
                    text,
                    at,
                    msg_id,
                    notice,
                    attachments,
                    ..
                }) => {
                    let mut last = json!({
                        "msg_id": msg_id,
                        "author": author,
                        "author_name": self.display_name(&author).await,
                        "text": truncate(&text, NOTIFY_BODY_CHARS),
                        "at": at,
                    });
                    // ADR-148: the phone draws a notice as the runtime's.
                    if let Some(notice) = notice {
                        last["notice"] = json!(notice);
                    }
                    // What it carries, for a post without words.
                    if !attachments.is_empty() {
                        last["files"] = attachments
                            .iter()
                            .map(|a| json!({ "name": a.name, "mime": a.mime }))
                            .collect();
                    }
                    last
                }
                _ => Value::Null,
            };
            let mut row = json!({
                "channel": channel.as_str(),
                "kind": kind,
                "last": last,
                "unread": read.unread,
                "read": read.mark,
                "working": working.contains(channel.as_str()),
                "failure": failures.get(channel.as_str()),
            });
            // ADR-155 D4: a chat a peko reads shows it wherever it is listed.
            if let Ok(Some(sitting)) = store.sit_in(&channel).await {
                row["sit_in"] = json!(sitting.on.as_str());
            }
            if let Some((waiting, closed)) = person_dms.get(channel.as_str()) {
                row["waiting"] = json!(waiting);
                // Hub ADR-021 D2: read, not written in.
                if *closed {
                    row["closed"] = json!(true);
                }
            }
            match kind {
                ConversationKind::Dm => {
                    let peer = self
                        .channel_port
                        .list_members(&channel)
                        .await
                        .unwrap_or_default()
                        .into_iter()
                        .find(|m| *m != own);
                    if let Some(peer) = peer {
                        let info = self.channel_port.actor_info(&peer).await;
                        // A removed peko answers nobody: its chat leaves
                        // the phone's list, as it leaves the computer's.
                        if store.is_removed(&info.address) {
                            continue;
                        }
                        row["name"] = json!(info
                            .display_name
                            .clone()
                            .or_else(|| info.name.clone())
                            .unwrap_or_else(|| info.address.clone()));
                        row["peer"] = json!({
                            "address": info.address,
                            "kind": info.kind,
                            "name": info.name,
                            "display_name": info.display_name,
                        });
                        put(&mut row["peer"], "avatar", self.hosted_avatar(&info).await);
                        // By which a phone asks PekoHub for their card
                        // (ADR-167).
                        put(&mut row["peer"], "hub_id", info.hub_id.clone());
                        if blocked.has(&info.address) {
                            row["blocked"] = json!(true);
                        }
                    }
                }
                ConversationKind::Group => {
                    row["name"] = json!(store.channel_name(&channel).await.unwrap_or_default());
                    row["faces"] = json!(self.group_faces(&channel).await);
                }
            }
            // A conversation nobody has written in yet is as new as the
            // day it began, not older than every other.
            let began = store
                .channel_created_at(&channel)
                .await
                .map(|at| at.to_rfc3339())
                .unwrap_or_default();
            rows.push((began, row));
        }
        rows.sort_by(|(began_a, a), (began_b, b)| {
            let at =
                |row: &Value, began: &str| row["last"]["at"].as_str().unwrap_or(began).to_string();
            at(b, began_b).cmp(&at(a, began_a))
        });
        let rows: Vec<Value> = rows.into_iter().map(|(_, row)| row).collect();
        let mut invitations = Vec::new();
        for invitation in self.waiting_invitations().await {
            invitations.push(self.invitation_row(&invitation).await);
        }
        Ok(json!({ "conversations": rows, "invitations": invitations }))
    }

    // ── People (ADR-095 D6, ADR-108 D14) ──────────────────────────────

    /// The people asking to message the person. A request names who
    /// asks, never what they wrote.
    async fn verb_requests(&self) -> Result<Value, String> {
        match self
            .as_local_user(RequestPacket::ChannelDmRequests { request_id: 1 })
            .await?
        {
            ResponsePacket::ChannelDmRequestsResult { requests, .. } => {
                let rows: Vec<Value> = requests.iter().map(request_row).collect();
                Ok(json!({ "requests": rows }))
            }
            _ => Err("unexpected answer".into()),
        }
    }

    /// Accept, decline, or block one message request.
    async fn verb_request_answer(&self, args: &Value) -> Result<Value, String> {
        let channel = ChannelId::parse(arg_str(args, "channel")?)
            .ok_or_else(|| "[not_found] no such message request".to_string())?;
        let answer = arg_str(args, "answer")?;
        if !REQUEST_ANSWERS.contains(&answer) {
            return Err("[bad_request] `answer` is accept, decline, or block".into());
        }
        match self
            .as_local_user(RequestPacket::ChannelDmRequestAnswer {
                request_id: 1,
                channel: channel.as_str().to_string(),
                answer: answer.to_string(),
            })
            .await?
        {
            ResponsePacket::ChannelPersonDmOpened { channel, peer, .. } => {
                Ok(json!({ "answer": answer, "channel": channel.as_str(), "peer": peer }))
            }
            ResponsePacket::Done { success: true, .. } => Ok(json!({ "answer": answer })),
            ResponsePacket::Done { error, .. } => {
                Err(error.unwrap_or_else(|| "not answered".into()))
            }
            _ => Err("unexpected answer".into()),
        }
    }

    /// Block a person, or take the block off, as the desktop's chat menu
    /// does (ADR-095 D6): someone already accepted too, whose request is
    /// long gone. `account` is also the mark of someone in a community
    /// (`mark-<personMark>-<handle>`, ADR-159), whose account ID nobody has.
    async fn verb_person_block(&self, args: &Value) -> Result<Value, String> {
        let account = arg_str(args, "account")?;
        let blocked = args
            .get("blocked")
            .and_then(Value::as_bool)
            .ok_or_else(|| "[bad_request] `blocked` is true or false".to_string())?;
        let id = match uuid::Uuid::parse_str(account) {
            Ok(id) => id.to_string(),
            Err(_) if peko_channel::is_block_mark(&format!("user:hub:{account}")) => {
                account.to_string()
            }
            Err(_) => return Err("[bad_request] `account` is a person's PekoHub account ID".into()),
        };
        let person = format!("user:hub:{id}");
        let own = self.store().actor_info(&me()).await.hub_id;
        if own.as_deref().is_some_and(|own| {
            let mark = |who: &str| peko_channel::person_mark(own, who);
            mark(&person) == mark(&format!("user:hub:{own}"))
        }) {
            return Err("[bad_request] that is your own account".into());
        }
        match self
            .as_local_user(RequestPacket::ChannelBlockPerson {
                request_id: 1,
                account: id.clone(),
                blocked,
            })
            .await?
        {
            ResponsePacket::ChannelBlockedPeople { people, .. } => Ok(json!({
                "account": id,
                "blocked": match own.as_deref() {
                    // Listed by their account, once that is known.
                    Some(own) => self.store().is_blocked(own, &person).await,
                    None => people.contains(&person),
                },
            })),
            _ => Err("unexpected answer".into()),
        }
    }

    /// The person's friends (Hub ADR-021), as the desktop shows and changes
    /// them; every one of these answers with the list as it is then.
    async fn verb_friends(&self, verb: &str, args: &Value) -> Result<Value, String> {
        let request_id = 1;
        let flag = |name: &str| {
            args.get(name)
                .and_then(Value::as_bool)
                .ok_or_else(|| format!("[bad_request] `{name}` is true or false"))
        };
        let request = match verb {
            "friend_set" => RequestPacket::ChannelFriendSet {
                request_id,
                account: arg_str(args, "account")?.to_string(),
                friend: flag("friend")?,
            },
            "open_to_messages" => RequestPacket::ChannelOpenToMessages {
                request_id,
                open: flag("open")?,
            },
            "friends_answer" => RequestPacket::ChannelFriendsAnswer {
                request_id,
                accounts: args
                    .get("accounts")
                    .and_then(|a| serde_json::from_value(a.clone()).ok())
                    .ok_or_else(|| {
                        "[bad_request] `accounts` is a list of PekoHub account IDs".to_string()
                    })?,
            },
            _ => RequestPacket::ChannelFriends { request_id },
        };
        match self.as_local_user(request).await? {
            ResponsePacket::ChannelFriendsResult { list, .. } => {
                serde_json::to_value(list).map_err(|e| e.to_string())
            }
            _ => Err("unexpected answer".into()),
        }
    }

    /// The people the person blocked, as the desktop lists them: someone
    /// blocked from their request has no chat to find them by.
    async fn verb_blocked(&self) -> Result<Value, String> {
        match self
            .as_local_user(RequestPacket::ChannelBlocked { request_id: 1 })
            .await?
        {
            ResponsePacket::ChannelBlockedPeople { people, names, .. } => {
                let rows: Vec<Value> = people
                    .iter()
                    .filter_map(|person| {
                        let account = person.strip_prefix("user:hub:")?;
                        Some(json!({ "account": account, "name": names.get(person) }))
                    })
                    .collect();
                Ok(json!({ "people": rows }))
            }
            _ => Err("unexpected answer".into()),
        }
    }

    /// The group invitations waiting for the person's answer. One they
    /// asked for with a link waits for the group, not for them.
    async fn waiting_invitations(&self) -> Vec<peko_channel::GroupInvitation> {
        self.tunnel_channel_port
            .group_invitations()
            .await
            .unwrap_or_default()
    }

    /// An invitation as a phone is told of it: which group and who
    /// invites, never its roster or the computers in it.
    async fn invitation_row(&self, invitation: &peko_channel::GroupInvitation) -> Value {
        let mut row = json!({
            "channel": invitation.channel.as_str(),
            "name": invitation.name,
            "inviter": invitation.inviter,
            "received_at": invitation.received_at,
        });
        put(
            &mut row,
            "inviter_name",
            self.inviter_name(invitation).await,
        );
        row
    }

    /// Who invites: what they are called here, or, for someone not known
    /// yet, the name the invitation gives them, as the group will show.
    async fn inviter_name(&self, invitation: &peko_channel::GroupInvitation) -> Option<String> {
        if let Some(name) = self.known_name(&invitation.inviter).await {
            return Some(name);
        }
        invitation
            .initial_members
            .iter()
            .find(|m| m.principal_did == invitation.inviter)
            .and_then(|m| m.name.clone())
            .filter(|name| !name.trim().is_empty())
    }

    /// What an actor is called here, when it is known.
    async fn known_name(&self, address: &str) -> Option<String> {
        let info = self
            .channel_port
            .actor_info(&ActorRef::from_str(address).ok()?)
            .await;
        info.display_name.or(info.name)
    }

    /// Accept or decline a group's invitation, as the desktop does
    /// (`channel_invitation_answer`).
    async fn verb_group_invitation_answer(&self, args: &Value) -> Result<Value, String> {
        let channel = ChannelId::parse(arg_str(args, "channel")?)
            .ok_or_else(|| "[not_found] no such invitation".to_string())?;
        let accept = args
            .get("accept")
            .and_then(Value::as_bool)
            .ok_or("[bad_request] `accept` is true or false")?;
        if !self
            .waiting_invitations()
            .await
            .iter()
            .any(|i| i.channel == channel)
        {
            return Err("[not_found] no such invitation".into());
        }
        Self::group_change_done(
            self.as_local_user(RequestPacket::ChannelInvitationAnswer {
                request_id: 1,
                channel: channel.as_str().to_string(),
                accept,
            })
            .await?,
        )?;
        Ok(json!({ "channel": channel.as_str(), "accepted": accept }))
    }

    /// Open, or find, the person's chat with another person, by that
    /// person's PekoHub account ID, or with someone's peko, by
    /// `@owner/name` or its PekoHub ID.
    async fn verb_open_dm(&self, args: &Value) -> Result<Value, String> {
        if args.get("peko").is_some() {
            return match self
                .as_local_user(RequestPacket::ChannelOpenRemoteDm {
                    request_id: 1,
                    hub_id: arg_str(args, "peko")?.trim().to_string(),
                    token: None,
                })
                .await?
            {
                ResponsePacket::ChannelRemoteDmOpened {
                    channel,
                    peer,
                    created,
                    ..
                } => Ok(json!({ "channel": channel.as_str(), "peer": peer, "created": created })),
                _ => Err("unexpected answer".into()),
            };
        }
        let account = arg_str(args, "account")?.trim();
        if uuid::Uuid::parse_str(account).is_err() {
            return Err("[bad_request] `account` is a person's PekoHub account ID".into());
        }
        let name = args
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(|name| truncate(name, MAX_PERSON_NAME_CHARS));
        match self
            .as_local_user(RequestPacket::ChannelOpenPersonDm {
                request_id: 1,
                account: account.to_string(),
                name,
            })
            .await?
        {
            ResponsePacket::ChannelPersonDmOpened {
                channel,
                peer,
                created,
                ..
            } => Ok(json!({ "channel": channel.as_str(), "peer": peer, "created": created })),
            _ => Err("unexpected answer".into()),
        }
    }

    /// ADR-150 D8 (ADR-108 D15): the person creates a group from their
    /// phone, as the desktop does: owned by them, with no peko in it.
    /// The computer holds the group and signs for it; the phone holds no
    /// copy and signs no roster link.
    async fn verb_group_create(&self, args: &Value) -> Result<Value, String> {
        let name = arg_str(args, "name")?.trim();
        if name.is_empty() || name.chars().count() > MAX_GROUP_NAME_CHARS {
            return Err(format!(
                "[bad_request] `name` is 1 to {MAX_GROUP_NAME_CHARS} characters"
            ));
        }
        match self
            .as_local_user(RequestPacket::ChannelCreate {
                request_id: 1,
                creator_name: String::new(),
                name: name.to_string(),
                id: None,
            })
            .await?
        {
            ResponsePacket::ChannelCreated { channel, .. } => {
                Ok(json!({ "channel": channel.as_str(), "name": name }))
            }
            _ => Err("unexpected answer".into()),
        }
    }

    /// ADR-108 D16: a group's members with who owns and who manages it,
    /// and what the person may change in it. It is `channel_info` as the
    /// local user, read for a phone.
    async fn verb_group_info(&self, args: &Value) -> Result<Value, String> {
        let channel = self.person_channel(arg_str(args, "channel")?).await?;
        let (name, group, people, wakes, created_at) = match self
            .as_local_user(RequestPacket::ChannelInfo {
                request_id: 1,
                channel: channel.as_str().to_string(),
            })
            .await?
        {
            ResponsePacket::ChannelInfoResult {
                kind: ConversationKind::Group,
                name,
                group: Some(group),
                people,
                pekos,
                created_at,
                ..
            } => (name, group, people, pekos, created_at),
            ResponsePacket::ChannelInfoResult { .. } => {
                return Err("[bad_request] that conversation is not a group".into());
            }
            _ => return Err("unexpected answer".into()),
        };
        let is = |person: &crate::ipc::packet::ChannelPerson, address: &str| {
            person.address == address || person.aliases.iter().any(|a| a == address)
        };
        let role_of = |person: &crate::ipc::packet::ChannelPerson| {
            if is(person, &group.owner) {
                "owner"
            } else {
                "member"
            }
        };
        // The person or a peko they own can own the group.
        // hosted here, else themself.
        let mut own = Vec::new();
        for (_, peko) in self.owned_pekos().await {
            let info = self
                .channel_port
                .actor_info(&ActorRef::from(&peko.id))
                .await;
            own.push((peko.id.clone(), info));
        }
        let mut acting = people.iter().find(|p| p.you).map_or("member", role_of);
        if let Some(owner) = people.iter().find(|p| is(p, &group.owner)) {
            if owner.kind == "principal"
                && owner.here
                && own.iter().any(|(_, info)| is(owner, &info.address))
            {
                acting = "owner";
            }
        }
        // Rename and transfer require a signed roster.
        let signed = group.signed;
        let manages = acting == "owner";
        // Kept by the computer that invited them, which hears the answer.
        let invited = self
            .store()
            .unanswered_invitations(&channel)
            .await
            .unwrap_or_default();
        let mut members = Vec::with_capacity(people.len());
        for person in &people {
            let mut member = json!({
                "address": person.address,
                "kind": person.kind,
                "name": person.name,
                "display_name": person.display_name,
                "handle": person.handle,
                "you": person.you,
                "role": role_of(person),
            });
            if let Ok(actor) = ActorRef::from_str(&person.address) {
                let info = self.channel_port.actor_info(&actor).await;
                put(&mut member, "avatar", self.hosted_avatar(&info).await);
            }
            if !person.you && invited.iter().any(|i| is(person, i)) {
                member["invited"] = json!(true);
            }
            // What makes one of the person's own pekos answer here.
            if let Some((id, _)) = own.iter().find(|(_, info)| is(person, &info.address)) {
                if let Some(peko) = wakes.iter().find(|w| w.local_id == id.0) {
                    member["wake"] = json!(peko.wake.as_str());
                }
            }
            members.push(member);
        }
        // The person's pekos that are not in a group they own.
        let owns = people.iter().any(|p| p.you && is(p, &group.owner));
        let mut add = Vec::new();
        if owns {
            for (_, info) in &own {
                if people.iter().any(|p| is(p, &info.address)) {
                    continue;
                }
                let mut row = json!({
                    "address": info.address,
                    "name": info.name,
                    "display_name": info.display_name,
                });
                put(&mut row, "avatar", self.hosted_avatar(info).await);
                add.push(row);
            }
        }
        Ok(json!({
            "channel": channel.as_str(),
            "name": name,
            "created_at": created_at,
            "members": members,
            "add": add,
            "can": {
                "rename": signed && manages,
                "transfer": signed && acting == "owner",
                // Someone from elsewhere joins by the signed roster.
                "invite": signed && owns,
                "link": signed && manages,
                "remove": manages,
                "leave": people.iter().any(|p| p.you) && people.len() > 1,
            },
        }))
    }

    /// What a roster change a phone asked for is recorded as (ADR-108 D3).
    async fn audit_group_change(&self, device: &DeviceRecord, channel: &ChannelId, change: Value) {
        let _ = self
            .observability
            .audit_security(
                "group.roster_change",
                None,
                json!({
                    "channel": channel.as_str(),
                    "change": change,
                    "via_device": device.device_id,
                }),
            )
            .await;
    }

    /// One roster change's answer: `Done`, or why the computer refused.
    fn group_change_done(answer: ResponsePacket) -> Result<(), String> {
        match answer {
            ResponsePacket::Done { success: true, .. } => Ok(()),
            ResponsePacket::Done { error, .. } => {
                Err(error.unwrap_or_else(|| "not changed".into()))
            }
            _ => Err("unexpected answer".into()),
        }
    }

    /// The name of the person's peko at `address`, hosted here.
    async fn own_peko_name(&self, address: &str) -> Result<String, String> {
        for (name, own) in self.owned_pekos().await {
            let actor = ActorRef::from(&own.id);
            if self.channel_port.actor_info(&actor).await.address == address {
                return Ok(name);
            }
        }
        Err("[not_found] `peko` is not one of your pekos on this computer".into())
    }

    /// Add to a group the person owns, as the desktop does
    /// (`channel_invite`): with `peko`, one of their own pekos on this
    /// computer; with `member`, a person or a peko elsewhere by PekoHub
    /// address. Someone whose peko runs on a server has only their phone
    /// to do it on.
    async fn verb_group_add(&self, device: &DeviceRecord, args: &Value) -> Result<Value, String> {
        let channel = self.person_channel(arg_str(args, "channel")?).await?;
        let (added, invitee) = if args.get("member").is_some() {
            let member = arg_str(args, "member")?.trim();
            let actor = ActorRef::from_str(member)
                .ok()
                .filter(ActorRef::is_hub_route)
                .ok_or(
                    "[bad_request] `member` is a person or a peko by PekoHub address \
                     (user:hub:<id>, peko:hub:<id>)",
                )?;
            (member.to_string(), actor.to_string())
        } else {
            let peko = arg_str(args, "peko")?;
            (peko.to_string(), self.own_peko_name(peko).await?)
        };
        match self
            .as_local_user(RequestPacket::ChannelInvite {
                request_id: 1,
                channel: channel.as_str().to_string(),
                inviter_name: String::new(),
                invitee_name: invitee,
            })
            .await?
        {
            ResponsePacket::ChannelInvited { .. } => {}
            _ => return Err("unexpected answer".into()),
        }
        self.audit_group_change(device, &channel, json!({ "added": added }))
            .await;
        Ok(json!({ "channel": channel.as_str(), "added": added }))
    }

    /// Take a member out of a group the person owns, as the desktop does
    /// (`channel_remove`).
    async fn verb_group_remove(
        &self,
        device: &DeviceRecord,
        args: &Value,
    ) -> Result<Value, String> {
        let channel = self.person_channel(arg_str(args, "channel")?).await?;
        let member = arg_str(args, "member")?;
        match self
            .as_local_user(RequestPacket::ChannelRemove {
                request_id: 1,
                channel: channel.as_str().to_string(),
                member: member.to_string(),
            })
            .await?
        {
            ResponsePacket::ChannelMemberLeft { .. } => {}
            _ => return Err("unexpected answer".into()),
        }
        self.audit_group_change(device, &channel, json!({ "removed": member }))
            .await;
        Ok(json!({ "channel": channel.as_str(), "removed": member }))
    }

    /// The person leaves a group, as the desktop does (`channel_leave`
    /// without a peko). A group they own passes to another member.
    async fn verb_group_leave(&self, device: &DeviceRecord, args: &Value) -> Result<Value, String> {
        let channel = self.person_channel(arg_str(args, "channel")?).await?;
        match self
            .as_local_user(RequestPacket::ChannelLeave {
                request_id: 1,
                channel: channel.as_str().to_string(),
                principal_name: None,
            })
            .await?
        {
            ResponsePacket::ChannelMemberLeft { .. } => {}
            _ => return Err("unexpected answer".into()),
        }
        self.audit_group_change(device, &channel, json!({ "left": true }))
            .await;
        Ok(json!({ "channel": channel.as_str(), "left": true }))
    }

    /// Make an invite link to a group the person owns, or with `revoke`
    /// stop every one, as the desktop does (`channel_group_link`). A
    /// group's first link lists it on PekoHub as invite-only, which the
    /// desktop asks for as a step of its own.
    async fn verb_group_link(&self, device: &DeviceRecord, args: &Value) -> Result<Value, String> {
        let channel = self.person_channel(arg_str(args, "channel")?).await?;
        let revoke = args.get("revoke").and_then(Value::as_bool).unwrap_or(false);
        let listed = match self
            .as_local_user(RequestPacket::ChannelInfo {
                request_id: 1,
                channel: channel.as_str().to_string(),
            })
            .await?
        {
            ResponsePacket::ChannelInfoResult {
                group: Some(group), ..
            } => group.hub_id.is_some(),
            _ => return Err("[bad_request] that conversation is not a group".into()),
        };
        if !listed {
            if revoke {
                return Ok(json!({ "channel": channel.as_str(), "revoked": 0 }));
            }
            match self
                .as_local_user(RequestPacket::ChannelGroupRegister {
                    request_id: 1,
                    channel: channel.as_str().to_string(),
                    visibility: "invite_only".into(),
                })
                .await?
            {
                ResponsePacket::ChannelGroupRegistered { .. } => {}
                _ => return Err("unexpected answer".into()),
            }
        }
        let (link, expires, revoked) = match self
            .as_local_user(RequestPacket::ChannelGroupLink {
                request_id: 1,
                channel: channel.as_str().to_string(),
                days: None,
                revoke,
            })
            .await?
        {
            ResponsePacket::ChannelGroupLinkResult {
                link,
                expires,
                revoked,
                ..
            } => (link, expires, revoked),
            _ => return Err("unexpected answer".into()),
        };
        // The link admits whoever holds it: it is not written down.
        let change = json!({ "invite_link": if revoke { "stopped" } else { "made" } });
        self.audit_group_change(device, &channel, change).await;
        Ok(json!({
            "channel": channel.as_str(),
            "link": link,
            "expires": expires,
            "revoked": revoked,
        }))
    }

    /// Ask to join a group with its invite link, as the desktop does
    /// (`channel_group_join`). The group appears once its owner's
    /// computer lets the person in.
    async fn verb_group_join(&self, args: &Value) -> Result<Value, String> {
        let link = arg_str(args, "link")?.trim();
        match self
            .as_local_user(RequestPacket::ChannelGroupJoin {
                request_id: 1,
                link: link.to_string(),
                peko: None,
            })
            .await
            // Tagged, so the phone says it in the person's language.
            .map_err(|e| {
                if e.contains(crate::tunnel::tunnel_channel_port::group_hub::NO_LIVE_LINK) {
                    format!("[link_ended] {e}")
                } else {
                    e
                }
            })? {
            ResponsePacket::ChannelGroupJoined { channel, name, .. } => {
                Ok(json!({ "channel": channel, "name": name }))
            }
            _ => Err("unexpected answer".into()),
        }
    }

    /// What makes one of the person's pekos answer in a group, as the
    /// desktop does (`channel_set_wake`): `human` (every message from a
    /// person), `mention` or `off`.
    async fn verb_group_wake(&self, args: &Value) -> Result<Value, String> {
        let channel = self.person_channel(arg_str(args, "channel")?).await?;
        let peko = arg_str(args, "peko")?;
        let wake = arg_str(args, "wake")?;
        let name = self.own_peko_name(peko).await?;
        match self
            .as_local_user(RequestPacket::ChannelSetWake {
                request_id: 1,
                channel: channel.as_str().to_string(),
                principal_name: name,
                wake: wake.to_string(),
            })
            .await?
        {
            ResponsePacket::ChannelWakeSet { wake, .. } => {
                Ok(json!({ "channel": channel.as_str(), "peko": peko, "wake": wake.as_str() }))
            }
            _ => Err("unexpected answer".into()),
        }
    }

    /// ADR-108 D16: hand a group the person owns to another member, as
    /// the desktop does (`channel_transfer`).
    async fn verb_group_transfer(
        &self,
        device: &DeviceRecord,
        args: &Value,
    ) -> Result<Value, String> {
        let channel = self.person_channel(arg_str(args, "channel")?).await?;
        let to = arg_str(args, "to")?;
        Self::group_change_done(
            self.as_local_user(RequestPacket::ChannelTransfer {
                request_id: 1,
                channel: channel.as_str().to_string(),
                to: to.to_string(),
            })
            .await?,
        )?;
        self.audit_group_change(device, &channel, json!({ "owner": to }))
            .await;
        Ok(json!({ "channel": channel.as_str(), "owner": to }))
    }

    /// ADR-108 D16: rename a group, as the desktop does
    /// (`channel_rename`).
    async fn verb_group_rename(
        &self,
        device: &DeviceRecord,
        args: &Value,
    ) -> Result<Value, String> {
        let channel = self.person_channel(arg_str(args, "channel")?).await?;
        let name = arg_str(args, "name")?.trim();
        if name.is_empty() || name.chars().count() > MAX_GROUP_NAME_CHARS {
            return Err(format!(
                "[bad_request] `name` is 1 to {MAX_GROUP_NAME_CHARS} characters"
            ));
        }
        Self::group_change_done(
            self.as_local_user(RequestPacket::ChannelRename {
                request_id: 1,
                channel: channel.as_str().to_string(),
                name: name.to_string(),
            })
            .await?,
        )?;
        self.audit_group_change(device, &channel, json!({ "name": name }))
            .await;
        Ok(json!({ "channel": channel.as_str(), "name": name }))
    }

    /// The person says what they are called, as on the desktop
    /// (`person_name_set`): someone whose peko runs on a server has only
    /// their phone to say it on.
    async fn verb_name_set(&self, args: &Value) -> Result<Value, String> {
        let name = crate::tunnel::people::clean_name(arg_str(args, "name")?).ok_or_else(|| {
            "[bad_request] `name` is 1 to 64 characters, without control characters".to_string()
        })?;
        match self
            .as_local_user(RequestPacket::PersonNameSet {
                request_id: 1,
                name: name.clone(),
            })
            .await?
        {
            ResponsePacket::Done { .. } => Ok(json!({ "name": name })),
            _ => Err("unexpected answer".into()),
        }
    }

    /// ADR-108 D16: what this computer holds about a person or a peko,
    /// for a profile card: what it calls them, the code to compare
    /// (ADR-112), and for a peko hosted here what it is for and whose it
    /// is. Nothing is asked of PekoHub for it.
    async fn verb_profile(&self, args: &Value) -> Result<Value, String> {
        let raw = arg_str(args, "actor")?;
        let actor = match ActorRef::from_str(raw) {
            Ok(actor @ (ActorRef::User(_) | ActorRef::Principal(_))) => actor,
            _ => return Err("[bad_request] `actor` is a person's or a peko's address".into()),
        };
        let info = self.channel_port.actor_info(&actor).await;
        let own = self.channel_port.actor_info(&me()).await;
        let you = info.kind == "user"
            && (info.local_id.as_deref() == Some("local")
                || (own.hub_id.is_some() && info.hub_id == own.hub_id));
        let mut out = json!({
            "address": if you { &own.address } else { &info.address },
            "kind": info.kind,
            "name": info.name,
            "you": you,
        });
        let hub_id = if you { &own.hub_id } else { &info.hub_id };
        put(&mut out, "hub_id", hub_id.clone());
        let code_of = if you {
            let person = crate::tunnel::people::person_in(self.store()).await;
            put(&mut out, "name", person.name);
            put(&mut out, "handle", person.handle);
            put(&mut out, "bio", person.bio);
            Some("account".to_string())
        } else if info.kind == "user" {
            put(&mut out, "handle", info.handle.clone());
            // Said either way: a phone offers to block only where this
            // computer can.
            if let (Some(account), Some(person)) = (&own.hub_id, &info.hub_id) {
                let person = format!("user:hub:{person}");
                out["blocked"] = json!(self.store().is_blocked(account, &person).await);
            }
            info.hub_id.as_ref().map(|id| format!("user:hub:{id}"))
        } else {
            put(&mut out, "display_name", info.display_name.clone());
            put(&mut out, "avatar", self.hosted_avatar(&info).await);
            let hosted = match info.local_id.clone() {
                Some(id) => {
                    self.principal_manager
                        .get(peko_subject::PrincipalId(id))
                        .await
                }
                None => None,
            };
            let mut code_of = info.hub_id.as_ref().map(|id| format!("peko:hub:{id}"));
            if let Some(principal) = hosted {
                let name = principal.config.read().await.name.clone();
                if let ResponsePacket::PrincipalGet {
                    principal: Some(summary),
                    ..
                } = self
                    .as_local_user(RequestPacket::PrincipalGet {
                        request_id: 1,
                        name: name.clone(),
                    })
                    .await?
                {
                    use peko_subject::ActorKeys as _;
                    let port: &dyn peko_channel::ChannelPort = self.tunnel_channel_port.as_ref();
                    let mine = peko_channel::PortKeys(port).same_actor(&summary.owner, &me());
                    let owner = summary.owner.canonical_address();
                    put(&mut out, "name", Some(summary.name));
                    put(&mut out, "display_name", summary.display_name);
                    put(&mut out, "description", summary.description);
                    if !mine {
                        let called = self.display_name(&owner).await;
                        put(&mut out, "owner_name", Some(called));
                    }
                    put(&mut out, "owner", Some(owner));
                    out["here"] = json!(true);
                    out["mine"] = json!(mine);
                }
                code_of = Some(name);
            }
            code_of
        };
        if let Some(of) = code_of {
            if let ResponsePacket::IdentityCodeResult { code, .. } = self
                .as_local_user(RequestPacket::IdentityCode { request_id: 1, of })
                .await?
            {
                if let Some(code) = code {
                    out["code"] = json!(code);
                }
            }
        }
        Ok(out)
    }

    async fn verb_read(&self, args: &Value) -> Result<Value, String> {
        let channel = self.person_channel(arg_str(args, "channel")?).await?;
        let limit = args
            .get("limit")
            .and_then(Value::as_u64)
            .map_or(50, |n| n as usize)
            .clamp(1, MAX_READ);
        let cursor = |key: &str| args.get(key).and_then(Value::as_str);
        let (events, has_more) = self
            .store()
            .history_page(&channel, cursor("before"), cursor("after"), limit)
            .await
            .map_err(|e| e.to_string())?;
        // ADR-126 D2, D8: reactions are not events here; each post
        // carries the reactions on it (its `reply_to` already rides it).
        let reactions = self
            .channel_port
            .reactions(&channel)
            .await
            .unwrap_or_default();
        // Each post names its author as this computer calls them, as a
        // conversation's `last` does (ADR-108 D12).
        let mut names: HashMap<String, String> = HashMap::new();
        let mut out = Vec::new();
        // An edited post reads as its newest text, with when that was.
        let edits = self.channel_port.edits(&channel).await.unwrap_or_default();
        let keys = peko_channel::PortKeys(self.channel_port.as_ref());
        for mut ev in events.into_iter().filter(ChannelEvent::is_message) {
            edits.apply(&mut ev, &keys);
            let mut value = with_reactions(&ev, &reactions);
            if let Some(at) = edits.edited_at(&ev, &keys) {
                value["edited_at"] = json!(at);
            }
            if let ChannelEvent::Posted { author, .. } = &ev {
                if !names.contains_key(author) {
                    names.insert(author.clone(), self.display_name(author).await);
                }
                with_author_name(&mut value, &names[author]);
            }
            out.push(value);
        }
        Ok(json!({ "channel": channel.as_str(), "events": out, "has_more": has_more }))
    }

    /// ADR-126 D8: put the person's `emoji` on post `to` in `channel`, or
    /// take it off (`remove`).
    async fn verb_react(&self, args: &Value) -> Result<Value, String> {
        let channel = self.person_channel(arg_str(args, "channel")?).await?;
        let to = arg_str(args, "to")?;
        let emoji = arg_str(args, "emoji")?;
        let remove = args.get("remove").and_then(Value::as_bool).unwrap_or(false);
        self.channel_port
            .post(
                &channel,
                &me(),
                peko_channel::PostMsg::reaction(to, emoji, remove),
            )
            .await
            .map_err(|e| match e {
                peko_channel::ChannelError::Adapter(reason) => format!("[bad_request] {reason}"),
                other => format!("could not react: {other}"),
            })?;
        let reactions = self
            .channel_port
            .reactions(&channel)
            .await
            .map_err(|e| e.to_string())?;
        Ok(json!({ "channel": channel.as_str(), "to": to, "reactions": reactions.on(to) }))
    }

    /// ADR-155 D1, D4: what this computer keeps beside `channel` for its
    /// person: the notes on its messages (all, or those on the posts `on`
    /// names; the newest [`MAX_NOTES`]), which peko sits in, and which of
    /// the person's pekos could.
    async fn verb_notes(&self, args: &Value) -> Result<Value, String> {
        let channel = self.person_channel(arg_str(args, "channel")?).await?;
        let all = self
            .channel_port
            .annotations(&channel)
            .await
            .map_err(|e| e.to_string())?;
        let on: Option<HashSet<&str>> = args
            .get("on")
            .and_then(Value::as_array)
            .map(|ids| ids.iter().filter_map(Value::as_str).collect());
        let mut notes: Vec<_> = all
            .annotations
            .into_iter()
            .filter(|note| on.as_ref().is_none_or(|on| on.contains(note.on.as_str())))
            .collect();
        let extra = notes.len().saturating_sub(MAX_NOTES);
        notes.drain(..extra);
        let mut pekos = Vec::new();
        for (name, principal) in self.owned_pekos().await {
            pekos.push(json!({ "id": principal.id.0, "name": name }));
        }
        let sit_in = self
            .as_local_user(RequestPacket::ChannelSitIn {
                request_id: 1,
                channel_id: channel.as_str().into(),
            })
            .await?;
        Ok(json!({
            "channel": channel.as_str(),
            "rev": all.rev,
            "notes": notes,
            "sit_in": sit_in_row(sit_in)?,
            "pekos": pekos,
        }))
    }

    /// ADR-155 D1: the person writes a note on a message (`on`, `text`),
    /// or removes one (`remove`: its `id`).
    async fn verb_note(&self, args: &Value) -> Result<Value, String> {
        let channel = self.person_channel(arg_str(args, "channel")?).await?;
        let given = |key: &str| args.get(key).and_then(Value::as_str).map(str::to_string);
        let remove = given("remove");
        match self
            .as_local_user(RequestPacket::ChannelAnnotate {
                request_id: 1,
                channel_id: channel.as_str().into(),
                on: given("on").filter(|_| remove.is_none()),
                label: None,
                text: given("text").filter(|_| remove.is_none()),
                remove: remove.is_some(),
                id: remove,
            })
            .await?
        {
            ResponsePacket::ChannelAnnotated {
                rev, annotation, ..
            } => Ok(json!({ "channel": channel.as_str(), "rev": rev, "note": annotation })),
            _ => Err("unexpected answer".into()),
        }
    }

    /// ADR-155 D4: the person has one of their pekos sit in on `channel`,
    /// changes it, or ends it (`on`: `others`, `all` or `off`).
    async fn verb_sit_in(&self, args: &Value) -> Result<Value, String> {
        let channel = self.person_channel(arg_str(args, "channel")?).await?;
        let given = |key: &str| args.get(key).and_then(Value::as_str).map(str::to_string);
        let set = self
            .as_local_user(RequestPacket::ChannelSitInSet {
                request_id: 1,
                channel_id: channel.as_str().into(),
                principal: given("peko"),
                on: arg_str(args, "on")?.into(),
                brief: given("brief"),
            })
            .await?;
        Ok(json!({ "channel": channel.as_str(), "sit_in": sit_in_row(set)? }))
    }

    /// ADR-155 D3: what a post to one's own peko is about, as the turn
    /// reads it. Refused before anything is posted.
    async fn about_from_phone(
        &self,
        channel: &ChannelId,
        about: &peko_protocol::channel::About,
    ) -> Result<String, String> {
        let owned = self.owned_pekos().await;
        let mut own = None;
        for id in self.human_dm_recipients(channel).await {
            if let Some(peko) = self.principal_manager.get(id).await {
                if owned.iter().any(|(_, mine)| mine.id == peko.id) {
                    own = Some(peko);
                }
            }
        }
        let Some(peko) = own else {
            return Err(
                "[bad_request] only your own peko on this computer can be pointed at another \
                 conversation"
                    .into(),
            );
        };
        crate::principal::owner_conversations::about_note(
            self.channel_port.as_ref(),
            &peko.id.0,
            &about.channel_id,
            about.msg_id.as_deref(),
            Some(&peko.workspace_path),
        )
        .await
        .map_err(|reason| format!("[bad_request] {reason}"))
    }

    /// ADR-108 D8: one piece of a file a post in the person's
    /// conversation carries. The file is named by its post and its place
    /// on it, never by a path.
    async fn verb_file(&self, args: &Value) -> Result<Value, String> {
        use base64::Engine as _;
        use tokio::io::{AsyncReadExt as _, AsyncSeekExt as _};
        let channel = self.person_channel(arg_str(args, "channel")?).await?;
        let msg_id = arg_str(args, "msg_id")?;
        let number = |key: &str| args.get(key).and_then(Value::as_u64).unwrap_or(0);
        let (index, offset) = (number("index") as usize, number("offset"));
        let store = self.store();
        let attachments = if crate::principal::drafts::is_draft_id(msg_id) {
            // ADR-165: what the person looks at before they send it.
            self.draft_files(&channel, msg_id).await
        } else {
            match store
                .post_by_id(&channel, msg_id)
                .await
                .map_err(|e| e.to_string())?
            {
                Some(ChannelEvent::Posted { attachments, .. }) => Some(attachments),
                _ => None,
            }
        }
        .ok_or("[not_found] that post is not in the conversation")?;
        let attachment = attachments
            .get(index)
            .ok_or("[not_found] that post has no such file")?;
        let files_dir = store.files_dir(&channel).await.ok();
        let path = match self.peko_copy(&channel, attachment).await {
            Some(path) => Some(path),
            None => crate::principal::attachments::locate(None, files_dir.as_deref(), attachment),
        }
        .ok_or("[not_here] that file has not reached this computer yet")?;
        let mut file = tokio::fs::File::open(&path)
            .await
            .map_err(|_| "[not_here] that file is no longer on this computer")?;
        let size = file.metadata().await.map_err(|e| e.to_string())?.len();
        if offset > size {
            return Err("[bad_request] `offset` is past the end of the file".into());
        }
        file.seek(std::io::SeekFrom::Start(offset))
            .await
            .map_err(|e| e.to_string())?;
        let mut data = Vec::with_capacity(FILE_CHUNK_BYTES.min((size - offset) as usize));
        file.take(FILE_CHUNK_BYTES as u64)
            .read_to_end(&mut data)
            .await
            .map_err(|e| e.to_string())?;
        Ok(json!({
            "name": attachment.name,
            "mime": attachment.mime,
            "size": size,
            "offset": offset,
            "done": offset + data.len() as u64 >= size,
            "data": base64::engine::general_purpose::STANDARD.encode(&data),
        }))
    }

    /// The files of the draft `id` one of the person's pekos wrote for
    /// `channel`, while it waits for them.
    async fn draft_files(
        &self,
        channel: &ChannelId,
        id: &str,
    ) -> Option<Vec<peko_protocol::channel::Attachment>> {
        for (_, principal) in self.owned_pekos().await {
            for record in crate::principal::policy_gate::pending_requests_for_owner(
                &self.principal_manager,
                &principal,
                None,
            )
            .await
            {
                if record.id != id {
                    continue;
                }
                let draft = crate::principal::drafts::draft_of(&record)?;
                let to = self
                    .channel_port
                    .forwarded(&ChannelId::parse(&draft.channel)?)
                    .await;
                return (to == *channel).then_some(draft.files);
            }
        }
        None
    }

    /// A peko hosted here keeps a copy of the files of its conversations
    /// in its workspace, both the ones it sent and the ones its owner sent
    /// it by path (ADR-088 D2): the copy `attachment` names, in the
    /// workspace of a peko of this conversation, when the path stays
    /// inside that workspace.
    async fn peko_copy(
        &self,
        channel: &ChannelId,
        attachment: &peko_protocol::channel::Attachment,
    ) -> Option<std::path::PathBuf> {
        if attachment.path.is_empty() {
            return None;
        }
        let members = self
            .channel_port
            .list_members(channel)
            .await
            .unwrap_or_default();
        for member in members {
            let ActorRef::Principal(route) = &member else {
                continue;
            };
            let id = peko_subject::PrincipalId::from_did(route);
            let Some(principal) = self.principal_manager.get(id).await else {
                continue;
            };
            let Ok(workspace) = tokio::fs::canonicalize(&principal.workspace_path).await else {
                continue;
            };
            let Ok(path) = tokio::fs::canonicalize(crate::principal::attachments::absolute(
                &principal.workspace_path,
                attachment,
            ))
            .await
            else {
                continue;
            };
            if path.starts_with(&workspace) && path.is_file() {
                return Some(path);
            }
        }
        None
    }

    /// Where `device` keeps the file it is sending as `id`.
    fn upload_path(&self, device: &DeviceRecord, id: &str) -> Result<std::path::PathBuf, String> {
        let plain = |s: &str| {
            (8..=64).contains(&s.len())
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        };
        if !plain(id) || !plain(&device.device_id) {
            return Err("[bad_request] `id` is 8 to 64 letters, digits, `-` or `_`".into());
        }
        Ok(self
            .devices
            .gate
            .uploads_dir()
            .join(&device.device_id)
            .join(id))
    }

    /// ADR-108 D8: one piece of a file the phone is sending. Pieces
    /// arrive in order; the answer says how much of the file is held, so
    /// a phone that lost an answer continues from there.
    async fn verb_upload(&self, device: &DeviceRecord, args: &Value) -> Result<Value, String> {
        use base64::Engine as _;
        use tokio::io::AsyncWriteExt as _;
        let path = self.upload_path(device, arg_str(args, "id")?)?;
        let offset = args.get("offset").and_then(Value::as_u64).unwrap_or(0);
        let data = base64::engine::general_purpose::STANDARD
            .decode(arg_str(args, "data")?)
            .map_err(|_| "[bad_request] `data` is not base64")?;
        if data.len() > UPLOAD_CHUNK_BYTES {
            return Err("[bad_request] a piece is at most 96 KiB".into());
        }
        let dir = path.parent().ok_or("no upload folder")?.to_path_buf();
        tokio::fs::create_dir_all(&dir)
            .await
            .map_err(|e| format!("cannot keep the file: {e}"))?;
        let _uploading = self.devices.uploading.lock().await;
        let held = tokio::fs::metadata(&path).await.map_or(0, |m| m.len());
        if offset == 0 && held == 0 {
            // A new file: what this phone left unfinished long ago goes
            // first, and it holds only so much at once.
            let (mut files, mut bytes) = (0usize, 0u64);
            let mut entries = tokio::fs::read_dir(&dir).await.map_err(|e| e.to_string())?;
            while let Ok(Some(entry)) = entries.next_entry().await {
                let Ok(meta) = entry.metadata().await else {
                    continue;
                };
                let stale = meta
                    .modified()
                    .ok()
                    .and_then(|at| at.elapsed().ok())
                    .is_some_and(|age| age > UPLOAD_KEPT);
                if stale {
                    let _ = tokio::fs::remove_file(entry.path()).await;
                } else {
                    files += 1;
                    bytes += meta.len();
                }
            }
            let limits = crate::principal::attachments::Limits::REMOTE;
            if files >= crate::principal::attachments::MAX_FILES
                || bytes >= limits.max_total.unwrap_or(u64::MAX)
            {
                return Err("[too_many] post or drop the files already sent first".into());
            }
        }
        if offset < held {
            // A piece sent again after its answer was lost.
            return Ok(json!({ "received": held }));
        }
        if offset > held {
            return Err(format!(
                "[out_of_order] {held} bytes are held; send from there"
            ));
        }
        if held + data.len() as u64 > crate::principal::attachments::REMOTE_MAX_FILE_BYTES {
            let _ = tokio::fs::remove_file(&path).await;
            return Err("[too_large] a file is at most 10 MB".into());
        }
        let mut file = tokio::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .await
            .map_err(|e| format!("cannot keep the file: {e}"))?;
        file.write_all(&data).await.map_err(|e| e.to_string())?;
        file.flush().await.map_err(|e| e.to_string())?;
        Ok(json!({ "received": held + data.len() as u64 }))
    }

    /// The files a post names, moved from what the phone sent into the
    /// conversation's file store. Each is `{ upload, name }`.
    async fn uploaded_files(
        &self,
        device: &DeviceRecord,
        channel: &ChannelId,
        named: &[Value],
    ) -> Result<Vec<peko_protocol::channel::Attachment>, String> {
        use crate::principal::attachments;
        if named.len() > attachments::MAX_FILES {
            return Err(format!(
                "[bad_request] a post carries at most {} files",
                attachments::MAX_FILES
            ));
        }
        // Each file gets a folder of its own, so it can carry its name.
        let mut paths = Vec::with_capacity(named.len());
        for file in named {
            let staged = self.upload_path(device, arg_str(file, "upload")?)?;
            // The name is a name, whatever folders the phone wrote before it.
            let name = arg_str(file, "name")?;
            let name = attachments::safe_file_name(name.rsplit(['/', '\\']).next().unwrap_or(name));
            let folder = staged.with_extension("d");
            let named_path = folder.join(&name);
            if !tokio::fs::try_exists(&named_path).await.unwrap_or(false) {
                if !tokio::fs::try_exists(&staged).await.unwrap_or(false) {
                    return Err(
                        "[not_found] that file was not sent, or was sent too long ago".into(),
                    );
                }
                tokio::fs::create_dir_all(&folder)
                    .await
                    .map_err(|e| e.to_string())?;
                tokio::fs::rename(&staged, &named_path)
                    .await
                    .map_err(|e| e.to_string())?;
            }
            paths.push(named_path.display().to_string());
        }
        let files_dir = self
            .store()
            .files_dir(channel)
            .await
            .map_err(|e| e.to_string())?;
        // The bytes crossed PekoHub to get here: its limits apply.
        attachments::ingest_into_channel(&files_dir, &paths, attachments::Limits::REMOTE).await
    }

    /// Forget what the phone sent for a post that is now made.
    async fn drop_uploads(&self, device: &DeviceRecord, named: &[Value]) {
        for file in named {
            let Some(Ok(staged)) = file
                .get("upload")
                .and_then(Value::as_str)
                .map(|id| self.upload_path(device, id))
            else {
                continue;
            };
            let _ = tokio::fs::remove_file(&staged).await;
            let _ = tokio::fs::remove_dir_all(staged.with_extension("d")).await;
        }
    }

    async fn verb_post(&self, device: &DeviceRecord, args: &Value) -> Result<Value, String> {
        use sha2::Digest as _;
        let channel = self.person_channel(arg_str(args, "channel")?).await?;
        let named = args
            .get("attachments")
            .and_then(Value::as_array)
            .map_or(&[][..], Vec::as_slice);
        // A post with files may have no words.
        let text = args.get("text").and_then(Value::as_str).unwrap_or("");
        if (text.trim().is_empty() && named.is_empty()) || text.chars().count() > MAX_POST_CHARS {
            return Err(
                "[bad_request] a post needs text or a file, and at most 32,000 characters".into(),
            );
        }
        // A repeated `client_msg_id` names the same post: the id is
        // derived from it, and a post already in the log is not made
        // again, however long ago the first try was.
        let client_msg_id = arg_str(args, "client_msg_id")?;
        let digest = sha2::Sha256::digest(
            format!(
                "{}\n{}\n{client_msg_id}",
                device.device_id,
                channel.as_str()
            )
            .as_bytes(),
        );
        let msg_id = format!("msg_{}", &hex::encode(digest)[..32]);
        let store = self.store();
        let posting = self.devices.posting.lock().await;
        if store
            .post_line(&channel, &msg_id)
            .await
            .map_err(|e| e.to_string())?
            .is_some()
        {
            self.drop_uploads(device, named).await;
            return Ok(json!({ "channel": channel.as_str(), "msg_id": msg_id, "repeated": true }));
        }
        // ADR-114 D8: answers to a post's questions, checked by the
        // store against the card they name. An answer is a root post.
        let answers = match args.get("answers") {
            None | Some(Value::Null) => None,
            Some(value) => {
                if args.get("reply_to").is_some() {
                    return Err("[bad_request] answers are a root post, not a reply".into());
                }
                Some(
                    serde_json::from_value::<peko_protocol::channel::Answers>(value.clone())
                        .map_err(|e| format!("[bad_request] `answers`: {e}"))?,
                )
            }
        };
        let about = match args.get("about") {
            None | Some(Value::Null) => None,
            Some(value) => Some(
                serde_json::from_value::<peko_protocol::channel::About>(value.clone())
                    .map_err(|e| format!("[bad_request] `about`: {e}"))?,
            ),
        };
        let about_note = match &about {
            Some(about) => Some(self.about_from_phone(&channel, about).await?),
            None => None,
        };
        let files = self.uploaded_files(device, &channel, named).await?;
        let mut msg = match args.get("reply_to").and_then(Value::as_str) {
            Some(parent) => {
                let line = store
                    .post_line(&channel, parent)
                    .await
                    .map_err(|e| e.to_string())?
                    .ok_or("[not_found] the post this replies to is not in the conversation")?;
                peko_channel::PostMsg::reply(line, text)
            }
            None => peko_channel::PostMsg::root(text),
        };
        msg.msg_id = Some(msg_id.clone());
        msg.attachments = files.clone();
        msg.answers = answers;
        msg.about = about;
        let me = me();
        self.channel_port
            .post(&channel, &me, msg)
            .await
            .map_err(|e| match e {
                peko_channel::ChannelError::Adapter(said)
                    if said == crate::tunnel::tunnel_channel_port::CHAT_CLOSED =>
                {
                    format!("[closed] {said}")
                }
                other => format!("could not post: {other}"),
            })?;
        self.drop_uploads(device, named).await;
        drop(posting);
        // Whose clock this turn, and what the peko schedules, goes by.
        crate::principal::owner_place::on_phone(
            &self.path_resolver.runtime_dir(),
            store.actor_info(&me).await.hub_id.as_deref(),
            &device.name,
            args.get("time_zone").and_then(Value::as_str),
        );
        // What the person writes is read by them.
        let _ = self.person_mark_read(&channel, &msg_id).await;
        // A DM with a peko hosted here: its turn starts as for any post
        // of the person's that arrives over the tunnel (ADR-090 D5), a
        // reply too (ADR-126 D7).
        {
            use crate::tunnel::TunnelHost as _;
            let reply_to = args
                .get("reply_to")
                .and_then(Value::as_str)
                .map(str::to_string);
            self.human_dm_post(
                channel.clone(),
                me,
                text.to_string(),
                files,
                None,
                reply_to,
                about_note,
            )
            .await;
        }
        Ok(json!({ "channel": channel.as_str(), "msg_id": msg_id, "repeated": false }))
    }

    /// ADR-108 D5: move the person's read mark and, when it moved, tell
    /// their other runtimes.
    pub(crate) async fn person_mark_read(
        &self,
        channel: &ChannelId,
        msg_id: &str,
    ) -> Result<peko_channel::PersonMarkMove, String> {
        if !peko_channel::is_post_id(msg_id) {
            return Err("[bad_request] `msg_id` is not a post's id".into());
        }
        let moved = self
            .store()
            .mark_person_read(channel, msg_id)
            .await
            .map_err(|e| e.to_string())?;
        if moved == peko_channel::PersonMarkMove::Moved {
            if let Some(account) = self.store().actor_info(&me()).await.hub_id {
                let iat = chrono::Utc::now().timestamp();
                let payload = ReadMarkPayload {
                    v: READ_MARK_VERSION.into(),
                    request_id: uuid::Uuid::new_v4().to_string(),
                    source_runtime_id: self.devices.gate.runtime_id().to_string(),
                    source_principal_did: format!("user:hub:{account}"),
                    channel_id: channel.as_str().to_string(),
                    msg_id: msg_id.to_string(),
                    iat,
                    exp: iat + 300,
                };
                let signature = sign_read_mark(&self.runtime_signing_key, &payload);
                self.send_to_hub(TunnelMessage::TunnelReadMark {
                    request_id: payload.request_id,
                    source_runtime_id: payload.source_runtime_id,
                    source_principal_did: payload.source_principal_did,
                    channel_id: payload.channel_id,
                    msg_id: payload.msg_id,
                    signature,
                })
                .await;
            }
        }
        Ok(moved)
    }

    /// The person read a conversation on another of their runtimes.
    /// PekoHub relays a read mark only between runtimes of one account;
    /// the mark must also name that account and be signed by the runtime
    /// it says it is from. It moves the mark here and goes no further.
    async fn on_read_mark(
        &self,
        request_id: &str,
        source_runtime_id: &str,
        source_principal_did: &str,
        channel_id: &str,
        msg_id: &str,
        signature: &str,
    ) {
        if source_runtime_id == self.devices.gate.runtime_id() {
            return;
        }
        let Some(account) = self.store().actor_info(&me()).await.hub_id else {
            return;
        };
        let verified = crate::tunnel::did_key_to_verifying_key(source_runtime_id)
            .map_err(|e| e.to_string())
            .and_then(|key| verify_read_mark(&key, signature));
        let agrees = verified.as_ref().is_ok_and(|p| {
            p.request_id == request_id
                && p.source_runtime_id == source_runtime_id
                && p.source_principal_did == source_principal_did
                && p.channel_id == channel_id
                && p.msg_id == msg_id
        });
        if !agrees || source_principal_did != format!("user:hub:{account}") {
            tracing::warn!(request_id, "read mark failed verification; dropped");
            return;
        }
        if let Ok(channel) = self.person_channel(channel_id).await {
            let _ = self.store().mark_person_read(&channel, msg_id).await;
        }
    }

    /// The pekos hosted here that the person owns, with their names.
    pub(super) async fn owned_pekos(&self) -> Vec<(String, Arc<crate::principal::Principal>)> {
        use peko_subject::ActorKeys as _;
        let port: &dyn peko_channel::ChannelPort = self.tunnel_channel_port.as_ref();
        let me = me();
        let mut out = Vec::new();
        for principal in self.principal_manager.list_all().await {
            let (name, owner) = {
                let config = principal.config.read().await;
                (config.name.clone(), config.owner.clone())
            };
            if peko_channel::PortKeys(port).same_actor(&owner, &me) {
                out.push((name, principal));
            }
        }
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }

    /// The approval requests waiting for the person on this computer.
    async fn local_approvals(&self) -> Vec<Value> {
        let mut out = Vec::new();
        for (name, principal) in self.owned_pekos().await {
            for record in crate::principal::policy_gate::pending_requests_for_owner(
                &self.principal_manager,
                &principal,
                None,
            )
            .await
            {
                let actor_name = crate::principal::policy_gate::request_actor_name(
                    &self.principal_manager,
                    &record,
                )
                .await;
                out.push(json!({
                    "peko": name,
                    "id": record.id,
                    "actor": record.call.stamp.actor,
                    "actor_name": actor_name,
                    "trust": record.call.stamp.trust.as_str(),
                    "summary": crate::principal::policy_gate::request_summary(&record),
                    "reason": record.reason,
                    "created_at": record.created_at.to_rfc3339(),
                    "expires_at": record.expires_at.to_rfc3339(),
                    "kind": crate::principal::policy_gate::request_kind(&record),
                    "draft": crate::principal::drafts::draft_of(&record),
                    "introduction": crate::principal::introductions::introduction_of(&record),
                    "publication": crate::principal::publications::publication_of(&record),
                    "card": crate::principal::cards::change_of(&record),
                }));
            }
        }
        out
    }

    async fn verb_approvals(&self) -> Result<Value, String> {
        let mut approvals = self.local_approvals().await;
        // ADR-099: the person's pekos on their other computers, asked
        // from this one. A computer that does not answer in time is left
        // out and named.
        let mut unreachable = Vec::new();
        if let Some(account) = self.store().actor_info(&me()).await.hub_id {
            let dms = self.store().remote_dms(&account).await.unwrap_or_default();
            let asks = dms.into_iter().map(|channel| async move {
                let asked = tokio::time::timeout(
                    REMOTE_APPROVALS_WAIT,
                    self.tunnel_channel_port.peko_approvals(&channel),
                )
                .await;
                (channel, asked)
            });
            for (channel, asked) in futures::future::join_all(asks).await {
                match asked {
                    Ok(Ok(list)) => {
                        for approval in list {
                            let mut row = serde_json::to_value(&approval).unwrap_or_default();
                            row["channel"] = json!(channel.as_str());
                            approvals.push(row);
                        }
                    }
                    // Not this person's own peko there: nothing to ask.
                    Ok(Err(_)) => {}
                    Err(_) => unreachable.push(channel.as_str().to_string()),
                }
            }
        }
        Ok(json!({ "approvals": approvals, "unreachable": unreachable }))
    }

    async fn verb_approval_decide(
        &self,
        device: &DeviceRecord,
        args: &Value,
    ) -> Result<Value, String> {
        use crate::principal::policy_gate::{close_edited_draft, decide_request_via, Decision};
        let id = arg_str(args, "id")?;
        let approve = args
            .get("approve")
            .and_then(Value::as_bool)
            .ok_or("[bad_request] `approve` is required")?;
        let always = approve && args.get("always").and_then(Value::as_bool).unwrap_or(false);
        let via = format!("device:{}", device.device_id);
        // A peko on another of the person's computers is named by its DM.
        if let Some(raw) = args.get("channel").and_then(Value::as_str) {
            let channel = self.person_channel(raw).await?;
            let message = self
                .tunnel_channel_port
                .decide_peko_approval(&channel, id, approve, always)
                .await
                .map_err(|e| format!("{e}"))?;
            let _ = self
                .observability
                .audit_security(
                    "policy.owner_decision",
                    None,
                    json!({
                        "channel": channel.as_str(),
                        "request_id": id,
                        "via_device": device.device_id,
                        "decision": if !approve { "deny" } else if always { "approve_always" } else { "approve" },
                    }),
                )
                .await;
            return Ok(json!({ "message": message }));
        }
        let name = arg_str(args, "peko")?;
        let (_, principal) = self
            .owned_pekos()
            .await
            .into_iter()
            .find(|(owned, _)| owned == name)
            .ok_or("[forbidden] Only the peko's owner decides its approval requests.")?;
        // ADR-165 D4: a draft the person edited and sent from the phone.
        if let (false, Some(text)) = (approve, args.get("sent_text").and_then(Value::as_str)) {
            let message =
                close_edited_draft(&self.principal_manager, &principal, id, text, Some(&via))
                    .await
                    .map_err(|e| format!("{e}"))?;
            return Ok(json!({ "message": message }));
        }
        let decision = if approve {
            Decision::Approve { always }
        } else {
            Decision::Deny
        };
        let message = decide_request_via(
            &self.principal_manager,
            &principal,
            id,
            decision,
            Some(&via),
        )
        .await
        .map_err(|e| format!("{e}"))?;
        Ok(json!({ "message": message }))
    }

    /// ADR-134 D11 (an ADR-108 amendment): the owner reads and changes a
    /// peko's access matrix from their phone, as on this computer: a
    /// change with a risk line applies only with `confirm`.
    async fn verb_access(
        &self,
        device: &DeviceRecord,
        verb: &str,
        args: &Value,
    ) -> Result<Value, String> {
        let name = arg_str(args, "peko")?;
        if !self
            .owned_pekos()
            .await
            .iter()
            .any(|(owned, _)| owned == name)
        {
            return Err("[forbidden] Only the peko's owner reads or changes its access.".into());
        }
        let request = match verb {
            "access" => RequestPacket::AccessShow {
                request_id: 1,
                principal_name: name.to_string(),
                actor: args
                    .get("actor")
                    .and_then(Value::as_str)
                    .map(str::to_string),
            },
            "access_set" => RequestPacket::AccessSet {
                request_id: 1,
                principal_name: name.to_string(),
                changes: args
                    .get("changes")
                    .cloned()
                    .ok_or("[bad_request] `changes` is required")?,
                confirm: args
                    .get("confirm")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
            },
            _ => RequestPacket::AccessUndo {
                request_id: 1,
                principal_name: name.to_string(),
                id: args.get("id").and_then(Value::as_str).map(str::to_string),
            },
        };
        let answer = match self.as_local_user(request).await? {
            ResponsePacket::AccessShown { matrix, .. } => return Ok(json!({ "matrix": matrix })),
            ResponsePacket::AccessSetResult {
                applied,
                summary,
                risks,
                needs_confirm,
                ..
            } => json!({
                "applied": applied,
                "summary": summary,
                "risks": risks,
                "needs_confirm": needs_confirm,
            }),
            other => return Err(format!("unexpected answer: {other:?}")),
        };
        let _ = self
            .observability
            .audit_security(
                "access.owner_change",
                None,
                json!({
                    "peko": name,
                    "verb": verb,
                    "via_device": device.device_id,
                    "applied": answer["applied"],
                }),
            )
            .await;
        Ok(answer)
    }

    /// This engine's secret desk (ADR-116): its own vault and principals.
    fn secret_desk(&self) -> crate::principal::secret_requests::SecretDesk {
        crate::principal::secret_requests::SecretDesk::new(
            Arc::clone(&self.vault),
            self.principal_manager.shared_inbox_registry(),
            Arc::downgrade(&self.principal_manager),
        )
    }

    /// ADR-116 D7 (amended): the secret requests the person's pekos on
    /// this computer have waiting, names only.
    async fn verb_secrets(&self) -> Result<Value, String> {
        use crate::principal::secret_requests::{waiting, Target};
        let mut rows = Vec::new();
        for (name, principal) in self.owned_pekos().await {
            // The address a DM names this peko by (`conversations`).
            let address = self
                .channel_port
                .actor_info(&ActorRef::from(&principal.id))
                .await
                .address;
            for r in waiting(&principal) {
                rows.push(json!({
                    "peko": name,
                    "address": address,
                    "id": r.id,
                    "secret": r.target.label(),
                    "kind": match r.target { Target::Peko { .. } => "peko", Target::Mcp { .. } => "mcp" },
                    "why": r.why,
                    "created_at": r.created_at.to_rfc3339(),
                    "expires_at": r.expires_at.to_rfc3339(),
                }));
            }
        }
        Ok(json!({ "secrets": rows }))
    }

    /// ADR-116 D7 (amended): the person gives (`provide`) or declines a
    /// secret from their phone. The request arrived sealed to this
    /// computer (ADR-110), and the value goes to the vault and nowhere
    /// else: not the audit, not the answer.
    async fn verb_secret_answer(
        &self,
        device: &DeviceRecord,
        args: &Value,
        provide: bool,
    ) -> Result<Value, String> {
        use crate::principal::secret_requests::{decline, provide as give};
        let name = arg_str(args, "peko")?;
        let id = arg_str(args, "id")?;
        let (_, principal) = self
            .owned_pekos()
            .await
            .into_iter()
            .find(|(owned, _)| owned == name)
            .ok_or("[forbidden] Only the peko's owner gives it secrets.")?;
        let desk = self.secret_desk();
        let message = if provide {
            let value = arg_str(args, "value")?;
            give(
                &desk,
                &principal,
                id,
                secrecy::SecretString::from(value.to_string()),
            )
            .await
        } else {
            decline(&desk, &principal, id).await
        }
        .map_err(|e| format!("[bad_request] {e}"))?;
        let _ = self
            .observability
            .audit_security(
                "secret.owner_answer",
                None,
                json!({
                    "peko": name,
                    "request_id": id,
                    "via_device": device.device_id,
                    "decision": if provide { "provide" } else { "decline" },
                }),
            )
            .await;
        Ok(json!({ "message": message }))
    }

    /// ADR-119 D6 (ADR-108 D12): the browsers of the person's pekos on
    /// this computer that are running or wait for the person's hand.
    async fn verb_browsers(&self) -> Result<Value, String> {
        let Some(desk) = crate::browser::browser_desk() else {
            return Ok(json!({ "browsers": [] }));
        };
        let mut rows = Vec::new();
        for (name, principal) in self.owned_pekos().await {
            let peko = desk.peko(&principal).await;
            let running = peko.is_open().await;
            let handoff = peko.handoff();
            if !running && handoff.is_none() {
                continue;
            }
            // The address a DM names this peko by (`conversations`).
            let address = self
                .channel_port
                .actor_info(&ActorRef::from(&principal.id))
                .await
                .address;
            rows.push(json!({
                "peko": name,
                "address": address,
                "running": running,
                "controller": peko.controller().map(|(viewer, _)| viewer),
                "handoff": handoff.map(|h| json!({
                    "why": h.why, "tab": h.tab, "url": h.url, "at": h.at.to_rfc3339(),
                })),
            }));
        }
        Ok(json!({ "browsers": rows }))
    }

    /// ADR-119 D6 (ADR-108 D12): the person watches a tab of their
    /// peko's browser, takes control of it, and acts in it from their
    /// phone (`do`: `state`, `frame`, `control`, `input`, `open`). The
    /// request arrived sealed to this computer and the pictures leave
    /// sealed to the phone (ADR-110), so PekoHub reads neither what is
    /// on the page nor what is typed into it.
    async fn verb_browser(&self, device: &DeviceRecord, args: &Value) -> Result<Value, String> {
        let name = arg_str(args, "peko")?;
        let action = arg_str(args, "do")?;
        if !matches!(action, "state" | "frame" | "control" | "input" | "open") {
            return Err(format!("[bad_request] a phone cannot `{action}` a browser"));
        }
        let (_, principal) = self
            .owned_pekos()
            .await
            .into_iter()
            .find(|(owned, _)| owned == name)
            .ok_or("[forbidden] Only the peko's owner uses its browser.")?;
        let desk = crate::browser::browser_desk()
            .ok_or("[not_here] The browser is not available on this computer.")?;
        let viewer = format!("device:{}", device.device_id);
        crate::browser::verbs::handle(&desk, &principal, &viewer, action, args)
            .await
            .map_err(|e| format!("[bad_request] {e}"))
    }

    async fn verb_stop(&self, args: &Value) -> Result<Value, String> {
        let channel = self.person_channel(arg_str(args, "channel")?).await?;
        let kind = self
            .channel_port
            .conversation_kind(&channel)
            .await
            .map_err(|e| e.to_string())?;
        let mut stopped = false;
        if kind == ConversationKind::Dm {
            // The person's own thread with each peko bound here: the same
            // stop `peko stop` sends.
            for principal in self.human_dm_recipients(&channel).await {
                let Some(principal) = self.principal_manager.get(principal).await else {
                    continue;
                };
                let name = principal.config.read().await.name.clone();
                if let Ok(ResponsePacket::Done { success: true, .. }) = self
                    .as_local_user(RequestPacket::PrincipalStop {
                        request_id: 1,
                        name,
                        peer: None,
                        main: false,
                    })
                    .await
                {
                    stopped = true;
                }
            }
            return Ok(json!({ "stopped": stopped }));
        }
        // A group: the person stops the pekos they own.
        for (_, principal) in self.owned_pekos().await {
            let mut sessions = peko_session::manager::SessionManager::new()
                .with_sessions_dir_internal(principal.memory.sessions_dir());
            let Ok(metas) = sessions.list_all_sessions(false).await else {
                continue;
            };
            for meta in metas {
                if meta.channel_id.as_deref() != Some(channel.as_str()) {
                    continue;
                }
                let cancel = self
                    .streaming_runs
                    .lock()
                    .expect("streaming runs")
                    .get(&meta.session_id.to_string())
                    .map(|run| run.cancel.clone());
                if let Some(cancel) = cancel {
                    cancel.cancel();
                    stopped = true;
                }
            }
        }
        Ok(json!({ "stopped": stopped }))
    }

    // ── Live events and push ──────────────────────────────────────────

    /// Send `event` to every watching device (ADR-108 D4).
    async fn emit_device_event(&self, event: Value) {
        let gate = &self.devices.gate;
        for (device, seq) in gate.next_events() {
            let signature = sign_event(
                &self.runtime_signing_key,
                &device.device_id,
                gate.runtime_id(),
                seq,
                event.clone(),
            );
            self.send_to_hub(TunnelMessage::TunnelDeviceEvent {
                device_id: device.device_id,
                runtime_id: gate.runtime_id().to_string(),
                signature,
            })
            .await;
        }
    }

    /// ADR-153 D1: tell the phones about each new device asking to join.
    /// Every computer that sees the ask does; the phone keeps one, by its
    /// collapse key.
    async fn push_join_asks(&self) {
        let (asks, _) = self.device_sync().asks().await;
        let fresh: Vec<_> = {
            let mut pushed = self.devices.asks_pushed.lock().expect("asks pushed");
            pushed.retain(|r| r.starts_with("reset:") || asks.iter().any(|a| a.request == *r));
            asks.into_iter()
                .filter(|a| pushed.insert(a.request.clone()))
                .collect()
        };
        for ask in fresh {
            let mut notification = self.notification(
                "Peko".into(),
                format!(
                    "{} wants to sign in as you. Open Peko to approve it.",
                    ask.name
                ),
                "",
            );
            notification.join = Some(ask.request.clone());
            self.notify_devices(&format!("join:{}", ask.request), notification)
                .await;
        }
    }

    /// ADR-151 §8: tell the phones once that the account's devices are
    /// being started over from another device.
    async fn push_reset(&self) {
        let Some((reset, false)) = self.device_sync().reset_view() else {
            return;
        };
        let key = format!("reset:{}", reset.requested_at);
        if !self
            .devices
            .asks_pushed
            .lock()
            .expect("asks pushed")
            .insert(key.clone())
        {
            return;
        }
        let notification = self.notification(
            "Peko".into(),
            format!(
                "Your devices are being started over from {} on {}. If this wasn't you, open Peko and stop it.",
                reset.name.as_deref().unwrap_or("another device"),
                reset.due_at.get(..10).unwrap_or(&reset.due_at)
            ),
            "",
        );
        self.notify_devices(&key, notification).await;
    }

    /// Seal `notification` to each paired device and hand it to PekoHub.
    async fn notify_devices(&self, collapse_key: &str, mut notification: DeviceNotifyPayload) {
        let gate = &self.devices.gate;
        for device in gate.devices() {
            notification.device_id.clone_from(&device.device_id);
            match seal_notification(
                &self.runtime_signing_key,
                &device.agreement_key,
                &notification,
            ) {
                Ok(sealed) => {
                    self.send_to_hub(TunnelMessage::TunnelDeviceNotify {
                        device_id: device.device_id,
                        runtime_id: gate.runtime_id().to_string(),
                        collapse_key: collapse_key.to_string(),
                        sealed: Some(sealed),
                        clear: false,
                    })
                    .await;
                }
                Err(e) => {
                    tracing::warn!(device = %device.device_id, "notification not sealed: {e}")
                }
            }
        }
        self.devices
            .notified
            .lock()
            .expect("notified")
            .insert(collapse_key.to_string());
    }

    fn notification(&self, title: String, body: String, channel: &str) -> DeviceNotifyPayload {
        DeviceNotifyPayload {
            v: DEVICE_NOTIFY_VERSION.into(),
            device_id: String::new(),
            runtime_id: self.devices.gate.runtime_id().to_string(),
            title,
            body: truncate(&body, NOTIFY_BODY_CHARS),
            channel: channel.to_string(),
            msg_id: None,
            approval: None,
            peko: None,
            join: None,
            iat: chrono::Utc::now().timestamp(),
        }
    }

    /// Whether a post by someone else is one the person is told about
    /// while the app is closed (ADR-108 D6): any post in a DM; in a group,
    /// one that mentions them or adds a board item for them.
    async fn post_notifies(
        &self,
        channel: &ChannelId,
        text: &str,
        board: Option<&peko_protocol::channel::BoardOp>,
    ) -> bool {
        if self.channel_port.conversation_kind(channel).await.ok() == Some(ConversationKind::Dm) {
            return true;
        }
        let me = me();
        let info = self.channel_port.actor_info(&me).await;
        if let Some(peko_protocol::channel::BoardOp::Add {
            for_member: Some(member),
            ..
        }) = board
        {
            return member
                .parse::<ActorRef>()
                .is_ok_and(|m| self.channel_port.key_of(&m) == self.channel_port.key_of(&me));
        }
        let mut names = vec![info.address.clone()];
        names.extend(info.hub_address());
        names.extend(info.name.clone());
        names.extend(self.store().person_display_name().await);
        names.iter().any(|name| peko_channel::mentions(text, name))
    }

    /// Something was appended to a conversation.
    async fn on_store_event(&self, channel: ChannelId, event: ChannelEvent) {
        if matches!(event, ChannelEvent::Received { .. }) {
            return;
        }
        if self.person_channel(channel.as_str()).await.is_err() {
            return;
        }
        // ADR-126 D2, D8: a reaction reaches a watching phone as the
        // reactions now on its post, and is never notified.
        if let Some(op) = event.reaction() {
            if self.devices.gate.has_watchers() {
                let reactions = self
                    .channel_port
                    .reactions(&channel)
                    .await
                    .unwrap_or_default();
                self.emit_device_event(json!({
                    "kind": "reactions",
                    "channel": channel.as_str(),
                    "to": op.to,
                    "reactions": reactions.on(&op.to),
                }))
                .await;
            }
            return;
        }
        // An edit reaches it as the new text of its post, and is never
        // notified either.
        if let Some(to) = event.edits() {
            if self.devices.gate.has_watchers() {
                self.tell_edited(&channel, to).await;
            }
            return;
        }
        if self.devices.gate.has_watchers() {
            let mut value = serde_json::to_value(&event).unwrap_or(Value::Null);
            if let ChannelEvent::Posted { author, .. } = &event {
                with_author_name(&mut value, &self.display_name(author).await);
            }
            self.emit_device_event(json!({
                "kind": "event",
                "channel": channel.as_str(),
                "event": value,
            }))
            .await;
        }
        let ChannelEvent::Posted {
            author,
            text,
            msg_id: Some(msg_id),
            board,
            notice,
            attachments,
            ..
        } = event
        else {
            return;
        };
        let approval_notice = notice
            .as_ref()
            .is_some_and(|n| n.code == peko_protocol::channel::NOTICE_APPROVAL_NEEDED);
        let own = self.store().actor_info(&me()).await;
        if author == own.address || Some(&author) == own.hub_address().as_ref() {
            return;
        }
        if !self.post_notifies(&channel, &text, board.as_ref()).await {
            return;
        }
        let state = self.clone();
        tokio::spawn(async move {
            tokio::time::sleep(NOTIFY_HOLD).await;
            if state
                .store()
                .person_has_read(&channel, &msg_id)
                .await
                .unwrap_or(false)
            {
                return;
            }
            // A peko's notice of an approval request: the request has a
            // notification of its own, which opens the request.
            if approval_notice
                || text.starts_with(crate::principal::policy_gate::APPROVAL_NOTICE_PREFIX)
            {
                return;
            }
            let text = said(text, &attachments);
            let author_name = state.display_name(&author).await;
            let dm = state.channel_port.conversation_kind(&channel).await.ok()
                == Some(ConversationKind::Dm);
            let (title, body) = if dm {
                (author_name, text)
            } else {
                (
                    state
                        .store()
                        .channel_name(&channel)
                        .await
                        .unwrap_or_default(),
                    format!("{author_name}: {text}"),
                )
            };
            let mut notification = state.notification(title, body, channel.as_str());
            notification.msg_id = Some(msg_id);
            state.notify_devices(channel.as_str(), notification).await;
        });
    }

    /// Tell watching phones what post `to` of `channel` says now.
    async fn tell_edited(&self, channel: &ChannelId, to: &str) {
        let Ok(Some((_, post))) = self.channel_port.find_post(channel, to).await else {
            return;
        };
        let edits = self.channel_port.edits(channel).await.unwrap_or_default();
        let keys = peko_channel::PortKeys(self.channel_port.as_ref());
        let (Some(at), ChannelEvent::Posted { text, .. }) = (edits.edited_at(&post, &keys), &post)
        else {
            return;
        };
        self.emit_device_event(json!({
            "kind": "edited",
            "channel": channel.as_str(),
            "to": to,
            "text": text,
            "edited_at": at,
        }))
        .await;
    }

    /// The person's read mark moved, here or on another computer.
    async fn on_person_read(&self, channel: ChannelId, msg_id: String) {
        self.emit_device_event(json!({
            "kind": "read",
            "channel": channel.as_str(),
            "msg_id": msg_id,
        }))
        .await;
        self.clear_notification(channel.as_str()).await;
    }

    /// Someone invited from this computer answered: a watching phone that
    /// shows the group's members reads them again.
    async fn on_invitation_answered(&self, channel: ChannelId) {
        if self.person_channel(channel.as_str()).await.is_err() {
            return;
        }
        self.emit_device_event(json!({ "kind": "group", "channel": channel.as_str() }))
            .await;
    }

    /// ADR-155: a watching phone reads a chat's notes, and who sits in,
    /// again. What a note says is not in the event.
    async fn on_beside_changed(&self, channel: ChannelId) {
        if self.person_channel(channel.as_str()).await.is_err() {
            return;
        }
        self.emit_device_event(json!({ "kind": "notes", "channel": channel.as_str() }))
            .await;
    }

    /// Runs and approval requests have no signal of their own: look at
    /// them, and tell phones what changed since the last look.
    async fn poll_for_devices(
        &self,
        working: &mut HashSet<String>,
        failing: &mut HashMap<String, Value>,
        pending: &mut Option<HashMap<String, Value>>,
        requests: &mut Option<HashSet<String>>,
        invitations: &mut Option<HashSet<String>>,
    ) {
        if self.devices.gate.devices().is_empty() {
            return;
        }
        self.poll_requests(requests).await;
        self.poll_invitations(invitations).await;
        self.push_join_asks().await;
        self.push_reset().await;
        let now: HashMap<String, Value> = self
            .local_approvals()
            .await
            .into_iter()
            .filter_map(|a| Some((a["id"].as_str()?.to_string(), a)))
            .collect();
        // The first look after a start only learns what is waiting.
        if let Some(before) = pending.as_ref() {
            let changed =
                before.len() != now.len() || now.keys().any(|id| !before.contains_key(id));
            if changed {
                self.emit_device_event(json!({ "kind": "approvals" })).await;
            }
            let mut fresh: Vec<_> = now
                .iter()
                .filter(|(id, _)| !before.contains_key(*id))
                .collect();
            fresh.sort_by_key(|(id, _)| (*id).clone());
            for (id, approval) in fresh {
                let peko = approval["peko"].as_str().unwrap_or_default().to_string();
                let grouped = approval["kind"]
                    .as_str()
                    .is_some_and(|kind| GROUPED_KINDS.contains(&kind));
                if grouped && !self.take_group_push(&peko) {
                    continue;
                }
                let mut notification = self.notification(
                    peko.clone(),
                    format!(
                        "Needs your approval: {}",
                        approval["summary"].as_str().unwrap_or_default()
                    ),
                    "",
                );
                notification.approval = Some(id.clone());
                notification.peko = Some(peko.clone());
                let key = if grouped {
                    format!("approvals:{peko}")
                } else {
                    format!("approval:{id}")
                };
                self.notify_devices(&key, notification).await;
            }
            self.push_held_groups(&now).await;
        }
        *pending = Some(now);

        if !self.devices.gate.has_watchers() {
            working.clear();
            failing.clear();
            return;
        }
        let now = self.working_channels().await;
        let failures = self.failures().await;
        let changed: HashSet<&String> = now
            .symmetric_difference(working)
            .chain(
                failures
                    .keys()
                    .chain(failing.keys())
                    .filter(|channel| failures.get(*channel) != failing.get(*channel)),
            )
            .collect();
        for channel in changed {
            if self.person_channel(channel).await.is_ok() {
                self.emit_device_event(json!({
                    "kind": "run",
                    "channel": channel,
                    "working": now.contains(channel),
                    "failure": failures.get(channel),
                }))
                .await;
            }
        }
        *working = now;
        *failing = failures;
    }

    /// Message requests have no signal either (ADR-095 D6). A new one is
    /// told to a watching phone and notified by who asks, never by what
    /// they wrote; one answered since has its notification taken away.
    async fn poll_requests(&self, known: &mut Option<HashSet<String>>) {
        let waiting = match self.store().actor_info(&me()).await.hub_id {
            Some(account) => self.store().dm_requests(&account).await.unwrap_or_default(),
            None => Vec::new(),
        };
        let now: HashSet<String> = waiting
            .iter()
            .map(|r| r.channel.as_str().to_string())
            .collect();
        // The first look after a start only learns what is waiting.
        if let Some(before) = known.as_ref() {
            if *before != now {
                self.emit_device_event(json!({ "kind": "requests" })).await;
            }
            for request in &waiting {
                if before.contains(request.channel.as_str()) {
                    continue;
                }
                let (title, body) = match request.name.as_deref() {
                    Some(name) => (name.to_string(), "wants to message you".to_string()),
                    None => (
                        "Message request".to_string(),
                        "Someone wants to message you".to_string(),
                    ),
                };
                let notification = self.notification(title, body, "");
                self.notify_devices(&format!("request:{}", request.channel), notification)
                    .await;
            }
            for answered in before.difference(&now) {
                self.clear_notification(&format!("request:{answered}"))
                    .await;
            }
        }
        *known = Some(now);
    }

    /// Group invitations, told and notified as message requests are.
    async fn poll_invitations(&self, known: &mut Option<HashSet<String>>) {
        let waiting = self.waiting_invitations().await;
        let now: HashSet<String> = waiting
            .iter()
            .map(|i| i.channel.as_str().to_string())
            .collect();
        // The first look after a start only learns what is waiting.
        if let Some(before) = known.as_ref() {
            if *before != now {
                self.emit_device_event(json!({ "kind": "invitations" }))
                    .await;
            }
            for invitation in &waiting {
                if before.contains(invitation.channel.as_str()) {
                    continue;
                }
                let body = match self.inviter_name(invitation).await {
                    Some(name) => format!("{name} invites you to this group"),
                    None => "You are invited to this group".to_string(),
                };
                let notification = self.notification(invitation.name.clone(), body, "");
                self.notify_devices(&format!("invitation:{}", invitation.channel), notification)
                    .await;
            }
            for answered in before.difference(&now) {
                self.clear_notification(&format!("invitation:{answered}"))
                    .await;
            }
        }
        *known = Some(now);
    }

    /// Take away the notification sent under `collapse_key`, if one was.
    async fn clear_notification(&self, collapse_key: &str) {
        let notified = self
            .devices
            .notified
            .lock()
            .expect("notified")
            .remove(collapse_key);
        if !notified {
            return;
        }
        let gate = &self.devices.gate;
        for device in gate.devices() {
            self.send_to_hub(TunnelMessage::TunnelDeviceNotify {
                device_id: device.device_id,
                runtime_id: gate.runtime_id().to_string(),
                collapse_key: collapse_key.to_string(),
                sealed: None,
                clear: true,
            })
            .await;
        }
    }

    /// Whether a grouped card of `peko` may push now (ADR-133 §5): yes
    /// when none did in the last `GROUP_PUSH_EVERY`; otherwise it is
    /// counted for the summary.
    fn take_group_push(&self, peko: &str) -> bool {
        let mut grouped = self.devices.grouped.lock().expect("grouped");
        let now = std::time::Instant::now();
        match grouped.get_mut(peko) {
            Some((last, held)) if now.duration_since(*last) < GROUP_PUSH_EVERY => {
                *held += 1;
                false
            }
            _ => {
                grouped.insert(peko.to_string(), (now, 0));
                true
            }
        }
    }

    /// Once a peko's hour is over, one push for the grouped cards that
    /// came in it and still wait.
    async fn push_held_groups(&self, waiting: &HashMap<String, Value>) {
        let due: Vec<String> = {
            let mut grouped = self.devices.grouped.lock().expect("grouped");
            let now = std::time::Instant::now();
            let due: Vec<String> = grouped
                .iter()
                .filter(|(_, (last, held))| {
                    *held > 0 && now.duration_since(*last) >= GROUP_PUSH_EVERY
                })
                .map(|(peko, _)| peko.clone())
                .collect();
            for peko in &due {
                grouped.insert(peko.clone(), (now, 0));
            }
            due
        };
        for peko in due {
            let count = waiting
                .values()
                .filter(|a| {
                    a["peko"].as_str() == Some(peko.as_str())
                        && a["kind"]
                            .as_str()
                            .is_some_and(|kind| GROUPED_KINDS.contains(&kind))
                })
                .count();
            if count == 0 {
                continue;
            }
            let mut notification = self.notification(
                peko.clone(),
                if count == 1 {
                    "1 request from visitors needs your approval".to_string()
                } else {
                    format!("{count} requests from visitors need your approval")
                },
                "",
            );
            notification.peko = Some(peko.clone());
            self.notify_devices(&format!("approvals:{peko}"), notification)
                .await;
        }
    }

    /// Start following conversations for paired phones. Idempotent.
    pub(crate) fn start_device_pump(&self) {
        if self.devices.pump_started.swap(true, Ordering::SeqCst) {
            return;
        }
        let state = self.clone();
        let mut signals = self.store().subscribe_all();
        let mut shutdown = self.shutdown_tx.subscribe();
        tokio::spawn(async move {
            use tokio::sync::broadcast::error::RecvError;
            let mut tick = tokio::time::interval(POLL);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let mut working = HashSet::new();
            let mut failing = HashMap::new();
            let mut pending = None;
            let mut requests = None;
            let mut invitations = None;
            loop {
                tokio::select! {
                    signal = signals.recv() => match signal {
                        Ok(_) if state.devices.gate.devices().is_empty() => {}
                        Ok(StoreSignal::Event { channel, event }) => {
                            state.on_store_event(channel, event).await;
                        }
                        Ok(StoreSignal::PersonRead { channel, msg_id }) => {
                            state.on_person_read(channel, msg_id).await;
                        }
                        Ok(StoreSignal::InvitationAnswered { channel }) => {
                            state.on_invitation_answered(channel).await;
                        }
                        Ok(StoreSignal::BesideChanged { channel }) => {
                            state.on_beside_changed(channel).await;
                        }
                        // Events were missed: a watching phone reads again.
                        Err(RecvError::Lagged(_)) => {
                            state.emit_device_event(json!({ "kind": "resync" })).await;
                        }
                        Err(RecvError::Closed) => break,
                    },
                    _ = tick.tick() => {
                        // ADR-151 §9: signed in only while on the account's devices.
                        state.sign_out_if_off_list().await;
                        state
                            .poll_for_devices(
                                &mut working,
                                &mut failing,
                                &mut pending,
                                &mut requests,
                                &mut invitations,
                            )
                            .await;
                    }
                    _ = shutdown.recv() => break,
                }
            }
        });
    }
}

#[async_trait::async_trait]
impl crate::ipc::handlers::device::DeviceHost for AppState {
    async fn show_code(&self, code: Option<&str>) -> Result<ShownCode, String> {
        self.start_device_pump();
        self.device_sync().show_code(code).await
    }

    async fn join(&self, code: &str) -> Result<(), String> {
        self.device_sync().join(code).await
    }

    async fn stop_reset(&self) -> Result<(), String> {
        self.stop_start_over().await.map_err(|e| format!("{e:#}"))
    }

    async fn join_asks(&self) -> (Vec<crate::tunnel::device_sync::AskShown>, Option<u64>) {
        self.device_sync().asks().await
    }

    async fn answer_ask(
        &self,
        request: &str,
        number: Option<&str>,
    ) -> Result<Option<String>, String> {
        self.device_sync().answer_ask(request, number).await
    }

    async fn make_recovery_key(&self) -> Result<String, String> {
        self.device_sync().make_recovery_key().await
    }

    async fn identity_code(&self, of: &str) -> (Option<String>, Option<String>) {
        match crate::principal::policy_gate::identity_code(&self.principal_manager, of).await {
            Some(found) => (found.name, Some(found.code)),
            None => (None, None),
        }
    }

    async fn devices(&self) -> crate::ipc::packet::DevicesView {
        let status = self.device_sync().status().await;
        // ADR-152 D4/D5: PekoHub's word on when each device was last seen
        // and which its website asked to remove (shown, never acted on).
        let hub: HashMap<String, crate::tunnel::protocol::DeviceStatusEntry> = if status.on_list {
            self.device_sync()
                .hub_status()
                .await
                .unwrap_or_default()
                .into_iter()
                .map(|d| (d.id.clone(), d))
                .collect()
        } else {
            HashMap::new()
        };
        let last_seen: HashMap<String, Option<String>> = self
            .devices
            .gate
            .devices()
            .into_iter()
            .map(|d| (d.device_id, d.last_seen))
            .collect();
        let router = self.link_router().await;
        let devices = status
            .devices
            .iter()
            .map(|m| crate::ipc::packet::DeviceInfo {
                // ADR-125 D9: how each other computer is reached now.
                path: match (&router, m.device.kind) {
                    (Some(router), crate::security::device_list::DeviceKind::Computer)
                        if m.device.id != status.me =>
                    {
                        Some(router.path_to(&m.device.id))
                    }
                    _ => None,
                },
                id: m.device.id.clone(),
                kind: match m.device.kind {
                    crate::security::device_list::DeviceKind::Computer => "computer",
                    crate::security::device_list::DeviceKind::Phone => "phone",
                    crate::security::device_list::DeviceKind::Recovery => "recovery",
                }
                .into(),
                name: m.device.name.clone(),
                hub_device_id: m.device.hub_device_id.clone(),
                added_at: chrono::DateTime::from_timestamp(m.added_at, 0)
                    .unwrap_or_default()
                    .to_rfc3339(),
                added_by: m.added_by.clone(),
                this: m.device.id == status.me,
                hosted_by: hub.get(&m.device.id).and_then(|d| d.hosted_by.clone()),
                last_seen: m
                    .device
                    .hub_device_id
                    .as_ref()
                    .and_then(|id| last_seen.get(id).cloned().flatten())
                    .or_else(|| {
                        (m.device.id != status.me)
                            .then(|| hub.get(&m.device.id).and_then(|d| d.last_seen_at.clone()))
                            .flatten()
                    }),
            })
            .collect();
        let mut security: Vec<crate::ipc::packet::SecurityInfo> =
            crate::principal::policy_gate::security_requests(&self.principal_manager)
                .await
                .into_iter()
                .map(|r| crate::ipc::packet::SecurityInfo {
                    id: r.id,
                    kind: r.kind,
                    summary: r.summary,
                    reason: r.reason,
                    peko: r.peko,
                    created_at: r.created_at.to_rfc3339(),
                    code: r.code,
                    pinned_code: r.pinned_code,
                })
                .collect();
        // ADR-151 D3: a device the recovery key added, for the owner to see.
        if let Some(own) = status.account.as_deref() {
            for added in self
                .principal_manager
                .device_lists()
                .unseen_recovery_adds(own, &status.me)
            {
                let name = added
                    .device
                    .name
                    .clone()
                    .unwrap_or_else(|| "A device".into());
                security.push(crate::ipc::packet::SecurityInfo {
                    id: recovery_request_id(&added.device.id),
                    kind: "recovery_used".into(),
                    summary: format!("Your recovery key added {name} to your devices. Was it you?"),
                    reason: "Keep it if you added it. If you did not, remove it: it leaves your \
                             devices, and nothing more reaches it. Then make a new recovery key."
                        .into(),
                    peko: None,
                    created_at: chrono::DateTime::from_timestamp(added.added_at, 0)
                        .unwrap_or_default()
                        .to_rfc3339(),
                    code: None,
                    pinned_code: None,
                });
            }
        }
        // ADR-152 D4: a device removed on the website, for the owner to
        // remove from the list too, or keep.
        for m in &status.devices {
            let Some(asked) = hub
                .get(&m.device.id)
                .and_then(|d| d.removal_asked_at.clone())
            else {
                continue;
            };
            if m.device.kind == crate::security::device_list::DeviceKind::Recovery
                || m.device.id == status.me
            {
                continue;
            }
            let name = m.device.name.clone().unwrap_or_else(|| {
                match m.device.kind {
                    crate::security::device_list::DeviceKind::Phone => "A phone",
                    _ => "A computer",
                }
                .into()
            });
            security.push(crate::ipc::packet::SecurityInfo {
                id: removal_request_id(&m.device.id),
                kind: "device_removal".into(),
                summary: format!("{name} was removed on PekoHub. Remove it from your devices too?"),
                reason: "Remove it if it is gone: it leaves your devices, and nothing more \
                         reaches it. Keep it if you still use it: it stays one of your devices, \
                         and signing in on it again puts it back on PekoHub."
                    .into(),
                peko: None,
                created_at: asked,
                code: None,
                pinned_code: None,
            });
        }
        let reset =
            self.device_sync()
                .reset_view()
                .map(|(reset, mine)| crate::ipc::packet::ResetInfo {
                    name: reset.name,
                    requested_at: reset.requested_at,
                    due_at: reset.due_at,
                    mine,
                });
        crate::ipc::packet::DevicesView {
            reset,
            removed: crate::tunnel::sign_in::removed(&self.path_resolver).map(|r| {
                crate::ipc::packet::RemovedInfo {
                    how: r.how,
                    at: r.at,
                }
            }),
            code: status.code,
            account: status.account,
            runtime: status.me,
            on_list: status.on_list,
            devices,
            security,
        }
    }

    async fn remove_device(&self, device_id: &str) -> Result<bool, String> {
        self.device_remove(device_id, "owner").await
    }

    async fn decide_security(&self, id: &str, approve: bool) -> Result<String, String> {
        // ADR-152 D4: a device removed on the website: remove it from the
        // list too, or keep it.
        if id.starts_with(REMOVAL_ID_PREFIX) {
            let status = self.device_sync().status().await;
            let device = status
                .devices
                .iter()
                .find(|m| removal_request_id(&m.device.id) == id)
                .ok_or("[not_found] Nothing waits with that id")?;
            let name = device
                .device
                .name
                .clone()
                .unwrap_or_else(|| "The device".into());
            if approve {
                self.device_remove(&device.device.id, "owner").await?;
                return Ok(format!("Removed {name} from your devices."));
            }
            self.device_sync().keep(&device.device.id).await?;
            return Ok(format!("Kept {name} on your devices."));
        }
        // ADR-151 D3: a device the recovery key added.
        if id.starts_with(RECOVERY_ID_PREFIX) {
            let own = self
                .device_sync()
                .status()
                .await
                .account
                .ok_or("[not_registered] This computer is not signed in")?;
            let lists = self.principal_manager.device_lists();
            let added = lists
                .unseen_recovery_adds(&own, "")
                .into_iter()
                .find(|m| recovery_request_id(&m.device.id) == id)
                .ok_or("[not_found] Nothing waits with that id")?;
            let name = added
                .device
                .name
                .clone()
                .unwrap_or_else(|| "The device".into());
            if !approve {
                self.device_remove(&added.device.id, "owner").await?;
            }
            lists.mark_recovery_seen(&added.device.id);
            return Ok(if approve {
                format!("Kept {name} on your devices.")
            } else {
                format!("Removed {name} from your devices. Make a new recovery key.")
            });
        }
        crate::principal::policy_gate::decide_account_claim(
            &self.principal_manager,
            id,
            approve,
            "local",
        )
        .await
        .map_err(|e| format!("[bad_request] {e}"))
    }

    async fn mark_read(
        &self,
        channel: &str,
        msg_id: Option<&str>,
        at: Option<&str>,
    ) -> Result<bool, String> {
        let channel = self.person_channel(channel).await?;
        let msg_id = match (msg_id, at) {
            (Some(msg_id), None) => msg_id.to_string(),
            (None, Some(at)) => {
                let at = chrono::DateTime::parse_from_rfc3339(at)
                    .map_err(|_| "[bad_request] `at` is not an RFC 3339 time".to_string())?
                    .with_timezone(&chrono::Utc);
                match self
                    .store()
                    .newest_post_by(&channel, at)
                    .await
                    .map_err(|e| e.to_string())?
                {
                    Some(msg_id) => msg_id,
                    // Nothing was posted by then: nothing to have seen.
                    None => return Ok(false),
                }
            }
            _ => return Err("[bad_request] give `msg_id` or `at`, one of them".into()),
        };
        Ok(self.person_mark_read(&channel, &msg_id).await? == peko_channel::PersonMarkMove::Moved)
    }

    async fn answering(&self) -> Vec<peko_channel::AnsweringEntry> {
        let entries = self.tunnel_channel_port.answering_now().await;
        if entries.is_empty() {
            return entries;
        }
        // Only the conversations the person is in.
        let mine: std::collections::HashSet<String> = self
            .store()
            .person_channels()
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|(channel, _)| channel.as_str().to_string())
            .collect();
        entries
            .into_iter()
            .filter(|entry| mine.contains(&entry.channel))
            .collect()
    }

    async fn typing(&self) -> Vec<peko_channel::TypingEntry> {
        self.typing_in_person_channels().await
    }

    async fn typing_settings(&self) -> (Option<String>, bool) {
        (self.person_hub_address().await, self.typing_shown())
    }

    async fn set_typing_enabled(&self, enabled: bool) -> Result<(Option<String>, bool), String> {
        self.set_typing_shown(enabled)?;
        Ok((self.person_hub_address().await, enabled))
    }

    async fn person_typing(
        &self,
        source: &str,
        channel: &str,
        seq: u64,
        typing: bool,
    ) -> Result<bool, String> {
        self.note_person_typing(source, channel, seq, typing).await
    }

    async fn read_state(&self) -> Result<Vec<crate::ipc::packet::ChannelReadInfo>, String> {
        let store = self.store();
        let own = me();
        let mut out = Vec::new();
        for (channel, kind) in store.person_channels().await.map_err(|e| e.to_string())? {
            if self
                .tunnel_channel_port
                .belongs_to_another_account(&channel)
                .await
            {
                continue;
            }
            let read = store.person_read(&channel).await.unwrap_or_default();
            let peer = match kind {
                ConversationKind::Dm => {
                    let other = self
                        .channel_port
                        .list_members(&channel)
                        .await
                        .unwrap_or_default()
                        .into_iter()
                        .find(|m| *m != own);
                    match other {
                        Some(other) => Some(self.channel_port.actor_info(&other).await),
                        None => None,
                    }
                }
                ConversationKind::Group => None,
            };
            let last_at = match store.newest_post(&channel).await.ok().flatten() {
                Some(ChannelEvent::Posted { at, .. }) => Some(at),
                _ => None,
            };
            let annotations_rev = store
                .annotations(&channel)
                .await
                .map(|a| a.rev)
                .unwrap_or_default();
            let sit_in = match store.sit_in(&channel).await.ok().flatten() {
                Some(state) => {
                    let peko = self
                        .channel_port
                        .actor_info(&ActorRef::from(&peko_subject::PrincipalId(
                            state.principal.clone(),
                        )))
                        .await;
                    Some(crate::ipc::packet::ChannelSitInInfo {
                        peko: crate::ipc::packet::SitInPeko {
                            local_id: state.principal,
                            name: crate::principal::owner_conversations::shown_name(&peko),
                        },
                        on: state.on.as_str().to_string(),
                    })
                }
                None => None,
            };
            out.push(crate::ipc::packet::ChannelReadInfo {
                channel,
                kind,
                peer,
                unread: read.unread,
                read: read.mark,
                last_at,
                annotations_rev,
                sit_in,
            });
        }
        Ok(out)
    }
}

/// A post as a phone reads it (ADR-126 D8): the event, with the
/// reactions on it when there are any.
/// A post as a phone gets it, with `author_name`: what this computer
/// calls its author (ADR-108 D12).
fn with_author_name(value: &mut Value, name: &str) {
    if let Value::Object(map) = value {
        map.insert("author_name".into(), json!(name));
    }
}

fn with_reactions(ev: &ChannelEvent, reactions: &peko_channel::Reactions) -> Value {
    let mut value = serde_json::to_value(ev).unwrap_or(Value::Null);
    if let (
        Value::Object(map),
        ChannelEvent::Posted {
            msg_id: Some(id), ..
        },
    ) = (&mut value, ev)
    {
        let on = reactions.on(id);
        if !on.is_empty() {
            map.insert("reactions".into(), json!(on));
        }
    }
    value
}

/// ADR-151 D3: ids of the Security list's "your recovery key added …".
const RECOVERY_ID_PREFIX: &str = "apr_recovery";
/// ADR-152 D4: the ids a website removal request is decided by.
const REMOVAL_ID_PREFIX: &str = "apr_removal";

/// The id the owner decides a website removal request by.
fn removal_request_id(device: &str) -> String {
    use sha2::{Digest, Sha256};
    let hash = Sha256::digest(device.as_bytes());
    format!("{REMOVAL_ID_PREFIX}{}", hex::encode(&hash[..8]))
}

/// The id the owner decides a recovery key's add by.
fn recovery_request_id(device: &str) -> String {
    use sha2::{Digest, Sha256};
    let hash = Sha256::digest(device.as_bytes());
    format!("{RECOVERY_ID_PREFIX}{}", hex::encode(&hash[..8]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::state::DaemonConfigSnapshot;
    use crate::tunnel::devices::test_device::TestDevice;
    use crate::tunnel::devices::{DeviceEventPayload, DeviceResponsePayload};
    use crate::tunnel::{TunnelDispatcher, TunnelHandle};
    use peko_channel::{CreateOpts, PostMsg};
    use peko_subject::PrincipalId;
    use tokio::sync::mpsc;

    const ACCOUNT: &str = "0b6c7a4e-1d2f-4a3b-8c9d-0e1f2a3b4c5d";
    const PEKO: &str = "156f1a95-d977-4c4a-979e-8ed4848ae6eb";

    /// A runtime whose tunnel is captured, with one paired phone.
    struct Rig {
        _dir: tempfile::TempDir,
        app: AppState,
        outbound: mpsc::Receiver<TunnelMessage>,
        phone: TestDevice,
        runtime: String,
        /// What `ask` saw go out besides its own answer.
        seen: Vec<TunnelMessage>,
        /// ADR-152: what the fake PekoHub says about the account's devices.
        hub_status: Arc<Mutex<Vec<crate::tunnel::protocol::DeviceStatusEntry>>>,
        /// ADR-152 D4: the devices it was told to keep.
        kept: Arc<Mutex<Vec<String>>>,
    }

    impl Rig {
        async fn new() -> Self {
            let dir = tempfile::TempDir::new().unwrap();
            let data_dir = dir.path().to_path_buf();
            let app = AppState::with_data_dir(
                data_dir.clone(),
                "127.0.0.1".to_string(),
                11435,
                DaemonConfigSnapshot {
                    config_dir: data_dir.clone(),
                    launch_mode: crate::daemon::LaunchMode::Headless,
                },
                data_dir,
            )
            .await
            .unwrap();
            // The Hub, as far as these tests need it: it takes every link
            // appended to the device list and passes everything else on.
            let (tx, mut wire) = mpsc::channel::<TunnelMessage>(256);
            let (seen_tx, outbound) = mpsc::channel(256);
            *app.tunnel_handle_slot().write().await = Some(TunnelHandle::new(tx));
            let hub_status: Arc<Mutex<Vec<crate::tunnel::protocol::DeviceStatusEntry>>> =
                Arc::default();
            let kept: Arc<Mutex<Vec<String>>> = Arc::default();
            {
                let app = app.clone();
                let hub_status = Arc::clone(&hub_status);
                let kept = Arc::clone(&kept);
                tokio::spawn(async move {
                    while let Some(message) = wire.recv().await {
                        match message {
                            TunnelMessage::DeviceStatusRequest { request_id } => {
                                let devices = hub_status.lock().unwrap().clone();
                                app.device_sync().on_status(&request_id, devices);
                            }
                            TunnelMessage::DeviceRemovalKeep {
                                request_id,
                                device_id,
                            } => {
                                let mut status = hub_status.lock().unwrap();
                                let asked = status.iter_mut().find(|d| d.id == device_id);
                                let ok = asked.is_some_and(|d| d.removal_asked_at.take().is_some());
                                drop(status);
                                kept.lock().unwrap().push(device_id);
                                app.device_sync().on_kept(&request_id, ok);
                            }
                            TunnelMessage::DeviceListAppend {
                                request_id, link, ..
                            } => {
                                let seq: Option<u64> = link
                                    .signed
                                    .split('.')
                                    .nth(1)
                                    .and_then(|p| {
                                        use base64::Engine as _;
                                        base64::engine::general_purpose::URL_SAFE_NO_PAD
                                            .decode(p)
                                            .ok()
                                    })
                                    .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
                                    .and_then(|v| v["seq"].as_u64());
                                app.device_sync().on_appended(&request_id, true, None, seq);
                            }
                            other => {
                                if seen_tx.send(other).await.is_err() {
                                    break;
                                }
                            }
                        }
                    }
                });
            }
            let runtime = app.devices.gate.runtime_id().to_string();
            app.store()
                .link_local_user(&runtime, ACCOUNT)
                .await
                .unwrap();
            let rig = Self {
                _dir: dir,
                app,
                outbound,
                phone: TestDevice::new(),
                runtime,
                seen: Vec::new(),
                hub_status,
                kept,
            };
            // ADR-111: the phone is on the person's device list.
            let key = Arc::clone(&rig.app.runtime_signing_key);
            let phone_key = rig.phone.signing.clone();
            let links = crate::security::device_list::test_chain(
                &format!("user:hub:{ACCOUNT}"),
                &[
                    (
                        key.as_ref(),
                        crate::security::device_list::test_computer(&key),
                    ),
                    (&phone_key, rig.phone.list_device()),
                ],
            );
            rig.app
                .principal_manager
                .device_lists()
                .accept_own(
                    &format!("user:hub:{ACCOUNT}"),
                    links,
                    &rig.runtime,
                    &std::collections::HashSet::new(),
                )
                .unwrap();
            rig.app.device_sync().load_phones().await;
            assert!(rig.app.devices.gate.device(&rig.phone.device_id).is_some());
            rig
        }

        fn sent(&mut self) -> Vec<TunnelMessage> {
            let mut out = std::mem::take(&mut self.seen);
            out.extend(std::iter::from_fn(|| self.outbound.try_recv().ok()));
            out
        }

        /// Everything sent until `quiet` passes with nothing new.
        async fn sent_within(&mut self, wait: Duration) -> Vec<TunnelMessage> {
            let mut out = std::mem::take(&mut self.seen);
            while let Ok(Some(message)) = tokio::time::timeout(wait, self.outbound.recv()).await {
                out.push(message);
            }
            out
        }

        /// The phone asks `verb` and reads the runtime's signed answer.
        async fn ask(&mut self, verb: &str, args: Value) -> Result<Value, String> {
            let (request_id, signature) = self.phone.request(&self.runtime, verb, args);
            self.app
                .on_device_message(TunnelMessage::TunnelDeviceRequest {
                    request_id: request_id.clone(),
                    device_id: self.phone.device_id.clone(),
                    runtime_id: self.runtime.clone(),
                    signature,
                })
                .await;
            let mut answer = None;
            for message in self.sent_within(Duration::from_millis(50)).await {
                match message {
                    TunnelMessage::TunnelDeviceResponse {
                        request_id: answered,
                        signature,
                        ..
                    } if answered == request_id => {
                        let read: DeviceResponsePayload =
                            TestDevice::read(&self.runtime, &signature).unwrap();
                        answer = Some(match (read.ok, read.body, read.error) {
                            (true, Some(body), _) => Ok(body),
                            (_, _, Some(error)) => Err(error),
                            other => panic!("malformed answer {other:?}"),
                        });
                    }
                    other => self.seen.push(other),
                }
            }
            answer.unwrap_or_else(|| panic!("no answer to `{verb}`"))
        }

        /// A group with the person and a peko in it.
        async fn group(&self) -> (ChannelId, ActorRef) {
            let peko = PrincipalId("prin_mochi".into());
            let store = self.app.store();
            let channel = store
                .create(&peko, CreateOpts::runtime("trip"))
                .await
                .unwrap();
            store.invite(&channel, &peko, &me()).await.unwrap();
            (channel, ActorRef::from(&peko))
        }

        /// The person's DM with a peko on another computer.
        async fn dm(&self) -> (ChannelId, ActorRef) {
            let peer: ActorRef = format!("principal:hub:{PEKO}").parse().unwrap();
            let channel = crate::tunnel::human_dm_channel_id(PEKO, &format!("user:hub:{ACCOUNT}"));
            self.app
                .store()
                .ensure_human_dm(&me(), &peer, &channel, "Mochi", ACCOUNT)
                .await
                .unwrap();
            (channel, peer)
        }

        async fn peer_posts(&self, channel: &ChannelId, peer: &ActorRef, text: &str) -> String {
            let (_, event) = self
                .app
                .store()
                .post_with_event(channel, peer, PostMsg::root(text))
                .await
                .unwrap();
            match event {
                ChannelEvent::Posted { msg_id, .. } => msg_id.unwrap(),
                other => panic!("{other:?}"),
            }
        }
    }

    /// ADR-114 D8: a phone answers a peko's questions through `post`;
    /// answers that do not fit the card, or that reply to a post, are
    /// refused.
    #[tokio::test]
    async fn a_phone_answers_a_pekos_questions() {
        let mut rig = Rig::new().await;
        let (group, peko) = rig.group().await;
        let card = peko_protocol::channel::Ask {
            for_actor: None,
            questions: vec![peko_protocol::channel::Question {
                text: "Which city?".into(),
                options: vec!["Lisbon".into(), "Porto".into()],
                multi: false,
            }],
        };
        let (_, event) = rig
            .app
            .store()
            .post_with_event(&group, &peko, PostMsg::root("Where?").with_ask(Some(card)))
            .await
            .unwrap();
        let ChannelEvent::Posted {
            msg_id: Some(card_id),
            ..
        } = event
        else {
            panic!("the card has an id");
        };
        let answer = |chosen: &str, n: u32| {
            json!({
                "channel": group.as_str(),
                "text": format!("Which city? → {chosen}"),
                "client_msg_id": format!("a-{n}"),
                "answers": { "to": card_id, "picks": [{ "chosen": [chosen] }] },
            })
        };
        let refused = rig.ask("post", answer("Madrid", 1)).await.unwrap_err();
        assert!(refused.contains("not one of the options"), "{refused}");
        let mut threaded = answer("Lisbon", 2);
        threaded["reply_to"] = json!(card_id);
        let refused = rig.ask("post", threaded).await.unwrap_err();
        assert!(refused.contains("root post"), "{refused}");

        let posted = rig.ask("post", answer("Lisbon", 3)).await.unwrap();
        let page = rig
            .ask(
                "read",
                json!({ "channel": group.as_str(), "after": card_id }),
            )
            .await
            .unwrap();
        let events = page["events"].as_array().unwrap();
        assert_eq!(events.len(), 1, "{events:?}");
        assert_eq!(events[0]["msg_id"], posted["msg_id"]);
        assert_eq!(events[0]["answers"]["picks"][0]["chosen"][0], "Lisbon");
    }

    /// ADR-126 D8: the phone reacts as the person; `read` gives each post
    /// its reactions and leaves reaction posts out; a reaction is not
    /// unread.
    #[tokio::test]
    async fn a_phone_reacts_and_reads_reactions_on_posts() {
        let mut rig = Rig::new().await;
        let (group, peko) = rig.group().await;
        let first = rig.peer_posts(&group, &peko, "Shall we book Lisbon?").await;
        let reacted = rig
            .ask(
                "react",
                json!({ "channel": group.as_str(), "to": first, "emoji": "👍" }),
            )
            .await
            .unwrap();
        assert_eq!(reacted["reactions"][0]["emoji"], "👍");
        let refused = rig
            .ask(
                "react",
                json!({ "channel": group.as_str(), "to": first, "emoji": "yes" }),
            )
            .await
            .unwrap_err();
        assert!(refused.starts_with("[bad_request]"), "{refused}");

        let page = rig
            .ask("read", json!({ "channel": group.as_str() }))
            .await
            .unwrap();
        let events = page["events"].as_array().unwrap();
        assert_eq!(events.len(), 1, "the reaction is not an event: {page}");
        assert_eq!(events[0]["reactions"][0]["emoji"], "👍");

        rig.ask(
            "react",
            json!({ "channel": group.as_str(), "to": first, "emoji": "👍", "remove": true }),
        )
        .await
        .unwrap();
        let page = rig
            .ask("read", json!({ "channel": group.as_str() }))
            .await
            .unwrap();
        assert!(page["events"][0].get("reactions").is_none(), "{page}");
    }

    /// ADR-155: a phone reads and writes the notes on a message, sees and
    /// ends sitting in, and is told when they change. None of it is in the
    /// conversation.
    #[tokio::test]
    async fn a_phone_reads_and_writes_what_is_kept_beside_a_chat() {
        let mut rig = Rig::new().await;
        let (group, peko) = rig.group().await;
        let first = rig.peer_posts(&group, &peko, "Shall we book Lisbon?").await;
        let second = rig.peer_posts(&group, &peko, "Or Porto?").await;
        rig.ask("watch", json!({})).await.unwrap();
        tokio::time::sleep(POLL * 3).await;
        rig.sent();

        let made = rig
            .ask(
                "note",
                json!({ "channel": group.as_str(), "on": first, "text": "Ask Bea first" }),
            )
            .await
            .unwrap();
        let id = made["note"]["id"].as_str().unwrap().to_string();
        let runtime = rig.runtime.clone();
        let told = rig.sent_within(POLL * 3).await.iter().any(|m| match m {
            TunnelMessage::TunnelDeviceEvent { signature, .. } => {
                let event: DeviceEventPayload = TestDevice::read(&runtime, signature).unwrap();
                event.event == json!({ "kind": "notes", "channel": group.as_str() })
            }
            _ => false,
        });
        assert!(told, "a watching phone is told, without the note's words");

        let all = rig
            .ask("notes", json!({ "channel": group.as_str() }))
            .await
            .unwrap();
        assert_eq!(all["notes"][0]["text"], "Ask Bea first");
        assert_eq!(all["notes"][0]["on"], first.as_str());
        assert_eq!(all["sit_in"]["on"], "off");
        let other = rig
            .ask(
                "notes",
                json!({ "channel": group.as_str(), "on": [second.as_str()] }),
            )
            .await
            .unwrap();
        assert_eq!(other["notes"], json!([]));

        // A note is no post.
        let page = rig
            .ask("read", json!({ "channel": group.as_str() }))
            .await
            .unwrap();
        assert_eq!(page["events"].as_array().unwrap().len(), 2);
        rig.ask("note", json!({ "channel": group.as_str(), "remove": id }))
            .await
            .unwrap();
        let all = rig
            .ask("notes", json!({ "channel": group.as_str() }))
            .await
            .unwrap();
        assert_eq!(all["notes"], json!([]));

        // A peko that is not the person's cannot sit in, and is not one to
        // point at a chat; neither posts anything.
        let refused = rig
            .ask(
                "sit_in",
                json!({ "channel": group.as_str(), "peko": "prin_mochi", "on": "others" }),
            )
            .await
            .unwrap_err();
        assert!(refused.starts_with("[not_found]"), "{refused}");
        let refused = rig
            .ask(
                "post",
                json!({
                    "channel": group.as_str(), "text": "what is this?", "client_msg_id": "a1",
                    "about": { "channel_id": group.as_str(), "msg_id": first },
                }),
            )
            .await
            .unwrap_err();
        assert!(refused.contains("only your own peko"), "{refused}");

        // Sitting in shows in the list, and the phone can end it.
        rig.app
            .store()
            .set_sit_in(
                &group,
                Some(peko_channel::SitIn {
                    principal: "prin_ada".into(),
                    on: Default::default(),
                    brief: String::new(),
                    session: None,
                    cursor: 0,
                    since: "2026-12-30T00:00:00Z".into(),
                }),
            )
            .await
            .unwrap();
        let sits = |listed: &Value| listed["conversations"][0]["sit_in"].clone();
        let listed = rig.ask("conversations", json!({})).await.unwrap();
        assert_eq!(sits(&listed), "others");
        let ended = rig
            .ask("sit_in", json!({ "channel": group.as_str(), "on": "off" }))
            .await
            .unwrap();
        assert_eq!(ended["sit_in"]["on"], "off");
        let listed = rig.ask("conversations", json!({})).await.unwrap();
        assert_eq!(sits(&listed), Value::Null);
    }

    /// A phone reads an edited post with its newest text and when that
    /// was, is told of the edit live, and counts nothing new.
    #[tokio::test]
    async fn a_phone_reads_and_is_told_of_edits() {
        let mut rig = Rig::new().await;
        let (group, peko) = rig.group().await;
        let first = rig.peer_posts(&group, &peko, "Looking into it.").await;
        rig.ask("watch", json!({})).await.unwrap();
        rig.app
            .store()
            .post(&group, &peko, PostMsg::edit(&first, "Fixed."))
            .await
            .unwrap();
        let page = rig
            .ask("read", json!({ "channel": group.as_str() }))
            .await
            .unwrap();
        let events = page["events"].as_array().unwrap();
        assert_eq!(events.len(), 1, "the edit is not an event: {page}");
        assert_eq!(events[0]["text"], "Fixed.");
        assert!(events[0]["edited_at"].is_string(), "{page}");
        let listed = rig.ask("conversations", json!({})).await.unwrap();
        let row = &listed["conversations"][0];
        assert_eq!(row["unread"], 1, "{row}");
        assert_eq!(row["last"]["text"], "Fixed.");

        let sent = rig.sent_within(Duration::from_millis(400)).await;
        let live: Vec<Value> = sent
            .iter()
            .filter_map(|m| match m {
                TunnelMessage::TunnelDeviceEvent { signature, .. } => {
                    Some(TestDevice::read::<DeviceEventPayload>(&rig.runtime, signature).unwrap())
                }
                _ => None,
            })
            .map(|e| e.event)
            .filter(|e| e["kind"] == "edited" || e["kind"] == "event")
            .collect();
        assert_eq!(live.len(), 1, "{live:?}");
        assert_eq!(live[0]["to"], first.as_str());
        assert_eq!(live[0]["text"], "Fixed.");
        assert_eq!(live[0]["edited_at"], events[0]["edited_at"]);
    }

    /// A removed peko answers nobody, so its chat leaves the phone's list,
    /// whether or not PekoHub knew it. It is back if the peko is.
    #[tokio::test]
    async fn a_removed_pekos_chat_leaves_the_phones_list() {
        let mut rig = Rig::new().await;
        for hub in [None, Some("hub-gone")] {
            let id = peko_subject::PrincipalId::generate();
            let peko = ActorRef::from(&id);
            let key = format!("did:key:{}", id.0);
            rig.app
                .store()
                .register_actor(
                    &peko,
                    hub,
                    Some(&key),
                    Some(&key),
                    Some("gone"),
                    peko_channel::Registration::Private,
                )
                .await
                .unwrap();
            let dm = rig
                .app
                .store()
                .ensure_dm(&id, &me(), "/gone")
                .await
                .unwrap();
            let listed = |answer: Value| {
                answer["conversations"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|row| row["channel"] == dm.as_str())
            };
            assert!(listed(rig.ask("conversations", json!({})).await.unwrap()));
            rig.app.store().unhost_principal(&id).await.unwrap();
            assert!(!listed(rig.ask("conversations", json!({})).await.unwrap()));
            rig.app
                .store()
                .register_actor(
                    &peko,
                    hub,
                    Some(&key),
                    Some(&key),
                    Some("gone"),
                    peko_channel::Registration::Private,
                )
                .await
                .unwrap();
            assert!(listed(rig.ask("conversations", json!({})).await.unwrap()));
        }
    }

    /// ADR-108 D12: a post the phone reads, or is told of live, names its
    /// author as this computer calls them.
    #[tokio::test]
    async fn a_phone_gets_each_posts_author_by_name() {
        let mut rig = Rig::new().await;
        let (group, peko) = rig.group().await;
        rig.app
            .store()
            .register_actor(
                &peko,
                None,
                None,
                None,
                Some("mochi"),
                peko_channel::Registration::LocalOnly,
            )
            .await
            .unwrap();
        rig.ask("watch", json!({})).await.unwrap();
        rig.peer_posts(&group, &peko, "Where shall we go?").await;
        let page = rig
            .ask("read", json!({ "channel": group.as_str() }))
            .await
            .unwrap();
        assert_eq!(page["events"][0]["author_name"], "mochi", "{page}");

        let sent = rig.sent_within(Duration::from_millis(400)).await;
        let live: Vec<DeviceEventPayload> = sent
            .iter()
            .filter_map(|m| match m {
                TunnelMessage::TunnelDeviceEvent { signature, .. } => {
                    Some(TestDevice::read(&rig.runtime, signature).unwrap())
                }
                _ => None,
            })
            .collect();
        let live: Vec<&DeviceEventPayload> =
            live.iter().filter(|e| e.event["kind"] == "event").collect();
        assert_eq!(live[0].event["event"]["author_name"], "mochi");
    }

    #[tokio::test]
    async fn a_paired_phone_reads_posts_and_marks_read_as_the_person() {
        let mut rig = Rig::new().await;
        let (group, peko) = rig.group().await;
        let first = rig.peer_posts(&group, &peko, "Where shall we go?").await;

        let listed = rig.ask("conversations", json!({})).await.unwrap();
        let row = &listed["conversations"][0];
        assert_eq!(row["channel"], group.as_str());
        assert_eq!(
            (row["kind"].as_str(), row["name"].as_str()),
            (Some("group"), Some("trip"))
        );
        assert_eq!(
            (row["unread"].as_u64(), row["working"].as_bool()),
            (Some(1), Some(false))
        );
        assert_eq!(row["last"]["text"], "Where shall we go?");

        let page = rig
            .ask("read", json!({ "channel": group.as_str(), "limit": 500 }))
            .await
            .unwrap();
        assert_eq!(page["events"].as_array().unwrap().len(), 1);
        assert_eq!(page["events"][0]["msg_id"], first.as_str());

        // A post, and the same post sent again after a lost answer.
        let post = json!({ "channel": group.as_str(), "text": "Lisbon", "client_msg_id": "c-1",
            "time_zone": "Europe/Lisbon" });
        let posted = rig.ask("post", post.clone()).await.unwrap();
        assert_eq!(posted["repeated"], false);
        let again = rig.ask("post", post).await.unwrap();
        assert_eq!(
            (again["repeated"].as_bool(), &again["msg_id"]),
            (Some(true), &posted["msg_id"])
        );
        let page = rig
            .ask("read", json!({ "channel": group.as_str(), "after": first }))
            .await
            .unwrap();
        let events = page["events"].as_array().unwrap();
        assert_eq!(events.len(), 1, "posted once");
        // The time zone is kept here for the owner's own turns, and is not
        // in the post, which goes to everyone in the group.
        let kept = rig.app.path_resolver.runtime_dir().join("owner_place.json");
        let kept = std::fs::read_to_string(kept).unwrap();
        assert!(kept.contains("Europe/Lisbon"), "{kept}");
        assert!(!page.to_string().contains("Europe/Lisbon"), "{page}");
        let me = rig.app.store().actor_info(&me()).await;
        assert_eq!(events[0]["author"].as_str(), Some(me.address.as_str()));

        // Writing reads.
        let read = rig.app.store().person_read(&group).await.unwrap();
        assert_eq!(
            (read.unread, read.mark.as_deref()),
            (0, posted["msg_id"].as_str())
        );
        let second = rig.peer_posts(&group, &peko, "Booked.").await;
        let moved = rig
            .ask(
                "mark_read",
                json!({ "channel": group.as_str(), "msg_id": second }),
            )
            .await
            .unwrap();
        assert_eq!(moved["moved"], true);
        // Not a post's id: refused, and nothing is kept for later.
        let refused = rig
            .ask(
                "mark_read",
                json!({ "channel": group.as_str(), "msg_id": "" }),
            )
            .await
            .unwrap_err();
        assert!(refused.starts_with("[bad_request]"), "{refused}");
        let marks: Vec<_> = rig
            .sent()
            .into_iter()
            .filter_map(|m| match m {
                TunnelMessage::TunnelReadMark {
                    source_principal_did,
                    channel_id,
                    msg_id,
                    ..
                } => Some((source_principal_did, channel_id, msg_id)),
                _ => None,
            })
            .collect();
        // Both marks, the post's and the asked one, went to the person's
        // other computers.
        let mark = |msg_id: String| {
            (
                format!("user:hub:{ACCOUNT}"),
                group.as_str().to_string(),
                msg_id,
            )
        };
        let posted = posted["msg_id"].as_str().unwrap().to_string();
        assert_eq!(marks, vec![mark(posted), mark(second)]);

        let board = rig
            .ask("board", json!({ "channel": group.as_str() }))
            .await
            .unwrap();
        assert!(board["items"].as_array().unwrap().is_empty());
    }

    /// A phone starts a poll in a group and votes in it (ADR-108 D19).
    #[tokio::test]
    async fn a_phone_uses_an_app_in_a_group() {
        let mut rig = Rig::new().await;
        let (group, peko) = rig.group().await;
        let page = tempfile::tempdir().unwrap();
        let page = page.path().join("poll.html");
        let html = r#"<script id="peko-app">{"title": "Dinner", "lists": {"vote": {"per_person": 1}}}</script>"#;
        std::fs::write(&page, html).unwrap();
        let files_dir = rig.app.store().files_dir(&group).await.unwrap();
        let (digest, size) =
            crate::principal::attachments::store_file(&files_dir, &page, "poll.html")
                .await
                .unwrap();
        let file = peko_protocol::channel::Attachment {
            name: "poll.html".into(),
            path: String::new(),
            mime: "text/html".into(),
            size,
            sha256: Some(digest.clone()),
        };
        let post = PostMsg::root("Dinner?").with_attachments(vec![file]);
        let (_, event) = rig
            .app
            .store()
            .post_with_event(&group, &peko, post)
            .await
            .unwrap();
        let ChannelEvent::Posted { msg_id, .. } = event else {
            panic!("a post");
        };
        let ask = |action: Value| json!({ "channel": group.as_str(), "msg_id": msg_id, "file": digest, "action": action });
        let vote = json!({ "do": "add", "list": "vote", "value": "thai" });
        let early = rig.ask("page_app", ask(vote.clone())).await.unwrap_err();
        assert!(early.contains("not been started"), "{early}");
        let started = rig
            .ask("page_app", ask(json!({ "do": "start" })))
            .await
            .unwrap();
        assert_eq!(started["yours"], true);
        let voted = rig.ask("page_app", ask(vote)).await.unwrap();
        assert_eq!(voted["lists"]["vote"][0]["value"], "thai");
        assert_eq!(voted["lists"]["vote"][0]["mine"], true);
        let odd = rig
            .ask("page_app", ask(json!({ "do": "run" })))
            .await
            .unwrap_err();
        assert!(odd.starts_with("[bad_request]"), "{odd}");
    }

    /// Two tries at one post arrive together when a dead signal comes back.
    #[tokio::test]
    async fn two_tries_at_once_post_once() {
        let mut rig = Rig::new().await;
        let (group, _) = rig.group().await;
        let post = json!({ "channel": group.as_str(), "text": "Porto", "client_msg_id": "c-2" });
        let (one, two) = tokio::join!(
            rig.app.device_verb_for_test("post", post.clone()),
            rig.app.device_verb_for_test("post", post)
        );
        let (one, two) = (one.unwrap(), two.unwrap());
        assert_eq!(one["msg_id"], two["msg_id"]);
        assert_ne!(one["repeated"], two["repeated"]);
        let page = rig
            .ask("read", json!({ "channel": group.as_str() }))
            .await
            .unwrap();
        assert_eq!(page["events"].as_array().unwrap().len(), 1);
    }

    /// A post without words is told by what it carries, in the list and
    /// in the notification.
    #[tokio::test]
    async fn a_photo_without_words_is_told_as_one() {
        let mut rig = Rig::new().await;
        let (dm, mochi) = rig.dm().await;
        rig.ask("watch", json!({})).await.unwrap();
        let file = |name: &str, mime: &str| peko_protocol::channel::Attachment {
            name: name.into(),
            path: String::new(),
            mime: mime.into(),
            size: 3,
            sha256: Some("ab".repeat(32)),
        };
        let mut post = PostMsg::root("");
        post.attachments = vec![file("cat.jpg", "image/jpeg")];
        rig.app
            .store()
            .post_with_event(&dm, &mochi, post)
            .await
            .unwrap();
        let sent = rig
            .sent_within(NOTIFY_HOLD + Duration::from_millis(500))
            .await;
        let sealed = sent
            .iter()
            .find_map(|m| match m {
                TunnelMessage::TunnelDeviceNotify {
                    sealed: Some(sealed),
                    clear: false,
                    ..
                } => Some(sealed.clone()),
                _ => None,
            })
            .expect("the photo is notified");
        let opened = rig.phone.open_notification(&rig.runtime, &sealed).unwrap();
        assert_eq!(opened.body, "Photo");

        let listed = rig.ask("conversations", json!({})).await.unwrap();
        let last = &listed["conversations"][0]["last"];
        assert_eq!(last["text"], "");
        assert_eq!(
            last["files"],
            json!([{ "name": "cat.jpg", "mime": "image/jpeg" }])
        );

        let (cat, doc) = (
            file("cat.jpg", "image/jpeg"),
            file("a.pdf", "application/pdf"),
        );
        let told = |text: &str, files: &[peko_protocol::channel::Attachment]| {
            said(text.to_string(), files)
        };
        assert_eq!(told("Look!", std::slice::from_ref(&cat)), "Look!");
        assert_eq!(told(" ", std::slice::from_ref(&doc)), "a.pdf");
        assert_eq!(told("", &[cat.clone(), cat.clone()]), "2 photos");
        assert_eq!(told("", &[cat, doc]), "2 files");
        assert_eq!(told("", &[]), "");
    }

    /// ADR-108 D8: a phone sends a file in pieces, names it on a post,
    /// and reads it back in pieces; a file is reached only through a post
    /// in one of the person's conversations.
    /// A phone whose signal was gone sends a piece again; the first try,
    /// held up on the way, arrives in the same moment.
    #[tokio::test]
    async fn a_piece_that_arrives_twice_at_once_is_kept_once() {
        use base64::Engine as _;
        let mut rig = Rig::new().await;
        let piece = base64::engine::general_purpose::STANDARD.encode(vec![7u8; 1000]);
        let tries: Vec<_> = (0..8)
            .map(|_| {
                rig.phone.request(
                    &rig.runtime,
                    "upload",
                    json!({ "id": "upload-0001", "offset": 0, "data": piece }),
                )
            })
            .collect();
        futures::future::join_all(tries.into_iter().map(|(request_id, signature)| {
            rig.app
                .on_device_message(TunnelMessage::TunnelDeviceRequest {
                    request_id,
                    device_id: rig.phone.device_id.clone(),
                    runtime_id: rig.runtime.clone(),
                    signature,
                })
        }))
        .await;
        rig.sent_within(Duration::from_millis(200)).await;
        let next = rig
            .ask(
                "upload",
                json!({ "id": "upload-0001", "offset": 1000, "data": "AA==" }),
            )
            .await
            .unwrap();
        assert_eq!(next["received"], 1001);
    }

    #[tokio::test]
    async fn a_phone_sends_a_file_and_reads_it_back() {
        use base64::Engine as _;
        let b64 = base64::engine::general_purpose::STANDARD;
        let mut rig = Rig::new().await;
        let (group, _peko) = rig.group().await;
        let bytes: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();

        // Pieces arrive in order; a repeated piece changes nothing.
        let mut sent = 0usize;
        for piece in bytes.chunks(UPLOAD_CHUNK_BYTES) {
            let answer = rig
                .ask(
                    "upload",
                    json!({ "id": "upload-0001", "offset": sent, "data": b64.encode(piece) }),
                )
                .await
                .unwrap();
            sent += piece.len();
            assert_eq!(answer["received"], sent);
        }
        let again = rig
            .ask(
                "upload",
                json!({ "id": "upload-0001", "offset": 0, "data": b64.encode(&bytes[..10]) }),
            )
            .await
            .unwrap();
        assert_eq!(again["received"], bytes.len());
        let gap = rig
            .ask(
                "upload",
                json!({ "id": "upload-0001", "offset": bytes.len() + 5, "data": b64.encode(b"x") }),
            )
            .await
            .unwrap_err();
        assert!(gap.starts_with("[out_of_order]"), "{gap}");
        let big = rig
            .ask(
                "upload",
                json!({ "id": "upload-0002", "offset": 0, "data": b64.encode(vec![0u8; UPLOAD_CHUNK_BYTES + 1]) }),
            )
            .await
            .unwrap_err();
        assert!(big.starts_with("[bad_request]"), "{big}");
        let odd = rig
            .ask(
                "upload",
                json!({ "id": "../../etc", "offset": 0, "data": b64.encode(b"x") }),
            )
            .await
            .unwrap_err();
        assert!(odd.starts_with("[bad_request]"), "{odd}");

        // A post names what was sent; a file that was not sent is refused
        // and nothing is posted.
        let missing = rig
            .ask(
                "post",
                json!({ "channel": group.as_str(), "text": "", "client_msg_id": "c0",
                        "attachments": [{ "upload": "upload-9999", "name": "a.png" }] }),
            )
            .await
            .unwrap_err();
        assert!(missing.starts_with("[not_found]"), "{missing}");
        let posted = rig
            .ask(
                "post",
                json!({ "channel": group.as_str(), "text": "", "client_msg_id": "c1",
                        "attachments": [{ "upload": "upload-0001", "name": "../my photo.png" }] }),
            )
            .await
            .unwrap();
        let msg_id = posted["msg_id"].as_str().unwrap().to_string();
        let uploads = rig
            .app
            .devices
            .gate
            .uploads_dir()
            .join(&rig.phone.device_id);
        assert!(
            std::fs::read_dir(&uploads).unwrap().next().is_none(),
            "what the phone sent is not kept once posted"
        );

        let page = rig
            .ask("read", json!({ "channel": group.as_str() }))
            .await
            .unwrap();
        let event = page["events"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["msg_id"] == msg_id.as_str())
            .unwrap();
        let file = &event["attachments"][0];
        assert_eq!(
            (file["name"].as_str(), file["size"].as_u64()),
            (Some("my_photo.png"), Some(bytes.len() as u64))
        );

        // Read back in pieces.
        let mut got = Vec::new();
        loop {
            let piece = rig
                .ask(
                    "file",
                    json!({ "channel": group.as_str(), "msg_id": msg_id, "index": 0, "offset": got.len() }),
                )
                .await
                .unwrap();
            assert_eq!(piece["size"], bytes.len());
            got.extend(b64.decode(piece["data"].as_str().unwrap()).unwrap());
            if piece["done"] == true {
                break;
            }
        }
        assert_eq!(got, bytes);
        assert!(
            got.len() > FILE_CHUNK_BYTES,
            "the file took more than one piece"
        );

        for (args, tag) in [
            (
                json!({ "channel": group.as_str(), "msg_id": msg_id, "index": 1 }),
                "[not_found]",
            ),
            (
                json!({ "channel": group.as_str(), "msg_id": "msg_none", "index": 0 }),
                "[not_found]",
            ),
            (
                json!({ "channel": group.as_str(), "msg_id": msg_id, "index": 0, "offset": bytes.len() + 1 }),
                "[bad_request]",
            ),
        ] {
            let refused = rig.ask("file", args).await.unwrap_err();
            assert!(refused.starts_with(tag), "{refused}");
        }

        // A conversation the person is not in has no files for the phone.
        let peko = PrincipalId("prin_mochi".into());
        let private = rig
            .app
            .store()
            .create(&peko, CreateOpts::runtime("not yours"))
            .await
            .unwrap();
        let refused = rig
            .ask(
                "file",
                json!({ "channel": private.as_str(), "msg_id": msg_id, "index": 0 }),
            )
            .await
            .unwrap_err();
        assert!(refused.starts_with("[not_found]"), "{refused}");
    }

    /// The list is the whole of what a phone may ask, a conversation the
    /// person is not in does not exist for it, and a request is carried
    /// out once.
    #[tokio::test]
    async fn a_phone_asks_only_what_the_list_names() {
        let mut rig = Rig::new().await;
        for verb in [
            "principal_remove",
            "channel_create",
            "credential_set",
            "bash",
        ] {
            let refused = rig.ask(verb, json!({ "name": "mochi" })).await.unwrap_err();
            assert!(refused.starts_with("[unknown_verb]"), "{verb}: {refused}");
        }

        let peko = PrincipalId("prin_mochi".into());
        let private = rig
            .app
            .store()
            .create(&peko, CreateOpts::runtime("not yours"))
            .await
            .unwrap();
        for (verb, args) in [
            ("read", json!({ "channel": private.as_str() })),
            (
                "post",
                json!({ "channel": private.as_str(), "text": "hi", "client_msg_id": "x" }),
            ),
            ("stop", json!({ "channel": private.as_str() })),
            ("board", json!({ "channel": private.as_str() })),
            (
                "page_app",
                json!({ "channel": private.as_str(), "msg_id": "m", "file": "f", "action": { "do": "read" } }),
            ),
        ] {
            let refused = rig.ask(verb, args).await.unwrap_err();
            assert!(refused.starts_with("[not_found]"), "{verb}: {refused}");
        }
        assert!(
            rig.ask("conversations", json!({})).await.unwrap()["conversations"]
                .as_array()
                .unwrap()
                .is_empty()
        );

        // A browser is reached only with the viewer's verbs, and only a
        // peko's the person owns here (ADR-119 D6).
        let refused = rig
            .ask("browser", json!({ "peko": "mochi", "do": "stop" }))
            .await
            .unwrap_err();
        assert!(refused.starts_with("[bad_request]"), "{refused}");
        let refused = rig
            .ask("browser", json!({ "peko": "mochi", "do": "state" }))
            .await
            .unwrap_err();
        assert!(refused.starts_with("[forbidden]"), "{refused}");
        assert!(rig.ask("browsers", json!({})).await.unwrap()["browsers"]
            .as_array()
            .unwrap()
            .is_empty());

        // The same signed request, relayed twice.
        let (request_id, signature) = rig.phone.request(&rig.runtime, "conversations", json!({}));
        let mut answers = Vec::new();
        for _ in 0..2 {
            rig.app
                .on_device_message(TunnelMessage::TunnelDeviceRequest {
                    request_id: request_id.clone(),
                    device_id: rig.phone.device_id.clone(),
                    runtime_id: rig.runtime.clone(),
                    signature: signature.clone(),
                })
                .await;
            for message in rig.sent_within(Duration::from_millis(50)).await {
                if let TunnelMessage::TunnelDeviceResponse { signature, .. } = message {
                    let answer: DeviceResponsePayload =
                        TestDevice::read(&rig.runtime, &signature).unwrap();
                    answers.push(answer.error);
                }
            }
        }
        assert!(answers[0].is_none());
        assert!(answers[1].as_deref().unwrap().starts_with("[replayed]"));

        // An approval decision names a peko the person owns.
        let refused = rig
            .ask(
                "approval_decide",
                json!({ "peko": "nobody", "id": "apr_1", "approve": true }),
            )
            .await
            .unwrap_err();
        assert!(refused.starts_with("[forbidden]"), "{refused}");
        assert!(rig.ask("approvals", json!({})).await.unwrap()["approvals"]
            .as_array()
            .unwrap()
            .is_empty());
    }

    /// ADR-108 D14: a phone sees who asks to message the person, answers
    /// them, and opens a chat with a person by account, each as the
    /// desktop does; a chat the other person has not accepted says so.
    #[tokio::test]
    async fn a_phone_answers_message_requests_and_opens_a_chat_with_a_person() {
        const NOAH: &str = "7a1d0c7e-52c4-4c58-9d0b-3f0a6c1e2b11";
        const IVY: &str = "c2b5e1f0-8a44-4b1e-a9a7-5d1f6e7a8b22";
        const KAI: &str = "e3f4a5b6-1c2d-4e3f-8a9b-0c1d2e3f4a5b";
        let mut rig = Rig::new().await;
        let asks = |account: &str, name: Option<&str>| {
            let from = format!("user:hub:{account}");
            peko_channel::DmRequest {
                channel: crate::tunnel::person_dm_channel_id(&from, &format!("user:hub:{ACCOUNT}")),
                from,
                name: name.map(str::to_string),
                source_runtime: "did:key:z6MkOtherComputer".into(),
                account: ACCOUNT.into(),
                received_at: chrono::Utc::now(),
            }
        };

        // What is missing or not one of the answers is refused.
        for (verb, args) in [
            ("request_answer", json!({})),
            ("request_answer", json!({ "channel": "dm_x" })),
            ("open_dm", json!({})),
            ("open_dm", json!({ "account": "noah" })),
            ("open_dm", json!({ "account": "" })),
        ] {
            let refused = rig.ask(verb, args.clone()).await.unwrap_err();
            assert!(
                refused.starts_with("[bad_request]") || refused.starts_with("[not_found]"),
                "{verb} {args}: {refused}"
            );
        }
        assert!(rig.ask("requests", json!({})).await.unwrap()["requests"]
            .as_array()
            .unwrap()
            .is_empty());

        let noah = asks(NOAH, Some("Noah"));
        rig.app.store().save_dm_request(&noah).await.unwrap();
        let listed = rig.ask("requests", json!({})).await.unwrap();
        let rows = listed["requests"].as_array().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["channel"], noah.channel.as_str());
        assert_eq!(rows[0]["from"], format!("user:hub:{NOAH}"));
        assert_eq!(rows[0]["account"], NOAH);
        assert_eq!(rows[0]["name"], "Noah");
        assert!(rows[0]["received_at"].is_string());
        assert!(rows[0].get("source_runtime").is_none());

        let refused = rig
            .ask(
                "request_answer",
                json!({ "channel": noah.channel.as_str(), "answer": "maybe" }),
            )
            .await
            .unwrap_err();
        assert!(refused.starts_with("[bad_request]"), "{refused}");
        assert_eq!(
            rig.ask("requests", json!({})).await.unwrap()["requests"]
                .as_array()
                .unwrap()
                .len(),
            1,
            "a refused answer leaves the request waiting"
        );

        // Accepting opens the chat; the asker's computer is known, so it
        // is not waiting.
        let accepted = rig
            .ask(
                "request_answer",
                json!({ "channel": noah.channel.as_str(), "answer": "accept" }),
            )
            .await
            .unwrap();
        assert_eq!(accepted["answer"], "accept");
        assert_eq!(accepted["channel"], noah.channel.as_str());
        assert_eq!(accepted["peer"], format!("user:hub:{NOAH}"));
        // Answered once: nothing waits under that id any more.
        rig.ask(
            "request_answer",
            json!({ "channel": noah.channel.as_str(), "answer": "accept" }),
        )
        .await
        .unwrap_err();

        // Declining and blocking open nothing.
        let ivy = asks(IVY, None);
        rig.app.store().save_dm_request(&ivy).await.unwrap();
        let declined = rig
            .ask(
                "request_answer",
                json!({ "channel": ivy.channel.as_str(), "answer": "decline" }),
            )
            .await
            .unwrap();
        assert_eq!(declined, json!({ "answer": "decline" }));
        rig.app.store().save_dm_request(&ivy).await.unwrap();
        let blocked = rig
            .ask(
                "request_answer",
                json!({ "channel": ivy.channel.as_str(), "answer": "block" }),
            )
            .await
            .unwrap();
        assert_eq!(blocked, json!({ "answer": "block" }));
        assert!(rig.ask("requests", json!({})).await.unwrap()["requests"]
            .as_array()
            .unwrap()
            .is_empty());
        // The checks the computer makes for the desktop hold for a phone.
        rig.ask("open_dm", json!({ "account": IVY }))
            .await
            .expect_err("a blocked person is not messaged");
        rig.ask("open_dm", json!({ "account": ACCOUNT }))
            .await
            .expect_err("nor is the person's own account");

        // A peko is named by `@owner/name` or its PekoHub ID.
        for peko in ["", "nori", "@kai"] {
            rig.ask("open_dm", json!({ "peko": peko }))
                .await
                .expect_err("that names no peko");
        }

        // ADR-150 D8: a group the phone creates is the person's own, on
        // their computer, with no peko in it.
        for args in [
            json!({}),
            json!({ "name": "  " }),
            json!({ "name": "x".repeat(129) }),
        ] {
            let refused = rig.ask("group_create", args).await.unwrap_err();
            assert!(refused.starts_with("[bad_request]"), "{refused}");
        }
        let made = rig
            .ask("group_create", json!({ "name": " weekend plans " }))
            .await
            .unwrap();
        assert_eq!(made["name"], "weekend plans");
        let made_channel = made["channel"].as_str().unwrap().to_string();
        let listed = rig.ask("conversations", json!({})).await.unwrap();
        assert!(
            listed["conversations"]
                .as_array()
                .unwrap()
                .iter()
                .any(|r| r["channel"] == made_channel.as_str() && r["kind"] == "group"),
            "{listed}"
        );

        // A chat the phone starts waits until the other person accepts.
        let opened = rig
            .ask("open_dm", json!({ "account": KAI, "name": "Kai" }))
            .await
            .unwrap();
        assert_eq!(opened["peer"], format!("user:hub:{KAI}"));
        assert_eq!(opened["created"], true);
        let again = rig.ask("open_dm", json!({ "account": KAI })).await.unwrap();
        assert_eq!(again["channel"], opened["channel"]);
        assert_eq!(again["created"], false);

        let listed = rig.ask("conversations", json!({})).await.unwrap();
        let rows = listed["conversations"].as_array().unwrap();
        let row = |channel: &Value| rows.iter().find(|r| r["channel"] == *channel).unwrap();
        assert_eq!(row(&opened["channel"])["waiting"], true);
        assert_eq!(row(&accepted["channel"])["waiting"], false);
        assert!(row(&accepted["channel"]).get("blocked").is_none());
        // One with someone they blocked says so.
        rig.ask("person_block", json!({ "account": NOAH, "blocked": true }))
            .await
            .unwrap();
        let listed = rig.ask("conversations", json!({})).await.unwrap();
        let noahs = listed["conversations"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["channel"] == accepted["channel"])
            .unwrap();
        assert_eq!(noahs["blocked"], true);
        // Only a chat with a person says whether it waits.
        let (group, _) = rig.group().await;
        let listed = rig.ask("conversations", json!({})).await.unwrap();
        let in_group = listed["conversations"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["channel"] == group.as_str())
            .unwrap();
        assert!(in_group.get("waiting").is_none());
    }

    /// A peko hosted on the rig's computer that the person owns.
    async fn hosted_peko(rig: &Rig, name: &str) -> Arc<crate::principal::Principal> {
        use crate::principal::config::{
            PrincipalConfig, PrincipalGovernanceConfig, PrincipalIdentityConfig,
            PrincipalIntentConfig, PrincipalRoutingConfig,
        };
        let roles = rig.app.data_dir.join(format!("pekos/{name}/roles"));
        tokio::fs::create_dir_all(&roles).await.unwrap();
        tokio::fs::write(
            roles.join("primary.md"),
            "---\ndescription: \"Test\"\n---\n\nYou are a peko.\n",
        )
        .await
        .unwrap();
        rig.app
            .principal_manager()
            .create(PrincipalConfig {
                actor_key: None,
                name: name.into(),
                id: None,
                did: None,
                owner: me(),
                identity: PrincipalIdentityConfig {
                    display_name: Some("Mochi".into()),
                    description: Some("Plans trips".into()),
                    avatar: Some("garden:fern".into()),
                },
                intent: PrincipalIntentConfig::default(),
                governance: PrincipalGovernanceConfig::default(),
                routing: PrincipalRoutingConfig::default(),
                exposure: peko_auth::Exposure::LocalOnly,
                status: None,
                boot_state: None,
                permissions: Vec::new(),
                preferred_model_id: None,
                quota: None,
                bootstrap: None,
            })
            .await
            .unwrap()
    }

    /// ADR-108 D16: a phone reads a group's members with who owns and
    /// manages it as the person through the
    /// signed request every verb arrives in; what the person may not do
    /// on the computer is refused. (Renaming and handing over a group
    /// with a signed roster: `a_phone_manages_a_chain_backed_group`.)
    #[tokio::test(flavor = "multi_thread")]
    async fn a_phone_manages_a_group_as_the_person() {
        let mut rig = Rig::new().await;
        let mochi = ActorRef::from(&hosted_peko(&rig, "mochi").await.id).canonical_address();

        // A conversation the person is not in does not exist for a phone.
        let private = rig
            .app
            .store()
            .create(
                &PrincipalId("prin_other".into()),
                CreateOpts::runtime("not yours"),
            )
            .await
            .unwrap();
        for (verb, args) in [
            ("group_info", json!({ "channel": private.as_str() })),
            (
                "group_transfer",
                json!({ "channel": private.as_str(), "to": mochi }),
            ),
            (
                "group_rename",
                json!({ "channel": private.as_str(), "name": "mine now" }),
            ),
        ] {
            let refused = rig.ask(verb, args).await.unwrap_err();
            assert!(refused.starts_with("[not_found]"), "{verb}: {refused}");
        }

        // The person's own group: they own it.
        let made = rig
            .ask("group_create", json!({ "name": "weekend" }))
            .await
            .unwrap();
        let channel = made["channel"].as_str().unwrap().to_string();
        for (verb, args) in [
            ("group_info", json!({})),
            ("group_transfer", json!({ "channel": channel })),
            ("group_rename", json!({ "channel": channel })),
            ("group_rename", json!({ "channel": channel, "name": "  " })),
            (
                "group_rename",
                json!({ "channel": channel, "name": "x".repeat(129) }),
            ),
        ] {
            let refused = rig.ask(verb, args.clone()).await.unwrap_err();
            assert!(
                refused.starts_with("[bad_request]"),
                "{verb} {args}: {refused}"
            );
        }
        let info = rig
            .ask("group_info", json!({ "channel": channel }))
            .await
            .unwrap();
        assert_eq!(info["name"], "weekend");
        let members = info["members"].as_array().unwrap();
        assert_eq!(members.len(), 1, "{info}");
        assert_eq!(members[0]["you"], true);
        assert_eq!(members[0]["kind"], "user");
        assert_eq!(members[0]["role"], "owner");
        // This computer is not signed in to PekoHub, so the group has no
        // signed roster: rename and transfer are unavailable.
        assert_eq!(
            info["can"],
            json!({
                "rename": false, "transfer": false, "invite": false,
                "link": false, "remove": true, "leave": false,
            })
        );

        assert!(rig
            .ask("group_admin", json!({"channel":channel, "member":mochi}))
            .await
            .unwrap_err()
            .contains("unknown_verb"));

        // The phone is told which of the person's pekos can join, and
        // adds one; nobody else's.
        let can_join = info["add"].as_array().unwrap();
        assert_eq!(can_join.len(), 1, "{info}");
        assert_eq!(can_join[0]["address"], mochi);
        assert_eq!(can_join[0]["avatar"], "garden:fern");
        let refused = rig
            .ask(
                "group_add",
                json!({ "channel": channel, "peko": "principal:local:prin_other" }),
            )
            .await
            .unwrap_err();
        assert!(refused.starts_with("[not_found]"), "{refused}");
        rig.ask("group_add", json!({ "channel": channel, "peko": mochi }))
            .await
            .unwrap();
        let role = |info: &Value, of: &str| {
            info["members"]
                .as_array()
                .unwrap()
                .iter()
                .find(|m| m["address"] == of)
                .unwrap_or_else(|| panic!("{of} in {info}"))["role"]
                .clone()
        };
        let info = rig
            .ask("group_info", json!({ "channel": channel }))
            .await
            .unwrap();
        assert_eq!(role(&info, &mochi), "member");
        assert_eq!(info["add"], json!([]));
        let faces: Vec<_> = info["members"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m.get("avatar").and_then(Value::as_str))
            .collect();
        assert_eq!(faces.iter().flatten().collect::<Vec<_>>(), [&"garden:fern"]);

        // The list of chats says whose faces make the group's icon: the
        // others first, then the person.
        let list = rig.ask("conversations", json!({})).await.unwrap();
        let row = list["conversations"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["channel"] == channel.as_str())
            .unwrap();
        let faces = row["faces"].as_array().unwrap();
        assert_eq!(faces.len(), 2, "{row}");
        assert_eq!(faces[0]["address"], mochi);
        assert_eq!(faces[0]["name"], "Mochi");
        assert_eq!(faces[0]["avatar"], "garden:fern");
        assert_eq!(faces[1]["address"], members[0]["address"]);

        // What makes the person's own peko answer, and nobody else's row.
        let wake = |info: &Value, of: &str| {
            info["members"]
                .as_array()
                .unwrap()
                .iter()
                .find(|m| m["address"] == of)
                .and_then(|m| m.get("wake").cloned())
        };
        assert_eq!(wake(&info, &mochi), Some(json!("mention")));
        assert_eq!(wake(&info, members[0]["address"].as_str().unwrap()), None);
        let set =
            |peko: &str, wake: &str| json!({ "channel": channel, "peko": peko, "wake": wake });
        let refused = rig
            .ask("group_wake", set("principal:local:prin_other", "off"))
            .await
            .unwrap_err();
        assert!(refused.starts_with("[not_found]"), "{refused}");
        let refused = rig
            .ask("group_wake", set(&mochi, "always"))
            .await
            .unwrap_err();
        assert!(refused.starts_with("[bad_request]"), "{refused}");
        let answered = rig.ask("group_wake", set(&mochi, "human")).await.unwrap();
        assert_eq!(answered, set(&mochi, "human"));
        let info = rig
            .ask("group_info", json!({ "channel": channel }))
            .await
            .unwrap();
        assert_eq!(wake(&info, &mochi), Some(json!("human")));

        // A rename and a hand-over are links on a signed roster; without
        // one the computer says so, and a phone is told in its words.
        let refused = rig
            .ask(
                "group_rename",
                json!({ "channel": channel, "name": "long weekend" }),
            )
            .await
            .unwrap_err();
        assert!(refused.contains("signed roster"), "{refused}");
        let refused = rig
            .ask("group_transfer", json!({ "channel": channel, "to": mochi }))
            .await
            .unwrap_err();
        assert!(refused.contains("signed roster"), "{refused}");
        let info = rig
            .ask("group_info", json!({ "channel": channel }))
            .await
            .unwrap();
        assert_eq!(info["name"], "weekend");
        assert_eq!(role(&info, &mochi), "member");

        // In someone else's peko's group the person is a plain member:
        // nothing is theirs to change, and a phone is refused as the
        // desktop is.
        let other = PrincipalId("prin_other".into());
        let group = rig
            .app
            .store()
            .create(&other, CreateOpts::runtime("trip"))
            .await
            .unwrap();
        rig.app.store().invite(&group, &other, &me()).await.unwrap();
        let info = rig
            .ask("group_info", json!({ "channel": group.as_str() }))
            .await
            .unwrap();
        assert_eq!(
            info["can"],
            json!({
                "rename": false, "transfer": false, "invite": false,
                "link": false, "remove": false, "leave": true,
            })
        );
        let you = info["members"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["you"] == true)
            .unwrap();
        assert_eq!(you["role"], "member");
        assert_eq!(info["add"], json!([]));
        let refused = rig
            .ask(
                "group_add",
                json!({ "channel": group.as_str(), "peko": mochi }),
            )
            .await
            .unwrap_err();
        assert!(refused.contains("only the group's owner"), "{refused}");
        let you = you["address"].as_str().unwrap().to_string();
        for (verb, args) in [
            (
                "group_rename",
                json!({ "channel": group.as_str(), "name": "mine now" }),
            ),
            (
                "group_transfer",
                json!({ "channel": group.as_str(), "to": you }),
            ),
        ] {
            let refused = rig.ask(verb, args).await.unwrap_err();
            assert!(!refused.starts_with("[unknown_verb]"), "{verb}: {refused}");
        }
        let after = rig
            .ask("group_info", json!({ "channel": group.as_str() }))
            .await
            .unwrap();
        assert_eq!(after, info, "nothing changed");

        // A DM has no roster to read.
        let (dm, _) = rig.dm().await;
        let refused = rig
            .ask("group_info", json!({ "channel": dm.as_str() }))
            .await
            .unwrap_err();
        assert!(refused.starts_with("[bad_request]"), "{refused}");
    }

    /// ADR-108 D16: a profile card is what this computer holds about a
    /// person or a peko, and nothing it would have to ask PekoHub for.
    #[tokio::test]
    async fn a_phone_reads_a_profile_card() {
        const NOAH: &str = "7a1d0c7e-52c4-4c58-9d0b-3f0a6c1e2b11";
        let mut rig = Rig::new().await;
        for args in [
            json!({}),
            json!({ "actor": "" }),
            json!({ "actor": "noah" }),
            json!({ "actor": "visitor:hub:abc" }),
            json!({ "actor": "public" }),
        ] {
            let refused = rig.ask("profile", args.clone()).await.unwrap_err();
            assert!(refused.starts_with("[bad_request]"), "{args}: {refused}");
        }

        // The person themself, by either address.
        for actor in [
            "user:local:local".to_string(),
            format!("user:hub:{ACCOUNT}"),
        ] {
            let card = rig.ask("profile", json!({ "actor": actor })).await.unwrap();
            assert_eq!(card["you"], true, "{card}");
            assert_eq!(card["kind"], "user");
            assert_eq!(card["hub_id"], ACCOUNT);
            assert!(card.get("mine").is_none() && card.get("owner").is_none());
        }

        // They say what they are called.
        for args in [
            json!({}),
            json!({ "name": " " }),
            json!({ "name": "a\u{202E}b" }),
        ] {
            let refused = rig.ask("name_set", args.clone()).await.unwrap_err();
            assert!(refused.starts_with("[bad_request]"), "{args}: {refused}");
        }
        // Their account's name is PekoHub's to take (`people::set_person_name`),
        // and this computer cannot reach it.
        let unsent = rig
            .ask("name_set", json!({ "name": " Kai  Mori " }))
            .await
            .unwrap_err();
        assert!(unsent.contains("PekoHub"), "{unsent}");

        // Another person: who they are here, and nothing of a peko's.
        let card = rig
            .ask("profile", json!({ "actor": format!("user:hub:{NOAH}") }))
            .await
            .unwrap();
        assert_eq!(card["address"], format!("user:hub:{NOAH}"));
        assert_eq!(card["hub_id"], NOAH);
        assert_eq!(card["kind"], "user");
        assert_eq!(card["you"], false);
        for absent in ["bio", "description", "owner", "mine", "here"] {
            assert!(card.get(absent).is_none(), "{absent}: {card}");
        }
        assert_eq!(card["blocked"], false);

        // They block that person from the card, and take it back.
        for args in [
            json!({}),
            json!({ "account": NOAH }),
            json!({ "account": "noah", "blocked": true }),
            json!({ "account": ACCOUNT, "blocked": true }),
        ] {
            let refused = rig.ask("person_block", args.clone()).await.unwrap_err();
            assert!(refused.starts_with("[bad_request]"), "{args}: {refused}");
        }
        // Someone in a community is blocked by the mark their messages carry.
        let marked = |who: &str| {
            let mark = peko_channel::person_mark(ACCOUNT, &format!("user:hub:{who}"));
            format!("mark-{mark}-noah")
        };
        let own = json!({ "account": marked(ACCOUNT), "blocked": true });
        let refused = rig.ask("person_block", own).await.unwrap_err();
        assert!(refused.contains("your own"), "{refused}");
        for blocked in [true, false] {
            let args = json!({ "account": marked(NOAH), "blocked": blocked });
            let answer = rig.ask("person_block", args.clone()).await.unwrap();
            assert_eq!(answer, args);
            let card = rig
                .ask("profile", json!({ "actor": format!("user:hub:{NOAH}") }))
                .await
                .unwrap();
            assert_eq!(card["blocked"], blocked);
        }
        for blocked in [true, false] {
            let answer = rig
                .ask(
                    "person_block",
                    json!({ "account": NOAH, "blocked": blocked }),
                )
                .await
                .unwrap();
            assert_eq!(answer, json!({ "account": NOAH, "blocked": blocked }));
            let card = rig
                .ask("profile", json!({ "actor": format!("user:hub:{NOAH}") }))
                .await
                .unwrap();
            assert_eq!(card["blocked"], blocked);
            let listed = rig.ask("blocked", json!({})).await.unwrap();
            let people = listed["people"].as_array().unwrap();
            assert_eq!(people.len(), usize::from(blocked), "{listed}");
            assert!(people.iter().all(|p| p["account"] == NOAH), "{listed}");
            let opened = rig.ask("open_dm", json!({ "account": NOAH })).await;
            assert_eq!(opened.is_err(), blocked, "{opened:?}");
        }

        // A peko on another computer: its address and what it is called.
        let (_, peer) = rig.dm().await;
        let card = rig
            .ask("profile", json!({ "actor": peer.canonical_address() }))
            .await
            .unwrap();
        assert_eq!(card["kind"], "principal");
        assert_eq!(card["you"], false);
        assert!(card.get("here").is_none() && card.get("description").is_none());

        // A peko hosted here: what it is for and whose it is.
        let peko = hosted_peko(&rig, "mochi").await;
        let address = ActorRef::from(&peko.id).canonical_address();
        let card = rig
            .ask("profile", json!({ "actor": address }))
            .await
            .unwrap();
        assert_eq!(card["kind"], "principal");
        assert_eq!(card["name"], "mochi");
        assert_eq!(card["display_name"], "Mochi");
        assert_eq!(card["description"], "Plans trips");
        assert_eq!(card["avatar"], "garden:fern");
        // Its chat shows the same face.
        rig.app
            .channel_port
            .ensure_dm(&peko.id, &me(), "test")
            .await
            .unwrap();
        let listed = rig.ask("conversations", json!({})).await.unwrap();
        let row = listed["conversations"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["peer"]["address"] == address.as_str())
            .unwrap_or_else(|| panic!("{listed}"));
        assert_eq!(row["peer"]["avatar"], "garden:fern");
        assert_eq!(card["here"], true);
        assert_eq!(card["mine"], true);
        assert!(
            card["owner"].as_str().unwrap().starts_with("user:"),
            "{card}"
        );
        assert!(card.get("owner_name").is_none(), "the owner is the person");
        // ADR-112: the code this computer holds for it, as the desktop shows.
        let digits = card["code"].as_str().unwrap().replace(' ', "");
        assert_eq!(digits.len(), 30, "{card}");
    }

    /// A peko that cannot answer: its conversation says what is wrong and
    /// when it tries again, a watching phone is told when that starts and
    /// ends, and the provider's own words stay here.
    #[tokio::test]
    async fn a_phone_is_told_when_a_peko_cannot_answer() {
        use crate::common::disruption::{Disrupted, PROVIDER_QUOTA};
        use crate::principal::run_failure::RunFailure;
        fn runs(rig: &Rig, sent: &[TunnelMessage]) -> Vec<Value> {
            sent.iter()
                .filter_map(|m| match m {
                    TunnelMessage::TunnelDeviceEvent { signature, .. } => Some(
                        TestDevice::read::<DeviceEventPayload>(&rig.runtime, signature)
                            .unwrap()
                            .event,
                    ),
                    _ => None,
                })
                .filter(|event| event["kind"] == "run")
                .collect()
        }
        let mut rig = Rig::new().await;
        let (group, _) = rig.group().await;
        let peko = hosted_peko(&rig, "mochi").await;
        let listed = rig.ask("conversations", json!({})).await.unwrap();
        assert_eq!(listed["conversations"][0]["failure"], Value::Null);
        rig.ask("watch", json!({})).await.unwrap();

        let error = anyhow::anyhow!("HTTP error 429: insufficient_quota for acct-7");
        peko.run_failures
            .record(group.as_str(), RunFailure::new(&error));
        let run = peko.parking.park(
            "s1",
            Some(group.as_str().to_string()),
            "luna",
            Disrupted {
                kind: PROVIDER_QUOTA,
                message: error.to_string(),
                resets_at: None,
            },
            Utc::now(),
        );
        let listed = rig.ask("conversations", json!({})).await.unwrap();
        let row = listed["conversations"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["channel"] == group.as_str())
            .unwrap();
        let failure = &row["failure"];
        assert_eq!(failure["kind"], "provider_quota", "{row}");
        assert_eq!(failure["name"], "mochi");
        assert_eq!(
            failure["next_attempt_at"],
            run.next_attempt_at.to_rfc3339().as_str()
        );
        assert!(!row.to_string().contains("acct-7"), "{row}");
        let sent = rig.sent_within(POLL * 6).await;
        let told = runs(&rig, &sent);
        assert_eq!(told.len(), 1, "told once: {told:?}");
        assert_eq!(&told[0]["failure"], failure);

        // A run went through.
        peko.run_failures.clear(group.as_str());
        peko.parking.unpark("s1");
        let sent = rig.sent_within(POLL * 6).await;
        let told = runs(&rig, &sent);
        assert_eq!(told.len(), 1, "{told:?}");
        assert_eq!(told[0]["failure"], Value::Null);
        assert_eq!(told[0]["working"], false);
    }

    /// A new message request is told to a watching phone and notified by
    /// who asks, never by what they wrote; answered, its notification is
    /// taken away.
    #[tokio::test]
    async fn a_phone_is_told_of_a_new_message_request() {
        const NOAH: &str = "7a1d0c7e-52c4-4c58-9d0b-3f0a6c1e2b11";
        let mut rig = Rig::new().await;
        rig.ask("watch", json!({})).await.unwrap();
        // The first look only learns what waits.
        tokio::time::sleep(POLL * 3).await;
        assert!(rig.sent().is_empty());

        let from = format!("user:hub:{NOAH}");
        let request = peko_channel::DmRequest {
            channel: crate::tunnel::person_dm_channel_id(&from, &format!("user:hub:{ACCOUNT}")),
            from,
            name: Some("Noah".into()),
            source_runtime: "did:key:z6MkOtherComputer".into(),
            account: ACCOUNT.into(),
            received_at: chrono::Utc::now(),
        };
        rig.app.store().save_dm_request(&request).await.unwrap();
        let sent = rig.sent_within(POLL * 6).await;
        let events: Vec<DeviceEventPayload> = sent
            .iter()
            .filter_map(|m| match m {
                TunnelMessage::TunnelDeviceEvent { signature, .. } => {
                    Some(TestDevice::read(&rig.runtime, signature).unwrap())
                }
                _ => None,
            })
            .collect();
        assert_eq!(events.len(), 1, "{sent:?}");
        assert_eq!(events[0].event, json!({ "kind": "requests" }));
        let key = format!("request:{}", request.channel);
        let pushed: Vec<_> = sent
            .iter()
            .filter_map(|m| match m {
                TunnelMessage::TunnelDeviceNotify {
                    collapse_key,
                    sealed: Some(sealed),
                    clear: false,
                    ..
                } => Some((collapse_key.clone(), sealed.clone())),
                _ => None,
            })
            .collect();
        assert_eq!(pushed.len(), 1, "{sent:?}");
        assert_eq!(pushed[0].0, key);
        let opened = rig
            .phone
            .open_notification(&rig.runtime, &pushed[0].1)
            .unwrap();
        assert_eq!(opened.title, "Noah");
        assert_eq!(opened.body, "wants to message you");
        assert_eq!(opened.channel, "");
        assert!(opened.msg_id.is_none() && opened.approval.is_none());

        // Declined on the phone: said once more, and the notification goes.
        rig.ask(
            "request_answer",
            json!({ "channel": request.channel.as_str(), "answer": "decline" }),
        )
        .await
        .unwrap();
        let sent = rig.sent_within(POLL * 6).await;
        assert!(sent.iter().any(|m| matches!(
            m,
            TunnelMessage::TunnelDeviceNotify { collapse_key, sealed: None, clear: true, .. }
                if *collapse_key == key
        )));
        assert!(sent.iter().any(|m| match m {
            TunnelMessage::TunnelDeviceEvent { signature, .. } => {
                let event: DeviceEventPayload = TestDevice::read(&rig.runtime, signature).unwrap();
                event.event["kind"] == "requests"
            }
            _ => false,
        }));
    }

    /// A group invitation is told to a watching phone and notified by the
    /// group's name; answered, its notification is taken away. A group the
    /// person asked to join themself is neither.
    #[tokio::test]
    async fn a_phone_is_told_when_someone_it_invited_answers() {
        let mut rig = Rig::new().await;
        let made = rig
            .ask("group_create", json!({ "name": "Hiking", "members": [] }))
            .await
            .unwrap();
        let channel = ChannelId::parse(made["channel"].as_str().unwrap()).unwrap();
        rig.ask("watch", json!({})).await.unwrap();
        tokio::time::sleep(POLL * 3).await;
        rig.sent();

        let bea = "user:hub:7a1d0c7e-52c4-4c58-9d0b-3f0a6c1e2b11";
        let expected = json!({ "kind": "group", "channel": channel.as_str() });
        let runtime = rig.runtime.clone();
        let told = |sent: &[TunnelMessage]| {
            sent.iter().any(|m| match m {
                TunnelMessage::TunnelDeviceEvent { signature, .. } => {
                    let event: DeviceEventPayload = TestDevice::read(&runtime, signature).unwrap();
                    event.event == expected
                }
                _ => false,
            })
        };
        let store = rig.app.store().clone();
        store.note_invitation(&channel, bea, true).await.unwrap();
        assert!(!told(&rig.sent_within(POLL * 3).await));
        store.note_invitation(&channel, bea, false).await.unwrap();
        assert!(told(&rig.sent_within(POLL * 3).await));
    }

    #[tokio::test]
    async fn a_phone_is_told_of_a_new_group_invitation() {
        let mut rig = Rig::new().await;
        rig.ask("watch", json!({})).await.unwrap();
        tokio::time::sleep(POLL * 3).await;
        assert!(rig.sent().is_empty());

        let invitation = |name: &str, requested: bool| peko_channel::GroupInvitation {
            channel: ChannelId::generate(),
            name: name.into(),
            inviter: "user:hub:7a1d0c7e-52c4-4c58-9d0b-3f0a6c1e2b11".into(),
            home_runtime: "did:key:z6MkOtherComputer".into(),
            account: ACCOUNT.into(),
            initial_members: Vec::new(),
            received_at: chrono::Utc::now(),
            requested,
            roster: Vec::new(),
        };
        let asked = invitation("asked for", true);
        rig.app.store().save_invitation(&asked).await.unwrap();
        assert!(rig.sent_within(POLL * 4).await.is_empty());

        let mut weekend = invitation("weekend", false);
        weekend.initial_members.push(
            serde_json::from_value(json!({ "principalDid": weekend.inviter, "name": "Bea" }))
                .unwrap(),
        );
        rig.app.store().save_invitation(&weekend).await.unwrap();
        let sent = rig.sent_within(POLL * 6).await;
        assert!(sent.iter().any(|m| match m {
            TunnelMessage::TunnelDeviceEvent { signature, .. } => {
                let event: DeviceEventPayload = TestDevice::read(&rig.runtime, signature).unwrap();
                event.event == json!({ "kind": "invitations" })
            }
            _ => false,
        }));
        let key = format!("invitation:{}", weekend.channel);
        let sealed: Vec<_> = sent
            .iter()
            .filter_map(|m| match m {
                TunnelMessage::TunnelDeviceNotify {
                    collapse_key,
                    sealed: Some(sealed),
                    ..
                } if *collapse_key == key => Some(sealed.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(sealed.len(), 1, "{sent:?}");
        let opened = rig
            .phone
            .open_notification(&rig.runtime, &sealed[0])
            .unwrap();
        assert_eq!(opened.title, "weekend");
        assert_eq!(opened.body, "Bea invites you to this group");
        assert_eq!(opened.channel, "");

        // Answered (that it can be from a phone: `group_roster.rs`).
        rig.app
            .store()
            .take_invitation(&weekend.channel)
            .await
            .unwrap();
        let sent = rig.sent_within(POLL * 6).await;
        assert!(sent.iter().any(|m| matches!(
            m,
            TunnelMessage::TunnelDeviceNotify { collapse_key, sealed: None, clear: true, .. }
                if *collapse_key == key
        )));
    }

    /// While the app is open the phone gets signed events; while it is
    /// closed, a sealed notification for a DM post it has not read, and a
    /// clear once the person reads it elsewhere.
    #[tokio::test]
    async fn a_phone_is_told_live_and_notified_sealed() {
        let mut rig = Rig::new().await;
        let (dm, mochi) = rig.dm().await;
        let (group, peko) = rig.group().await;
        rig.ask("watch", json!({})).await.unwrap();

        let msg_id = rig.peer_posts(&dm, &mochi, "Your report is ready.").await;
        rig.peer_posts(&group, &peko, "No one is mentioned here.")
            .await;
        // Past the hold: the notification is among what was sent.
        let sent = rig
            .sent_within(NOTIFY_HOLD + Duration::from_millis(500))
            .await;

        let events: Vec<DeviceEventPayload> = sent
            .iter()
            .filter_map(|m| match m {
                TunnelMessage::TunnelDeviceEvent { signature, .. } => {
                    Some(TestDevice::read(&rig.runtime, signature).unwrap())
                }
                _ => None,
            })
            .collect();
        assert_eq!(events.len(), 2);
        assert_eq!(events.iter().map(|e| e.seq).collect::<Vec<_>>(), vec![1, 2]);
        assert_eq!(events[0].event["kind"], "event");
        assert_eq!(events[0].event["channel"], dm.as_str());
        assert_eq!(events[0].event["event"]["text"], "Your report is ready.");

        let notified: Vec<_> = sent
            .iter()
            .filter_map(|m| match m {
                TunnelMessage::TunnelDeviceNotify {
                    device_id,
                    collapse_key,
                    sealed: Some(sealed),
                    clear: false,
                    ..
                } => Some((device_id.clone(), collapse_key.clone(), sealed.clone())),
                _ => None,
            })
            .collect();
        assert_eq!(notified.len(), 1, "the DM post, not the group post");
        assert_eq!(
            (notified[0].0.as_str(), notified[0].1.as_str()),
            (rig.phone.device_id.as_str(), dm.as_str())
        );
        let opened = rig
            .phone
            .open_notification(&rig.runtime, &notified[0].2)
            .unwrap();
        assert_eq!(opened.body, "Your report is ready.");
        assert_eq!(opened.msg_id.as_deref(), Some(msg_id.as_str()));

        // Read on the computer: the phone clears what it shows.
        rig.app.person_mark_read(&dm, &msg_id).await.unwrap();
        let sent = rig.sent_within(Duration::from_millis(300)).await;
        assert!(sent.iter().any(|m| matches!(
            m,
            TunnelMessage::TunnelDeviceNotify { collapse_key, sealed: None, clear: true, .. }
                if collapse_key == dm.as_str()
        )));
        assert!(sent.iter().any(|m| match m {
            TunnelMessage::TunnelDeviceEvent { signature, .. } => {
                let event: DeviceEventPayload = TestDevice::read(&rig.runtime, signature).unwrap();
                event.event["kind"] == "read"
            }
            _ => false,
        }));

        // A post the person reads within the hold is never notified.
        let quick = rig.peer_posts(&dm, &mochi, "One more thing.").await;
        rig.app.person_mark_read(&dm, &quick).await.unwrap();
        let sent = rig
            .sent_within(NOTIFY_HOLD + Duration::from_millis(300))
            .await;
        assert!(!sent
            .iter()
            .any(|m| matches!(m, TunnelMessage::TunnelDeviceNotify { clear: false, .. })));

        // A group post that mentions the person is notified.
        rig.ask("unwatch", json!({})).await.unwrap();
        let me = rig.app.store().actor_info(&me()).await;
        rig.peer_posts(&group, &peko, &format!("@{} which day?", me.address))
            .await;
        let sent = rig
            .sent_within(NOTIFY_HOLD + Duration::from_millis(500))
            .await;
        assert!(!sent
            .iter()
            .any(|m| matches!(m, TunnelMessage::TunnelDeviceEvent { .. })));
        let sealed = sent
            .iter()
            .find_map(|m| match m {
                TunnelMessage::TunnelDeviceNotify {
                    sealed: Some(s), ..
                } => Some(s.clone()),
                _ => None,
            })
            .expect("a mention is notified");
        assert_eq!(
            rig.phone
                .open_notification(&rig.runtime, &sealed)
                .unwrap()
                .title,
            "trip"
        );
    }

    /// ADR-133 §5: cards visitors cause push at most once per peko per
    /// hour; the ones held in that hour go out as one summary after it.
    #[tokio::test]
    async fn visitor_cards_push_once_an_hour_per_peko() {
        let mut rig = Rig::new().await;
        assert!(rig.app.take_group_push("mochi"));
        assert!(!rig.app.take_group_push("mochi"));
        assert!(!rig.app.take_group_push("mochi"));
        assert!(rig.app.take_group_push("other"), "each peko has its own");

        let card = |id: &str, kind: &str| {
            (
                id.to_string(),
                json!({ "id": id, "peko": "mochi", "kind": kind, "summary": "x" }),
            )
        };
        let waiting: HashMap<String, Value> = [
            card("apr_1", "visitor_block"),
            card("apr_2", "access_request"),
            card("apr_3", "visitor_block"),
            card("apr_4", "owner_task"),
        ]
        .into_iter()
        .collect();
        // Within the hour: nothing yet.
        rig.app.push_held_groups(&waiting).await;
        assert!(rig.sent_within(Duration::from_millis(50)).await.is_empty());

        tokio::time::sleep(GROUP_PUSH_EVERY).await;
        rig.app.push_held_groups(&waiting).await;
        let sent = rig.sent_within(Duration::from_millis(100)).await;
        let pushed: Vec<_> = sent
            .iter()
            .filter_map(|m| match m {
                TunnelMessage::TunnelDeviceNotify {
                    collapse_key,
                    sealed: Some(sealed),
                    ..
                } => Some((collapse_key.clone(), sealed.clone())),
                _ => None,
            })
            .collect();
        assert_eq!(pushed.len(), 1, "{sent:?}");
        assert_eq!(pushed[0].0, "approvals:mochi");
        let opened = rig
            .phone
            .open_notification(&rig.runtime, &pushed[0].1)
            .unwrap();
        assert_eq!(opened.body, "3 requests from visitors need your approval");

        // Said once: the next look sends nothing.
        rig.app.push_held_groups(&waiting).await;
        assert!(rig.sent_within(Duration::from_millis(50)).await.is_empty());
    }

    /// A read mark from another of the person's runtimes moves the mark
    /// here; one for another account, or not signed by the runtime it
    /// names, does not.
    #[tokio::test]
    async fn a_read_mark_from_the_persons_other_runtime_moves_the_mark() {
        let rig = Rig::new().await;
        let (group, peko) = rig.group().await;
        let msg_id = rig.peer_posts(&group, &peko, "hello").await;
        let other = crate::tunnel::devices::fresh_signing_key();
        let other_id = crate::tunnel::verifying_key_to_did_key(&other.verifying_key());
        let mark = |account: &str, key: &ed25519_dalek::SigningKey| {
            let iat = chrono::Utc::now().timestamp();
            let payload = ReadMarkPayload {
                v: READ_MARK_VERSION.into(),
                request_id: uuid::Uuid::new_v4().to_string(),
                source_runtime_id: other_id.clone(),
                source_principal_did: format!("user:hub:{account}"),
                channel_id: group.as_str().to_string(),
                msg_id: msg_id.clone(),
                iat,
                exp: iat + 300,
            };
            TunnelMessage::TunnelReadMark {
                signature: sign_read_mark(key, &payload),
                request_id: payload.request_id,
                source_runtime_id: payload.source_runtime_id,
                source_principal_did: payload.source_principal_did,
                channel_id: payload.channel_id,
                msg_id: payload.msg_id,
            }
        };
        let unread = || async { rig.app.store().person_read(&group).await.unwrap().unread };

        rig.app
            .on_device_message(mark("someone-else", &other))
            .await;
        assert_eq!(unread().await, 1);
        let forger = crate::tunnel::devices::fresh_signing_key();
        rig.app.on_device_message(mark(ACCOUNT, &forger)).await;
        assert_eq!(unread().await, 1);

        // Through the dispatcher, as PekoHub delivers it: not acted on
        // until that computer is on the person's device list (ADR-111 D5),
        // then applied.
        let dispatcher = TunnelDispatcher::new(Arc::new(rig.app.clone()));
        let handle = rig.app.tunnel_handle_slot().read().await.clone().unwrap();
        dispatcher
            .handle_message(mark(ACCOUNT, &other), handle.clone())
            .await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(unread().await, 1, "held");
        let lists = rig.app.principal_manager.device_lists();
        let person = format!("user:hub:{ACCOUNT}");
        let list = lists.list(&person).unwrap();
        let payload = list.next_payload(crate::security::device_list::Change::Add {
            device: crate::security::device_list::test_computer(&other),
        });
        let me_key = Arc::clone(&rig.app.runtime_signing_key);
        lists
            .accept_after(
                &person,
                vec![crate::security::device_list::Link {
                    by: rig.runtime.clone(),
                    signed: crate::security::device_list::sign_payload(&me_key, &payload),
                    joiner: Some(crate::security::device_list::sign_payload(&other, &payload)),
                }],
            )
            .unwrap();
        dispatcher
            .handle_message(mark(ACCOUNT, &other), handle)
            .await;
        // Applied off the dispatcher's task: a loaded CI runner took over
        // the second this once allowed (Windows, 2026-12-13).
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while unread().await != 0 && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(unread().await, 0);
    }

    /// The app on this computer (ADR-108 D5): read state names each
    /// conversation's other side, and what has been shown is named by
    /// time, the way an app that draws a thread knows it.
    /// ADR-140 D4: the app is told who is answering in the person's
    /// conversations, and nothing about conversations they are not in.
    #[tokio::test]
    async fn the_app_is_told_who_is_answering_in_its_conversations() {
        use crate::ipc::handlers::RequestDispatcher;
        use peko_channel::{AnsweringPhase, ChannelPort};
        let rig = Rig::new().await;
        let (dm, peko) = rig.dm().await;
        let peer = crate::ipc::server::PeerAddr::Ip(([127, 0, 0, 1], 0).into());
        let answering = || async {
            let sink = Collect(Mutex::new(Vec::new()));
            RequestDispatcher::dispatch(
                rig.app.clone(),
                RequestPacket::ChannelActivity {
                    request_id: 1,
                    include_typing: false,
                },
                &CallerContext::local(),
                &sink,
                &peer,
            )
            .await
            .unwrap();
            match sink.0.into_inner().unwrap().pop().unwrap() {
                ResponsePacket::ChannelActivityResult { channels, .. } => channels,
                other => panic!("{other:?}"),
            }
        };
        assert!(answering().await.is_empty());

        let board = rig.app.tunnel_channel_port.answering().unwrap();
        let since = chrono::Utc::now();
        board.heard(
            dm.as_str(),
            &peko.to_string(),
            Some(AnsweringPhase::Working),
            since,
        );
        board.heard(
            "chan_someone_elses",
            "principal:hub:other",
            Some(AnsweringPhase::Writing),
            since,
        );
        let told = answering().await;
        assert_eq!(told.len(), 1, "{told:?}");
        assert_eq!(told[0].channel, dm.as_str());
        assert_eq!(told[0].actor, peko.to_string());
        assert_eq!(told[0].phase, AnsweringPhase::Working);

        board.heard(dm.as_str(), &peko.to_string(), None, since);
        assert!(answering().await.is_empty());
    }

    /// ADR-161 D3, D6: a window and the phone say the person is typing,
    /// whether it is shown is the person's choice, and the person is told
    /// who else is typing, never themselves.
    #[tokio::test]
    async fn the_person_types_and_is_told_who_else_types() {
        use crate::ipc::handlers::RequestDispatcher;
        use peko_channel::{AnsweringPhase, ChannelPort};
        let mut rig = Rig::new().await;
        let (dm, peko) = rig.dm().await;
        let peer = crate::ipc::server::PeerAddr::Ip(([127, 0, 0, 1], 0).into());
        let app = rig.app.clone();
        let send = |request: RequestPacket| {
            let app = app.clone();
            let peer = peer.clone();
            async move {
                let sink = Collect(Mutex::new(Vec::new()));
                RequestDispatcher::dispatch(app, request, &CallerContext::local(), &sink, &peer)
                    .await
                    .unwrap();
                sink.0.into_inner().unwrap().pop().unwrap()
            }
        };
        let typing = |seq: u64, typing: bool| RequestPacket::ChannelTyping {
            request_id: 1,
            channel: dm.as_str().to_string(),
            source: "w1".into(),
            seq,
            typing,
        };
        let board = rig.app.tunnel_channel_port.answering().unwrap();

        // A window types in the DM; the other computers would be told.
        assert!(matches!(
            send(typing(1, true)).await,
            ResponsePacket::ChannelTypingResult { accepted: true, .. }
        ));
        let local = board.local_people_typing();
        assert_eq!(local.len(), 1, "{local:?}");
        assert_eq!(local[0].channel, dm.as_str());
        // A conversation the person is not in does not exist for it.
        let refused = send(RequestPacket::ChannelTyping {
            request_id: 1,
            channel: "chan_not_mine".into(),
            source: "w1".into(),
            seq: 2,
            typing: true,
        })
        .await;
        assert!(
            matches!(refused, ResponsePacket::Error { .. }),
            "{refused:?}"
        );
        // The phone types too: one person, one entry.
        let said = rig
            .ask(
                "typing",
                json!({ "channel": dm.as_str(), "seq": 1, "typing": true }),
            )
            .await
            .unwrap();
        assert_eq!(said["accepted"], true);
        assert_eq!(board.local_people_typing().len(), 1);

        // Turned off: every window and phone stops, and starts are dropped.
        match send(RequestPacket::TypingSettingsSet {
            request_id: 1,
            enabled: false,
        })
        .await
        {
            ResponsePacket::TypingSettingsResult { enabled, .. } => assert!(!enabled),
            other => panic!("{other:?}"),
        }
        assert!(board.local_people_typing().is_empty());
        assert!(matches!(
            send(typing(3, true)).await,
            ResponsePacket::ChannelTypingResult {
                accepted: false,
                ..
            }
        ));
        assert!(board.local_people_typing().is_empty());
        let activity = rig.ask("activity", json!({})).await.unwrap();
        assert_eq!(activity["typing_enabled"], false);
        match send(RequestPacket::TypingSettings { request_id: 1 }).await {
            ResponsePacket::TypingSettingsResult { enabled, .. } => assert!(!enabled),
            other => panic!("{other:?}"),
        }
        send(RequestPacket::TypingSettingsSet {
            request_id: 1,
            enabled: true,
        })
        .await;

        // Others typing: the peko writing and a person another computer
        // told of; the person themselves never.
        let now = chrono::Utc::now();
        board.heard(
            dm.as_str(),
            &peko.to_string(),
            Some(AnsweringPhase::Writing),
            now,
        );
        board.heard_typing(
            "did:key:zOther",
            dm.as_str(),
            "user:hub:maya",
            true,
            now.timestamp_millis(),
        );
        let own = rig.app.channel_port.actor_info(&me()).await;
        for address in std::iter::once(own.address.clone()).chain(own.hub_address()) {
            board.heard_typing(
                "did:key:zMine",
                dm.as_str(),
                &address,
                true,
                now.timestamp_millis(),
            );
        }
        match send(RequestPacket::ChannelActivity {
            request_id: 1,
            include_typing: true,
        })
        .await
        {
            ResponsePacket::ChannelActivityResult { typing, .. } => {
                let mut actors: Vec<String> = typing
                    .unwrap()
                    .into_iter()
                    .map(|entry| entry.actor)
                    .collect();
                actors.sort();
                let mut expected = vec![peko.to_string(), "user:hub:maya".to_string()];
                expected.sort();
                assert_eq!(actors, expected);
            }
            other => panic!("{other:?}"),
        }
        // An older client does not ask, and is not told.
        match send(RequestPacket::ChannelActivity {
            request_id: 1,
            include_typing: false,
        })
        .await
        {
            ResponsePacket::ChannelActivityResult { typing, .. } => assert!(typing.is_none()),
            other => panic!("{other:?}"),
        }
        let activity = rig.ask("activity", json!({})).await.unwrap();
        assert_eq!(
            activity["typing"].as_array().unwrap().len(),
            2,
            "{activity}"
        );
    }

    #[tokio::test]
    async fn the_app_reads_and_moves_the_mark_by_time() {
        use crate::ipc::handlers::RequestDispatcher;
        let rig = Rig::new().await;
        let (dm, peko) = rig.dm().await;
        let peer = crate::ipc::server::PeerAddr::Ip(([127, 0, 0, 1], 0).into());
        let ask = |request: RequestPacket| {
            let app = rig.app.clone();
            let peer = peer.clone();
            async move {
                let sink = Collect(Mutex::new(Vec::new()));
                RequestDispatcher::dispatch(app, request, &CallerContext::local(), &sink, &peer)
                    .await
                    .unwrap();
                sink.0.into_inner().unwrap().pop().unwrap()
            }
        };
        let state = || async {
            match ask(RequestPacket::ChannelReadState { request_id: 1 }).await {
                ResponsePacket::ChannelReadStateResult { channels, .. } => channels
                    .into_iter()
                    .find(|c| c.channel == dm)
                    .expect("the DM is listed"),
                other => panic!("{other:?}"),
            }
        };
        let mark = |msg_id: Option<String>, at: Option<String>| {
            ask(RequestPacket::ChannelMarkRead {
                request_id: 1,
                channel: dm.as_str().to_string(),
                msg_id,
                at,
            })
        };

        let first = rig.peer_posts(&dm, &peko, "one").await;
        tokio::time::sleep(Duration::from_millis(20)).await;
        let between = chrono::Utc::now();
        tokio::time::sleep(Duration::from_millis(20)).await;
        rig.peer_posts(&dm, &peko, "two").await;

        let before = state().await;
        assert_eq!(before.kind, ConversationKind::Dm);
        assert_eq!((before.unread, before.read.clone()), (2, None));
        let other = before.peer.expect("a DM names its other member");
        assert_eq!(other.kind, "principal");
        assert_eq!(other.hub_id.as_deref(), Some(PEKO));

        // Seen up to a moment between the two posts: the first is read.
        match mark(None, Some(between.to_rfc3339())).await {
            ResponsePacket::ChannelReadMarked { moved, .. } => assert!(moved),
            other => panic!("{other:?}"),
        }
        let after = state().await;
        assert_eq!((after.unread, after.read), (1, Some(first)));
        // A time before anything was posted moves nothing.
        let early = (between - chrono::Duration::hours(1)).to_rfc3339();
        match mark(None, Some(early)).await {
            ResponsePacket::ChannelReadMarked { moved, .. } => assert!(!moved),
            other => panic!("{other:?}"),
        }
        // Seen up to now: nothing is unread.
        mark(None, Some(chrono::Utc::now().to_rfc3339())).await;
        assert_eq!(state().await.unread, 0);

        // One of the two, and a real time.
        for (msg_id, at) in [
            (None, None),
            (Some("msg_a".to_string()), Some(between.to_rfc3339())),
            (None, Some("yesterday".to_string())),
        ] {
            match mark(msg_id, at).await {
                ResponsePacket::Error { message, .. } => {
                    assert!(message.starts_with("[bad_request]"), "{message}");
                }
                other => panic!("{other:?}"),
            }
        }
    }

    /// Only someone at the computer adds or removes a phone; a removed
    /// phone is refused and PekoHub is told.
    #[tokio::test]
    async fn the_owner_lists_and_removes_phones_on_the_computer() {
        use crate::ipc::handlers::RequestDispatcher;
        let mut rig = Rig::new().await;
        let peer = crate::ipc::server::PeerAddr::Ip(([127, 0, 0, 1], 0).into());
        let ask = |request: RequestPacket, caller: CallerContext| {
            let app = rig.app.clone();
            let peer = peer.clone();
            async move {
                let sink = Collect(Mutex::new(Vec::new()));
                RequestDispatcher::dispatch(app, request, &caller, &sink, &peer)
                    .await
                    .unwrap();
                sink.0.into_inner().unwrap().pop().unwrap()
            }
        };
        for request in [
            RequestPacket::DeviceAdd {
                request_id: 1,
                code: None,
            },
            RequestPacket::DeviceList { request_id: 1 },
            RequestPacket::IdentityCode {
                request_id: 1,
                of: "account".into(),
            },
            RequestPacket::DeviceRemove {
                request_id: 1,
                device_id: rig.phone.device_id.clone(),
            },
            RequestPacket::ChannelReadState { request_id: 1 },
        ] {
            match ask(request, CallerContext::from_jwt(ACCOUNT.into())).await {
                ResponsePacket::Error { message, .. } => {
                    assert!(message.starts_with("[permission_denied]"), "{message}");
                }
                other => panic!("a remote caller got {other:?}"),
            }
        }
        match ask(
            RequestPacket::DeviceAdd {
                request_id: 1,
                code: None,
            },
            CallerContext::local(),
        )
        .await
        {
            ResponsePacket::Error { message, .. } => {
                assert!(message.contains("PekoHub"), "{message}");
            }
            other => panic!("a computer with no tunnel offered {other:?}"),
        }
        match ask(
            RequestPacket::DeviceList { request_id: 1 },
            CallerContext::local(),
        )
        .await
        {
            ResponsePacket::DeviceListResult { view, .. } => {
                assert!(view.on_list);
                assert_eq!(view.devices.len(), 2);
                assert!(view.devices.iter().any(|d| d.this && d.kind == "computer"));
                assert!(view
                    .devices
                    .iter()
                    .any(|d| d.hub_device_id.as_deref() == Some(rig.phone.device_id.as_str())));
                // ADR-112: the account's code is its list's, and the same
                // answer comes from `identity_code`.
                let account = view.account.clone().unwrap();
                let genesis = rig
                    .app
                    .principal_manager
                    .device_lists()
                    .list(&account)
                    .unwrap()
                    .genesis()
                    .to_string();
                let expected = crate::security::identity_code::code_of(
                    crate::security::identity_code::Identity::Person(&genesis),
                );
                assert_eq!(view.code.as_deref(), Some(expected.as_str()));
                match ask(
                    RequestPacket::IdentityCode {
                        request_id: 1,
                        of: "account".into(),
                    },
                    CallerContext::local(),
                )
                .await
                {
                    ResponsePacket::IdentityCodeResult { code, .. } => {
                        assert_eq!(code.as_deref(), Some(expected.as_str()));
                    }
                    other => panic!("{other:?}"),
                }
                for of in ["peko:hub:never-met", "user:hub:someone-else"] {
                    match ask(
                        RequestPacket::IdentityCode {
                            request_id: 1,
                            of: of.into(),
                        },
                        CallerContext::local(),
                    )
                    .await
                    {
                        ResponsePacket::IdentityCodeResult { code: None, .. } => {}
                        other => panic!("{of}: {other:?}"),
                    }
                }
            }
            other => panic!("{other:?}"),
        }
        let removed = ask(
            RequestPacket::DeviceRemove {
                request_id: 1,
                device_id: rig.phone.device_id.clone(),
            },
            CallerContext::local(),
        )
        .await;
        assert!(
            matches!(removed, ResponsePacket::Done { success: true, .. }),
            "{removed:?}"
        );
        assert!(rig.app.devices.gate.device(&rig.phone.device_id).is_none());
        let refused = rig.ask("conversations", json!({})).await.unwrap_err();
        assert!(refused.starts_with("[unpaired]"), "{refused}");
    }

    /// ADR-152 D4/D5: a device removed on PekoHub's website waits on the
    /// owner's devices with when it was last seen; Keep tells PekoHub, and
    /// Remove takes it off the list.
    #[tokio::test]
    async fn a_device_removed_on_the_website_is_kept_or_removed_here() {
        use crate::ipc::handlers::RequestDispatcher;
        let rig = Rig::new().await;
        let peer = crate::ipc::server::PeerAddr::Ip(([127, 0, 0, 1], 0).into());
        let ask = |request: RequestPacket| {
            let app = rig.app.clone();
            let peer = peer.clone();
            async move {
                let sink = Collect(Mutex::new(Vec::new()));
                RequestDispatcher::dispatch(app, request, &CallerContext::local(), &sink, &peer)
                    .await
                    .unwrap();
                sink.0.into_inner().unwrap().pop().unwrap()
            }
        };
        let phone_id = rig.phone.list_device().id;
        let view = || async {
            match ask(RequestPacket::DeviceList { request_id: 1 }).await {
                ResponsePacket::DeviceListResult { view, .. } => view,
                other => panic!("{other:?}"),
            }
        };

        // Nothing asked: nothing waits.
        assert!(view().await.security.is_empty());

        *rig.hub_status.lock().unwrap() = vec![crate::tunnel::protocol::DeviceStatusEntry {
            id: phone_id.clone(),
            last_seen_at: Some("2026-11-01T08:00:00Z".into()),
            removal_asked_at: Some("2026-12-12T10:00:00Z".into()),
            hosted_by: None,
        }];
        let seen = view().await;
        let item = seen
            .security
            .iter()
            .find(|s| s.kind == "device_removal")
            .expect("the removal waits")
            .clone();
        assert!(
            item.summary.contains("removed on PekoHub"),
            "{}",
            item.summary
        );
        assert_eq!(item.created_at, "2026-12-12T10:00:00Z");
        let phone = seen.devices.iter().find(|d| d.id == phone_id).unwrap();
        assert!(phone.last_seen.is_some());

        // Keep: PekoHub is told, and the request is gone.
        match ask(RequestPacket::SecurityDecide {
            request_id: 2,
            id: item.id.clone(),
            approve: false,
        })
        .await
        {
            ResponsePacket::ApprovalDecided { message, .. } => {
                assert!(message.starts_with("Kept"), "{message}");
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(*rig.kept.lock().unwrap(), vec![phone_id.clone()]);
        assert!(view().await.security.is_empty());
        assert!(rig.app.devices.gate.device(&rig.phone.device_id).is_some());

        // Asked again, and removed this time: off the list.
        rig.hub_status.lock().unwrap()[0].removal_asked_at = Some("2026-12-12T11:00:00Z".into());
        let item = view().await.security.remove(0);
        match ask(RequestPacket::SecurityDecide {
            request_id: 3,
            id: item.id,
            approve: true,
        })
        .await
        {
            ResponsePacket::ApprovalDecided { message, .. } => {
                assert!(message.starts_with("Removed"), "{message}");
            }
            other => panic!("{other:?}"),
        }
        assert!(rig.app.devices.gate.device(&rig.phone.device_id).is_none());
    }

    /// ADR-152 D3: a computer taking itself off its list; the list's last
    /// device stays, so the account keeps a list.
    #[tokio::test]
    async fn a_computer_takes_itself_off_its_list_unless_it_is_the_last() {
        let rig = Rig::new().await;
        let lists = rig.app.principal_manager.device_lists();
        let own = format!("user:hub:{ACCOUNT}");
        assert_eq!(rig.app.device_sync().remove_self().await, Ok(true));
        let list = lists.list(&own).unwrap();
        assert!(list.member(&rig.runtime).is_none());
        // Off the list now: nothing more to take off.
        assert_eq!(rig.app.device_sync().remove_self().await, Ok(false));
    }

    /// ADR-151 §9: a computer is signed in only while it is on its
    /// account's devices. Off them, over a live connection, it signs out.
    #[tokio::test]
    async fn a_computer_off_its_list_signs_out() {
        let rig = Rig::new().await;
        let signed_out = || crate::tunnel::sign_in::is_signed_out(&rig.app.path_resolver);
        // On the list, or not connected: nothing happens.
        *rig.app.tunnel_connected.write().await = true;
        rig.app.sign_out_if_off_list().await;
        assert!(!signed_out());
        assert_eq!(rig.app.device_sync().remove_self().await, Ok(true));
        *rig.app.tunnel_connected.write().await = false;
        rig.app.sign_out_if_off_list().await;
        assert!(
            !signed_out(),
            "a list not heard over a connection says nothing"
        );

        *rig.app.tunnel_connected.write().await = true;
        rig.app.sign_out_if_off_list().await;
        assert!(signed_out());
        assert!(crate::principal::paused::is());
        let why = crate::tunnel::sign_in::removed(&rig.app.path_resolver).unwrap();
        assert_eq!(why.how, "not_on_list", "the sign-in screen says why");
        assert!(
            crate::tunnel::registration::linked_account(&rig.app.path_resolver)
                .await
                .is_some(),
            "the folder stays the account's"
        );
    }

    /// ADR-152 D8: PekoHub refused this computer as unknown; the owner
    /// sees it, and removes it from this computer without PekoHub.
    #[tokio::test]
    async fn a_computer_pekohub_forgot_is_removed_here() {
        use crate::ipc::handlers::tunnel::TunnelHost as _;
        use crate::ipc::handlers::RequestDispatcher;
        let rig = Rig::new().await;
        let peer = crate::ipc::server::PeerAddr::Ip(([127, 0, 0, 1], 0).into());
        let view = || async {
            let sink = Collect(Mutex::new(Vec::new()));
            RequestDispatcher::dispatch(
                rig.app.clone(),
                RequestPacket::DeviceList { request_id: 1 },
                &CallerContext::local(),
                &sink,
                &peer,
            )
            .await
            .unwrap();
            match sink.0.into_inner().unwrap().pop().unwrap() {
                ResponsePacket::DeviceListResult { view, .. } => view,
                other => panic!("{other:?}"),
            }
        };
        assert!(view().await.removed.is_none());
        rig.app.forgotten_by_hub().await;
        let removed = view().await.removed.expect("the owner is told");
        assert_eq!(removed.how, "forgotten", "still on its list");
        // ADR-151 §9: signed in only while PekoHub knows it: signed out.
        let signed_out = || crate::tunnel::sign_in::is_signed_out(&rig.app.path_resolver);
        for _ in 0..100 {
            if signed_out() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert!(signed_out(), "the folder signs out");
        assert!(crate::principal::paused::is(), "its pekos wait");
        assert!(
            crate::tunnel::registration::linked_account(&rig.app.path_resolver)
                .await
                .is_some()
        );

        // Removed here: no PekoHub asked, the folder no longer the account's.
        rig.app.remove_computer(None, false).await.unwrap();
        assert!(view().await.removed.is_none());
        assert!(
            crate::tunnel::registration::linked_account(&rig.app.path_resolver)
                .await
                .is_none()
        );
    }

    /// ADR-134 D11: the owner reads and changes a peko's access matrix
    /// from their phone; a risky change waits for `confirm`, and only the
    /// owner's own pekos are reached.
    #[tokio::test]
    async fn a_phone_changes_a_pekos_access() {
        use crate::principal::config::{
            PrincipalConfig, PrincipalGovernanceConfig, PrincipalIdentityConfig,
            PrincipalIntentConfig, PrincipalRoutingConfig,
        };
        let mut rig = Rig::new().await;
        let roles = rig.app.data_dir.join("pekos/mochi/roles");
        tokio::fs::create_dir_all(&roles).await.unwrap();
        tokio::fs::write(
            roles.join("primary.md"),
            "---\ndescription: \"Test\"\n---\n\nYou are mochi.\n",
        )
        .await
        .unwrap();
        let peko = rig
            .app
            .principal_manager()
            .create(PrincipalConfig {
                actor_key: None,
                name: "mochi".into(),
                id: None,
                did: None,
                owner: me(),
                identity: PrincipalIdentityConfig {
                    display_name: Some("mochi".into()),
                    description: None,
                    avatar: None,
                },
                intent: PrincipalIntentConfig::default(),
                governance: PrincipalGovernanceConfig::default(),
                routing: PrincipalRoutingConfig::default(),
                exposure: peko_auth::Exposure::LocalOnly,
                status: None,
                boot_state: None,
                permissions: Vec::new(),
                preferred_model_id: None,
                quota: None,
                bootstrap: None,
            })
            .await
            .unwrap();

        let refused = rig
            .ask("access", json!({ "peko": "someone-elses" }))
            .await
            .unwrap_err();
        assert!(refused.starts_with("[forbidden]"), "{refused}");

        let set = rig
            .ask(
                "access_set",
                json!({ "peko": "mochi", "changes": [
                    {"column": "user:hub:ana", "resource": "Workflow:triage", "cell": "allow"}
                ]}),
            )
            .await
            .unwrap();
        let applied = set["applied"].as_str().expect("applied").to_string();
        let text = std::fs::read_to_string(peko.workspace_path.join("ACCESS.toml")).unwrap();
        assert!(text.contains("Workflow:triage"), "{text}");
        let shown = rig
            .ask(
                "access",
                json!({ "peko": "mochi", "actor": "user:hub:ana" }),
            )
            .await
            .unwrap();
        assert!(
            shown["matrix"].to_string().contains("Workflow:triage"),
            "{shown}"
        );

        // A risky change waits for confirm.
        let risky = json!({ "peko": "mochi", "changes": [
            {"column": "principal:hub:lead", "setting": "clearance", "value": "owner"}
        ]});
        let held = rig.ask("access_set", risky.clone()).await.unwrap();
        assert_eq!(held["needs_confirm"], true, "{held}");
        assert!(held["applied"].is_null(), "{held}");
        let mut confirmed = risky;
        confirmed["confirm"] = json!(true);
        let done = rig.ask("access_set", confirmed).await.unwrap();
        assert!(done["applied"].is_string(), "{done}");

        // Newest first: the earlier change waits until the later is undone.
        let refused = rig
            .ask("access_undo", json!({ "peko": "mochi", "id": applied }))
            .await
            .unwrap_err();
        assert!(
            refused.contains("undo the later changes first"),
            "{refused}"
        );
        for _ in 0..2 {
            let undone = rig
                .ask("access_undo", json!({ "peko": "mochi" }))
                .await
                .unwrap();
            assert!(undone["summary"].as_str().unwrap().starts_with("Undone"));
        }
        let text = std::fs::read_to_string(peko.workspace_path.join("ACCESS.toml")).unwrap();
        assert!(!text.contains("Workflow:triage"), "{text}");
    }

    /// The phone lists the requests waiting for the person on this
    /// computer and decides one: the owner's own action, audited with the
    /// device it came from.
    #[tokio::test]
    async fn a_phone_gives_a_secret_its_peko_asked_for() {
        use crate::principal::config::{
            PrincipalConfig, PrincipalGovernanceConfig, PrincipalIdentityConfig,
            PrincipalIntentConfig, PrincipalRoutingConfig,
        };
        use crate::principal::secret_requests::{self, Target};

        let mut rig = Rig::new().await;
        let roles = rig.app.data_dir.join("pekos").join("mochi").join("roles");
        tokio::fs::create_dir_all(&roles).await.unwrap();
        tokio::fs::write(
            roles.join("primary.md"),
            "---\ndescription: \"Test\"\n---\n\nYou are mochi.\n",
        )
        .await
        .unwrap();
        let peko = rig
            .app
            .principal_manager()
            .create(PrincipalConfig {
                actor_key: None,
                name: "mochi".into(),
                id: None,
                did: None,
                owner: me(),
                identity: PrincipalIdentityConfig {
                    display_name: Some("mochi".into()),
                    description: None,
                    avatar: None,
                },
                intent: PrincipalIntentConfig::default(),
                governance: PrincipalGovernanceConfig::default(),
                routing: PrincipalRoutingConfig::default(),
                exposure: peko_auth::Exposure::LocalOnly,
                status: None,
                boot_state: None,
                permissions: Vec::new(),
                preferred_model_id: None,
                quota: None,
                bootstrap: None,
            })
            .await
            .unwrap();
        let record = secret_requests::request(
            &peko,
            Target::parse("GITHUB_TOKEN", None).unwrap(),
            "to open pull requests",
            Some("sess-asker".into()),
        )
        .await
        .unwrap();

        let listed = rig.ask("secrets", json!({})).await.unwrap();
        let waiting = listed["secrets"].as_array().unwrap();
        assert_eq!(waiting.len(), 1);
        assert_eq!(waiting[0]["peko"], "mochi");
        assert_eq!(waiting[0]["id"], record.id.as_str());
        assert_eq!(waiting[0]["secret"], "GITHUB_TOKEN");
        let address = rig
            .app
            .channel_port
            .actor_info(&ActorRef::from(&peko.id))
            .await
            .address;
        assert_eq!(waiting[0]["address"], address.as_str());

        let refused = rig
            .ask(
                "secret_provide",
                json!({ "peko": "someone-elses", "id": record.id, "value": "ghp_phone_value_1" }),
            )
            .await
            .unwrap_err();
        assert!(refused.starts_with("[forbidden]"), "{refused}");
        let given = rig
            .ask(
                "secret_provide",
                json!({ "peko": "mochi", "id": record.id, "value": "ghp_phone_value_1" }),
            )
            .await
            .unwrap();
        assert!(
            given["message"]
                .as_str()
                .unwrap()
                .starts_with("Saved GITHUB_TOKEN"),
            "{given}"
        );
        assert!(!given.to_string().contains("ghp_phone_value_1"));
        let stored = rig
            .app
            .secret_desk()
            .peko_secret(&peko.id.0, "GITHUB_TOKEN")
            .unwrap()
            .unwrap();
        assert_eq!(
            secrecy::ExposeSecret::expose_secret(&stored),
            "ghp_phone_value_1"
        );
        assert!(rig.ask("secrets", json!({})).await.unwrap()["secrets"]
            .as_array()
            .unwrap()
            .is_empty());

        // Declined from the phone too.
        let second = secret_requests::request(
            &peko,
            Target::parse("FLY_API_TOKEN", None).unwrap(),
            "to deploy",
            None,
        )
        .await
        .unwrap();
        let declined = rig
            .ask(
                "secret_decline",
                json!({ "peko": "mochi", "id": second.id }),
            )
            .await
            .unwrap();
        assert!(
            declined["message"]
                .as_str()
                .unwrap()
                .starts_with("Declined"),
            "{declined}"
        );
    }

    #[tokio::test]
    async fn a_phone_makes_a_new_peko() {
        let mut rig = Rig::new().await;
        mochi(&rig).await;
        rig.app
            .as_local_user(RequestPacket::ModelAdd {
                request_id: 1,
                args: serde_json::from_value(json!({
                    "name": "first",
                    "api_format": "openai_completions",
                    "base_url": "http://127.0.0.1:9/v1",
                    "model": ["m"],
                    "key": "a-key",
                }))
                .unwrap(),
            })
            .await
            .unwrap();

        for (args, code) in [
            (json!({ "model": "first" }), "[bad_request]"),
            (json!({ "name": "  ", "model": "first" }), "[bad_request]"),
            (json!({ "name": "Kit" }), "[bad_request]"),
            (json!({ "name": "Kit", "model": "gone" }), "[not_found]"),
        ] {
            let error = rig.ask("peko_create", args.clone()).await.unwrap_err();
            assert!(error.starts_with(code), "{args}: {error}");
        }

        let made = rig
            .ask(
                "peko_create",
                json!({ "name": "Trip Planner", "model": "first" }),
            )
            .await
            .unwrap();
        assert_eq!(
            made,
            json!({ "peko": "trip-planner", "name": "Trip Planner" })
        );
        let peko = rig
            .app
            .principal_manager()
            .get_by_name("trip-planner")
            .await
            .unwrap();
        {
            let config = peko.config.read().await;
            assert_eq!(config.preferred_model_id.as_deref(), Some("first"));
            assert_eq!(
                config.identity.display_name.as_deref(),
                Some("Trip Planner")
            );
        }
        // The person's own: every other verb for their pekos reaches it.
        let listed = rig.ask("models", json!({})).await.unwrap();
        assert!(listed["pekos"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["peko"] == "trip-planner"));

        // A taken name gets a handle of its own, and replaces nobody.
        let second = rig
            .ask("peko_create", json!({ "name": "Mochi", "model": "first" }))
            .await
            .unwrap();
        assert_eq!(second["peko"], "mochi-2");
    }

    #[tokio::test]
    async fn a_phone_raises_what_a_peko_may_use() {
        let mut rig = Rig::new().await;
        let peko = mochi(&rig).await;
        assert_eq!(
            rig.ask("limits", json!({})).await.unwrap()["pekos"][0]["limits"],
            json!([])
        );
        peko.quota_meter.set_config(peko_quota::QuotaConfig {
            budget_per_cycle: Some(5.0),
            request_count: Some(10),
            cycle: peko_quota::QuotaCycle::Monthly,
            ..Default::default()
        });
        for _ in 0..11 {
            let _ = peko
                .quota_meter
                .charge_with_cost(&Default::default(), 0.25)
                .await;
        }
        assert!(peko.quota_meter.check().is_some());

        let listed = rig.ask("limits", json!({})).await.unwrap();
        let row = &listed["pekos"][0];
        assert_eq!(row["cycle"], "monthly");
        assert!(row["starts_again_at"].is_string());
        assert_eq!(row["limits"][1]["what"], "requests");
        assert_eq!(row["limits"][1]["limit"], 10.0);

        for (args, code) in [
            (
                json!({ "peko": "someone-elses", "what": "requests", "limit": 50 }),
                "[forbidden]",
            ),
            (
                json!({ "peko": "mochi", "what": "output_tokens", "limit": 50 }),
                "[not_found]",
            ),
            (
                json!({ "peko": "mochi", "what": "requests", "limit": 5 }),
                "[bad_request]",
            ),
            (
                json!({ "peko": "mochi", "what": "requests" }),
                "[bad_request]",
            ),
        ] {
            let error = rig.ask("limit_set", args.clone()).await.unwrap_err();
            assert!(error.starts_with(code), "{args}: {error}");
        }

        let raised = rig
            .ask(
                "limit_set",
                json!({ "peko": "mochi", "what": "requests", "limit": 50 }),
            )
            .await
            .unwrap();
        assert_eq!(raised["pekos"][0]["limits"][1]["limit"], 50.0);
        assert!(peko.quota_meter.check().is_none(), "it goes on");
        // Kept for the next start, with the limits nobody touched.
        let kept = peko.config.read().await.quota.clone().unwrap();
        assert_eq!(kept.request_count, Some(50));
        assert_eq!(kept.budget_per_cycle, Some(5.0));
    }

    /// A model provider that answers only to `good-key`.
    async fn provider_with_one_key() -> String {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}/v1", listener.local_addr().unwrap());
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let mut request = vec![0u8; 16 * 1024];
                let n = socket.read(&mut request).await.unwrap_or(0);
                let known = String::from_utf8_lossy(&request[..n]).contains("good-key");
                let (status, kind, body) = if known {
                    let chunk = json!({
                        "id": "c1", "object": "chat.completion.chunk", "created": 1, "model": "m",
                        "choices": [{
                            "index": 0,
                            "delta": { "role": "assistant", "content": "hi" },
                            "finish_reason": "stop"
                        }]
                    });
                    (
                        "200 OK",
                        "text/event-stream",
                        format!("data: {chunk}\n\ndata: [DONE]\n\n"),
                    )
                } else {
                    (
                        "401 Unauthorized",
                        "application/json",
                        json!({ "error": { "message": "that key is not valid" } }).to_string(),
                    )
                };
                let _ = socket
                    .write_all(
                        format!(
                            "HTTP/1.1 {status}\r\ncontent-type: {kind}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                            body.len()
                        )
                        .as_bytes(),
                    )
                    .await;
            }
        });
        base
    }

    #[tokio::test]
    async fn a_phone_puts_a_pekos_dead_model_right() {
        let mut rig = Rig::new().await;
        let peko = mochi(&rig).await;
        let base = provider_with_one_key().await;
        for (name, key) in [("first", "old-key"), ("second", "good-key")] {
            rig.app
                .as_local_user(RequestPacket::ModelAdd {
                    request_id: 1,
                    args: serde_json::from_value(json!({
                        "name": name,
                        "api_format": "openai_completions",
                        "base_url": base,
                        "model": ["m"],
                        "key": key,
                    }))
                    .unwrap(),
                })
                .await
                .unwrap();
        }

        let listed = rig.ask("models", json!({})).await.unwrap();
        assert_eq!(listed["pekos"][0]["peko"], "mochi");
        assert!(listed["pekos"][0]["address"].is_string());
        let first = listed["models"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["id"] == "first")
            .unwrap();
        assert_eq!(first["paid_with"], "key");
        assert_eq!(first["host"], "127.0.0.1");
        assert!(!listed.to_string().contains("old-key"));

        // Its owner has it use a model, whose key turns out to be dead.
        let used = rig
            .ask("model_use", json!({ "peko": "mochi", "model": "first" }))
            .await
            .unwrap();
        assert_eq!(used["ok"], false, "{used}");
        assert_eq!(
            peko.config.read().await.preferred_model_id.as_deref(),
            Some("first")
        );
        assert_eq!(
            rig.ask("models", json!({})).await.unwrap()["pekos"][0]["model"],
            "first"
        );

        // A key that is refused says so; the right one is used from then
        // on by the same credential.
        let credential = |models: Vec<crate::ipc::packet::ModelSummary>| {
            models
                .into_iter()
                .find(|m| m.id == "first")
                .and_then(|m| m.credential_id)
                .unwrap()
        };
        let before = credential(rig.app.configured_models().await.unwrap());
        let refused = rig
            .ask(
                "model_key",
                json!({ "model": "first", "value": "wrong-key" }),
            )
            .await
            .unwrap();
        assert_eq!(refused["ok"], false, "{refused}");
        let fixed = rig
            .ask(
                "model_key",
                json!({ "model": "first", "value": " good-key\n" }),
            )
            .await
            .unwrap();
        assert_eq!(fixed["ok"], true, "{fixed}");
        assert!(!fixed.to_string().contains("good-key"));
        assert_eq!(
            credential(rig.app.configured_models().await.unwrap()),
            before
        );

        // Or the peko takes another model.
        let used = rig
            .ask("model_use", json!({ "peko": "mochi", "model": "second" }))
            .await
            .unwrap();
        assert_eq!(used["ok"], true, "{used}");

        // Only the owner's pekos, only models set up here, and a sign-in
        // only where a plan pays.
        for (verb, args, code) in [
            (
                "model_use",
                json!({ "peko": "someone-elses", "model": "first" }),
                "[forbidden]",
            ),
            (
                "model_use",
                json!({ "peko": "mochi", "model": "nowhere" }),
                "[not_found]",
            ),
            ("model_key", json!({ "model": "first" }), "[bad_request]"),
            (
                "model_sign_in",
                json!({ "model": "first" }),
                "[bad_request]",
            ),
        ] {
            let error = rig.ask(verb, args).await.unwrap_err();
            assert!(error.starts_with(code), "{verb}: {error}");
        }
    }

    #[tokio::test]
    async fn an_engine_nobody_can_update_from_afar_says_so() {
        let mut rig = Rig::new().await;
        let offer = rig.ask("update", json!({})).await.unwrap();
        assert_eq!(offer["current"], crate::VERSION);
        assert_eq!(offer["can_install"], false);
        let refused = rig.ask("update_install", json!({})).await.unwrap_err();
        assert!(refused.starts_with("[bad_request]"), "{refused}");
    }

    #[tokio::test]
    async fn a_phone_decides_an_approval_request_as_the_owner() {
        use crate::principal::policy_gate::{pending_requests, PrincipalPolicyGate};
        use crate::security::judge::{GatedCall, PolicyGate as _};
        use peko_tools_core::{ActingFor, Compartment, Origin, Trust};

        let mut rig = Rig::new().await;
        let peko = mochi(&rig).await;
        let gate = PrincipalPolicyGate::new(Arc::downgrade(rig.app.principal_manager()));
        let mut call = GatedCall {
            call_id: Some("call_gated".into()),
            principal_id: peko.id.0.clone(),
            principal_name: None,
            session_id: Some("guest-session".into()),
            agent_id: None,
            workspace: None,
            stamp: ActingFor {
                origin_actor: None,
                actor: "user:hub:noah".into(),
                name: Some("Noah".into()),
                trust: Trust::Untrusted,
                compartment: Compartment::Conversation {
                    channel: "dm_x".into(),
                },
                origin: Origin::Ingress { channel: None },
                owner_request: false,
            },
            tool_name: "Read".into(),
            params: json!({ "file_path": "finances/q3.md" }),
        };
        let id = gate.ask_owner(&call, "finances are private").await.unwrap();

        let listed = rig.ask("approvals", json!({})).await.unwrap();
        let waiting = listed["approvals"].as_array().unwrap();
        assert_eq!(waiting.len(), 1);
        assert_eq!(
            (waiting[0]["peko"].as_str(), waiting[0]["id"].as_str()),
            (Some("mochi"), Some(id.as_str()))
        );
        assert_eq!(waiting[0]["actor_name"], "Noah");

        let decided = rig
            .ask(
                "approval_decide",
                json!({ "peko": "mochi", "id": id, "approve": false }),
            )
            .await
            .unwrap();
        assert!(
            decided["message"].as_str().unwrap().starts_with("Denied"),
            "{decided}"
        );
        assert!(pending_requests(&peko).is_empty());
        let again = rig
            .ask(
                "approval_decide",
                json!({ "peko": "mochi", "id": id, "approve": true }),
            )
            .await
            .unwrap_err();
        assert!(again.contains("already decided"), "{again}");

        // A request that carries no name reads the same on the phone, on
        // this computer and on the owner's other computers: the name this
        // computer knows them by.
        let maya = format!("user:hub:{}", uuid::Uuid::new_v4());
        rig.app
            .store()
            .register_actor(
                &maya.parse().unwrap(),
                None,
                None,
                None,
                Some("Maya"),
                peko_channel::Registration::Public,
            )
            .await
            .unwrap();
        call.stamp.actor = maya;
        call.stamp.name = None;
        gate.ask_owner(&call, "finances are private").await.unwrap();

        let phone = rig.ask("approvals", json!({})).await.unwrap();
        assert_eq!(phone["approvals"][0]["actor_name"], "Maya", "{phone}");

        let did = peko.did().await;
        let elsewhere = {
            use crate::tunnel::TunnelHost as _;
            rig.app
                .peko_approvals_for_owner(&did.0, &format!("user:hub:{ACCOUNT}"))
                .await
        };
        assert_eq!(elsewhere.len(), 1);
        assert_eq!(elsewhere[0].actor_name.as_deref(), Some("Maya"));

        struct Sink(Mutex<Vec<Value>>);
        #[async_trait::async_trait]
        impl crate::ipc::response_sink::ResponseSink for Sink {
            async fn send_bytes(&self, bytes: &[u8]) -> std::io::Result<()> {
                self.0
                    .lock()
                    .unwrap()
                    .push(serde_json::from_slice(bytes).map_err(std::io::Error::other)?);
                Ok(())
            }
        }
        use crate::ipc::handlers::RequestHandler as _;
        let sink = Sink(Mutex::default());
        crate::ipc::handlers::principal::PrincipalHandler::new(Arc::new(rig.app.clone()))
            .handle(
                crate::ipc::packet::RequestPacket::ApprovalList {
                    request_id: 1,
                    name: "mochi".into(),
                },
                &peko_auth::caller::CallerContext::local(),
                &sink,
                &crate::ipc::server::PeerAddr::Ip("127.0.0.1:0".parse().unwrap()),
            )
            .await
            .unwrap();
        let here = sink.0.into_inner().unwrap().pop().expect("one response");
        assert_eq!(here["approvals"][0]["actor_name"], "Maya", "{here}");
    }

    /// A peko of the person's, `mochi`.
    async fn mochi(rig: &Rig) -> Arc<crate::principal::Principal> {
        use crate::principal::config::{
            PrincipalConfig, PrincipalGovernanceConfig, PrincipalIdentityConfig,
            PrincipalIntentConfig, PrincipalRoutingConfig,
        };
        let roles = rig.app.data_dir.join("pekos").join("mochi").join("roles");
        tokio::fs::create_dir_all(&roles).await.unwrap();
        tokio::fs::write(
            roles.join("primary.md"),
            "---\ndescription: \"Test\"\n---\n\nYou are mochi.\n",
        )
        .await
        .unwrap();
        rig.app
            .principal_manager()
            .create(PrincipalConfig {
                actor_key: None,
                name: "mochi".into(),
                id: None,
                did: None,
                owner: me(),
                identity: PrincipalIdentityConfig {
                    display_name: Some("mochi".into()),
                    description: None,
                    avatar: None,
                },
                intent: PrincipalIntentConfig::default(),
                governance: PrincipalGovernanceConfig::default(),
                routing: PrincipalRoutingConfig::default(),
                exposure: peko_auth::Exposure::LocalOnly,
                status: None,
                boot_state: None,
                permissions: Vec::new(),
                preferred_model_id: None,
                quota: None,
                bootstrap: None,
            })
            .await
            .unwrap()
    }

    /// ADR-165 D6: the phone shows who would be introduced, and decides it.
    /// Without PekoHub no link can be made: nothing is sent, that is said,
    /// and the request is spent.
    #[tokio::test]
    async fn a_phone_decides_an_introduction() {
        use crate::principal::introductions;
        use peko_channel::ChannelPort as _;

        const LENA: &str = "user:hub:3f0f3c55-0a53-4f0e-9f0e-1a2b3c4d5e6f";
        let mut rig = Rig::new().await;
        let peko = mochi(&rig).await;
        let port = Arc::clone(&rig.app.tunnel_channel_port);
        let dm = port
            .ensure_dm(&peko.id, &LENA.parse().unwrap(), "/lena")
            .await
            .unwrap();
        let sessions = peko.memory.sessions_dir();
        let dir = sessions.parent().unwrap().join("approvals");
        let file = || {
            let params = json!({
                "with": LENA, "name": "Lena", "channel": dm.as_str(), "meet": "group",
                "group": "Lessons", "owner": "", "text": "Kai says yes.",
            });
            let call = crate::security::judge::GatedCall {
                call_id: None,
                principal_id: peko.id.0.clone(),
                principal_name: Some("mochi".into()),
                session_id: None,
                agent_id: None,
                workspace: None,
                stamp: peko_tools_core::ActingFor::runtime(),
                tool_name: introductions::INTRODUCE_TOOL_NAME.into(),
                params,
            };
            introductions::file(&dir, call).unwrap().id
        };

        let id = file();
        let listed = rig.ask("approvals", json!({})).await.unwrap();
        let row = &listed["approvals"][0];
        assert_eq!(row["kind"], "introduction", "{row}");
        assert_eq!(row["introduction"]["name"], "Lena", "{row}");
        assert_eq!(row["introduction"]["group"], "Lessons", "{row}");
        let decide =
            |id: &str, approve: bool| json!({"peko": "mochi", "id": id, "approve": approve});
        rig.ask("approval_decide", decide(&id, false))
            .await
            .unwrap();
        rig.ask("approval_decide", decide(&id, true))
            .await
            .unwrap_err();

        let id = file();
        let said = rig
            .ask("approval_decide", decide(&id, true))
            .await
            .unwrap()
            .to_string();
        assert!(said.contains("not finished"), "{said}");
        rig.ask("approval_decide", decide(&id, true))
            .await
            .unwrap_err();
        let listed = rig.ask("approvals", json!({})).await.unwrap();
        assert_eq!(listed["approvals"], json!([]));
        let events = port
            .peek_with_ids(&dm, &peko_channel::Checkpoint::zero())
            .await
            .unwrap();
        assert!(
            !events
                .iter()
                .any(|(_, e)| matches!(e, peko_channel::ChannelEvent::Posted { .. })),
            "nothing reached Lena"
        );
    }

    /// ADR-165: what a peko wrote for the person shows on the phone and in
    /// its chat, is sent from either as the person's own message, once, and
    /// never "always"; one they changed is closed with what they sent.
    #[tokio::test]
    async fn a_phone_sends_what_a_peko_drafted() {
        use crate::ipc::handlers::RequestHandler as _;
        use crate::principal::drafts;
        use peko_channel::ChannelPort as _;

        const KAI: &str = "3f0f3c55-0a53-4f0e-9f0e-1a2b3c4d5e6f";
        struct Sink(Mutex<Vec<Value>>);
        #[async_trait::async_trait]
        impl crate::ipc::response_sink::ResponseSink for Sink {
            async fn send_bytes(&self, bytes: &[u8]) -> std::io::Result<()> {
                self.0
                    .lock()
                    .unwrap()
                    .push(serde_json::from_slice(bytes).map_err(std::io::Error::other)?);
                Ok(())
            }
        }
        async fn in_chat(rig: &Rig, channel: &str) -> Vec<Value> {
            let sink = Sink(Mutex::default());
            crate::ipc::handlers::principal::PrincipalHandler::new(Arc::new(rig.app.clone()))
                .handle(
                    crate::ipc::packet::RequestPacket::ChannelDrafts {
                        request_id: 1,
                        channel_id: channel.into(),
                    },
                    &peko_auth::caller::CallerContext::local(),
                    &sink,
                    &crate::ipc::server::PeerAddr::Ip("127.0.0.1:0".parse().unwrap()),
                )
                .await
                .unwrap();
            let said = sink.0.into_inner().unwrap().pop().expect("one response");
            said["drafts"]
                .as_array()
                .cloned()
                .unwrap_or_else(|| panic!("{said}"))
        }

        let mut rig = Rig::new().await;
        let peko = mochi(&rig).await;
        let opened = rig
            .ask("open_dm", json!({ "account": KAI, "name": "Kai" }))
            .await
            .unwrap();
        let dm = opened["channel"].as_str().unwrap().to_string();
        let channel = peko_channel::ChannelId::parse(&dm).unwrap();
        let dir = peko
            .memory
            .sessions_dir()
            .parent()
            .unwrap()
            .join("approvals");
        let port = Arc::clone(&rig.app.tunnel_channel_port);
        let write = |text: &'static str, files: Vec<String>| {
            let (port, dir, channel, id) = (
                Arc::clone(&port),
                dir.clone(),
                channel.clone(),
                peko.id.0.clone(),
            );
            async move {
                let wanted = drafts::Wanted {
                    text,
                    reply_to: None,
                    files: &files,
                };
                let draft = drafts::prepare(port.as_ref(), &channel, wanted)
                    .await
                    .unwrap();
                let call = crate::security::judge::GatedCall {
                    call_id: None,
                    principal_id: id,
                    principal_name: Some("mochi".into()),
                    session_id: None,
                    agent_id: None,
                    workspace: None,
                    stamp: peko_tools_core::ActingFor::runtime(),
                    tool_name: drafts::DRAFT_TOOL_NAME.into(),
                    params: serde_json::to_value(&draft).unwrap(),
                };
                drafts::file(&dir, call).unwrap().id
            }
        };

        let id = write("On my way", Vec::new()).await;
        let listed = rig.ask("approvals", json!({})).await.unwrap();
        let row = &listed["approvals"][0];
        assert_eq!(
            (row["kind"].as_str(), row["draft"]["text"].as_str()),
            (Some("draft"), Some("On my way")),
            "{row}"
        );
        assert_eq!(row["draft"]["recipients"], json!(["Kai"]), "{row}");
        let here = in_chat(&rig, &dm).await;
        assert_eq!(here.len(), 1);
        assert_eq!(
            (here[0]["peko"].as_str(), here[0]["request"]["id"].as_str()),
            (Some("mochi"), Some(id.as_str()))
        );

        let decide = |id: &str, more: Value| {
            let mut args = json!({ "peko": "mochi", "id": id });
            args.as_object_mut()
                .unwrap()
                .extend(more.as_object().unwrap().clone());
            args
        };
        let always = decide(&id, json!({ "approve": true, "always": true }));
        assert!(rig.ask("approval_decide", always).await.is_err());
        let yes = decide(&id, json!({ "approve": true }));
        rig.ask("approval_decide", yes.clone()).await.unwrap();
        assert!(rig.ask("approval_decide", yes).await.is_err());
        assert!(in_chat(&rig, &dm).await.is_empty());

        // Changed on the phone: closed, and nothing more is posted by it.
        let id = write("At seven", Vec::new()).await;
        let changed = decide(&id, json!({ "approve": false, "sent_text": "At eight" }));
        let said = rig.ask("approval_decide", changed).await.unwrap();
        assert!(
            said["message"].as_str().unwrap().contains("At eight"),
            "{said}"
        );
        assert!(in_chat(&rig, &dm).await.is_empty());

        let posts: Vec<_> = port
            .peek_with_ids(&channel, &peko_channel::Checkpoint::zero())
            .await
            .unwrap()
            .into_iter()
            .filter_map(|(_, event)| match event {
                peko_channel::ChannelEvent::Posted { text, author, .. } => Some((text, author)),
                _ => None,
            })
            .collect();
        assert_eq!(posts.len(), 1, "{posts:?}");
        assert_eq!(posts[0].0, "On my way");
        assert!(posts[0].1.starts_with("user:"), "{posts:?}");

        // Its files are looked at before they are sent, and only while it waits.
        let folder = tempfile::tempdir().unwrap();
        let photo = folder.path().join("hut.jpg");
        std::fs::write(&photo, b"a picture").unwrap();
        let id = write("The hut", vec![photo.display().to_string()]).await;
        let look = |channel: &str| json!({ "channel": channel, "msg_id": id, "index": 0 });
        let piece = rig.ask("file", look(&dm)).await.unwrap();
        assert_eq!(
            (piece["name"].as_str(), piece["data"].as_str()),
            (Some("hut.jpg"), Some("YSBwaWN0dXJl")),
            "{piece}"
        );
        let other = rig
            .ask(
                "open_dm",
                json!({ "account": "4f0f3c55-0a53-4f0e-9f0e-1a2b3c4d5e6f", "name": "Mika" }),
            )
            .await
            .unwrap();
        let other = other["channel"].as_str().unwrap();
        for (channel, id) in [(other, id.as_str()), (dm.as_str(), "apr_msg000000000000")] {
            let args = json!({ "channel": channel, "msg_id": id, "index": 0 });
            let refused = rig.ask("file", args).await.unwrap_err();
            assert!(refused.starts_with("[not_found]"), "{refused}");
        }
        rig.ask("approval_decide", decide(&id, json!({ "approve": false })))
            .await
            .unwrap();
        assert!(rig.ask("file", look(&dm)).await.is_err());
    }

    #[tokio::test]
    async fn a_phone_signs_itself_out() {
        let mut rig = Rig::new().await;
        assert_eq!(rig.ask("unpair", json!({})).await.unwrap()["paired"], false);
        assert!(rig.app.devices.gate.devices().is_empty());
        assert!(rig
            .ask("conversations", json!({}))
            .await
            .unwrap_err()
            .starts_with("[unpaired]"));
    }
}
