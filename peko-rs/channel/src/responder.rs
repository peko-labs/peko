//! `ChannelResponder` trait + a `Noop` impl.
//!
//! The trait is consumer-defined (lives here, NOT in `peko-engine`) so
//! the dep direction stays acyclic:
//!
//! - `peko-channel` declares the contract;
//! - `peko-channel::ChannelSubscriber` consumes it via
//!   `Arc<dyn ChannelResponder>`.
//!
//! Only the `Noop` impl ships in this crate. The production responder
//! (`GroupWakeResponder`) lives in the root crate
//! (`peko-rs/core/src/daemon/channel_binding.rs`) because driving a
//! turn needs the subagent executor — a root-only dependency this leaf
//! crate must not take.

use async_trait::async_trait;
use peko_protocol::channel::{ChannelEvent, ChannelId};
use peko_subject::PrincipalId;

use crate::port::TaskId;
use crate::Result;

// ---------------------------------------------------------------------------
// Trait
// ---------------------------------------------------------------------------

/// Callback the per-member subscription loop calls on every *new* event
/// (i.e. an event keyed strictly after the local cursor). The
/// implementation owns the "should I respond?" decision.
///
/// Naming choice: `consider_response` (vs. `respond`) — the polling
/// semantic is a "should I?" question, not a forced reply. Captures the
/// anti-loop inheritance from the multi-model subagent work
/// (`multi-model-subagents-phase2-shipped.md`): the responder may
/// decide to dispatch a subagent, drop the event, or post a
/// continuation, but it never forces an answer.
#[async_trait]
pub trait ChannelResponder: Send + Sync + 'static {
    /// Consider whether to respond to `ctx.event` posted in `ctx.channel`
    /// while acting as `ctx.principal`.
    async fn consider_response(&self, ctx: RespondCtx) -> Result<()>;
}

// ---------------------------------------------------------------------------
// Context
// ---------------------------------------------------------------------------

/// Per-call context passed to [`ChannelResponder::consider_response`].
///
/// `now` is the wall-clock instant at which the subscriber observed the
/// event (NOT the event's own `at` field — clocks can drift between
/// hosts and we want the responder to see its own time).
///
/// `event_id` is the triggering event's [`TaskId`] (its line number in
/// the LOCAL `events.jsonl`). Responders that post a reply thread it
/// via `PostMsg::reply(event_id, …)` so the anti-loop parent rule
/// (`parent.is_none()` on the trigger side) can tell replies from root
/// posts. Line numbers are runtime-local: a mirrored channel's line
/// numbers diverge from the source runtime's, so a `parent` value is
/// only meaningful in the log where the reply was written.
#[derive(Debug, Clone)]
pub struct RespondCtx {
    pub channel: ChannelId,
    pub principal: PrincipalId,
    pub event: ChannelEvent,
    pub event_id: TaskId,
    pub now: std::time::SystemTime,
    /// How many events follow this one in the same read of the log.
    /// More than zero means the subscriber is catching up: a responder
    /// may then gather what it would act on and act once, at the last
    /// event (ADR-128 D8).
    pub more: usize,
}

// ---------------------------------------------------------------------------
// Noop
// ---------------------------------------------------------------------------

/// `ChannelResponder` impl that does nothing. Production default
/// (audit observation runs alongside it via `ChannelMeter`); tests wrap
/// it in a counter to verify per-event fan-out.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopChannelResponder;

#[async_trait]
impl ChannelResponder for NoopChannelResponder {
    async fn consider_response(&self, _ctx: RespondCtx) -> Result<()> {
        Ok(())
    }
}

/// Whether `text` mentions `@<name>`: case-insensitive and not part of a
/// longer word (`@ada` is not mentioned by `@adam`; `@ada,` and `@ada.`
/// are mentions). Japanese and Chinese put no space around a name:
/// `@adaさん` and `ねえ@ada` mention `ada`.
pub fn mentions(text: &str, name: &str) -> bool {
    let name = name.trim().to_lowercase();
    if name.is_empty() {
        return false;
    }
    let text = text.to_lowercase();
    let needle = format!("@{name}");
    text.match_indices(&needle).any(|(at, _)| {
        text[..at]
            .chars()
            .next_back()
            .is_none_or(|c| !in_ascii_word(c) && c != '@')
            && ends_a_name(&name, &text[at + needle.len()..])
    })
}

/// Whether `text` speaks to `name` without mentioning it: a sentence that
/// starts "Ada, could you", and not "Ada says" or "@ada, could you".
pub fn calls_without_mention(text: &str, name: &str) -> bool {
    let name = name.trim().to_lowercase();
    let text = text.to_lowercase();
    !name.is_empty()
        && !mentions(&text, &name)
        && text.match_indices(&name).any(|(at, _)| {
            let before = text[..at].trim_end().chars().next_back();
            before.is_none_or(|c| ".!?:;\u{2014}。！？：".contains(c))
                && text[at + name.len()..].starts_with([',', ':', '、', '，', '：'])
        })
}

fn in_ascii_word(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '-'
}

/// Whether a name ends where `rest` begins. After a name in ASCII any
/// other script ends it; within one script only a sign or a space does.
fn ends_a_name(name: &str, rest: &str) -> bool {
    rest.chars().next().is_none_or(|c| {
        !in_ascii_word(c) && (name.ends_with(|n: char| n.is_ascii()) || !c.is_alphanumeric())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mentions_match_whole_names_case_insensitively() {
        for text in [
            "@self hi",
            "hi @Self",
            "ping @SELF, please",
            "(@self)",
            "@self.",
        ] {
            assert!(mentions(text, "self"), "{text}");
        }
        for text in ["self hi", "@selfish", "me@self", "@@self", "@sel"] {
            assert!(!mentions(text, "self"), "{text}");
        }
        assert!(
            !mentions("@ anything", ""),
            "an empty name is never mentioned"
        );
        assert!(mentions("cc @ada-lab", "ada-lab"));
    }

    #[test]
    fn a_name_needs_no_space_around_it_in_japanese() {
        for text in ["@mioさん、おすすめは？", "ねえ@mio教えて", "@Mio、お願い"] {
            assert!(mentions(text, "mio"), "{text}");
        }
        assert!(mentions("@ミオ、お願い", "ミオ"));
        assert!(!mentions("@ミオナ、お願い", "ミオ"));
    }

    #[test]
    fn someone_is_spoken_to_without_a_mention() {
        for text in [
            "Mio, could you look?",
            "Yes, that works. mio: which one?",
            "Mio、おすすめは？",
        ] {
            assert!(calls_without_mention(text, "mio"), "{text}");
        }
        for text in [
            "@mio, could you?",
            "Mio: @mio, could you?",
            "Mio recommends the garden.",
            "I'll ask Mio, then tell you.",
            "Hello.",
        ] {
            assert!(!calls_without_mention(text, "mio"), "{text}");
        }
    }
}
