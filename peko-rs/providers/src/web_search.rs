//! The search a model provider hosts, asked for one answer (ADR-103 D6):
//! Anthropic's `web_search` tool on the Messages API and OpenAI's on the
//! Responses API. One request outside any conversation, whose reply holds
//! the answer and the pages it cites.

use peko_message::TokenUsage;
use serde_json::{json, Value};

use crate::catalog::ApiFormat;

/// Searches one question may make.
const MAX_SEARCHES: u32 = 4;
const MAX_OUTPUT_TOKENS: u32 = 4_000;
const MAX_SOURCES: usize = 12;

/// What a search came back with.
#[derive(Debug, Default)]
pub struct Found {
    pub answer: String,
    /// `(title, url)`, the pages the answer cites first.
    pub sources: Vec<(String, String)>,
    /// How many searches the provider reports.
    pub searches: u64,
    pub usage: TokenUsage,
}

impl Found {
    fn add_source(&mut self, item: &Value) {
        let Some(url) = item.get("url").and_then(Value::as_str) else {
            return;
        };
        let title = item.get("title").and_then(Value::as_str).unwrap_or(url);
        if self.sources.len() < MAX_SOURCES && !self.sources.iter().any(|(_, u)| u == url) {
            self.sources.push((title.to_string(), url.to_string()));
        }
    }
}

fn array<'a>(value: &'a Value, key: &str) -> impl Iterator<Item = &'a Value> {
    value
        .get(key)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
}

/// The request of `format`: its path under the base URL, and its body.
/// `None` when `format` has no hosted search. A ChatGPT `plan` (ADR-115)
/// must stream and takes no limits.
pub(crate) fn request(
    format: ApiFormat,
    model: &str,
    question: &str,
    plan: bool,
    time_zone: Option<&str>,
) -> Option<(&'static str, Value)> {
    let place = time_zone.map(|zone| json!({"type": "approximate", "timezone": zone}));
    let mut tool = match format {
        ApiFormat::AnthropicMessages => json!({
            "type": "web_search_20250305", "name": "web_search", "max_uses": MAX_SEARCHES,
        }),
        ApiFormat::OpenAiResponses => json!({"type": "web_search"}),
        ApiFormat::OpenaiCompletions => return None,
    };
    if let Some(place) = place {
        tool["user_location"] = place;
    }
    Some(match format {
        ApiFormat::AnthropicMessages => (
            "/v1/messages",
            json!({
                "model": model,
                "max_tokens": MAX_OUTPUT_TOKENS,
                "messages": [{"role": "user", "content": question}],
                "tools": [tool],
            }),
        ),
        _ => {
            let mut body = json!({
                "model": model,
                "instructions": "Answer the question from a web search.",
                "input": [{"role": "user", "content": [
                    {"type": "input_text", "text": question}]}],
                "tools": [tool],
                "tool_choice": "required",
                "store": false,
                "stream": plan,
            });
            if !plan {
                body["max_output_tokens"] = json!(MAX_OUTPUT_TOKENS);
                body["max_tool_calls"] = json!(MAX_SEARCHES);
            }
            ("/responses", body)
        }
    })
}

/// Read a Messages API reply: text blocks, their citations, and the results
/// of each search.
fn read_anthropic(reply: &Value) -> Found {
    let mut found = Found::default();
    for block in array(reply, "content") {
        if block["type"] == "text" {
            found
                .answer
                .push_str(block["text"].as_str().unwrap_or_default());
            for citation in array(block, "citations") {
                found.add_source(citation);
            }
        }
    }
    for block in array(reply, "content") {
        // A failed search has an error object where the results would be.
        if block["type"] == "web_search_tool_result" && block["content"].is_array() {
            found.searches += 1;
            for result in array(block, "content") {
                found.add_source(result);
            }
        }
    }
    found
}

/// Read a Responses API reply: the message's text and URL citations.
fn read_openai(reply: &Value) -> Found {
    let mut found = Found::default();
    for item in array(reply, "output") {
        match item["type"].as_str() {
            Some("web_search_call") if item["action"]["type"] != "open_page" => {
                found.searches += 1;
            }
            Some("message") => {
                for part in array(item, "content") {
                    found
                        .answer
                        .push_str(part["text"].as_str().unwrap_or_default());
                    for note in array(part, "annotations") {
                        found.add_source(note);
                    }
                }
            }
            _ => {}
        }
    }
    found
}

/// Read the reply to [`request`].
pub(crate) fn read(format: ApiFormat, reply: &Value) -> Found {
    let mut found = match format {
        ApiFormat::AnthropicMessages => read_anthropic(reply),
        _ => read_openai(reply),
    };
    let tokens = |key: &str| reply["usage"][key].as_u64().unwrap_or(0);
    let (input, output) = (tokens("input_tokens"), tokens("output_tokens"));
    found.usage = TokenUsage {
        input,
        output,
        total: input + output,
        ..Default::default()
    };
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_an_anthropic_reply() {
        let found = read_anthropic(&json!({"content": [
            {"type": "text", "text": "Let me look. "},
            {"type": "server_tool_use", "id": "s1", "name": "web_search", "input": {"query": "q"}},
            {"type": "web_search_tool_result", "tool_use_id": "s1", "content": [
                {"type": "web_search_result", "url": "https://a.example/1", "title": "A",
                 "encrypted_content": "x"},
                {"type": "web_search_result", "url": "https://b.example/2", "title": "B",
                 "encrypted_content": "y"}]},
            {"type": "web_search_tool_result", "tool_use_id": "s2",
             "content": {"type": "web_search_tool_result_error", "error_code": "unavailable"}},
            {"type": "text", "text": "It opens at 9.", "citations": [
                {"type": "web_search_result_location", "url": "https://b.example/2",
                 "title": "B", "cited_text": "9"}]}
        ]}));
        assert_eq!(found.answer, "Let me look. It opens at 9.");
        assert_eq!(found.searches, 1);
        let urls: Vec<_> = found.sources.iter().map(|(_, u)| u.as_str()).collect();
        assert_eq!(urls, ["https://b.example/2", "https://a.example/1"]);
    }

    #[test]
    fn reads_an_openai_reply() {
        let found = read_openai(&json!({"output": [
            {"type": "reasoning", "summary": []},
            {"type": "web_search_call", "status": "completed",
             "action": {"type": "search", "query": "q"}},
            {"type": "web_search_call", "status": "completed",
             "action": {"type": "open_page", "url": "https://a.example/1"}},
            {"type": "message", "content": [{"type": "output_text", "text": "It opens at 9.",
             "annotations": [{"type": "url_citation", "url": "https://a.example/1", "title": "A",
                              "start_index": 0, "end_index": 5},
                             {"type": "url_citation", "url": "https://a.example/1", "title": "A",
                              "start_index": 6, "end_index": 9}]}]}
        ]}));
        assert_eq!(found.answer, "It opens at 9.");
        assert_eq!(found.searches, 1);
        assert_eq!(
            found.sources,
            [("A".to_string(), "https://a.example/1".to_string())]
        );
    }

    #[test]
    fn asks_each_provider_for_its_own_search() {
        let zone = Some("Asia/Tokyo");
        let (path, body) = request(ApiFormat::AnthropicMessages, "m", "q", false, zone).unwrap();
        assert_eq!(path, "/v1/messages");
        assert_eq!(body["tools"][0]["type"], "web_search_20250305");
        assert_eq!(body["tools"][0]["user_location"]["timezone"], "Asia/Tokyo");
        let (path, body) = request(ApiFormat::OpenAiResponses, "m", "q", true, None).unwrap();
        assert_eq!(path, "/responses");
        assert_eq!(body["tools"], json!([{"type": "web_search"}]));
        assert_eq!(
            (&body["store"], &body["stream"]),
            (&json!(false), &json!(true))
        );
        // A ChatGPT plan takes a list only.
        assert!(body["input"].is_array());
        assert!(body.get("max_output_tokens").is_none());
        assert!(request(ApiFormat::OpenaiCompletions, "m", "q", false, None).is_none());
    }
}
