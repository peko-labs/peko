//! `peko_channel_read` / `peko_channel_send` — channel read + send tools.
//!
//! These are the agentic-loop entry points for PR-4a (read) and PR-5c
//! (send). The principal's agentic loop calls either on demand; the
//! audit ring buffer (PR-3c) observes every event regardless of
//! whether a tool fires. No daemon-side cross-principal reach — the
//! principal invokes the tool itself, so the boundary model stays
//! intact.
//!
//! ## Implementation
//!
//! Both are thin wrappers around the [`peko_channel::ChannelPort`]
//! trait (`peek` / `post` respectively). They pull `PrincipalId` out
//! of the [`ToolContext`] and use it as the `sender` argument, so the
//! principal boundary is enforced at the port call site (which has
//! its own `NotMember` check).
//!
//! ADR-066 P2: no capability gate — the membership check at the
//! port call site is the boundary; these tools do not gate further.

pub mod annotate;
pub mod ask;
pub mod attach;
pub mod block;
pub mod channel_read;
pub mod channel_send;
pub mod channel_tool;
pub mod contacts;
pub mod draft;
mod find;
mod introduce;
pub(crate) mod invite_links;
pub mod suggest;
pub use annotate::{AnnotateTool, ANNOTATE_TOOL_NAME};
pub use ask::{AskTool, ASK_TOOL_NAME};
pub use attach::{AttachTool, ATTACH_TOOL_NAME};
pub use block::{BlockTool, BLOCK_TOOL_NAME};
pub use channel_read::ChannelReadTool;
pub use channel_send::{
    ChannelSendArgs, ChannelSendResult, ChannelSendTool, CHANNEL_SEND_TOOL_NAME,
};
pub use channel_tool::{ChannelTool, CHANNEL_TOOL_NAME};
pub use draft::{DraftTool, DRAFT_TOOL_NAME};
pub use introduce::{IntroduceTool, INTRODUCE_TOOL_NAME};
pub use suggest::{SuggestTool, SUGGEST_TOOL_NAME};

/// The log line of the message `reference` names: a post's line `id` as it
/// is, or its `msg_id`. ChannelRead shows both, so a model copies either;
/// the log pages, threads and watches by line. `field` names the argument
/// in the error, as in "ChannelRead: since".
pub(crate) async fn line_of(
    port: &dyn peko_channel::ChannelPort,
    channel: &peko_channel::ChannelId,
    field: &str,
    reference: &str,
) -> anyhow::Result<String> {
    let reference = reference.trim();
    if reference.parse::<u64>().is_ok() {
        return Ok(reference.to_string());
    }
    match port.find_post(channel, reference).await {
        Ok(Some((line, _))) => Ok(line),
        Ok(None) => anyhow::bail!(
            "{field} {reference} is not a message in {}; use a post's `id` or `msg_id` from \
             ChannelRead",
            channel.as_str()
        ),
        // The call itself reports an unknown channel.
        Err(peko_channel::ChannelError::NotFound(_)) => Ok(reference.to_string()),
        Err(e) => anyhow::bail!("{field}: {e}"),
    }
}

/// The `msg_id` of the message `reference` names, by its `msg_id` or its
/// line `id`; the error is [`line_of`]'s.
pub(crate) async fn msg_id_of(
    port: &dyn peko_channel::ChannelPort,
    channel: &peko_channel::ChannelId,
    field: &str,
    reference: &str,
) -> anyhow::Result<String> {
    let reference = reference.trim();
    let Ok(line) = reference.parse::<u64>() else {
        return Ok(reference.to_string());
    };
    let page = port
        .peek_tail(channel, 1, Some(&line.saturating_add(1).to_string()))
        .await
        .map_err(|e| anyhow::anyhow!("{field}: {e}"))?;
    match page.events.into_iter().find(|(id, _)| id == reference) {
        Some((
            _,
            peko_channel::ChannelEvent::Posted {
                msg_id: Some(msg_id),
                ..
            },
        )) => Ok(msg_id),
        _ => anyhow::bail!(
            "{field} {reference} is not a message in {}; use a post's `id` or `msg_id` from \
             ChannelRead",
            channel.as_str()
        ),
    }
}

/// What runs now for a conversation: its own turn, or a helper that turn
/// started.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct AtWork {
    pub turn: bool,
    pub helper: bool,
}

impl AtWork {
    /// What another run of this peko that reads the conversation is told.
    pub(crate) fn note(self) -> Option<&'static str> {
        if self.turn {
            Some(
                "Your turn in this conversation is at work now, on what was asked here last and \
                 with helpers of its own. Leave that to it: do not answer it or start the same \
                 work.",
            )
        } else if self.helper {
            Some(
                "A helper that your turn in this conversation started is still at work, and its \
                 result goes there. Do not start the same work.",
            )
        } else {
            None
        }
    }
}

/// What runs now for the conversation `channel`.
pub(crate) async fn at_work(sessions_dir: &std::path::Path, channel: &str) -> AtWork {
    use crate::session::last_runs::{of_session, RunState};
    let metas = peko_session::manager::SessionManager::new()
        .with_sessions_dir_internal(sessions_dir)
        .list_all_sessions(false)
        .await
        .unwrap_or_default();
    at_work_in(&metas, channel, |id| {
        of_session(sessions_dir, id).is_some_and(|run| run.state_now() == RunState::Running)
    })
}

fn at_work_in(
    metas: &[peko_session::metadata::SessionMetadata],
    channel: &str,
    running: impl Fn(&str) -> bool,
) -> AtWork {
    let mut work = AtWork {
        turn: false,
        helper: false,
    };
    for meta in metas.iter().filter(|m| running(&m.session_id.as_str())) {
        // Up to the conversation it works for.
        let (mut at, mut steps) = (Some(meta), 0);
        while let Some(m) = at.filter(|_| steps < 32) {
            if let Some(of) = m.channel_id.as_deref() {
                if of == channel {
                    work.turn |= steps == 0;
                    work.helper |= steps > 0;
                }
                break;
            }
            at = m
                .parent_session_id
                .and_then(|id| metas.iter().find(|m| m.session_id == id));
            steps += 1;
        }
    }
    work
}

/// Whom the calling run's posts are marked as written for (ADR-134 D9):
/// `owner` only when it acts for the owner, no visitor started it, and it is
/// not the nightly memory pass.
pub(crate) fn acted_for(ctx: &peko_tools_core::ToolContext) -> Option<String> {
    let owner = crate::security::memory_gate::writes_for_owner(ctx.acting_for.as_ref()?);
    Some(if owner { "owner" } else { "visitor" }.to_string())
}

/// Build the principal-scoped `ChannelSend` tool for `caller_did`, using
/// the shared channel port and resolving the current cross-runtime context
/// per invocation. Caller identity and reply locks survive tunnel changes.
///
/// Returns `None` when the runtime has no channel port installed — the
/// tool is useless without one.
#[must_use]
pub fn build_channel_send_tool(
    tooling: &crate::tools::runtime::ToolingRuntime,
    caller_did: &str,
) -> Option<std::sync::Arc<dyn peko_tools_core::Tool>> {
    let port = tooling.services().channel_port()?;
    let tool = ChannelSendTool::new_local_only(port, caller_did.to_string())
        .with_services(std::sync::Arc::downgrade(tooling.services()));
    Some(std::sync::Arc::new(tool))
}

#[cfg(test)]
mod tests {
    use super::*;
    use peko_session::metadata::SessionMetadata;
    use peko_session::SessionId;

    #[test]
    fn a_conversations_turn_and_its_helpers_are_its_work() {
        let id = |n: u128| SessionId(uuid::Uuid::from_u128(n));
        let meta = |n, parent: Option<u128>, channel: Option<&str>| {
            let mut m = SessionMetadata::new(id(n), "root", "x");
            m.parent_session_id = parent.map(id);
            m.channel_id = channel.map(str::to_string);
            m
        };
        let metas = [
            meta(1, None, None),
            meta(2, Some(1), Some("dm_x")),
            meta(3, Some(2), None),
            meta(4, Some(3), None),
            meta(5, Some(1), None),
            meta(6, Some(5), None),
        ];
        let work = |n: u128, channel| {
            let at = id(n).as_str().clone();
            let work = at_work_in(&metas, channel, |s| s == at);
            (work.turn, work.helper)
        };
        assert_eq!(work(2, "dm_x"), (true, false));
        assert_eq!(work(4, "dm_x"), (false, true), "a helper's helper");
        assert_eq!(work(2, "dm_y"), (false, false));
        assert_eq!(work(6, "dm_x"), (false, false), "a round's own helper");
    }
}
