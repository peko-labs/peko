//! `peko call`: any request to the engine, as Peko Chat sends them.
//!
//! What `peko hub` is for PekoHub, for the engine: a way to the requests no
//! command covers, so that an agent of the owner's in a terminal can do what
//! Peko Chat can. The engine checks it like every other request.

use std::collections::BTreeSet;
use std::path::PathBuf;

use anyhow::{bail, ensure, Context, Result};
use clap::Args;
use peko_core::ipc::packet::{RequestPacket, ResponsePacket};
use peko_core::ipc::{schema::SCHEMA_JSON, DaemonClient};
use serde_json::{json, Map, Value};

/// `peko call channel_sit_in_set --body '{…}'`
#[derive(Args)]
pub struct CallArgs {
    /// The request's name, as `--list` shows it
    #[arg(required_unless_present = "list")]
    request: Option<String>,
    /// Its fields, as a JSON object
    #[arg(long, value_name = "JSON")]
    body: Option<String>,
    /// Read the fields from this file (`-` for standard input)
    #[arg(long, value_name = "PATH", conflicts_with = "body")]
    body_file: Option<PathBuf>,
    /// Show what the request does and takes, and send nothing
    #[arg(long, conflicts_with_all = ["body", "body_file"])]
    explain: bool,
    /// List every request
    #[arg(long, conflicts_with_all = ["request", "body", "body_file", "explain"])]
    list: bool,
}

pub async fn handle_call(args: CallArgs) -> Result<()> {
    if args.list {
        let lines: Vec<String> = requests()?.iter().map(line).collect();
        println!("{}", lines.join("\n"));
        return Ok(());
    }
    let name = args.request.context("Name a request")?;
    if args.explain {
        println!("{:#}", explained(&name)?);
        return Ok(());
    }
    ensure!(
        !peko_protocol::ipc::started_for_a_peko(),
        "`peko call` is for your owner and was run by a peko. Use your own tools"
    );
    let body = match args.body_file {
        Some(path) => Some(super::hub::read(&path)?),
        None => args.body,
    };
    let packet = packet(&name, body.as_deref())?;
    let client = DaemonClient::connect()
        .await
        .map_err(|_| anyhow::anyhow!("Peko is not running. Start it with `peko engine start`."))?;
    let mut answers = client.call(packet).await?;
    loop {
        let answer = answers
            .next()
            .await
            .context("The engine did not finish its answer")?;
        match &answer {
            ResponsePacket::Heartbeat { .. } => continue,
            ResponsePacket::Error { message, .. } => bail!("{message}"),
            _ => {}
        }
        let more = more_follow(&answer);
        let mut shown = serde_json::to_value(&answer)?;
        if let Some(fields) = shown.as_object_mut() {
            fields.remove("request_id");
        }
        println!("{shown}");
        if let ResponsePacket::Done {
            success: false,
            error,
            ..
        } = answer
        {
            bail!("{}", error.unwrap_or_else(|| "it did not succeed".into()));
        }
        if !more {
            return Ok(());
        }
    }
}

/// The request `name` with its fields. The engine's types say what is wrong
/// with them.
fn packet(name: &str, body: Option<&str>) -> Result<RequestPacket> {
    let mut fields: Map<String, Value> = match body {
        Some(text) => serde_json::from_str(text).context("The body is not a JSON object")?,
        None => Map::new(),
    };
    // A name that does not exist would read as a wrong body.
    explained(name)?;
    fields.insert("type".into(), json!(name));
    fields.insert("request_id".into(), json!(1));
    serde_json::from_value(fields.into())
        .with_context(|| format!("See what it takes with `peko call {name} --explain`"))
}

/// Whether the engine sends more after `answer`: a message's reply as it is
/// written, a conversation being watched, or a part of a long answer.
fn more_follow(answer: &ResponsePacket) -> bool {
    match answer {
        ResponsePacket::HubAnswered { more, .. } => *more,
        ResponsePacket::Text { .. }
        | ResponsePacket::PrincipalSent { .. }
        | ResponsePacket::PrincipalSentChunk { .. }
        | ResponsePacket::PrincipalSentThinking { .. }
        | ResponsePacket::PrincipalSentIteration { .. }
        | ResponsePacket::PrincipalSentToolStart { .. }
        | ResponsePacket::PrincipalSentToolEnd { .. }
        | ResponsePacket::PrincipalSentDone { .. }
        | ResponsePacket::PrincipalSentSuccessor { .. }
        | ResponsePacket::RunSummary { .. }
        | ResponsePacket::ChannelEventReceived { .. }
        | ResponsePacket::PrincipalLogAppended { .. }
        | ResponsePacket::PrincipalSentAppended { .. } => true,
        _ => false,
    }
}

fn schema() -> Result<Value> {
    serde_json::from_str(SCHEMA_JSON).context("Could not read the engine's schema")
}

fn requests() -> Result<Vec<Value>> {
    let mut schema = schema()?;
    match schema["$defs"]["RequestPacket"]["oneOf"].take() {
        Value::Array(requests) => Ok(requests),
        _ => bail!("The engine's schema lists no requests"),
    }
}

fn name_of(request: &Value) -> &str {
    request["properties"]["type"]["const"]
        .as_str()
        .unwrap_or_default()
}

/// A request's name and the first sentence of what it does.
fn line(request: &Value) -> String {
    let said = request["description"].as_str().unwrap_or_default();
    let said = said.split_whitespace().collect::<Vec<_>>().join(" ");
    let first = without_records(said.split(". ").next().unwrap_or_default());
    format!("{:<30}{first}", name_of(request))
        .trim_end()
        .to_string()
}

/// `text` without the design records it names, in front or in brackets.
fn without_records(text: &str) -> String {
    let mut rest = match text.split_once(": ") {
        Some((record, said)) if record.starts_with("ADR-") => said,
        _ => text,
    };
    let mut out = String::new();
    while let Some((before, (inside, after))) = rest
        .split_once(" (")
        .and_then(|(before, rest)| Some((before, rest.split_once(')')?)))
    {
        out.push_str(before);
        if !inside.contains("ADR-") {
            out.push_str(&format!(" ({inside})"));
        }
        rest = after;
    }
    out + rest
}

/// The request's part of the schema, with the types its fields name.
fn explained(name: &str) -> Result<Value> {
    let mut request = requests()?
        .into_iter()
        .find(|request| name_of(request) == name)
        .with_context(|| format!("There is no request `{name}`. `peko call --list` has them"))?;
    if let Some(fields) = request["properties"].as_object_mut() {
        fields.remove("type");
        fields.remove("request_id");
    }
    if let Some(required) = request["required"].as_array_mut() {
        required.retain(|field| field != "type" && field != "request_id");
    }
    let all = schema()?;
    let mut types = Map::new();
    let mut wanted = named_types(&request);
    while let Some(one) = wanted.pop_first() {
        let found = all["$defs"][&one].clone();
        for next in named_types(&found) {
            if next != one && !types.contains_key(&next) {
                wanted.insert(next);
            }
        }
        types.insert(one, found);
    }
    if !types.is_empty() {
        request["$defs"] = types.into();
    }
    Ok(request)
}

fn named_types(part: &Value) -> BTreeSet<String> {
    match part {
        Value::Object(fields) => fields
            .iter()
            .flat_map(|(key, value)| match value.as_str() {
                Some(to) if key == "$ref" => to
                    .strip_prefix("#/$defs/")
                    .map(str::to_string)
                    .into_iter()
                    .collect(),
                _ => named_types(value),
            })
            .collect(),
        Value::Array(parts) => parts.iter().flat_map(named_types).collect(),
        _ => BTreeSet::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_body_becomes_the_request_it_names() {
        let body = r#"{"channel_id": "dm_1", "on": "others", "principal": "ada"}"#;
        let asked = packet("channel_sit_in_set", Some(body)).unwrap();
        assert!(matches!(
            asked,
            RequestPacket::ChannelSitInSet { principal: Some(peko), .. } if peko == "ada"
        ));
        assert!(packet("channel_read_state", None).is_ok());
        let missing = packet("channel_sit_in_set", None).unwrap_err();
        assert!(format!("{missing:#}").contains("channel_id"), "{missing:#}");
        let unknown = packet("channel_sit", None).unwrap_err();
        assert!(unknown.to_string().contains("--list"), "{unknown}");
        assert!(packet("ping", Some("[]")).is_err());
        // The name on the command line counts, not one in the body.
        assert!(matches!(
            packet("ping", Some(r#"{"type": "shutdown", "force": true}"#)).unwrap(),
            RequestPacket::Ping { .. }
        ));
    }

    #[test]
    fn an_explanation_has_the_fields_and_their_types() {
        let add = explained("scheduled_add").unwrap();
        assert!(add["properties"]["deliver_at"].is_object());
        assert!(add["properties"]["request_id"].is_null());
        assert!(add["$defs"]["ScheduledTarget"].is_object());
    }

    #[test]
    fn every_request_is_listed_with_its_name() {
        let requests = requests().unwrap();
        assert!(requests.len() > 100);
        assert!(requests.iter().all(|one| !name_of(one).is_empty()));
        assert!(!requests.iter().any(|one| line(one).contains("ADR-")));
        assert_eq!(
            without_records("ADR-1 D2: a (`b`) c (ADR-2, ADR-3): d (e"),
            "a (`b`) c: d (e"
        );
    }
}
