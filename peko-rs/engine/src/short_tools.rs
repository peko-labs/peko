//! A delegated run starts with the tools such work uses in full and the
//! others in short: the name and the first sentence. The first call to a
//! short one is not run; from the next request on the run has its full
//! definition. All 37 definitions are about 90% of what such a run starts
//! with, and few runs use more than the ones kept in full.
//!
//! Which tools are in full is read from the history, so a run that goes on
//! later in the same session keeps what it had.
//!
//! A conversation has only the tools it seldom uses in short ([`RARE`]), and
//! its list never changes: the list comes before the whole conversation, so
//! a change would make the provider read all of it anew. The first call to
//! such a tool returns its full definition instead, and the next one runs.

use peko_message::{ContentBlock, LlmMessage, MessageRole};
use peko_provider_api::ToolDefinition;
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};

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

/// What a conversation has in short, each with what it is for. A tool the
/// peko should think of by itself (`Ask`, `Suggest`, `Draft`) is not here,
/// nor is `Access`: with it in short, a small model denied visitors the
/// wrong tool and answered what they may do without looking.
const RARE: [(&str, &str); 12] = [
    ("Browser", "A web browser, for pages `Fetch` cannot read: drawn by scripts, behind a sign-in, or on sites that turn automated requests away."),
    ("Changes", "The files your recent turns changed, and undoing a turn when your owner asks (\"undo that\", \"put my notes back\")."),
    ("Channel", "Group channels: create, invite, join, leave, members, invite links, a group's board of work, what wakes you there; your owner's conversations, and sitting in on one."),
    ("Computer", "Your owner's computer: its screen, mouse and keyboard."),
    ("Contacts", "Who you know and where you talk: list them, or find a person, peko or group by name and get their address."),
    ("Hub", "PekoHub as your owner: read, search and write posts, replies and deals, topics, saved searches, published pekos."),
    ("MCP", "Your MCP servers: their state, reconnecting, signing in, their resources and prompts."),
    ("Machines", "Run your file tools, `Bash` and `Computer` on another of your owner's computers that lends them to you."),
    ("ModelCall", "One model call without tools or session, charged to your budget."),
    ("Page", "Public web pages of your owner: publish an HTML file, ZIP or folder, list, restore or remove them."),
    ("Secret", "Ask your owner for a secret (a token, password, or API key) without it ever passing through the conversation."),
    ("Workflow", "Run a Python script from your `workflows/` folder; it can call your tools and run many agents at once."),
];

const FIRST: &str = "(Short form: the first call runs nothing and returns how to use it.)";

/// Shortens the [`RARE`] definitions in `tools`, always in the same way, and
/// returns what a call to each one that `messages` does not explain yet
/// answers. An explanation that a summary has replaced is given again.
///
/// The parameters keep their names and types: some providers let a model
/// write only parameters the definition has.
pub fn shorten_rare(
    tools: &mut [ToolDefinition],
    messages: &[LlmMessage],
) -> HashMap<String, String> {
    let mut answers = HashMap::new();
    for tool in tools {
        let Some((_, purpose)) = RARE.iter().find(|(name, _)| *name == tool.name) else {
            continue;
        };
        let heading = format!("Nothing ran yet. This is how `{}` works", tool.name);
        if !messages.iter().any(|message| explains(message, &heading)) {
            answers.insert(
                tool.name.clone(),
                format!(
                    "{heading}; call it again to use it.\n\n{}\n\nParameters: {}",
                    tool.description, tool.parameters
                ),
            );
        }
        tool.description = format!("{purpose} {FIRST}");
        tool.parameters = names_and_types(&tool.parameters);
    }
    answers
}

fn explains(message: &LlmMessage, heading: &str) -> bool {
    message.content.iter().any(|block| match block {
        ContentBlock::ToolResult { content, .. } => content
            .iter()
            .any(|part| matches!(part, ContentBlock::Text { text } if text.contains(heading))),
        _ => false,
    })
}

fn names_and_types(parameters: &Value) -> Value {
    let properties: Map<String, Value> = parameters["properties"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(name, property)| {
            let short = match property["type"].as_str() {
                Some("array") => json!({"type": "array", "items": {}}),
                Some(kind) => json!({"type": kind}),
                None => json!({}),
            };
            (name.clone(), short)
        })
        .collect();
    json!({"type": "object", "properties": properties})
}

/// Shortens the definitions in `tools` a run has no need of yet, and returns
/// what a call to each answers. Kept in full: [`IN_FULL`], tools of MCP servers (their owner
/// chose them), and any tool that `role` or the run's task names in
/// backticks or that the run has called. The order stays, so the start of
/// the list still comes from the provider's cache.
pub fn shorten(
    tools: &mut [ToolDefinition],
    role: &str,
    messages: &[LlmMessage],
) -> HashMap<String, String> {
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
    let mut short = HashMap::new();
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
        tool.parameters = json!({"type": "object", "properties": {}});
        short.insert(tool.name.clone(), answer(&tool.name));
    }
    short
}

/// What the first call to a delegated run's short tool returns.
fn answer(name: &str) -> String {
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
        let mut names: Vec<_> = shorten(&mut tools(), role, messages).into_keys().collect();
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
        assert!(!shorten(&mut list, "", &[]).contains_key("Cron"));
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

    #[test]
    fn a_rare_tool_explains_itself_once_and_the_list_never_changes() {
        let full: Vec<ToolDefinition> = ["Bash", "Hub"]
            .map(|name| ToolDefinition {
                name: name.into(),
                description: "Everything about it.".into(),
                parameters: json!({"type": "object", "required": ["path"], "properties": {
                    "path": {"type": "string", "description": "Where."},
                    "ids": {"type": "array", "items": {"type": "string"}},
                    "body": {"description": "Anything."}
                }}),
            })
            .into();
        let mut before = full.clone();
        let answers = shorten_rare(&mut before, &[]);
        assert_eq!(answers.keys().collect::<Vec<_>>(), ["Hub"]);
        assert!(answers["Hub"].contains("Everything about it."));
        assert!(answers["Hub"].contains(r#""required":["path"]"#));
        assert_eq!(before[0].description, full[0].description);
        assert!(before[1].description.ends_with(FIRST));
        assert_eq!(
            before[1].parameters,
            json!({"type": "object", "properties": {
                "path": {"type": "string"}, "ids": {"type": "array", "items": {}}, "body": {}
            }})
        );

        let told = LlmMessage::tool_result("1", "Hub", &answers["Hub"], false);
        let mut after = full.clone();
        assert!(shorten_rare(&mut after, &[told]).is_empty());
        assert_eq!(after[1].description, before[1].description);
        assert_eq!(after[1].parameters, before[1].parameters);

        // The same words from a person explain nothing.
        let said = LlmMessage::user(answers["Hub"].as_str());
        assert_eq!(shorten_rare(&mut full.clone(), &[said]).len(), 1);
    }
}
