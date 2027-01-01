//! `Draft` — a message for the owner to send (ADR-165).
//!
//! The peko writes it, the owner sends it. The tool files a request of
//! kind `draft` ([`crate::principal::drafts`]) and returns at once.
//!
//! Who may draft: a run acting for the owner, to any conversation the
//! owner has with people; and a turn sitting in on a conversation
//! (ADR-155 D4), to that conversation and without files, since its words
//! come from a message someone else wrote.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use peko_channel::{ChannelId, ChannelPort};
use peko_tools_core::{Tool, ToolContext};
use serde_json::json;

use crate::principal::{attachments, drafts};
use crate::security::judge::GatedCall;

/// Wire name registered with the ToolingRuntime.
pub const DRAFT_TOOL_NAME: &str = drafts::DRAFT_TOOL_NAME;

/// File messages for the owner to send.
pub struct DraftTool {
    port: Arc<dyn ChannelPort>,
    /// The peko's approval requests.
    requests: PathBuf,
}

impl DraftTool {
    /// `local` is the peko's local folder, where its requests are kept.
    #[must_use]
    pub fn new(port: Arc<dyn ChannelPort>, local: &Path) -> Self {
        Self {
            port,
            requests: local.join("approvals"),
        }
    }
}

fn text_of<'a>(params: &'a serde_json::Value, key: &str) -> Option<&'a str> {
    params
        .get(key)
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn files_of(params: &serde_json::Value) -> Vec<&str> {
    params["files"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(serde_json::Value::as_str)
        .collect()
}

#[async_trait]
impl Tool for DraftTool {
    fn name(&self) -> &'static str {
        DRAFT_TOOL_NAME
    }

    fn description(&self) -> String {
        format!(
            r#"Write a message for your owner to send, as themself, in one of their conversations with people: a direct message or a group. You do not send it. Your owner sees it in that conversation, as a suggested message under the others, and in yours with them: its text, its files and who would get it, with buttons to send, edit or dismiss it. Nobody else sees a draft. Once sent, it is an ordinary message of your owner's; nothing in it says that you wrote it.

This call returns when the draft is stored, before your owner has decided: at that point nothing has been sent. You are told in your conversation with your owner what they decided. A draft lapses after 24 hours, and up to {} wait at once.

Files are copied when you call: later changes to them do not change the draft.

Works for a turn acting for your owner, on any conversation of theirs with a person or a group (`Channel` `conversations` lists them), whether or not you are a member; and for a turn sitting in on a conversation, on that conversation, without files, where a new draft takes the place of the one still waiting.

Up to {} characters and {} files of 20 MB, or 10 MB each and 25 MB in all when someone there is on another computer."#,
            drafts::MAX_OWNER_DRAFTS,
            drafts::MAX_DRAFT_CHARS,
            attachments::MAX_FILES,
        )
    }

    fn parameters(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {
                "to": {
                    "type": "string",
                    "description": "The conversation's id (`dm_…`, `chan_…` or `group:<slug>`). Default: this turn's own conversation, which cannot be your owner's chat with you."
                },
                "text": {
                    "type": "string",
                    "description": "The message, in your owner's voice. All of it goes to the recipients as written; nothing in it is only for your owner. Needed unless there are files."
                },
                "files": {
                    "type": "array",
                    "items": { "type": "string" },
                    "maxItems": attachments::MAX_FILES,
                    "description": "Files to send with it: absolute, `~/…`, or relative to your workspace."
                },
                "reply_to": {
                    "type": "string",
                    "description": "The message in that conversation it replies to: its `msg_id` or `id` from ChannelRead."
                }
            }
        })
    }

    fn parallelizable(&self) -> bool {
        // Read-modify-write of the waiting requests: calls apply in order.
        false
    }

    async fn resolve_call(
        &self,
        params: &serde_json::Value,
        _ctx: &ToolContext,
    ) -> anyhow::Result<Option<serde_json::Value>> {
        anyhow::ensure!(
            text_of(params, "text").is_some() || !files_of(params).is_empty(),
            "Draft requires 'text' or 'files'"
        );
        Ok(None)
    }

    async fn execute(&self, _params: serde_json::Value) -> anyhow::Result<serde_json::Value> {
        Err(anyhow::anyhow!(
            "Draft requires a ToolContext (use execute_with_context)"
        ))
    }

    async fn execute_with_context(
        &self,
        params: serde_json::Value,
        ctx: &ToolContext,
    ) -> anyhow::Result<serde_json::Value> {
        let principal = ctx
            .principal_id
            .as_deref()
            .filter(|p| !p.is_empty())
            .ok_or_else(|| anyhow::anyhow!("Draft requires a peko"))?;
        let stamp = ctx.acting_for();
        let named = text_of(&params, "to").or_else(|| stamp.compartment.channel());
        let channel = named.and_then(ChannelId::parse).ok_or_else(|| {
            anyhow::anyhow!(
                "Draft: name the conversation with `to` (`dm_…`, `chan_…` or `group:<slug>`)"
            )
        })?;
        // ADR-095 D7: an id kept from before a DM moved still reaches it.
        let channel = self.port.forwarded(&channel).await;
        let files = files_of(&params);
        if crate::principal::sit_in::is_sit_in_turn(principal, &channel, ctx) {
            anyhow::ensure!(
                files.is_empty(),
                "Draft: a turn sitting in on a conversation drafts text only; what it reads is \
                 someone else's. Your owner can ask you for the files in your own conversation"
            );
        } else {
            anyhow::ensure!(
                stamp.is_owner(),
                "Draft: only a turn acting for your owner, or one sitting in on that \
                 conversation, drafts messages for them; this turn acts for {}",
                crate::security::floor::shown_actor(&stamp.actor)
            );
            anyhow::ensure!(
                crate::principal::owner_conversations::owner_is_in(
                    self.port.as_ref(),
                    principal,
                    &channel
                )
                .await,
                "Draft: your owner is not in a conversation `{}` on this computer",
                channel.as_str()
            );
        }
        let workspace = ctx
            .workspace
            .as_deref()
            .filter(|w| !w.is_empty())
            .map(PathBuf::from)
            .ok_or_else(|| anyhow::anyhow!("Draft requires the peko's workspace"))?;
        // The dispatcher checked each path as it checks a `Read`
        // (`floor::file_tool_targets`).
        let paths: Vec<String> = files
            .into_iter()
            .map(|raw| {
                super::attach::resolve(raw, &workspace)
                    .display()
                    .to_string()
            })
            .collect();
        let reply_to = match text_of(&params, "reply_to") {
            Some(on) => {
                Some(super::msg_id_of(self.port.as_ref(), &channel, "Draft: reply_to", on).await?)
            }
            None => None,
        };
        let draft = drafts::prepare(
            self.port.as_ref(),
            &channel,
            drafts::Wanted {
                text: text_of(&params, "text").unwrap_or_default(),
                reply_to: reply_to.as_deref(),
                files: &paths,
            },
        )
        .await
        .map_err(|e| anyhow::anyhow!("Draft: {e:#}"))?;
        let record = drafts::file(
            &self.requests,
            GatedCall {
                principal_id: principal.to_string(),
                principal_name: ctx.principal_name.clone(),
                session_id: ctx.session_id.clone(),
                agent_id: ctx.agent_id.clone(),
                workspace: ctx.workspace.clone(),
                stamp: stamp.clone(),
                tool_name: DRAFT_TOOL_NAME.into(),
                params: serde_json::to_value(&draft)?,
                call_id: ctx.call_id.clone(),
            },
        )
        .map_err(|e| anyhow::anyhow!("Draft: {e:#}"))?;
        drafts::announce(&record, &draft).await;
        Ok(json!({
            "draft": record.id,
            "sent": false,
            "waits_for": "your owner, who sends, edits or dismisses it",
            "channel": draft.channel,
            "recipients": draft.recipients,
            "files": draft.files.iter().map(|f| json!({"name": f.name, "size": f.size})).collect::<Vec<_>>(),
            "expires_at": record.expires_at.to_rfc3339(),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::principal::policy_gate::{pending_records, request_kind, request_summary};
    use crate::tools::builtin::test_harness::{Caller, ToolHarness, PRINCIPAL};
    use peko_channel::{ChannelEvent, Checkpoint};
    use peko_tools_core::{ActingFor, Compartment, Origin, Trust};

    fn requests(h: &ToolHarness) -> PathBuf {
        h.workspace().parent().unwrap().join("approvals")
    }

    fn visitor_in(channel: &ChannelId) -> Caller {
        Caller::acting_for(ActingFor {
            origin_actor: None,
            actor: "user:hub:jun".into(),
            name: None,
            trust: Trust::Untrusted,
            compartment: Compartment::Conversation {
                channel: channel.as_str().into(),
            },
            origin: Origin::Ingress { channel: None },
            owner_request: false,
        })
    }

    /// Text, author and file names of every post in `channel`.
    async fn posts(h: &ToolHarness, channel: &ChannelId) -> Vec<(String, String, Vec<String>)> {
        h.channels
            .peek_with_ids(channel, &Checkpoint::zero())
            .await
            .unwrap()
            .into_iter()
            .filter_map(|(_, event)| match event {
                ChannelEvent::Posted {
                    text,
                    author,
                    attachments,
                    ..
                } => Some((
                    text,
                    author,
                    attachments.into_iter().map(|a| a.name).collect(),
                )),
                _ => None,
            })
            .collect()
    }

    /// ADR-165 §5.1, §5.2: nothing is posted until the owner sends; then
    /// the owner's own message is, with the bytes that were shown, once.
    #[tokio::test]
    async fn an_owner_run_drafts_and_a_yes_posts_what_was_shown_once() {
        let h = ToolHarness::new().await;
        let (dm, _) = h.person_dm("jun").await;
        let file = h.write("hut.txt", "as shown");
        let owner = Caller::default();
        let drafted = h
            .call_as(
                &owner,
                "Draft",
                json!({"to": dm.as_str(), "text": "Here is the booking.", "files": ["hut.txt"]}),
            )
            .await
            .ok();
        assert_eq!(drafted["sent"], false);
        assert!(posts(&h, &dm).await.is_empty(), "nothing is posted yet");

        let dir = requests(&h);
        let waiting = pending_records(&dir);
        assert_eq!(waiting.len(), 1);
        assert_eq!(request_kind(&waiting[0]).as_deref(), Some("draft"));
        let summary = request_summary(&waiting[0]);
        assert!(
            summary.contains("hut.txt") && summary.contains("Here is the booking."),
            "{summary}"
        );

        std::fs::write(&file, "changed afterwards").unwrap();
        let id = drafted["draft"].as_str().unwrap();
        let (one, two) = tokio::join!(
            drafts::send(&dir, h.channels.as_ref(), id),
            drafts::send(&dir, h.channels.as_ref(), id)
        );
        assert!(
            one.is_ok() != two.is_ok(),
            "one yes sends, the other is told"
        );
        let sent = posts(&h, &dm).await;
        assert_eq!(sent.len(), 1, "{sent:?}");
        assert_eq!(sent[0].0, "Here is the booking.");
        assert!(
            !sent[0].1.contains(PRINCIPAL),
            "it is the owner's: {sent:?}"
        );
        assert_eq!(sent[0].2, ["hut.txt"]);
        let draft = drafts::draft_of(&waiting[0]).unwrap();
        let held = attachments::locate(
            None,
            Some(&h.channels.files_dir(&dm).await.unwrap()),
            &draft.files[0],
        )
        .unwrap();
        assert_eq!(std::fs::read_to_string(held).unwrap(), "as shown");
        assert!(pending_records(&dir).is_empty());
    }

    /// The card names who would get it: someone who joined the group since
    /// does not, and the draft still waits.
    #[tokio::test]
    async fn a_group_someone_joined_since_is_not_written_to() {
        let h = ToolHarness::new().await;
        h.person_dm("jun").await; // the peko is this person's
        let creator = peko_subject::PrincipalId("prin_other".into());
        let group = h.channel(&creator.0, "Trip").await;
        let add = |who: &str| {
            let who = peko_subject::ActorRef::User(who.into());
            let (channels, creator, group) = (h.channels.clone(), creator.clone(), group.clone());
            async move { channels.invite(&group, &creator, &who).await.unwrap() }
        };
        add("local").await;
        let owner = Caller::default();
        let dir = requests(&h);
        let words = json!({"to": group.as_str(), "text": "We meet at nine."});
        let before = h.call_as(&owner, "Draft", words.clone()).await.ok();
        add("hub:ken").await;
        let refused = drafts::send(&dir, h.channels.as_ref(), before["draft"].as_str().unwrap())
            .await
            .unwrap_err()
            .to_string();
        assert!(
            refused.contains("ken joined since you were shown this"),
            "{refused}"
        );
        assert!(posts(&h, &group).await.is_empty());
        assert_eq!(pending_records(&dir).len(), 1, "the owner still decides");

        // One made now names them, and goes out.
        let after = h.call_as(&owner, "Draft", words).await.ok();
        drafts::send(&dir, h.channels.as_ref(), after["draft"].as_str().unwrap())
            .await
            .unwrap();
        assert_eq!(posts(&h, &group).await.len(), 1);
    }

    /// A person only the owner talks with is found by name, with where to
    /// write, and a post that cannot go there says how it can: the peko
    /// that was told neither said it could not reach them.
    #[tokio::test]
    async fn a_peko_finds_who_its_owner_talks_with_and_how_to_write_to_them() {
        let h = ToolHarness::new().await;
        let (dm, jun) = h.person_dm("jun").await;
        h.store
            .register_actor(
                &jun,
                Some("jun"),
                None,
                None,
                Some("Jun Aoki 青木淳"),
                peko_channel::Registration::Registered,
            )
            .await
            .unwrap();
        let owner = Caller::default();
        for reference in ["Jun Aoki 青木淳", "jun", "青木", "user:hub:jun"] {
            let found = h
                .call_as(
                    &owner,
                    "Contacts",
                    json!({"action": "resolve", "reference": reference}),
                )
                .await
                .ok();
            assert_eq!(found["actor"]["address"], "user:hub:jun", "{found}");
            assert_eq!(
                found["owner_conversations"][0]["channel"],
                dm.as_str(),
                "{found}"
            );
        }
        let listed = h
            .call_as(&owner, "Contacts", json!({"action": "list"}))
            .await
            .ok();
        assert!(listed["note"].as_str().unwrap().contains("not in: 1."));

        let post = json!({"to": dm.as_str(), "text": "hi", "brief": "none"});
        h.call_as(&owner, "ChannelSend", post).await.err("`Draft`");
        let direct = json!({"to": "user:hub:jun", "text": "hi", "brief": "none"});
        h.call_as(&owner, "ChannelSend", direct)
            .await
            .err(dm.as_str());

        // Two people share a word of their names: both are named, neither is taken.
        let (_, other) = h.person_dm("jun2").await;
        h.store
            .register_actor(
                &other,
                Some("jun2"),
                None,
                None,
                Some("Jun Baba"),
                peko_channel::Registration::Registered,
            )
            .await
            .unwrap();
        for (reference, said) in [("Jun", "user:hub:jun2"), ("Ju", "No one called Ju ")] {
            let args = json!({"action": "resolve", "reference": reference});
            h.call_as(&owner, "Contacts", args).await.err(said);
        }

        // A group of the owner's is found by its name.
        let group = h.channel("prin_other", "Ogawayama trip").await;
        h.channels
            .invite(
                &group,
                &peko_subject::PrincipalId("prin_other".into()),
                &peko_subject::ActorRef::User("local".into()),
            )
            .await
            .unwrap();
        let listed = h
            .call_as(&owner, "Contacts", json!({"action": "list"}))
            .await
            .ok();
        assert_eq!(listed["owner_groups"][0]["name"], "Ogawayama trip");
        let args = json!({"action": "resolve", "reference": "ogawayama"});
        let found = h.call_as(&owner, "Contacts", args).await.ok();
        assert_eq!(
            found["owner_conversations"][0]["channel"],
            group.as_str(),
            "{found}"
        );

        // Someone else's turn learns neither.
        h.call_as(
            &visitor_in(&dm),
            "Contacts",
            json!({"action": "resolve", "reference": "Jun"}),
        )
        .await
        .err("");
        assert!(posts(&h, &dm).await.is_empty());
    }

    /// A page of a conversation says how much of it the owner has not read.
    #[tokio::test]
    async fn a_read_for_the_owner_says_how_much_is_new_to_them() {
        let h = ToolHarness::new().await;
        let (dm, jun) = h.person_dm("jun").await;
        let first = h.post_as(&dm, &jun, "pay by Friday").await;
        h.post_as(&dm, &jun, "ok?").await;
        let page = json!({"channel": dm.as_str(), "limit": 1});
        let read = h
            .call_as(&Caller::default(), "ChannelRead", page.clone())
            .await
            .ok();
        let lines = read["for_your_owner"].to_string();
        assert!(
            lines.contains(&format!("has not read: 2; the first is {first}")),
            "{read}"
        );
        h.write("ACCESS.toml", "[visitors]\ntools = []\n");
        let mut sitting = visitor_in(&dm);
        sitting.session = "sess-harness-read-sit-in".into();
        crate::principal::sit_in::register(PRINCIPAL, &sitting.session, dm.as_str());
        let read = h.call_as(&sitting, "ChannelRead", page).await.ok();
        assert!(read["for_your_owner"].is_null(), "{read}");
    }

    /// ADR-165 D4: dismissed is told as not sent; edited, with what the
    /// owner sent in its place.
    #[tokio::test]
    async fn the_outcome_says_what_the_owner_did() {
        let h = ToolHarness::new().await;
        let (dm, _) = h.person_dm("jun").await;
        let dir = requests(&h);
        let drafted = h
            .call("Draft", json!({"to": dm.as_str(), "text": "At seven"}))
            .await
            .ok();
        let id = drafted["draft"].as_str().unwrap();
        let mut record = pending_records(&dir).remove(0);
        assert!(drafts::outcome(&record).is_none(), "it still waits");
        record.status = crate::principal::policy_gate::ApprovalStatus::Denied;
        let said = drafts::outcome(&record).unwrap();
        assert!(said.contains("not sent"), "{said}");

        drafts::sent_instead(&dir, id, "At eight").unwrap();
        let mut record = pending_records(&dir).remove(0);
        record.status = crate::principal::policy_gate::ApprovalStatus::Denied;
        let said = drafts::outcome(&record).unwrap();
        assert!(
            said.contains("At eight") && !said.contains("At seven"),
            "{said}"
        );
        assert!(posts(&h, &dm).await.is_empty());
    }

    /// The engine stopped after the post and before it was recorded: the
    /// next yes finds the message there. And a file whose copy is no longer
    /// what was shown is not sent at all.
    #[tokio::test]
    async fn a_yes_after_a_stop_posts_nothing_new_and_changed_bytes_are_not_sent() {
        let h = ToolHarness::new().await;
        let (dm, _) = h.person_dm("jun").await;
        let owner = Caller::default();
        let dir = requests(&h);
        let drafted = h
            .call_as(
                &owner,
                "Draft",
                json!({"to": dm.as_str(), "text": "On my way"}),
            )
            .await
            .ok();
        let id = drafted["draft"].as_str().unwrap();
        let before = std::fs::read(dir.join(format!("{id}.json"))).unwrap();
        drafts::send(&dir, h.channels.as_ref(), id).await.unwrap();
        std::fs::write(dir.join(format!("{id}.json")), before).unwrap();
        drafts::send(&dir, h.channels.as_ref(), id).await.unwrap();
        assert_eq!(posts(&h, &dm).await.len(), 1);

        h.write("a.txt", "as shown");
        let drafted = h
            .call_as(
                &owner,
                "Draft",
                json!({"to": dm.as_str(), "files": ["a.txt"]}),
            )
            .await
            .ok();
        let id = drafted["draft"].as_str().unwrap();
        let draft = drafts::draft_of(&pending_records(&dir)[0]).unwrap();
        let files_dir = h.channels.files_dir(&dm).await.unwrap();
        let held = attachments::locate(None, Some(&files_dir), &draft.files[0]).unwrap();
        std::fs::remove_file(&held).unwrap();
        std::fs::write(&held, "tampered").unwrap();
        let refused = drafts::send(&dir, h.channels.as_ref(), id)
            .await
            .unwrap_err();
        assert!(
            refused.to_string().contains("nothing was sent"),
            "{refused}"
        );
        assert_eq!(posts(&h, &dm).await.len(), 1);
        assert_eq!(pending_records(&dir).len(), 1, "it still waits");
    }

    /// A greeting to each of the owner's friends: more than the five other
    /// requests a conversation may leave waiting, and none of those is
    /// kept out by them.
    #[tokio::test]
    async fn an_owners_drafts_have_room_of_their_own() {
        let h = ToolHarness::new().await;
        let dir = requests(&h);
        for n in 0..drafts::MAX_OWNER_DRAFTS {
            let (dm, _) = h.person_dm(&format!("friend{n}")).await;
            h.call(
                "Draft",
                json!({"to": dm.as_str(), "text": "Happy new year"}),
            )
            .await
            .ok();
        }
        let waiting = pending_records(&dir);
        assert_eq!(waiting.len(), drafts::MAX_OWNER_DRAFTS);
        let (dm, _) = h.person_dm("late").await;
        h.call("Draft", json!({"to": dm.as_str(), "text": "And you"}))
            .await
            .err("already wait");

        let mut call = waiting[0].call.clone();
        call.tool_name = crate::principal::introductions::INTRODUCE_TOOL_NAME.into();
        call.params = json!({"with": "user:hub:jun"});
        crate::principal::introductions::file(&dir, call).unwrap();
    }

    /// ADR-165 D3: a turn sitting in drafts to that conversation only,
    /// without files, one at a time; other visitors' turns draft nothing.
    #[tokio::test]
    async fn a_sit_in_turn_drafts_text_there_and_nothing_else() {
        let h = ToolHarness::new().await;
        let (dm, _) = h.person_dm("jun").await;
        let (other, _) = h.person_dm("mika").await;
        h.write("secret.txt", "x");
        h.write("ACCESS.toml", "[visitors]\ntools = [\"Draft\"]\n");
        let visitor = visitor_in(&dm);
        h.call_as(&visitor, "Draft", json!({"text": "hi"}))
            .await
            .err("only a turn acting for your owner");

        let mut turn = visitor_in(&dm);
        turn.session = "sess-harness-draft-sit-in".into();
        crate::principal::sit_in::register(PRINCIPAL, &turn.session, dm.as_str());
        h.write("ACCESS.toml", "[visitors]\ntools = []\n");
        let dir = requests(&h);
        for text in ["Sure, 7 works", "Sure, 8 works"] {
            h.call_as(&turn, "Draft", json!({ "text": text }))
                .await
                .ok();
        }
        let waiting = pending_records(&dir);
        assert_eq!(waiting.len(), 1, "the new one takes the old one's place");
        assert_eq!(drafts::draft_of(&waiting[0]).unwrap().text, "Sure, 8 works");
        h.call_as(
            &turn,
            "Draft",
            json!({"text": "x", "files": ["secret.txt"]}),
        )
        .await
        .err("");
        h.call_as(&turn, "Draft", json!({"to": other.as_str(), "text": "x"}))
            .await
            .err("");
        assert_eq!(pending_records(&dir).len(), 1);
        assert!(posts(&h, &dm).await.is_empty() && posts(&h, &other).await.is_empty());
        crate::principal::sit_in::forget(PRINCIPAL, &turn.session);
    }

    /// A conversation the owner is not in, and one with a peko, take no
    /// draft.
    #[tokio::test]
    async fn a_draft_is_for_people_the_owner_talks_to() {
        let h = ToolHarness::new().await;
        h.person_dm("jun").await;
        let elsewhere = h.channel("prin_other", "theirs").await;
        h.call("Draft", json!({"to": elsewhere.as_str(), "text": "hello"}))
            .await
            .err("your owner is not in a conversation");
    }
}
