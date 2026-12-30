//! `Introduce` — put someone who wrote to the peko in touch with its
//! owner (ADR-165 D6).
//!
//! The tool files a request ([`crate::principal::introductions`]) and
//! returns at once; the owner's yes carries it out. Only a run acting for
//! the owner may file one.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use peko_auth::ActorRef;
use peko_channel::ChannelPort;
use peko_subject::PrincipalId;
use peko_tools_core::{Tool, ToolContext};
use serde_json::json;

use crate::principal::introductions::{self as introductions, Meet, Wanted};
use crate::security::judge::GatedCall;

/// Wire name registered with the ToolingRuntime.
pub const INTRODUCE_TOOL_NAME: &str = introductions::INTRODUCE_TOOL_NAME;

/// File introductions for the owner to allow.
pub struct IntroduceTool {
    port: Arc<dyn ChannelPort>,
    /// The peko's approval requests.
    requests: PathBuf,
}

impl IntroduceTool {
    /// `local` is the peko's local folder, where its requests are kept.
    #[must_use]
    pub fn new(port: Arc<dyn ChannelPort>, local: &Path) -> Self {
        Self {
            port,
            requests: local.join("approvals"),
        }
    }
}

#[async_trait]
impl Tool for IntroduceTool {
    fn name(&self) -> &'static str {
        INTRODUCE_TOOL_NAME
    }

    fn description(&self) -> String {
        format!(
            r#"Put a person who wrote to you in touch with your owner. Your owner sees who it is, what the person would get and your exact words, and allows or refuses it; also when they have just asked you for it.

On their yes, Peko does all of it: for `group` it makes the group with your owner and you in it, makes the link and sends it to the person; for `chat` it sends them your owner's address, so they can write to your owner directly. Your `text` goes with it, in your direct conversation with that person.

This call returns before your owner has decided: at that point no group exists and the person has been told nothing. You are told in your conversation with your owner what came of it. Someone who was sent a link is not in the group until they open it. A request lapses after 24 hours.

Works only for a turn acting for your owner, and for a person you already have a direct conversation with. `text` has up to {} characters."#,
            introductions::MAX_TEXT_CHARS
        )
    }

    fn parameters(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {
                "with": {
                    "type": "string",
                    "description": "The person's address (`user:hub:<id>`)."
                },
                "meet": {
                    "type": "string",
                    "enum": ["chat", "group"],
                    "description": "`chat`: just the two of them. `group`: the two of them and you."
                },
                "name": {
                    "type": "string",
                    "description": "The new group's name. Needed for `group`."
                },
                "text": {
                    "type": "string",
                    "description": "Your message to that person. The link or the address is added below it."
                }
            },
            "required": ["with", "meet", "text"]
        })
    }

    fn parallelizable(&self) -> bool {
        // Read-modify-write of the waiting requests: calls apply in order.
        false
    }

    async fn execute(&self, _params: serde_json::Value) -> anyhow::Result<serde_json::Value> {
        Err(anyhow::anyhow!(
            "Introduce requires a ToolContext (use execute_with_context)"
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
            .ok_or_else(|| anyhow::anyhow!("Introduce requires a peko"))?;
        let stamp = ctx.acting_for();
        anyhow::ensure!(
            stamp.is_owner(),
            "Introduce: only a turn acting for your owner introduces someone to them; this turn \
             acts for {}. A note to your owner tells them about this person",
            crate::security::floor::shown_actor(&stamp.actor)
        );
        let owner = crate::security::owners::owner_of(principal)
            .and_then(|owner| owner.parse::<ActorRef>().ok())
            .ok_or_else(|| {
                anyhow::anyhow!("Introduce: your owner is not known on this computer")
            })?;
        let word = |key: &str| params[key].as_str().unwrap_or_default();
        let meet = match word("meet") {
            "chat" => Meet::Chat,
            "group" => Meet::Group,
            _ => anyhow::bail!("Introduce: `meet` is `chat` or `group`"),
        };
        let wanted = Wanted {
            with: word("with"),
            meet,
            group: word("name"),
            text: word("text"),
        };
        ask_owner(self.port.as_ref(), &self.requests, &owner, wanted, ctx)
            .await
            .map_err(|e| anyhow::anyhow!("Introduce: {e:#}"))
    }
}

/// File `wanted` for `owner` to allow, show it to them, and say what the
/// peko reads: that nothing is made yet. `requests` is where the peko's
/// approval requests are kept.
pub(super) async fn ask_owner(
    port: &dyn ChannelPort,
    requests: &Path,
    owner: &ActorRef,
    wanted: Wanted<'_>,
    ctx: &ToolContext,
) -> anyhow::Result<serde_json::Value> {
    let principal = ctx.principal_id.clone().unwrap_or_default();
    let intro =
        introductions::prepare(port, &PrincipalId(principal.clone()), owner, wanted).await?;
    let record = introductions::file(
        requests,
        GatedCall {
            principal_id: principal,
            principal_name: ctx.principal_name.clone(),
            session_id: ctx.session_id.clone(),
            agent_id: ctx.agent_id.clone(),
            workspace: ctx.workspace.clone(),
            stamp: ctx.acting_for(),
            tool_name: INTRODUCE_TOOL_NAME.into(),
            params: serde_json::to_value(&intro)?,
            call_id: ctx.call_id.clone(),
        },
    )?;
    crate::principal::drafts::announce_note(&record, &introductions::notice(&record, &intro)).await;
    Ok(json!({
        "introduction": record.id,
        "made": false,
        "waits_for": "your owner, who allows or refuses it",
        "with": intro.with,
        "name": intro.name,
        "expires_at": record.expires_at.to_rfc3339(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::principal::policy_gate::{
        pending_records, request_kind, request_summary, ApprovalStatus,
    };
    use crate::tools::builtin::test_harness::{Caller, ToolHarness, PRINCIPAL};
    use peko_channel::{ChannelEvent, ChannelId, Checkpoint};
    use peko_tools_core::{ActingFor, Compartment, Origin, Trust};

    const LENA: &str = "user:hub:lena";
    const LINK: &str = "https://hub.example/g/1?invite=x";

    fn peko() -> PrincipalId {
        PrincipalId(PRINCIPAL.into())
    }

    /// The harness peko, its requests, and its conversation with Lena.
    async fn with_lena() -> (ToolHarness, PathBuf, ChannelId) {
        let h = ToolHarness::new().await;
        crate::security::owners::register(PRINCIPAL, &ActorRef::User("local".into()));
        let dm = h
            .channels
            .ensure_dm(&peko(), &LENA.parse().unwrap(), "/lena")
            .await
            .unwrap();
        let dir = h.workspace().parent().unwrap().join("approvals");
        (h, dir, dm)
    }

    async fn posts(h: &ToolHarness, channel: &ChannelId) -> Vec<(String, String)> {
        h.channels
            .peek_with_ids(channel, &Checkpoint::zero())
            .await
            .unwrap()
            .into_iter()
            .filter_map(|(_, event)| match event {
                ChannelEvent::Posted { text, author, .. } => Some((author, text)),
                _ => None,
            })
            .collect()
    }

    async fn filed(h: &ToolHarness) -> String {
        let out = h
            .call(
                "Introduce",
                json!({"with": LENA, "meet": "group", "name": "Lessons", "text": "Kai says yes."}),
            )
            .await
            .ok();
        assert_eq!(out["made"], false);
        out["introduction"].as_str().unwrap().to_string()
    }

    /// ADR-165 §6.7, §6.9: nothing happens before the yes; two yeses send
    /// one message, to that person, from the peko, with the link in it;
    /// and nobody is said to have joined.
    #[tokio::test]
    async fn a_yes_sends_the_link_to_the_person_once() {
        let (h, dir, dm) = with_lena().await;
        let id = filed(&h).await;
        assert!(posts(&h, &dm).await.is_empty());
        let waiting = pending_records(&dir);
        assert_eq!(request_kind(&waiting[0]).as_deref(), Some("introduction"));
        let shown = request_summary(&waiting[0]);
        for part in [LENA, "Lessons", "Kai says yes."] {
            assert!(shown.contains(part), "{part} in {shown}");
        }

        let port = h.channels.as_ref();
        let me = peko();
        let yes =
            || introductions::carry_out(&dir, port, &me, &id, |_| async { Ok(LINK.to_string()) });
        let (one, two) = tokio::join!(yes(), yes());
        assert!(one.is_ok() != two.is_ok(), "the second yes is refused");
        let sent = posts(&h, &dm).await;
        assert_eq!(sent.len(), 1, "{sent:?}");
        assert!(sent[0].0.contains(PRINCIPAL), "{sent:?}");
        assert_eq!(sent[0].1, format!("Kai says yes.\n\n{LINK}"));
        let said = introductions::outcome(&one.or(two).unwrap()).unwrap();
        assert!(said.contains("not in it until"), "{said}");
    }

    /// A group or link that could not be made sends nothing, is told as
    /// not finished, and is not tried again.
    #[tokio::test]
    async fn a_failed_introduction_is_told_and_not_repeated() {
        let (h, dir, dm) = with_lena().await;
        let id = filed(&h).await;
        let port = h.channels.as_ref();
        let record = introductions::carry_out(&dir, port, &peko(), &id, |_| async {
            anyhow::bail!("PekoHub cannot be reached")
        })
        .await
        .unwrap();
        let said = introductions::outcome(&record).unwrap();
        assert!(
            said.contains("not finished") && said.contains("PekoHub cannot be reached"),
            "{said}"
        );
        assert!(posts(&h, &dm).await.is_empty());
        introductions::carry_out(&dir, port, &peko(), &id, |_| async { Ok(LINK.to_string()) })
            .await
            .unwrap_err();
        assert!(posts(&h, &dm).await.is_empty());
    }

    /// The engine stopped after the yes was recorded and before its result
    /// was: that is said, not guessed. A refusal says nothing was told.
    #[tokio::test]
    async fn an_interrupted_or_refused_introduction_is_not_called_made() {
        let (h, dir, _) = with_lena().await;
        filed(&h).await;
        let mut record = pending_records(&dir).remove(0);
        assert!(introductions::outcome(&record).is_none());
        record.status = ApprovalStatus::Approved;
        let said = introductions::outcome(&record).unwrap();
        assert!(said.contains("unknown"), "{said}");
        record.status = ApprovalStatus::Denied;
        let said = introductions::outcome(&record).unwrap();
        assert!(said.contains("was not made"), "{said}");
    }

    /// The owner's address as given is the one that works from anywhere,
    /// not what they are called on this computer.
    #[tokio::test]
    async fn the_address_given_is_the_owners_on_pekohub() {
        let (h, dir, _) = with_lena().await;
        let here = ActorRef::User("local".into());
        let kai = h
            .channels
            .register_actor(
                &here,
                Some("kai"),
                None,
                Some("local@did:key:zHere"),
                None,
                peko_channel::Registration::Registered,
            )
            .await
            .unwrap();
        assert_eq!(kai.address, "user:local:local");
        h.call(
            "Introduce",
            json!({"with": LENA, "meet": "chat", "text": "Hello"}),
        )
        .await
        .ok();
        let waiting = pending_records(&dir).remove(0);
        let intro = introductions::introduction_of(&waiting).unwrap();
        assert_eq!(intro.owner, "user:hub:kai");
    }

    /// Only the owner's turn, to a person the peko talks with; asking again
    /// replaces the one that waits.
    #[tokio::test]
    async fn who_may_be_introduced_and_by_whom() {
        let (h, dir, dm) = with_lena().await;
        filed(&h).await;
        filed(&h).await;
        assert_eq!(pending_records(&dir).len(), 1);
        let ask = |with: &str, name: &str| json!({"with": with, "meet": "group", "name": name, "text": "Hello"});
        h.call("Introduce", ask("user:hub:max", "Lessons"))
            .await
            .err("Unknown actor");
        // Known, from a group say, but without a conversation of their own.
        h.channels
            .register_actor(
                &"user:hub:mika".parse().unwrap(),
                None,
                None,
                Some("key-mika"),
                Some("Mika"),
                peko_channel::Registration::Private,
            )
            .await
            .unwrap();
        h.call("Introduce", ask("user:hub:mika", "Lessons"))
            .await
            .err("no direct conversation");
        h.channels
            .ensure_dm(&peko(), &ActorRef::User("local".into()), "/local-user")
            .await
            .unwrap();
        h.call("Introduce", ask("user:local:local", "Lessons"))
            .await
            .err("that is your owner");
        h.call("Introduce", ask(LENA, " "))
            .await
            .err("needs `name`");
        // No PekoHub account in the harness: no address to give.
        h.call(
            "Introduce",
            json!({"with": LENA, "meet": "chat", "text": "Hello"}),
        )
        .await
        .err("no PekoHub account");

        h.write("ACCESS.toml", "[visitors]\ntools = [\"Introduce\"]\n");
        let visitor = Caller::acting_for(ActingFor {
            origin_actor: None,
            actor: LENA.into(),
            name: None,
            trust: Trust::Untrusted,
            compartment: Compartment::Conversation {
                channel: dm.as_str().into(),
            },
            origin: Origin::Ingress { channel: None },
            owner_request: false,
        });
        h.call_as(&visitor, "Introduce", ask(LENA, "Lessons"))
            .await
            .err("");
        assert_eq!(pending_records(&dir).len(), 1);
    }
}
