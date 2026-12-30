//! `Attach` — share files in the run's conversation (ADR-088 D7).
//!
//! The counterpart of a user's attachments: the peko hands files to the
//! person it is talking to. Each file is copied into the workspace
//! (`attachments/<YYYY-MM-DD>/<8 hex>-<name>`, the same place and limits
//! as inbound attachments) and posted on the run's conversation channel
//! as the principal's own message, so clients show it beside the reply.
//!
//! ADR-094: in a conversation with anyone on another runtime or the Hub,
//! the files also go into the channel's file store under their digest,
//! within the remote limits, and the receiving runtime pulls the bytes.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use peko_auth::ActorRef;
use peko_channel::{ChannelId, ChannelPort, PostMsg};
use peko_subject::PrincipalId;
use peko_tools_core::{Tool, ToolContext};
use serde_json::json;

use crate::principal::attachments;

/// Wire name registered with the ToolingRuntime.
pub const ATTACH_TOOL_NAME: &str = "Attach";

/// Post files to the calling run's conversation.
pub struct AttachTool {
    port: Arc<dyn ChannelPort>,
}

impl AttachTool {
    #[must_use]
    pub fn new(port: Arc<dyn ChannelPort>) -> Self {
        Self { port }
    }
}

/// `raw` as an absolute path: `~` expanded, relative paths taken from
/// the workspace (as the file tools do).
pub(super) fn resolve(raw: &str, workspace: &Path) -> PathBuf {
    let path = crate::tools::builtin::paths::expand_tilde(raw);
    if path.is_absolute() {
        path
    } else {
        workspace.join(path)
    }
}

#[async_trait]
impl Tool for AttachTool {
    fn name(&self) -> &'static str {
        ATTACH_TOOL_NAME
    }

    fn description(&self) -> String {
        r#"Send files to the person you are talking to. Each file is copied into your workspace's `attachments/` folder and posted in this conversation as a message from you, with `text` as an optional caption; it appears beside your reply (images and SVG inline, audio and video playable, anything else opens in its app).

An `.html` file shows as a page (a chart, a table, a mockup): one self-contained file up to 2 MB; nothing loads from the network. The `peko` skill's `pages-in-chat` page says how to write one, with buttons that answer you; its `mods` page does so for a Peko Chat theme (`mod.toml`).

Up to 8 files per call, each up to 20 MB — or, when someone in the conversation is on another computer, each up to 10 MB and 25 MB in all. Only in a conversation (not in cron or internal work). In the result, `path` is your copy, and `reads_as` is how a PDF's text begins for whoever opens it: if that is not what you wrote, its font lacks those characters. An `.xlsx` is calculated before it is sent, so its formulas need no saved values, and `reads_as` is its first sheet as a phone shows it: take the totals you mention from there, and check that every row is there."#
            .to_string()
    }

    fn parameters(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {
                "paths": {
                    "type": "array",
                    "items": { "type": "string" },
                    "minItems": 1,
                    "maxItems": attachments::MAX_FILES,
                    "description": "Files to send: absolute, `~/…`, or relative to your workspace."
                },
                "text": {
                    "type": "string",
                    "description": "Optional caption posted with the files."
                }
            },
            "required": ["paths"]
        })
    }

    fn parallelizable(&self) -> bool {
        // A channel post: appends ordered lines, like ChannelSend.
        false
    }

    async fn execute(&self, _params: serde_json::Value) -> anyhow::Result<serde_json::Value> {
        Err(anyhow::anyhow!(
            "Attach requires a ToolContext (use execute_with_context)"
        ))
    }

    async fn execute_with_context(
        &self,
        params: serde_json::Value,
        ctx: &ToolContext,
    ) -> anyhow::Result<serde_json::Value> {
        let raw_paths: Vec<String> = params
            .get("paths")
            .and_then(|v| v.as_array())
            .ok_or_else(|| anyhow::anyhow!("Attach requires 'paths' (array of strings)"))?
            .iter()
            .map(|p| {
                p.as_str()
                    .map(str::to_string)
                    .ok_or_else(|| anyhow::anyhow!("Attach: every path must be a string"))
            })
            .collect::<anyhow::Result<_>>()?;
        anyhow::ensure!(!raw_paths.is_empty(), "Attach requires at least one path");
        let text = params
            .get("text")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .trim()
            .to_string();

        let principal = ctx
            .principal_id
            .as_deref()
            .filter(|p| !p.is_empty())
            .ok_or_else(|| anyhow::anyhow!("Attach requires a peko"))?;
        let workspace = ctx
            .workspace
            .as_deref()
            .filter(|w| !w.is_empty())
            .map(PathBuf::from)
            .ok_or_else(|| anyhow::anyhow!("Attach requires the peko's workspace"))?;
        let stamp = ctx.acting_for();
        let channel = stamp
            .compartment
            .channel()
            .and_then(ChannelId::parse)
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "Attach: this run is not in a conversation, so there is no one to send \
                     files to; mention the paths in your result instead"
                )
            })?;
        let remote = attachments::crosses_runtimes(self.port.as_ref(), &channel).await?;

        // The dispatcher checked each path as it checks a `Read`
        // (`floor::file_tool_targets`, ADR-113 D4).
        let paths: Vec<String> = raw_paths
            .iter()
            .map(|raw| resolve(raw, &workspace).display().to_string())
            .collect();
        let app = declares_app(&paths).await?;
        if remote {
            attachments::validate(&paths, attachments::Limits::REMOTE)
                .await
                .map_err(|e| anyhow::anyhow!("Attach: {e}"))?;
        }
        let mut copies = attachments::ingest(&workspace, &paths)
            .await
            .map_err(|e| anyhow::anyhow!("Attach: {e}"))?;
        for copy in copies
            .iter_mut()
            .filter(|c| is_workbook(Path::new(&c.path)))
        {
            let path = attachments::absolute(&workspace, copy);
            calculate(&path).await?;
            copy.size = tokio::fs::metadata(&path).await?.len();
        }
        // ADR-094: the bytes go to the channel's file store, where the
        // other runtimes pull them from.
        // An app's page (ADR-166) is served from there too, by its digest.
        let posted = if remote || app {
            let files_dir = self.port.files_dir(&channel).await?;
            attachments::share_with_channel(&files_dir, &workspace, copies.clone())
                .await
                .map_err(|e| anyhow::anyhow!("Attach: {e}"))?
        } else {
            copies.clone()
        };

        let mut msg = PostMsg::root(text).with_attachments(posted);
        msg.acted_for = super::acted_for(ctx);
        if let Some(via) = crate::tools::builtin::channel::channel_send::via_for_ctx(ctx).await {
            msg = msg.with_via(via);
        }
        let id = self
            .port
            .post(
                &channel,
                &ActorRef::from(&PrincipalId(principal.into())),
                msg,
            )
            .await
            .map_err(|e| anyhow::anyhow!("Attach to {} failed: {e}", channel.as_str()))?;

        let mut sent = Vec::new();
        for a in &copies {
            let path = attachments::absolute(&workspace, a);
            let mut file = json!({
                "name": a.name,
                "path": path.display().to_string(),
                "mime": a.mime,
                "size": a.size,
            });
            if let Some(text) = opening(&path).await {
                file["reads_as"] = json!(text);
            }
            sent.push(file);
        }
        Ok(json!({
            "success": true,
            "channel": channel.as_str(),
            "id": id,
            "attachments": sent,
            "note": super::channel_send::final_message_note(self.port.as_ref(), ctx).await,
        }))
    }
}

/// Whether one of `paths` is a page that saves data (ADR-166). One whose
/// declaration this computer could not serve is refused, so the peko
/// corrects it before anyone sees it.
async fn declares_app(paths: &[String]) -> anyhow::Result<bool> {
    let mut any = false;
    for path in paths.iter().map(Path::new).filter(|p| is_page(p)) {
        let shown = tokio::fs::metadata(path)
            .await
            .is_ok_and(|m| m.is_file() && m.len() <= crate::page_apps::MAX_PAGE_BYTES);
        if !shown {
            continue;
        }
        if let Ok(page) = tokio::fs::read_to_string(path).await {
            let app = crate::page_apps::declaration(&page)
                .map_err(|e| anyhow::anyhow!("Attach: {}: {e}", path.display()))?;
            any |= app.is_some();
        }
    }
    Ok(any)
}

fn is_page(path: &Path) -> bool {
    path.extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("html") || e.eq_ignore_ascii_case("htm"))
}

fn is_workbook(path: &Path) -> bool {
    path.extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("xlsx"))
}

/// Save the values of a workbook's formulas in it. One that cannot be
/// calculated, or takes too long, goes out as it is.
async fn calculate(path: &Path) -> std::io::Result<()> {
    const PATIENCE: std::time::Duration = std::time::Duration::from_secs(10);
    let file = path.to_path_buf();
    let work = tokio::task::spawn_blocking(move || crate::common::sheet::calculate(&file));
    if let Ok(Ok(Some(bytes))) = tokio::time::timeout(PATIENCE, work).await {
        tokio::fs::write(path, bytes).await?;
    }
    Ok(())
}

/// How the PDF or workbook at `path` begins for whoever opens it; `None` for
/// any other file.
async fn opening(path: &Path) -> Option<String> {
    if is_workbook(path) {
        let path = path.to_path_buf();
        return tokio::task::spawn_blocking(move || crate::common::sheet::preview(&path))
            .await
            .ok()?;
    }
    pdf_opening(path).await
}

/// How the text of the PDF at `path` begins, or why it has none; `None`
/// for any other file. A peko without a PDF tool writes one by hand, and
/// text its font lacks turns into other characters without an error.
async fn pdf_opening(path: &Path) -> Option<String> {
    const SHOWN: usize = 300;
    let bytes = tokio::fs::read(path).await.ok()?;
    if !crate::common::pdf::is_pdf(&bytes) {
        return None;
    }
    let text = match crate::common::pdf::text(bytes).await {
        Ok(text) => text,
        Err(why) => format!("({why})"),
    };
    Some(text.chars().take(SHOWN).collect())
}

#[cfg(test)]
mod tests {
    use crate::tools::builtin::test_harness::{Caller, ToolHarness, PRINCIPAL};
    use peko_channel::{ChannelEvent, Checkpoint};
    use peko_tools_core::{ActingFor, Compartment, Origin, Trust};
    use serde_json::json;

    fn in_conversation(channel: &str, trust: Trust) -> Caller {
        Caller::acting_for(ActingFor {
            origin_actor: None,
            actor: "user:local:local".into(),
            name: None,
            trust,
            compartment: Compartment::Conversation {
                channel: channel.into(),
            },
            origin: Origin::Ingress { channel: None },
            owner_request: false,
        })
    }

    /// A PDF's result shows the text its reader sees, so a peko notices
    /// when that is not what it wrote.
    #[tokio::test]
    async fn a_pdf_shows_how_its_text_reads() {
        let h = ToolHarness::new().await;
        let channel = h.channel(PRINCIPAL, "chat").await;
        let pdf = crate::common::pdf::sample(&["奈良 日帰りプラン"]);
        std::fs::write(h.workspace().join("plan.pdf"), pdf).unwrap();
        h.write("plan.md", "# Nara");
        let sheet =
            crate::common::sheet::sample(r#"<row r="1"><c r="A1"><f>1+1</f></c></row>"#, "");
        std::fs::write(h.workspace().join("costs.xlsx"), sheet).unwrap();
        let value = h
            .call_as(
                &in_conversation(channel.as_str(), Trust::Owner),
                "Attach",
                json!({"paths": ["plan.pdf", "plan.md", "costs.xlsx"]}),
            )
            .await
            .ok();
        let sent = value["attachments"].as_array().unwrap();
        let reads_as = sent[0]["reads_as"].as_str().unwrap();
        assert!(reads_as.contains("奈良 日帰りプラン"), "{reads_as}");
        assert!(sent[1].get("reads_as").is_none(), "{}", sent[1]);
        let reads_as = sent[2]["reads_as"].as_str().unwrap();
        assert_eq!(reads_as, "2 (=1+1)");
        assert!(value["note"].is_string(), "{value}");
    }

    /// The files are copied into the workspace and posted on the run's
    /// conversation as one message from the principal, caption included.
    #[tokio::test]
    async fn files_are_copied_and_posted_in_the_conversation() {
        let h = ToolHarness::new().await;
        let channel = h.channel(PRINCIPAL, "chat").await;
        h.write("out/chart.svg", "<svg xmlns='http://www.w3.org/2000/svg'/>");
        h.write("out/report.md", "# Q3");

        let value = h
            .call_as(
                &in_conversation(channel.as_str(), Trust::Owner),
                "Attach",
                json!({"paths": ["out/chart.svg", "out/report.md"], "text": "Here you go"}),
            )
            .await
            .ok();
        assert_eq!(value["channel"], channel.as_str());
        let sent = value["attachments"].as_array().unwrap();
        assert_eq!(sent.len(), 2);
        assert_eq!(sent[0]["name"], "chart.svg");
        assert_eq!(sent[0]["mime"], "image/svg+xml");
        let copy = std::path::Path::new(sent[0]["path"].as_str().unwrap());
        assert!(copy.starts_with(h.workspace().join("attachments")));
        assert!(std::fs::read_to_string(copy).unwrap().starts_with("<svg"));

        let posts: Vec<_> = h
            .channels
            .peek(&channel, &Checkpoint::default())
            .await
            .unwrap()
            .into_iter()
            .filter_map(|event| match event {
                ChannelEvent::Posted {
                    author,
                    text,
                    attachments,
                    ..
                } => Some((author, text, attachments)),
                _ => None,
            })
            .collect();
        assert_eq!(posts.len(), 1);
        let (author, text, attachments) = &posts[0];
        assert!(author.contains(PRINCIPAL), "{author}");
        assert_eq!(text, "Here you go");
        assert_eq!(attachments.len(), 2);
        assert!(attachments[1].path.starts_with("attachments/"));
        assert!(attachments[1].path.ends_with("-report.md"));
    }

    /// ADR-078: a non-owner run's call goes to the policy reviewer too
    /// (none is configured here, so it is refused).
    #[tokio::test]
    async fn non_owner_runs_go_to_the_policy_reviewer() {
        let h = ToolHarness::new().await;
        let channel = h.channel(PRINCIPAL, "chat").await;
        h.write("public/ok.txt", "ok");
        h.call_as(
            &in_conversation(channel.as_str(), Trust::Untrusted),
            "Attach",
            json!({"paths": ["public/ok.txt"]}),
        )
        .await
        .err("policy");
        assert!(!h.workspace().join("attachments").exists());
    }

    /// An untrusted run sends only files the owner's `ACCESS.toml` lets it
    /// read (ADR-113 D4).
    #[tokio::test]
    async fn untrusted_runs_send_only_files_they_may_read() {
        let h = ToolHarness::new().await;
        let channel = h.channel(PRINCIPAL, "chat").await;
        h.write(
            "ACCESS.toml",
            "version = 2\n[visitors]\nread = [\"public\"]\ncells = { Attach = \"allow\" }\n",
        );
        let outside = tempfile::tempdir().unwrap();
        let secret = outside.path().join("secret.txt");
        std::fs::write(&secret, "s").unwrap();
        h.write("inside.txt", "the owner's");
        h.write("public/price-list.txt", "fine");
        let visitor = in_conversation(channel.as_str(), Trust::Untrusted);
        for (path, refusal) in [
            (
                secret.display().to_string(),
                "outside this peko's workspace",
            ),
            ("inside.txt".into(), "not shared"),
        ] {
            let out = h
                .call_as(&visitor, "Attach", json!({"paths": [path]}))
                .await;
            assert!(
                !out.success && out.display.contains(refusal),
                "{}",
                out.display
            );
            assert!(!h.workspace().join("attachments").exists());
        }
        let out = h
            .call_as(
                &visitor,
                "Attach",
                json!({"paths": ["public/price-list.txt"]}),
            )
            .await;
        assert!(out.success, "{}", out.display);
        assert!(h.workspace().join("attachments").exists());
    }

    /// A page that saves data (ADR-166) is kept by its digest whoever is
    /// in the conversation, a peko reads what it holds, and one with a
    /// declaration nobody could use is not sent.
    #[tokio::test]
    async fn a_page_that_saves_data_can_be_served() {
        use crate::page_apps::{act, held, stored_app, Action, Person};
        let h = ToolHarness::new().await;
        let channel = h.channel(PRINCIPAL, "chat").await;
        let page = |lists: &str| {
            format!(r#"<script id="peko-app">{{"title": "Dinner", "lists": {lists}}}</script>"#)
        };
        h.write("bad.html", &page("{}"));
        h.write("poll.html", &page(r#"{"vote": {"per_person": 1}}"#));
        let caller = in_conversation(channel.as_str(), Trust::Owner);
        h.call_as(&caller, "Attach", json!({"paths": ["bad.html"]}))
            .await
            .err("1 to 10 lists");
        h.call_as(&caller, "Attach", json!({"paths": ["poll.html"]}))
            .await
            .ok();

        let events = h
            .channels
            .peek(&channel, &Checkpoint::default())
            .await
            .unwrap();
        let (post, msg_id, file) = events
            .iter()
            .find_map(|event| match event {
                ChannelEvent::Posted {
                    msg_id,
                    attachments,
                    ..
                } => Some((event, msg_id.clone()?, attachments.first()?.sha256.clone()?)),
                _ => None,
            })
            .expect("one post, its page by digest");
        let files_dir = h.channels.files_dir(&channel).await.unwrap();
        let app = stored_app(&files_dir, &file).unwrap();
        let owner = Person {
            address: "user:local:local".into(),
            owner: true,
        };
        let vote = Action::Add {
            list: "vote".into(),
            value: json!("thai"),
        };
        for (request, action) in [("r1", Action::Start), ("r2", vote)] {
            act(&files_dir, &msg_id, &file, &app, &owner, request, action).unwrap();
        }
        let apps = held(h.channels.as_ref(), &files_dir, post).await;
        assert_eq!(apps[0]["state"], "running");
        assert_eq!(apps[0]["lists"]["vote"][0]["value"], "thai");
        assert!(apps[0]["lists"]["vote"][0]["by"].is_string());
    }

    /// ADR-094: a conversation with a Hub account gets the files too —
    /// stored under their digest for the other runtime to pull, within
    /// the remote limits.
    #[tokio::test]
    async fn conversations_with_remote_members_get_files_by_digest() {
        let h = ToolHarness::new().await;
        let channel = h.channel(PRINCIPAL, "chat").await;
        h.channels
            .invite(
                &channel,
                &peko_subject::PrincipalId(PRINCIPAL.into()),
                &peko_auth::ActorRef::User(peko_subject::Route::hub("acct")),
            )
            .await
            .unwrap();
        h.write("ok.txt", "ok");
        let caller = in_conversation(channel.as_str(), Trust::Owner);
        h.call_as(&caller, "Attach", json!({"paths": ["ok.txt"]}))
            .await
            .ok();
        let posted = h
            .channels
            .peek(&channel, &Checkpoint::default())
            .await
            .unwrap()
            .into_iter()
            .find_map(|e| match e {
                ChannelEvent::Posted { attachments, .. } if !attachments.is_empty() => {
                    Some(attachments)
                }
                _ => None,
            })
            .unwrap();
        let digest = posted[0].sha256.clone().expect("a digest");
        let stored = h
            .channels
            .files_dir(&channel)
            .await
            .unwrap()
            .join(&digest)
            .join("ok.txt");
        assert_eq!(std::fs::read_to_string(stored).unwrap(), "ok");
        // The peko keeps its own copy as before.
        assert!(posted[0].path.starts_with("attachments/"));

        // Over the remote per-file limit: refused, nothing posted.
        let big = h.workspace().join("big.bin");
        std::fs::File::create(&big)
            .unwrap()
            .set_len(crate::principal::attachments::REMOTE_MAX_FILE_BYTES + 1)
            .unwrap();
        h.call_as(&caller, "Attach", json!({"paths": ["big.bin"]}))
            .await
            .err("another computer");
    }

    /// A missing file refuses the whole call before anything is posted.
    #[tokio::test]
    async fn a_bad_path_posts_nothing() {
        let h = ToolHarness::new().await;
        let channel = h.channel(PRINCIPAL, "chat").await;
        h.write("ok.txt", "ok");
        h.call_as(
            &in_conversation(channel.as_str(), Trust::Owner),
            "Attach",
            json!({"paths": ["ok.txt", "missing.txt"]}),
        )
        .await
        .err("cannot read attachment");
        let events = h
            .channels
            .peek(&channel, &Checkpoint::default())
            .await
            .unwrap();
        assert!(!events
            .iter()
            .any(|e| matches!(e, ChannelEvent::Posted { .. })));
    }

    /// A post with files is marked with whom its turn acted for, and a
    /// visitor's never as the owner.
    #[tokio::test]
    async fn the_post_says_whom_it_was_written_for() {
        let h = ToolHarness::new().await;
        let channel = h.channel(PRINCIPAL, "chat").await;
        h.write("public/a.txt", "a");
        let owner = in_conversation(channel.as_str(), Trust::Owner).acting_for;
        // Started by a visitor's post, though it runs with the owner's trust.
        let mut started_by_visitor = owner.clone();
        started_by_visitor.origin_actor = Some("visitor".into());
        for (stamp, expected) in [(owner, "owner"), (started_by_visitor, "visitor")] {
            h.call_as(
                &Caller::acting_for(stamp),
                "Attach",
                json!({"paths": ["public/a.txt"]}),
            )
            .await
            .ok();
            let events = h
                .channels
                .peek(&channel, &Checkpoint::default())
                .await
                .unwrap();
            let Some(ChannelEvent::Posted { acted_for, .. }) = events.last() else {
                panic!("{events:?}");
            };
            assert_eq!(acted_for.as_deref(), Some(expected));
        }
    }
}
