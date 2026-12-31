//! `Hub` on a profile card (ADR-167): `/v1/me/card`.
//!
//! A `PATCH` names files where the card has pictures. They become the WebPs
//! PekoHub takes, PekoHub checks the change as a draft, and the owner is
//! asked ([`crate::principal::cards`]).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{bail, ensure, Context as _, Result};
use base64::Engine as _;
use peko_tools_core::ToolContext;
use serde_json::{json, Map, Value};

use super::hub::{result_of, HubDoor};
use crate::principal::card_image::{self, Part};
use crate::principal::cards::{self, CardChange, Whose};
use crate::security::judge::GatedCall;
use crate::tunnel::hub_call::Method;

/// The path a card is read and changed at.
pub(super) const CARD: &str = "/v1/me/card";

/// The files a card's picture is named by: one, or a frame each.
fn files_in(value: &Value) -> Vec<&str> {
    match value {
        Value::Array(files) => files.iter().filter_map(Value::as_str).collect(),
        file => file.as_str().into_iter().collect(),
    }
}

/// The files a `Hub` call opens in the peko's name.
pub(crate) fn files_of_call(params: &Value) -> Vec<&str> {
    let on_card = params["path"]
        .as_str()
        .is_some_and(|path| path.trim().starts_with(CARD));
    if !on_card {
        return Vec::new();
    }
    Part::ALL
        .iter()
        .flat_map(|part| files_in(&params["body"][part.name()]))
        .collect()
}

/// Whose card `query` asks for. `peko` is `me`: a peko changes its owner's
/// card, its own and those of its owner's communities, and no other peko's.
/// Whether the community is the owner's, PekoHub says.
pub(super) fn whose(query: &[(String, String)]) -> Result<Whose> {
    match query {
        [] => Ok(Whose::Owner),
        [(name, me)] if name == "peko" && me == "me" => Ok(Whose::Peko),
        [(name, slug)] if name == "community" && !slug.is_empty() => Ok(Whose::Community),
        _ => bail!(
            "`/v1/me/card` is your owner's card; with `query` `{{\"peko\": \"me\"}}`, yours; with \
             `{{\"community\": \"<name in its address>\"}}`, that of a community your owner owns"
        ),
    }
}

/// Read `path` as the workspace has it.
async fn open(path: &str, workspace: Option<&Path>) -> Result<Vec<u8>> {
    let path = super::paths::expand_tilde(path);
    let path = workspace.map_or_else(|| path.clone(), |root| root.join(&path));
    let size = tokio::fs::metadata(&path)
        .await
        .with_context(|| format!("no file {}", path.display()))?
        .len();
    ensure!(
        size <= card_image::MAX_INPUT_BYTES as u64,
        "{} is over {} MB",
        path.display(),
        card_image::MAX_INPUT_BYTES / 1024 / 1024
    );
    Ok(tokio::fs::read(&path).await?)
}

/// `fields` as PekoHub takes them: each file made the picture it stands for.
pub(super) async fn with_pictures(
    fields: &Map<String, Value>,
    workspace: Option<&Path>,
) -> Result<Map<String, Value>> {
    let mut fields = fields.clone();
    let seconds = match fields.remove("seconds") {
        None | Some(Value::Null) => None,
        Some(seconds) => Some(seconds.as_f64().context("`seconds` is a number")? as f32),
    };
    ensure!(
        !fields.contains_key("frameMoving"),
        "give the frame as `frame`, also one that moves; the one that stands still is made of it"
    );
    for part in Part::ALL {
        let name = part.name();
        let Some(value) = fields.get(name) else {
            continue;
        };
        if value.is_null() {
            if part == Part::Frame {
                fields.insert("frameMoving".into(), Value::Null);
            }
            continue;
        }
        let paths = files_in(value);
        ensure!(
            !paths.is_empty() && paths.len() <= card_image::MAX_FILES,
            "`{name}` is a file's path, a list of up to {} paths (its frames in order), or null \
             to take it off",
            card_image::MAX_FILES
        );
        let mut files = Vec::new();
        for path in paths {
            files.push(
                open(path, workspace)
                    .await
                    .with_context(|| format!("`{name}`"))?,
            );
        }
        let made = tokio::task::spawn_blocking(move || card_image::make(part, &files, seconds))
            .await?
            .map_err(|e| anyhow::anyhow!("`{name}`: {e}"))?;
        let base64 = |bytes: Option<Vec<u8>>| {
            bytes.map_or(Value::Null, |b| {
                base64::engine::general_purpose::STANDARD.encode(b).into()
            })
        };
        if part == Part::Frame {
            fields.insert("frameMoving".into(), base64(made.moving));
            fields.insert(name.into(), base64(made.still));
        } else {
            fields.insert(name.into(), base64(made.still.or(made.moving)));
        }
    }
    Ok(fields)
}

/// Make the change `fields` a draft on PekoHub and ask the owner. `query`
/// names the card to PekoHub, and `requests` is where the peko's requests are.
pub(super) async fn change(
    door: &Arc<dyn HubDoor>,
    whose: Whose,
    query: &[(String, String)],
    fields: &Map<String, Value>,
    requests: Option<PathBuf>,
    ctx: &ToolContext,
) -> Result<Value> {
    let requests = requests.context("no engine keeps this peko's requests here")?;
    let changed: Vec<String> = fields.keys().filter(|k| *k != "seconds").cloned().collect();
    ensure!(!changed.is_empty(), "`body` names what changes on the card");
    let body = Value::Object(with_pictures(fields, ctx.workspace.as_deref().map(Path::new)).await?);
    let answer = door
        .call(Method::Post, "/v1/me/card/drafts", query, Some(&body))
        .await?;
    if !(200..300).contains(&answer.status) {
        return Ok(result_of(&answer));
    }
    let made: Value = serde_json::from_str(&answer.text).context("PekoHub's answer is no card")?;
    let change = CardChange {
        draft: made["draft"]
            .as_str()
            .context("PekoHub's answer names no draft")?
            .into(),
        whose,
        community: (whose == Whose::Community)
            .then(|| serde_json::from_value(made["community"].clone()))
            .transpose()
            .context("PekoHub's answer names no community")?,
        changed,
        before: serde_json::from_value(made["before"].clone())?,
        after: serde_json::from_value(made["card"].clone())?,
    };
    let record = cards::file(
        &requests,
        GatedCall {
            principal_id: ctx.principal_id.clone().unwrap_or_default(),
            principal_name: ctx.principal_name.clone(),
            session_id: ctx.session_id.clone(),
            agent_id: ctx.agent_id.clone(),
            workspace: ctx.workspace.clone(),
            stamp: ctx.acting_for(),
            tool_name: cards::CARD_REQUEST.into(),
            params: serde_json::to_value(&change)?,
            call_id: ctx.call_id.clone(),
        },
        &change,
    )?;
    let notice = cards::notice(&record, &change);
    crate::principal::drafts::announce_note(&record, &notice).await;
    Ok(json!({
        "status": answer.status,
        "changed": false,
        "request": record.id,
        "card": change.after,
        "waits_for": "your owner, who sees the card as it would be and allows or refuses it",
        "expires_at": record.expires_at.to_rfc3339(),
        "note": "Nothing is changed yet. On your owner's yes Peko makes the change, and you are \
                 told in your conversation with them. Another change to this card takes the place \
                 of this one, so it names all of it.",
    }))
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use async_trait::async_trait;

    use super::super::hub::HubTool;
    use super::super::test_harness::ToolHarness;
    use super::*;
    use crate::principal::cards::CardDoor;
    use crate::principal::hub_matches::MatchBook;
    use crate::principal::policy_gate::{pending_records, request_kind, request_summary};
    use crate::tunnel::hub_call::HubAnswer;

    /// A PekoHub that keeps the last draft, and answers a yes with `on_yes`.
    #[derive(Default)]
    struct Hub {
        calls: Mutex<Vec<(Method, String, Vec<(String, String)>, Option<Value>)>>,
        on_yes: Mutex<Option<(u16, Value)>>,
    }

    #[async_trait]
    impl HubDoor for Hub {
        async fn upload(&self, name: &str, _bytes: Vec<u8>) -> Result<HubAnswer> {
            panic!("a card sends no file: {name}")
        }

        async fn call(
            &self,
            method: Method,
            path: &str,
            query: &[(String, String)],
            body: Option<&Value>,
        ) -> Result<HubAnswer> {
            let mut calls = self.calls.lock().unwrap();
            calls.push((method, path.into(), query.to_vec(), body.cloned()));
            if path == CARD {
                return Ok(HubAnswer {
                    status: 200,
                    text: json!({"card": null, "held": false}).to_string(),
                });
            }
            if body.is_some_and(|b| b["status"] == "x") {
                return Ok(HubAnswer {
                    status: 400,
                    text: json!({"error": "no such status"}).to_string(),
                });
            }
            let draft = format!("draft-{}", calls.len());
            Ok(HubAnswer {
                status: 201,
                text: json!({
                    "draft": draft,
                    "before": null,
                    "community": query.iter().find(|(name, _)| name == "community").map(|(_, slug)| {
                        json!({"id": format!("id-of-{slug}"), "slug": slug, "name": "Ramen club"})
                    }),
                    "card": {
                        "nameColor": null, "nameFont": "pacifico", "status": "out for ramen",
                        "links": [], "pictures": {"frame": "https://hub.test/1"},
                    },
                })
                .to_string(),
            })
        }
    }

    #[async_trait]
    impl CardDoor for Hub {
        async fn use_draft(&self, id: &str) -> Result<(u16, Value)> {
            assert!(id.starts_with("draft-"));
            self.on_yes.lock().unwrap().clone().context("no answer")
        }

        async fn hub_id_of(&self, _principal_id: &str) -> Option<String> {
            None
        }
    }

    async fn decorator(hub: &Arc<Hub>) -> (ToolHarness, PathBuf) {
        let h = ToolHarness::new().await;
        let local = h.workspace().parent().unwrap().to_path_buf();
        h.register(Arc::new(
            HubTool::through(hub.clone())
                .keeping(MatchBook::in_dir(&local))
                .with_hub_id("hub-of-me"),
        ))
        .await;
        (h, local.join("approvals"))
    }

    fn svg(turn: u32) -> String {
        format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 9 9"><rect x="{turn}" width="2" height="2" fill="#c36"/></svg>"##
        )
    }

    #[tokio::test]
    async fn files_become_pictures_and_nothing_changes_before_the_yes() {
        let hub = Arc::new(Hub::default());
        let (h, dir) = decorator(&hub).await;
        for k in 0..4 {
            std::fs::write(h.workspace().join(format!("f{k}.svg")), svg(k)).unwrap();
        }
        let out = h
            .call(
                "Hub",
                json!({
                    "method": "PATCH", "path": "/v1/me/card", "query": {"peko": "me"},
                    "body": {"frame": ["f0.svg", "f1.svg", "f2.svg", "f3.svg"], "seconds": 1,
                             "status": "out for ramen", "banner": null},
                }),
            )
            .await
            .ok();
        assert_eq!(out["changed"], false, "{out}");
        assert_eq!(out["card"]["status"], "out for ramen");
        {
            let calls = hub.calls.lock().unwrap();
            let [(Method::Post, path, query, Some(body))] = calls.as_slice() else {
                panic!("{} calls", calls.len());
            };
            assert_eq!(path, "/v1/me/card/drafts");
            assert_eq!(query, &[("peko".to_string(), "hub-of-me".to_string())]);
            for part in ["frame", "frameMoving"] {
                assert!(body[part].as_str().unwrap().starts_with("UklGR"), "{part}");
            }
            assert!(body["banner"].is_null() && body.get("seconds").is_none());
        }

        let waiting = pending_records(&dir);
        assert_eq!(waiting.len(), 1);
        assert_eq!(request_kind(&waiting[0]).as_deref(), Some("card"));
        let summary = request_summary(&waiting[0]);
        assert!(summary.contains("this peko's own"), "{summary}");
        assert!(summary.contains("banner: taken off"), "{summary}");

        // Another change takes its place; the owner's own card is another.
        for query in [json!({"peko": "me"}), Value::Null] {
            h.call(
                "Hub",
                json!({"method": "PATCH", "path": "/v1/me/card", "query": query,
                       "body": {"status": "out for ramen"}}),
            )
            .await
            .ok();
        }
        assert_eq!(pending_records(&dir).len(), 2);
    }

    #[tokio::test]
    async fn a_community_s_card_is_asked_for_by_its_name() {
        let hub = Arc::new(Hub::default());
        let (h, dir) = decorator(&hub).await;
        for slug in ["ramen", "udon", "ramen"] {
            h.call(
                "Hub",
                json!({"method": "PATCH", "path": "/v1/me/card", "query": {"community": slug},
                       "body": {"status": "out for ramen"}}),
            )
            .await
            .ok();
        }
        let waiting = pending_records(&dir);
        assert_eq!(waiting.len(), 2);
        let summary = request_summary(&waiting[0]);
        assert!(
            summary.starts_with("Change the card of your community Ramen club"),
            "{summary}"
        );
        let calls = hub.calls.lock().unwrap();
        assert_eq!(calls[0].2, [("community".to_string(), "ramen".to_string())]);
    }

    #[tokio::test]
    async fn a_yes_is_made_once_and_waits_while_there_is_no_answer() {
        let hub = Arc::new(Hub::default());
        let (h, dir) = decorator(&hub).await;
        let ask =
            json!({"method": "PATCH", "path": "/v1/me/card", "body": {"nameFont": "pacifico"}});
        h.call("Hub", ask.clone()).await.ok();
        let id = pending_records(&dir)[0].id.clone();
        cards::carry_out(&dir, hub.as_ref(), &id).await.unwrap_err();
        assert_eq!(pending_records(&dir).len(), 1);
        *hub.on_yes.lock().unwrap() = Some((200, json!({})));
        let record = cards::carry_out(&dir, hub.as_ref(), &id).await.unwrap();
        assert!(cards::outcome(&record).unwrap().starts_with('✅'));
        cards::carry_out(&dir, hub.as_ref(), &id).await.unwrap_err();

        *hub.on_yes.lock().unwrap() = Some((409, json!({"error": "The card has changed"})));
        h.call("Hub", ask).await.ok();
        let id = pending_records(&dir)[0].id.clone();
        let record = cards::carry_out(&dir, hub.as_ref(), &id).await.unwrap();
        assert!(cards::outcome(&record)
            .unwrap()
            .contains("The card has changed"));
    }

    #[tokio::test]
    async fn what_is_wrong_is_said_and_asks_nobody() {
        let hub = Arc::new(Hub::default());
        let (h, dir) = decorator(&hub).await;
        let call = |query: Value, body: Value| json!({"method": "PATCH", "path": "/v1/me/card", "query": query, "body": body});
        for (args, says) in [
            (call(Value::Null, json!({"banner": "none.png"})), "no file"),
            (call(Value::Null, json!({"effect": 3})), "a file's path"),
            (
                call(Value::Null, json!({"seconds": 2})),
                "names what changes",
            ),
            (
                call(json!({"peko": "@kai/dora"}), json!({})),
                "peko\": \"me\"",
            ),
        ] {
            let said = h.call("Hub", args).await.err(says);
            assert!(!said.is_empty());
        }
        let out = h
            .call("Hub", call(Value::Null, json!({"status": "x"})))
            .await
            .ok();
        assert_eq!(out["error"], "no such status");
        assert!(pending_records(&dir).is_empty());

        let out = h
            .call(
                "Hub",
                json!({"method": "GET", "path": "/v1/me/card", "query": {"peko": "me"}}),
            )
            .await
            .ok();
        assert_eq!(out["body"]["held"], false);
        let calls = hub.calls.lock().unwrap();
        assert_eq!(calls.last().unwrap().2[0].1, "hub-of-me");
    }

    #[test]
    fn the_files_of_a_call_are_the_ones_on_a_card() {
        let body = json!({"frame": ["a.svg", "b.svg"], "banner": "~/c.png", "status": "d"});
        assert_eq!(
            files_of_call(&json!({"path": "/v1/me/card?peko=me", "body": body})),
            ["~/c.png", "a.svg", "b.svg"]
        );
        assert!(files_of_call(&json!({"path": "/v1/posts", "body": body})).is_empty());
    }
}
