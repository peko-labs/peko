//! Messages a peko drafts for its owner to send (ADR-165).
//!
//! A draft is an approval request of its own kind, `draft`. The peko
//! files it with the `Draft` tool; the owner sends it, edits it or
//! dismisses it, like any request of ADR-078 D7. What differs is what a
//! yes does: no tool call is replayed and no model runs. The runtime
//! posts exactly the message the owner saw, as the owner.
//!
//! - **The files are the ones shown.** They are copied into the
//!   conversation's file store when the draft is made, under their
//!   digest, and the digest is checked again before they are sent.
//! - **The people are the ones shown.** A group someone joined since is
//!   not written to.
//! - **Sent once.** The post's id is derived from the draft's, so a yes
//!   given twice, or again after the engine stopped between the post and
//!   the record of it, finds the message there.

use std::path::Path;

use anyhow::{Context as _, Result};
use chrono::Utc;
use peko_auth::ActorRef;
use peko_channel::{ActorInfo, ChannelEvent, ChannelId, ChannelPort, Checkpoint, PostMsg};
use peko_protocol::channel::Attachment;
use serde::{Deserialize, Serialize};

use super::owner_conversations::{local_owner, shown_name};
use super::policy_gate::{
    load_record, pending_records, save_record, ApprovalRecord, ApprovalStatus,
    APPROVAL_NOTICE_PREFIX, APPROVAL_TTL_HOURS, MAX_PENDING_PER_CONVERSATION,
};
use crate::principal::attachments;
use crate::security::judge::GatedCall;

/// The tool that files a draft, and the request's kind on the wire.
pub(crate) const DRAFT_TOOL_NAME: &str = "Draft";
pub(crate) const DRAFT_KIND: &str = "draft";

/// How a draft's id starts, so a decision on it is told from any other.
const REQUEST_ID_PREFIX: &str = "apr_msg";

/// Most drafts of an owner's own turns that wait in one conversation: a
/// greeting to each of their friends fits.
pub(crate) const MAX_OWNER_DRAFTS: usize = 20;

/// Most characters of a draft: a message's own limit on the phone.
pub(crate) const MAX_DRAFT_CHARS: usize = 32_000;

/// A drafted message, as the request holds it and the apps show it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Draft {
    /// The conversation it is for.
    pub channel: String,
    /// `dm` or `group`.
    pub conversation: String,
    /// The group's name, or the other person's.
    pub to: String,
    /// Everyone who would receive it, by name.
    pub recipients: Vec<String>,
    /// The same people by identity, for a group: who joined since is not
    /// among them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub members: Vec<String>,
    #[serde(default)]
    pub text: String,
    /// The `msg_id` of the message it replies to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<String>,
    /// Its files, in the conversation's file store on this computer.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<Attachment>,
    /// Once the owner edited it: the text they sent in its place.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sent_instead: Option<String>,
}

/// Whether `id` is a draft's.
pub(crate) fn is_draft_id(id: &str) -> bool {
    id.starts_with(REQUEST_ID_PREFIX)
}

/// Whether `record` is a drafted message.
pub(crate) fn is_draft(record: &ApprovalRecord) -> bool {
    record.call.tool_name == DRAFT_TOOL_NAME
}

/// Whether `record` is a draft the owner asked for themself. These have
/// their own limit and take no other request's place.
pub(crate) fn is_owners_draft(record: &ApprovalRecord) -> bool {
    is_draft(record) && record.call.stamp.is_owner()
}

/// The draft `record` holds, if it is one.
#[must_use]
pub fn draft_of(record: &ApprovalRecord) -> Option<Draft> {
    is_draft(record)
        .then(|| serde_json::from_value(record.call.params.clone()).ok())
        .flatten()
}

/// The request in words, for whoever shows only its summary: where it
/// goes, to whom, every file, and the whole text.
pub(crate) fn summary(draft: &Draft) -> String {
    let mut out = format!("Send to {}", destination(draft));
    for file in &draft.files {
        out.push_str(&format!("\n📎 {} ({} bytes)", file.name, file.size));
    }
    if !draft.text.is_empty() {
        out.push_str(&format!("\n\n{}", draft.text));
    }
    peko_tools_core::neutralize_runtime_tags(&out)
}

/// "Jun", or "“Trip” (Jun, Mika)".
fn destination(draft: &Draft) -> String {
    if draft.conversation == "group" {
        format!("“{}” ({})", draft.to, draft.recipients.join(", "))
    } else {
        draft.to.clone()
    }
}

/// What a caller of [`prepare`] asks for.
pub(crate) struct Wanted<'a> {
    pub text: &'a str,
    pub reply_to: Option<&'a str>,
    /// Absolute paths, already checked as a `Read` of each would be.
    pub files: &'a [String],
}

/// Everyone in `channel` but the owner, each once.
async fn others_in(port: &dyn ChannelPort, channel: &ChannelId) -> Result<Vec<ActorInfo>> {
    let me = port.actor_info(&local_owner()).await.identity_key;
    let mut others: Vec<ActorInfo> = port
        .participants(channel)
        .await?
        .into_iter()
        .filter(|member| member.identity_key != me)
        .collect();
    // The participants list the routes to a remote member beside it.
    let mut seen = std::collections::HashSet::new();
    others.retain(|member| seen.insert(member.identity_key.clone()));
    Ok(others)
}

/// Hold `wanted` as a message of the owner's to `channel`: check that the
/// owner can post it there and copy its files.
pub(crate) async fn prepare(
    port: &dyn ChannelPort,
    channel: &ChannelId,
    wanted: Wanted<'_>,
) -> Result<Draft> {
    let text = wanted.text.trim();
    anyhow::ensure!(
        !text.is_empty() || !wanted.files.is_empty(),
        "a draft needs `text` or `files`"
    );
    anyhow::ensure!(
        text.chars().count() <= MAX_DRAFT_CHARS,
        "a draft has at most {MAX_DRAFT_CHARS} characters"
    );
    let others = others_in(port, channel).await?;
    let group = matches!(
        port.conversation_kind(channel).await,
        Ok(peko_channel::ConversationKind::Group)
    );
    anyhow::ensure!(
        group || others.iter().all(|member| member.kind == "user"),
        "`{}` is your owner's conversation with a peko. A draft is for a person or a group",
        channel.as_str()
    );
    let recipients: Vec<String> = others.iter().map(shown_name).collect();
    // Hub ADR-021 D2: no card for a message that could not be sent.
    anyhow::ensure!(
        !port.is_closed_chat(channel).await,
        "your owner's chat with {} is closed, because they are no longer friends: nothing can be sent there",
        recipients.join(", ")
    );
    let to = if group {
        port.membership(channel)
            .await
            .ok()
            .map(|m| m.name.trim().to_string())
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| channel.as_str().to_string())
    } else {
        recipients.join(", ")
    };
    if let Some(parent) = wanted.reply_to {
        anyhow::ensure!(
            line_of_post(port, channel, parent).await?.is_some(),
            "`reply_to`: {parent} is not a message in {}",
            channel.as_str()
        );
    }
    let files = if wanted.files.is_empty() {
        Vec::new()
    } else {
        let limits = if attachments::crosses_runtimes(port, channel).await? {
            attachments::Limits::REMOTE
        } else {
            attachments::Limits::LOCAL
        };
        attachments::ingest_into_channel(&port.files_dir(channel).await?, wanted.files, limits)
            .await
            .map_err(|e| anyhow::anyhow!("{e}"))?
            .into_iter()
            .map(|file| Attachment {
                path: String::new(),
                ..file
            })
            .collect()
    };
    Ok(Draft {
        channel: channel.as_str().to_string(),
        conversation: if group { "group" } else { "dm" }.into(),
        to,
        recipients,
        members: if group {
            others.into_iter().map(|m| m.identity_key).collect()
        } else {
            Vec::new()
        },
        text: text.to_string(),
        reply_to: wanted.reply_to.map(str::to_string),
        files,
        sent_instead: None,
    })
}

/// The draft `record` holds for an app on this computer: each file's
/// `path` is its copy here, so the app can show what would be sent.
pub(crate) async fn shown(port: &dyn ChannelPort, record: &ApprovalRecord) -> Option<Draft> {
    let mut draft = draft_of(record)?;
    if let Some(channel) = ChannelId::parse(&draft.channel) {
        let channel = port.forwarded(&channel).await;
        draft.channel = channel.as_str().to_string();
        if let Ok(dir) = port.files_dir(&channel).await {
            for file in &mut draft.files {
                if let Some(path) = attachments::locate(None, Some(&dir), file) {
                    file.path = path.display().to_string();
                }
            }
        }
    }
    Some(draft)
}

/// The owner edited draft `id` and sent `text` themself. The draft keeps
/// it, for the peko to read; the decision that follows closes it.
pub(crate) fn sent_instead(dir: &Path, id: &str, text: &str) -> Result<()> {
    let mut record = load_record(dir, id).with_context(|| format!("No approval request {id}."))?;
    anyhow::ensure!(
        record.status == ApprovalStatus::Pending,
        "Request {id} was already decided."
    );
    let mut draft = draft_of(&record).with_context(|| format!("Request {id} holds no message."))?;
    draft.sent_instead = Some(text.trim().to_string());
    record.call.params = serde_json::to_value(&draft)?;
    save_record(dir, &record)
}

/// File `call`, whose arguments are a [`Draft`], for the owner. A turn
/// that is not the owner's (one sitting in) has at most one waiting for a
/// conversation: the new one takes the old one's place.
pub(crate) fn file(dir: &Path, call: GatedCall) -> Result<ApprovalRecord> {
    let owners = call.stamp.is_owner();
    let most = if owners {
        MAX_OWNER_DRAFTS
    } else {
        MAX_PENDING_PER_CONVERSATION
    };
    let mut waiting = 0;
    for record in pending_records(dir)
        .into_iter()
        .filter(|r| r.call.stamp.compartment == call.stamp.compartment)
    {
        if !owners && is_draft(&record) && !record.call.stamp.is_owner() {
            settle(dir, record, ApprovalStatus::Denied)?;
        } else if is_owners_draft(&record) == owners {
            waiting += 1;
        }
    }
    anyhow::ensure!(
        waiting < most,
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

/// Say in the owner's conversation with the peko that a draft waits.
/// Best effort: `approval_list` lists it either way.
pub(crate) async fn announce(record: &ApprovalRecord, draft: &Draft) {
    let peko = record.call.principal_name.as_deref().unwrap_or_default();
    let note = format!(
        "{APPROVAL_NOTICE_PREFIX} ({id}): a message drafted for you, not sent yet. {what}\n\nSend \
         or dismiss it in the Peko app, or with `peko approve {peko} {id}` / `peko deny {peko} \
         {id}`. Expires {exp}.",
        id = record.id,
        what = summary(draft),
        exp = record.expires_at.format("%Y-%m-%d %H:%M UTC"),
    );
    announce_note(record, &note).await;
}

/// Post `note` in the owner's conversation, marked as the request `record`.
pub(crate) async fn announce_note(record: &ApprovalRecord, note: &str) {
    let (Some(messenger), Some(owner)) = (
        crate::principal::messenger::global_messenger(),
        crate::security::owners::owner_of(&record.call.principal_id)
            .and_then(|owner| owner.parse::<ActorRef>().ok()),
    ) else {
        return;
    };
    let peko = record.call.principal_name.clone().unwrap_or_default();
    let mark = peko_protocol::channel::Notice::new(peko_protocol::channel::NOTICE_APPROVAL_NEEDED)
        .with("id", record.id.clone())
        .with("peko", peko);
    let delivered = crate::principal::peer_dm::RUNTIME_NOTICE
        .scope(
            Some(mark),
            messenger.deliver_note(
                &record.call.principal_id,
                &owner,
                note,
                None,
                peko_session::events::MessageSource::Agent,
                Some("approvals"),
            ),
        )
        .await;
    if !matches!(delivered, Ok(true)) {
        tracing::warn!(id = %record.id, "request stored; no owner conversation to announce it in");
    }
}

/// The id of the message draft `id` becomes.
fn post_id(id: &str) -> String {
    use sha2::Digest as _;
    let digest = sha2::Sha256::digest(format!("draft\n{id}").as_bytes());
    format!("msg_{}", &hex::encode(digest)[..32])
}

/// The line of the post `msg_id` in `channel`, if it is there.
async fn line_of_post(
    port: &dyn ChannelPort,
    channel: &ChannelId,
    msg_id: &str,
) -> Result<Option<String>> {
    Ok(port
        .peek_with_ids(channel, &Checkpoint::zero())
        .await?
        .into_iter()
        .find(|(_, event)| {
            matches!(event, ChannelEvent::Posted { msg_id: Some(held), .. } if held == msg_id)
        })
        .map(|(line, _)| line))
}

fn settle(
    dir: &Path,
    mut record: ApprovalRecord,
    status: ApprovalStatus,
) -> Result<ApprovalRecord> {
    record.status = status;
    save_record(dir, &record)?;
    Ok(record)
}

/// The owner's yes to draft `id`: post it as the owner, then mark it
/// sent. A post that fails leaves the draft waiting.
pub(crate) async fn send(dir: &Path, port: &dyn ChannelPort, id: &str) -> Result<ApprovalRecord> {
    // One at a time: the phone and the computer may both say yes.
    static SENDING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _one = SENDING.lock().await;
    let record = load_record(dir, id).with_context(|| format!("No approval request {id}."))?;
    anyhow::ensure!(
        record.status == ApprovalStatus::Pending,
        "Request {id} was already decided."
    );
    anyhow::ensure!(record.expires_at > Utc::now(), "Request {id} has expired.");
    anyhow::ensure!(
        record.digest == record.call.digest(),
        "Request {id} is not the one that was drafted."
    );
    let draft = draft_of(&record).with_context(|| format!("Request {id} holds no message."))?;
    let channel = ChannelId::parse(&draft.channel).context("The draft names no conversation.")?;
    // ADR-095 D7: a DM that moved since is reached by its old id.
    let channel = port.forwarded(&channel).await;
    let msg_id = post_id(id);
    if line_of_post(port, &channel, &msg_id).await?.is_none() {
        if draft.conversation == "group" {
            let joined: Vec<String> = others_in(port, &channel)
                .await?
                .iter()
                .filter(|member| !draft.members.contains(&member.identity_key))
                .map(shown_name)
                .collect();
            anyhow::ensure!(
                joined.is_empty(),
                "{} joined since you were shown this, so nothing was sent.",
                joined.join(", ")
            );
        }
        let files_dir = port.files_dir(&channel).await;
        for file in &draft.files {
            let held = files_dir
                .as_ref()
                .ok()
                .and_then(|dir| attachments::locate(None, Some(dir), file));
            anyhow::ensure!(
                match held {
                    Some(path) => is_file_shown(&path, file).await,
                    None => false,
                },
                "“{}” is no longer the file that was shown, so nothing was sent.",
                file.name
            );
        }
        let mut msg = match &draft.reply_to {
            Some(parent) => match line_of_post(port, &channel, parent).await? {
                Some(line) => PostMsg::reply(line, &draft.text),
                None => anyhow::bail!("The message this replies to is gone, so nothing was sent."),
            },
            None => PostMsg::root(&draft.text),
        };
        msg.msg_id = Some(msg_id);
        msg.attachments.clone_from(&draft.files);
        port.post(&channel, &local_owner(), msg)
            .await
            .map_err(|e| anyhow::anyhow!("It could not be sent: {e}"))?;
    }
    settle(dir, record, ApprovalStatus::Approved)
}

/// Whether the bytes at `path` are those of `file`.
async fn is_file_shown(path: &Path, file: &Attachment) -> bool {
    use sha2::Digest as _;
    let Ok(bytes) = tokio::fs::read(path).await else {
        return false;
    };
    file.sha256.as_deref() == Some(hex::encode(sha2::Sha256::digest(&bytes)).as_str())
}

/// What the peko and the owner's conversation read once it is decided.
pub(crate) fn outcome(record: &ApprovalRecord) -> Option<String> {
    let draft = draft_of(record)?;
    let to = peko_tools_core::neutralize_runtime_tags(&destination(&draft));
    let short = |text: &str| {
        let mut out: String = text.chars().take(120).collect();
        if out.len() < text.len() {
            out.push('…');
        }
        peko_tools_core::neutralize_runtime_tags(&out)
    };
    if let (Some(sent), ApprovalStatus::Denied) = (&draft.sent_instead, record.status) {
        return Some(format!(
            "✅ You changed the message drafted for {to} and sent this instead: {}",
            short(sent)
        ));
    }
    let text = short(&draft.text);
    match record.status {
        ApprovalStatus::Pending => None,
        ApprovalStatus::Approved => {
            Some(format!("✅ You sent the drafted message to {to}: {text}"))
        }
        ApprovalStatus::Denied => Some(format!(
            "🚫 You dismissed the message drafted for {to}. It was not sent: {text}"
        )),
    }
}
