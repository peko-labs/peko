//! A delegated run starts with the tools such work uses in full and the
//! others in short: the name and the first sentence. The first call to a
//! short one is not run; from the next request on the run has its full
//! definition. All 37 definitions are about 90% of what such a run starts
//! with, and few runs use more than the ones kept in full.
//!
//! Which tools are in full is read from the history, so a run that goes on
//! later in the same session keeps what it had.

use peko_message::{ContentBlock, LlmMessage, MessageRole};
use peko_provider_api::ToolDefinition;
use std::collections::HashSet;

/// In full from the start: files, commands, the web, and what the worker
/// role is told to use.
const IN_FULL: [&str; 12] = [
    "Agent",
    "Ask",
    "Async",
    "Bash",
    "Edit",
    "Fetch",
    "Glob",
    "Grep",
    "Read",
    "Skill",
    "WebSearch",
    "Write",
];

const MORE: &str = "(Short form: call it with {} to see how to use it.)";

/// A definition up to this many characters is not worth shortening.
const SMALL: usize = 500;

/// Shortens the definitions in `tools` a run has no need of yet, and returns
/// their names. Kept in full: [`IN_FULL`], tools of MCP servers (their owner
/// chose them), and any tool that `role` or the run's task names in
/// backticks or that the run has called. The order stays, so the start of
/// the list still comes from the provider's cache.
pub fn shorten(
    tools: &mut [ToolDefinition],
    role: &str,
    messages: &[LlmMessage],
) -> HashSet<String> {
    let mut called = HashSet::new();
    let mut texts = vec![role];
    for message in messages {
        for block in &message.content {
            match block {
                ContentBlock::ToolCall { name, .. } => {
                    called.insert(name.as_str());
                }
                ContentBlock::Text { text }
                    if message.role == MessageRole::User
                        && !text.starts_with("<runtime-context>") =>
                {
                    texts.push(text);
                }
                _ => {}
            }
        }
    }
    let mut short = HashSet::new();
    for tool in tools {
        let quoted = format!("`{}`", tool.name);
        if IN_FULL.contains(&tool.name.as_str())
            || tool.name.starts_with("mcp__")
            || tool.description.len() + tool.parameters.to_string().len() <= SMALL
            || called.contains(tool.name.as_str())
            || texts.iter().any(|text| text.contains(&quoted))
        {
            continue;
        }
        tool.description = format!("{} {MORE}", first_sentence(&tool.description));
        tool.parameters = serde_json::json!({"type": "object", "properties": {}});
        short.insert(tool.name.clone());
    }
    short
}

/// What the first call to a short tool returns.
pub fn answer(name: &str) -> String {
    format!(
        "Nothing ran: this was the short form of `{name}`. Its full description and parameters \
         are in your tools now; call it again with them."
    )
}

fn first_sentence(text: &str) -> &str {
    let line = text.lines().next().unwrap_or_default();
    line.find(". ").map_or(line, |end| &line[..=end])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tools() -> Vec<ToolDefinition> {
        ["Bash", "Cron", "Page", "mcp__a__b"]
            .map(|name| ToolDefinition {
                name: name.into(),
                description: format!("Does a thing. And {}.", "more ".repeat(120)),
                parameters: serde_json::json!({"type": "object", "required": ["x"]}),
            })
            .into()
    }

    fn short(role: &str, messages: &[LlmMessage]) -> Vec<String> {
        let mut names: Vec<_> = shorten(&mut tools(), role, messages).into_iter().collect();
        names.sort();
        names
    }

    #[test]
    fn only_tools_the_run_has_no_need_of_yet_are_short() {
        let mut list = tools();
        shorten(&mut list, "", &[]);
        assert_eq!(list[0].description, tools()[0].description);
        assert_eq!(list[1].description, format!("Does a thing. {MORE}"));
        assert!(list[1].parameters.get("required").is_none());
        assert_eq!(
            list.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(),
            ["Bash", "Cron", "Page", "mcp__a__b"]
        );

        assert_eq!(short("", &[]), ["Cron", "Page"]);
        assert_eq!(short("Set it with `Cron`.", &[]), ["Page"]);
        assert_eq!(short("", &[LlmMessage::user("Use `Page`.")]), ["Cron"]);
        let context = LlmMessage::user("<runtime-context>\n`Page`\n</runtime-context>");
        assert_eq!(short("", &[context]), ["Cron", "Page"]);
    }

    #[test]
    fn a_small_definition_stays_as_it_is() {
        let mut list = tools();
        list[1].description = "Does a thing. And more.".into();
        assert!(!shorten(&mut list, "", &[]).contains("Cron"));
    }

    #[test]
    fn a_called_tool_is_in_full_from_then_on() {
        let call = LlmMessage {
            role: MessageRole::Assistant,
            content: vec![ContentBlock::ToolCall {
                id: "1".into(),
                name: "Cron".into(),
                arguments: serde_json::json!({}),
            }],
            ..Default::default()
        };
        assert_eq!(short("", &[call]), ["Page"]);
    }
}
