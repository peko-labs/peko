//! Putting someone who wrote to the peko in touch with its owner (ADR-165
//! D6): `Channel`'s `introduce`, and its `create` with one person.
//!
//! [`ask_owner`] files a request ([`crate::principal::introductions`]) and
//! returns at once; the owner's yes carries it out. Only a run acting for
//! the owner may file one.

use std::path::Path;

use peko_auth::ActorRef;
use peko_channel::ChannelPort;
use peko_subject::PrincipalId;
use peko_tools_core::ToolContext;
use serde_json::json;

use crate::principal::introductions::{self as introductions, Wanted};
use crate::security::judge::GatedCall;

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
            tool_name: introductions::INTRODUCE_TOOL_NAME.into(),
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
    use crate::principal::introductions::Meet;
    use crate::principal::policy_gate::{
        pending_records, request_kind, request_summary, ApprovalStatus,
    };
    use crate::tools::builtin::test_harness::{ToolHarness, PRINCIPAL};
    use peko_channel::{ChannelEvent, ChannelId, Checkpoint};
    use peko_tools_core::ActingFor;
    use std::path::PathBuf;

    const LENA: &str = "user:hub:lena";
    const LINK: &str = "https://hub.example/g/1?invite=x";

    fn peko() -> PrincipalId {
        PrincipalId(PRINCIPAL.into())
    }

    /// The harness peko, its requests, and its conversation with Lena.
    async fn with_lena() -> (ToolHarness, PathBuf, ChannelId) {
        let h = ToolHarness::new().await;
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

    /// What the owner's run asks for, as the `Channel` tool does.
    async fn ask(
        h: &ToolHarness,
        with: &str,
        meet: Meet,
        group: &str,
    ) -> anyhow::Result<serde_json::Value> {
        let mut ctx =
            ToolContext::default_for_tool("Channel").with_acting_for(ActingFor::runtime());
        ctx.principal_id = Some(PRINCIPAL.into());
        let wanted = Wanted {
            with,
            meet,
            group,
            text: "Kai says yes.",
        };
        let dir = h.workspace().parent().unwrap().join("approvals");
        let owner = ActorRef::User("local".into());
        ask_owner(h.channels.as_ref(), &dir, &owner, wanted, &ctx).await
    }

    async fn filed(h: &ToolHarness) -> String {
        let out = ask(h, LENA, Meet::Group, "Lessons").await.unwrap();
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
        ask(&h, LENA, Meet::Chat, "").await.unwrap();
        let waiting = pending_records(&dir).remove(0);
        let intro = introductions::introduction_of(&waiting).unwrap();
        assert_eq!(intro.owner, "user:hub:kai");
    }

    /// Only a person the peko talks with; asking again replaces the one
    /// that waits.
    #[tokio::test]
    async fn who_may_be_introduced() {
        let (h, dir, _) = with_lena().await;
        filed(&h).await;
        filed(&h).await;
        assert_eq!(pending_records(&dir).len(), 1);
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
        h.channels
            .ensure_dm(&peko(), &ActorRef::User("local".into()), "/local-user")
            .await
            .unwrap();
        for (with, meet, group, expected) in [
            ("user:hub:max", Meet::Group, "Lessons", "Unknown actor"),
            (
                "user:hub:mika",
                Meet::Group,
                "Lessons",
                "no direct conversation",
            ),
            (
                "user:local:local",
                Meet::Group,
                "Lessons",
                "that is your owner",
            ),
            (LENA, Meet::Group, " ", "needs `name`"),
            // No PekoHub account in the harness: no address to give.
            (LENA, Meet::Chat, "", "no PekoHub account"),
        ] {
            let err = format!("{:#}", ask(&h, with, meet, group).await.unwrap_err());
            assert!(err.contains(expected), "{with}: {err}");
        }
        assert_eq!(pending_records(&dir).len(), 1);
    }
}
