//! `ChannelRead` without a `channel`: one search over every conversation
//! an owner run may read, the peko's own and its owner's (ADR-155 D2).
//!
//! "Forward what Mika said about Aki" names no conversation. Without this
//! a peko looks up Mika, then searches each place she writes in with a
//! call of its own, and each call sends the whole turn to the model again.

use std::collections::HashSet;

use peko_channel::{ActorInfo, ChannelEvent, ChannelId, ChannelPort, ChannelQuery};
use peko_subject::PrincipalId;
use peko_tools_core::ToolContext;
use serde_json::{json, Value};

use crate::principal::owner_conversations::{self, shown_name, OwnerConversation};

/// Most posts returned when the call names no limit, and at most.
const DEFAULT_POSTS: usize = 20;
const MAX_POSTS: usize = 100;
/// Most characters of one post; reading its conversation has the rest.
const POST_CHARS: usize = 600;

/// Whether `who`, as the call wrote it, is `actor`: its address, or a name
/// it is known by, whole or one word of it.
fn is_called(actor: &ActorInfo, who: &str) -> bool {
    if actor.address == who || actor.identity_key == who {
        return true;
    }
    let who = who.trim().trim_start_matches('@').to_lowercase();
    !who.is_empty()
        && [&actor.display_name, &actor.name, &actor.handle]
            .into_iter()
            .flatten()
            .map(|name| name.to_lowercase())
            .any(|name| name == who || name.split_whitespace().any(|word| word == who))
}

/// Every conversation an owner run of `principal` reads but `here`.
async fn readable(
    port: &dyn ChannelPort,
    principal: &PrincipalId,
    here: Option<&str>,
) -> anyhow::Result<Vec<OwnerConversation>> {
    let mut all = if owner_conversations::belongs_to_local_owner(port, &principal.0) {
        owner_conversations::conversations(port, principal).await?
    } else {
        Vec::new()
    };
    let known: HashSet<ChannelId> = all.iter().map(|c| c.channel.clone()).collect();
    for channel in port.list_for_principal(principal).await? {
        if known.contains(&channel) {
            continue;
        }
        let kind = port.conversation_kind(&channel).await?;
        let name = match kind {
            peko_channel::ConversationKind::Group => {
                port.membership(&channel).await.ok().map(|m| m.name)
            }
            _ => None,
        };
        all.push(OwnerConversation {
            with: port.participants(&channel).await.unwrap_or_default(),
            channel,
            kind,
            name,
            member: true,
        });
    }
    all.retain(|c| Some(c.channel.as_str()) != here);
    Ok(all)
}

/// The posts that match `query` and `author` (either may be missing, not
/// both), the newest `limit` of them, under the conversation each is in.
pub(super) async fn find(
    port: &dyn ChannelPort,
    params: &Value,
    ctx: &ToolContext,
) -> anyhow::Result<Value> {
    let text = |field: &str| {
        params[field]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    let stamp = ctx.acting_for();
    let (query, author) = (text("query"), text("author"));
    anyhow::ensure!(
        stamp.is_owner() && (query.is_some() || author.is_some()),
        "ChannelRead requires 'channel' (string). Only a turn acting for your owner may leave it \
         out, with `query` or `author`, to search every conversation at once"
    );
    for field in ["since", "before", "reply_to"] {
        anyhow::ensure!(
            text(field).is_none(),
            "ChannelRead: `{field}` belongs to one conversation: name it in `channel`"
        );
    }
    anyhow::ensure!(
        params["watch"] != true,
        "ChannelRead: `watch` waits in one conversation: name it in `channel`"
    );
    let principal = PrincipalId(
        ctx.principal_id
            .clone()
            .ok_or_else(|| anyhow::anyhow!("ChannelRead requires a peko context"))?,
    );
    let limit = params["limit"]
        .as_u64()
        .map_or(DEFAULT_POSTS, |n| (n as usize).clamp(1, MAX_POSTS));
    let stopped = match &ctx.workspace {
        Some(workspace) if params["include_stopped"] != true => {
            crate::principal::stopped_view::keys_for_workspace(workspace)
        }
        _ => HashSet::new(),
    };

    let here = stamp.compartment.channel();
    let conversations = readable(port, &principal, here).await?;
    let searched = conversations.len();
    let (mut found, mut not_all, mut known) = (Vec::new(), Vec::new(), author.is_none());
    for conversation in &conversations {
        let members = port
            .participants(&conversation.channel)
            .await
            .unwrap_or_default();
        let authors: Vec<Option<String>> = match &author {
            None => vec![None],
            Some(who) => members
                .iter()
                .filter(|member| is_called(member, who))
                .map(|member| Some(member.address.clone()))
                .collect(),
        };
        known |= !authors.is_empty();
        for author in authors {
            let page = port
                .search(
                    &conversation.channel,
                    &ChannelQuery {
                        text: query.clone(),
                        author,
                        before: None,
                        limit,
                    },
                )
                .await;
            // One conversation that cannot be read does not hide the rest.
            let page = match page {
                Ok(page) => page,
                Err(e) => {
                    tracing::debug!("ChannelRead: {}: {e}", conversation.channel.as_str());
                    not_all.push(conversation.channel.as_str().to_string());
                    continue;
                }
            };
            if page.has_more && page.events.len() < limit {
                not_all.push(conversation.channel.as_str().to_string());
            }
            let (events, _) = crate::principal::stopped_view::hide(port, &stopped, page.events);
            for (id, event) in events {
                if let ChannelEvent::Posted { at, .. } = &event {
                    let when = chrono::DateTime::parse_from_rfc3339(at).ok();
                    found.push((when, conversation, id, event));
                }
            }
        }
    }
    if let (Some(who), false) = (&author, known) {
        anyhow::bail!("ChannelRead: author: no one called `{who}` is in any conversation here");
    }
    found.sort_by_key(|(when, ..)| std::cmp::Reverse(*when));
    let has_more = found.len() > limit;
    found.truncate(limit);

    let zone = crate::principal::owner_place::time_zone(&stamp);
    let mut rows: Vec<(ChannelId, Value)> = Vec::new();
    for (_, conversation, id, event) in found {
        let ChannelEvent::Posted {
            author,
            text,
            msg_id,
            attachments,
            at,
            ..
        } = event
        else {
            continue;
        };
        let mut post = json!({
            "id": id,
            "msg_id": msg_id,
            "at": crate::principal::owner_place::on_their_clock(&at, zone).unwrap_or(at),
            "author": match author.parse::<peko_subject::ActorRef>() {
                Ok(actor) => shown_name(&port.actor_info(&actor).await),
                Err(_) => author,
            },
            "text": text.chars().take(POST_CHARS).collect::<String>(),
        });
        if text.chars().count() > POST_CHARS {
            post["cut"] = json!(true);
        }
        if !attachments.is_empty() {
            post["files"] = json!(attachments.iter().map(|a| &a.name).collect::<Vec<_>>());
        }
        let row = match rows.iter().position(|(c, _)| *c == conversation.channel) {
            Some(row) => row,
            None => {
                let with: Vec<_> = conversation.with.iter().map(shown_name).collect();
                let mut row = json!({"channel": conversation.channel, "kind": conversation.kind,
                    "with": with, "posts": []});
                if let Some(name) = &conversation.name {
                    row["name"] = json!(name);
                }
                rows.push((conversation.channel.clone(), row));
                rows.len() - 1
            }
        };
        if let Some(posts) = rows[row].1["posts"].as_array_mut() {
            posts.push(post);
        }
    }
    let mut out = json!({
        "conversations": rows.into_iter().map(|(_, row)| row).collect::<Vec<_>>(),
        "searched": searched,
        "has_more": has_more,
    });
    if here.is_some() {
        out["left_out"] = json!("the conversation this turn is in");
    }
    not_all.dedup();
    if !not_all.is_empty() {
        out["only_newest_searched"] = json!(not_all);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use crate::tools::builtin::test_harness::{Caller, ToolHarness};
    use peko_tools_core::{ActingFor, Compartment, Origin, Trust};
    use serde_json::json;

    /// "Forward what Mika said about Aki": one call names the message, who
    /// wrote it and where, over chats the peko is not in.
    #[tokio::test]
    async fn one_search_finds_a_post_in_any_of_the_owners_conversations() {
        let h = ToolHarness::new().await;
        let (with_mika, mika) = h.person_dm("mika").await;
        let (with_jun, jun) = h.person_dm("jun").await;
        let said = h
            .post_as(&with_mika, &mika, "I told Aki you'd call her")
            .await;
        h.post_as(&with_mika, &mika, "see you").await;
        h.post_as(&with_jun, &jun, "Aki is out this week").await;
        let owner = Caller::default();

        let both = h
            .call_as(&owner, "ChannelRead", json!({"query": "aki"}))
            .await
            .ok();
        assert_eq!(both["conversations"].as_array().unwrap().len(), 2, "{both}");
        assert_eq!(both["has_more"], false);

        let one = h
            .call_as(
                &owner,
                "ChannelRead",
                json!({"query": "aki", "author": mika.to_string()}),
            )
            .await
            .ok();
        let rows = one["conversations"].as_array().unwrap();
        assert_eq!(rows.len(), 1, "{one}");
        assert_eq!(rows[0]["channel"], with_mika.as_str());
        assert_eq!(rows[0]["posts"].as_array().unwrap().len(), 1);
        assert_eq!(rows[0]["posts"][0]["msg_id"], said);

        let newest = h
            .call_as(&owner, "ChannelRead", json!({"query": "aki", "limit": 1}))
            .await
            .ok();
        assert_eq!(newest["has_more"], true);
        assert_eq!(newest["conversations"][0]["channel"], with_jun.as_str());
    }

    /// Only an owner run searches everywhere, and only a search leaves the
    /// conversation out.
    #[tokio::test]
    async fn leaving_the_conversation_out_is_for_an_owners_search() {
        let h = ToolHarness::new().await;
        let (dm, mika) = h.person_dm("mika").await;
        h.post_as(&dm, &mika, "between us").await;
        let visitor = Caller::acting_for(ActingFor {
            origin_actor: None,
            actor: "user:hub:jun".into(),
            name: None,
            trust: Trust::Untrusted,
            compartment: Compartment::Conversation {
                channel: dm.as_str().into(),
            },
            origin: Origin::Ingress { channel: None },
            owner_request: false,
        });
        let refused = h
            .call_as(&visitor, "ChannelRead", json!({"query": "between"}))
            .await
            .err("requires 'channel'");
        assert!(!refused.contains("between us"), "{refused}");
        let owner = Caller::default();
        for (params, says) in [
            (json!({}), "requires 'channel'"),
            (json!({"query": "x", "before": "3"}), "`before`"),
            (json!({"query": "x", "watch": true}), "`watch`"),
            (json!({"query": "x", "author": "nobody"}), "no one called"),
        ] {
            h.call_as(&owner, "ChannelRead", params).await.err(says);
        }
    }

    #[test]
    fn a_name_is_whole_or_one_word_of_it() {
        let someone: peko_subject::ActorRef = "user:hub:1".parse().unwrap();
        let mut mika = peko_channel::ActorInfo::from_subject(&someone, Some("Mika Sato"));
        mika.handle = Some("mika-s".into());
        for who in ["Mika", "mika sato", "@mika-s", "user:hub:1"] {
            assert!(super::is_called(&mika, who), "{who}");
        }
        for who in ["Mik", "", "@", "user:hub:2"] {
            assert!(!super::is_called(&mika, who), "{who}");
        }
    }
}
