//! Per-turn prompt rendering context and control banners.

use peko_provider_api::ToolDefinition;
use std::path::PathBuf;

/// Iteration counter state for the `{{iteration_budget}}` control surface.
///
/// This is a bare counter, not a budget: the loop has no iteration
/// ceiling and runs until natural completion (the model stops calling
/// tools), abort/interrupt, quota trip, or provider error. The section
/// doubles as the always-on heartbeat line of the runtime-context tail.
#[derive(Debug, Clone, Copy)]
pub struct IterationBudgetState {
    /// Current iteration number (1-indexed; the loop increments at top).
    pub iteration: usize,
}

impl IterationBudgetState {
    /// Render the section body (section header + counter line). Always
    /// rendered when `iteration_budget` is requested, even at iteration 1.
    #[must_use]
    pub fn render(&self) -> String {
        format!("## Iteration budget\nIteration {}.\n", self.iteration)
    }
}

/// Render the `{{quota_tripped}}` banner. Empty string when the trip
/// indicator is `false` (the template's `remove_missing=true` strips
/// the marker); otherwise the short advisory the LLM should see at the
/// moment the principal's quota first trips.
///
/// Mirrors `render_soft_cancel_section` (see `renderer.rs`) — both
/// single-shot banners render to empty unless their flag is set.
#[must_use]
pub fn render_quota_tripped_section() -> String {
    "## Quota tripped\n\
     The principal's quota was just tripped: model calls past it are refused until it \
     resets.\n"
        .to_string()
}

/// What a turn that answers a person's direct message is told until it has
/// posted or reacted there. Models tend to write "I'll look that up" beside
/// their first tool call and take it as said, so the person waited in
/// silence; the role says to speak first, but it is far up the prompt.
pub const SPEAK_FIRST: &str = "When you can answer without a tool, just answer: no `ChannelSend`. \
    Otherwise, before any other tool, call `ChannelSend` in the same response. For a quick job (a \
    reminder, a note, a list, one look-up), react: {\"react\": \"<one emoji>\", \"parent\": \"<id \
    of the message above>\"}; your answer follows in seconds. For longer work, say what you are \
    doing: {\"text\": \"<one short line>\"}. The person has heard nothing from you since they \
    wrote, and text beside a tool call reaches no one.";

/// [`SPEAK_FIRST`] for a turn whose history already has it: still said
/// where the peko acts, without the reasons.
const SPEAK_FIRST_AGAIN: &str = "The person has heard nothing from you since they wrote. Unless \
    you can answer without a tool, call `ChannelSend` before any other tool, in the same \
    response: {\"react\": \"<one emoji>\", \"parent\": \"<id of the message above>\"} for a quick \
    job, {\"text\": \"<one short line>\"} for longer work.";

/// The line that says how long the conversation was quiet before this turn.
/// The current time alone is not enough: among the other sections it is easy
/// to miss, and a "tomorrow" said last week is then taken for the day after
/// today.
#[must_use]
pub fn render_pause_section(minutes: i64) -> String {
    let (count, unit) = match minutes / 60 {
        hours @ ..48 => (hours, "hour"),
        hours => (hours / 24, "day"),
    };
    let plural = if count == 1 { "" } else { "s" };
    format!(
        "The message before this turn is from {count} {unit}{plural} ago. \"Today\" or \
         \"tomorrow\" said there counts from then, not from now."
    )
}

/// The reminder for `iteration`; `told` when the history holds
/// [`SPEAK_FIRST`] already.
///
/// Nothing on the second iteration: after one look-up a turn is mostly ready
/// to answer, and told to call `ChannelSend` there it posted its answer and
/// then ended with the same answer again.
#[must_use]
pub fn render_unheard_section(iteration: usize, told: bool) -> Option<&'static str> {
    match iteration {
        0 | 1 if told => Some(SPEAK_FIRST_AGAIN),
        0 | 1 => Some(SPEAK_FIRST),
        2 => None,
        _ => Some(
            "The person has still heard nothing from you: what you write beside a tool call is not \
             sent. When you can answer now, just answer: no `ChannelSend`. Otherwise call \
             `ChannelSend` together with your next calls.",
        ),
    }
}

/// The single typed input the renderer reads each iteration.
///
/// Built by [`AgenticLoop::run_inner`](crate::AgenticLoop)
/// at the top of every iteration and consumed exactly once by
/// [`PromptRenderer::render_for_iteration`](super::renderer::PromptRenderer::render_for_iteration).
///
/// Cheap to construct (mostly `Arc` clones). Holds no `&'static` references.
#[derive(Clone)]
pub struct TurnPromptContext {
    /// Principal runtime id (for hook dispatch).
    pub principal_id: String,
    /// Real session id for this run.
    pub session_id: String,
    /// Role name (for `{{role_name}}`; `{{agent_name}}` is a legacy
    /// alias rendered with the same value).
    pub role_name: String,
    /// Agent prompt body template (Markdown with `{{placeholder}}` tokens).
    pub body: String,
    /// ADR-052 D5 (T2): the nearest `AGENTS.md` discovered above the
    /// run's focus directory, as `(label, content)` where the label is
    /// the file's path. Rendered as the `## Project instructions`
    /// runtime-context tail section (explicitly labeled as
    /// environment-provided, below principal instructions in
    /// authority). `None` when no `AGENTS.md` is in scope — the change
    /// tracker then retracts the section.
    pub project_instructions: Option<(String, String)>,
    /// Workspace path (for `{{workspace}}`).
    pub workspace: PathBuf,
    /// Resolved model id for the LLM call this iteration (for `{{runtime}}`).
    pub resolved_model: String,
    /// Channel that triggered the LLM call (for `{{channel}}`).
    pub channel: String,
    /// Thinking level (for `{{thinking_level}}`).
    pub thinking_level: String,
    /// Sandbox status (for `{{sandbox}}`).
    pub sandbox_enabled: bool,
    /// Configured model aliases (for `{{model_aliases}}`).
    pub model_aliases: Vec<String>,

    /// Peer-conversation DM channel id (peer-ingress turns only),
    /// rendered into the `{{session_context}}` section as the channel
    /// that reaches the user. `None` for non-conversation runs.
    pub conversation_channel: Option<String>,
    /// Whom the run acts for (ADR-078). Forwarded to the prompt-section
    /// providers, which render it as the `<acting-for>` block.
    pub acting_for: Option<peko_tools_core::ActingFor>,

    // ---- Control surfaces ----
    /// Iteration counter state (`None` ⇒ `{{iteration_budget}}` not rendered).
    pub iteration_budget: Option<IterationBudgetState>,
    /// The person this turn answers has heard nothing from it yet: it is a
    /// direct message ([`Self::answers_a_person`]) and the run has not
    /// sent anything there with `ChannelSend`. Rendered by [`render_unheard_section`].
    pub unheard: bool,
    /// How long the conversation was quiet before this turn, when that was
    /// long. Set on the first iteration. Rendered by [`render_pause_section`].
    pub paused_minutes: Option<i64>,
    /// Quota-tripped rising-edge flag (`false` ⇒ `{{quota_tripped}}` not
    /// rendered). Set by `build_turn_context` on the iteration the
    /// principal's `QuotaMeter` first trips; cleared on subsequent
    /// iterations until quota rolls over and trips again. Single-shot so
    /// the banner doesn't spam the prompt every turn while the run
    /// stays tripped. Full quota state (counters, limits, window) is
    /// available via the `Session` tool's `status` action — see
    /// `QuotaSnapshot`.
    pub quota_tripped: bool,
    /// Soft-cancel pending flag (`false` ⇒ `{{soft_cancel}}` not rendered).
    pub soft_cancel_pending: bool,

    /// Tool definitions resolved by the loop for this iteration. The
    /// renderer does NOT consume this field — tool catalogs travel
    /// exclusively on the wire as the `tools[]` JSON-schema array,
    /// built by `ToolingSeam::list_tool_definitions`. Kept on the
    /// typed context so hook handlers can introspect the visible set
    /// if they need to.
    pub tool_definitions: Vec<ToolDefinition>,
}

impl TurnPromptContext {
    /// Whether the run answers a person's message in a direct message and
    /// can post there. Not a group, where silence is often right, nor a
    /// turn that a peko, a schedule or a finished job started.
    #[must_use]
    pub fn answers_a_person(&self) -> bool {
        self.conversation_channel
            .as_deref()
            .is_some_and(|channel| channel.starts_with("dm_"))
            && self.acting_for.as_ref().is_some_and(|by| {
                by.actor.starts_with("user:")
                    && matches!(by.origin, peko_tools_core::Origin::Ingress { .. })
            })
            && self
                .tool_definitions
                .iter()
                .any(|tool| tool.name == "ChannelSend")
    }
}

/// Whether `call` posts or reacts in the conversation `channel` of a run
/// acting for `by`. An edit notifies no one, so it is not heard.
#[must_use]
pub fn posts_here(
    call: &peko_message::ContentBlock,
    channel: Option<&str>,
    by: Option<&peko_tools_core::ActingFor>,
) -> bool {
    let peko_message::ContentBlock::ToolCall {
        name, arguments, ..
    } = call
    else {
        return false;
    };
    let to = arguments.get("to").and_then(|to| to.as_str()).unwrap_or("");
    name == "ChannelSend"
        && arguments.get("edit").is_none_or(|edit| edit.is_null())
        && (to.is_empty()
            || channel == Some(to)
            || by.is_some_and(|by| by.actor == to || (to == "owner" && by.is_owner())))
}

#[cfg(test)]
mod tests {
    use super::*;
    use peko_tools_core::{ActingFor, Origin, Trust};

    fn owner() -> ActingFor {
        ActingFor {
            actor: "user:local:local".into(),
            trust: Trust::Owner,
            origin: Origin::Ingress { channel: None },
            ..ActingFor::unattributed()
        }
    }

    #[test]
    fn only_a_post_or_reaction_here_is_heard() {
        let call =
            |name: &str, arguments: serde_json::Value| peko_message::ContentBlock::ToolCall {
                id: "c".into(),
                name: name.into(),
                arguments,
            };
        let here =
            |call: &peko_message::ContentBlock| posts_here(call, Some("dm_1"), Some(&owner()));
        let json = serde_json::json!({"text": "On it."});
        assert!(here(&call("ChannelSend", json.clone())));
        assert!(!here(&call("Bash", json)));
        let react = serde_json::json!({"react": "👀", "parent": "msg_1"});
        assert!(here(&call("ChannelSend", react)));
        let edit = serde_json::json!({"edit": "msg_1", "text": "Done."});
        assert!(!here(&call("ChannelSend", edit)));
        for (to, heard) in [("dm_1", true), ("owner", true), ("chan_2", false)] {
            let args = serde_json::json!({"to": to, "text": "Hi", "brief": "none"});
            assert_eq!(here(&call("ChannelSend", args)), heard, "{to}");
        }
    }

    #[test]
    fn iteration_budget_render_is_bare_counter() {
        let s = IterationBudgetState { iteration: 3 };
        let rendered = s.render();
        assert!(rendered.contains("## Iteration budget"));
        assert!(rendered.contains("Iteration 3."));
        // No ceiling language — the loop has no iteration cap.
        assert!(!rendered.contains(" of "));
        assert!(!rendered.contains("Approaching limit"));
        assert!(!rendered.contains("Stop and finalize"));
    }

    #[test]
    fn quota_tripped_section_renders_banner() {
        // The trip banner is the rising-edge payload the renderer
        // substitutes into `{{quota_tripped}}`. Mirrors the soft-cancel
        // pattern: empty when the flag is false, advisory when true.
        let rendered = render_quota_tripped_section();
        assert!(rendered.contains("## Quota tripped"));
        assert!(rendered.contains("refused until it"));
    }
}
