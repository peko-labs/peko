//! ADR-166 end to end, three people on three computers in process: one
//! poll in a group, kept on the computer that posted it.

use super::group_sync::{held, route_until, trio, Trio};
use super::*;
use crate::page_apps::Action;
use crate::tunnel::tunnel_channel_port::page_app::AppRequest;
use crate::tunnel::tunnel_channel_signature::jws_sign;
use peko_channel::{ChannelPort, PostMsg};
use serde_json::{json, Value};

const POLL: &str = r#"<!doctype html>
<script type="application/json" id="peko-app">
{"title": "Friday dinner", "lists": {"vote": {"per_person": 1}, "dishes": {}}}
</script>"#;

/// A posts the poll; the post's id and the page's digest, once B and C
/// hold the post.
async fn posted(t: &mut Trio) -> (String, String) {
    let port = t.a.app.tunnel_channel_port();
    let files_dir = port.local().files_dir(&t.channel).await.unwrap();
    let page = tempfile::tempdir().unwrap();
    let page = page.path().join("poll.html");
    std::fs::write(&page, POLL).unwrap();
    let (digest, size) = crate::principal::attachments::store_file(&files_dir, &page, "poll.html")
        .await
        .unwrap();
    let file = peko_protocol::channel::Attachment {
        name: "poll.html".into(),
        path: String::new(),
        mime: "text/html".into(),
        size,
        sha256: Some(digest.clone()),
    };
    port.post(
        &t.channel,
        &ActorRef::User("local".into()),
        PostMsg::root("Dinner?").with_attachments(vec![file]),
    )
    .await
    .unwrap();
    let channel = t.channel.clone();
    let (b, c) = (t.b.app.tunnel_channel_port(), t.c.app.tunnel_channel_port());
    route_until(&mut [&mut t.a, &mut t.b, &mut t.c], || async {
        for port in [&b, &c] {
            if super::group_sync::held_on(port, &channel, "Dinner?")
                .await
                .is_none()
            {
                return false;
            }
        }
        true
    })
    .await;
    let post = held(&t.a, &t.channel, "Dinner?").await.unwrap();
    let peko_channel::ChannelEvent::Posted { msg_id, .. } = post else {
        unreachable!()
    };
    (msg_id.unwrap(), digest)
}

/// `who` (0, 1, 2: A, B, C) asks the app one thing in Peko Chat.
async fn ask(
    t: &mut Trio,
    who: usize,
    (msg_id, file): &(String, String),
    action: Value,
) -> Result<Value, String> {
    let port = [&t.a, &t.b, &t.c][who].app.tunnel_channel_port();
    let (channel, msg_id, file) = (t.channel.clone(), msg_id.clone(), file.clone());
    let action: Action = serde_json::from_value(action).unwrap();
    let asked = tokio::spawn(async move { port.page_app(&channel, &msg_id, &file, action).await });
    route_until(&mut [&mut t.a, &mut t.b, &mut t.c], || async {
        asked.is_finished()
    })
    .await;
    asked.await.unwrap()
}

fn votes(body: &Value) -> Vec<&str> {
    let entries = body["lists"]["vote"].as_array().unwrap();
    entries
        .iter()
        .map(|e| e["value"].as_str().unwrap())
        .collect()
}

fn vote(what: &str) -> Value {
    json!({"do": "add", "list": "vote", "value": what})
}

#[tokio::test]
async fn three_people_on_three_computers_share_one_poll() {
    let mut t = trio(true).await;
    let app = posted(&mut t).await;

    let seen = ask(&mut t, 1, &app, json!({"do": "read"})).await.unwrap();
    assert_eq!(
        (&seen["state"], &seen["yours"]),
        (&json!("new"), &json!(false))
    );
    let early = ask(&mut t, 1, &app, vote("thai")).await.unwrap_err();
    assert!(early.contains("not been started"), "{early}");
    let theirs = ask(&mut t, 1, &app, json!({"do": "start"}))
        .await
        .unwrap_err();
    assert!(theirs.contains("Only the owner"), "{theirs}");

    let started = ask(&mut t, 0, &app, json!({"do": "start"})).await.unwrap();
    assert_eq!(
        (&started["state"], &started["yours"]),
        (&json!("running"), &json!(true))
    );
    ask(&mut t, 0, &app, vote("thai")).await.unwrap();
    ask(&mut t, 1, &app, vote("pizza")).await.unwrap();
    ask(&mut t, 2, &app, vote("thai")).await.unwrap();
    // B changes their mind: still one vote each.
    ask(&mut t, 1, &app, vote("sushi")).await.unwrap();
    for who in 0..3 {
        let body = ask(&mut t, who, &app, json!({"do": "read"})).await.unwrap();
        assert_eq!(votes(&body), ["thai", "sushi", "thai"], "reader {who}");
        let mine: Vec<bool> = body["lists"]["vote"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["mine"].as_bool().unwrap())
            .collect();
        assert_eq!(mine, [who == 0, who == 1, who == 2]);
    }

    // C cannot take B's vote away.
    let body = ask(&mut t, 2, &app, json!({"do": "read"})).await.unwrap();
    let id = &body["lists"]["vote"][1]["id"];
    let take = json!({"do": "remove", "list": "vote", "id": id});
    assert!(ask(&mut t, 2, &app, take).await.is_err());
}

/// C's computer signs a request that says it is B's; an account outside
/// the group signs its own. Neither changes anything or gets an answer.
#[tokio::test]
async fn nobody_votes_as_someone_else() {
    let mut t = trio(true).await;
    let app = posted(&mut t).await;
    ask(&mut t, 0, &app, json!({"do": "start"})).await.unwrap();
    let person_of = |rt: &DmRuntime| {
        let port = rt.app.tunnel_channel_port();
        async move {
            port.local()
                .actor_info(&ActorRef::User("local".into()))
                .await
                .hub_address()
                .unwrap()
        }
    };
    let b = person_of(&t.b).await;
    let stranger = person_runtime(&uuid::Uuid::new_v4().to_string()).await;
    let outside = person_of(&stranger).await;
    for (rt, person) in [(&t.c, b), (&stranger, outside)] {
        let source = rt.app.runtime_did();
        let request = AppRequest {
            v: "peko-page-app-request/1".into(),
            request_id: uuid::Uuid::new_v4().to_string(),
            runtime_id: source.clone(),
            recipient_runtime_id: t.a.app.runtime_did(),
            person,
            channel_id: t.channel.as_str().into(),
            msg_id: app.0.clone(),
            file: app.1.clone(),
            action: serde_json::from_value(vote("forged")).unwrap(),
            iat: chrono::Utc::now().timestamp(),
        };
        t.a.receive(TunnelMessage::TunnelPageAppRequest {
            request_id: request.request_id.clone(),
            source_runtime_id: source.clone(),
            recipient_runtime_id: t.a.app.runtime_did(),
            statement: jws_sign(
                &rt.app.runtime_signing_key,
                &serde_json::to_vec(&request).unwrap(),
            ),
        })
        .await;
        assert!(t.a.sent().is_empty(), "no answer to a forgery");
    }
    let body = ask(&mut t, 0, &app, json!({"do": "read"})).await.unwrap();
    assert!(votes(&body).is_empty(), "{body}");
}

/// While A's computer is off, B sees what it said last and is told that a
/// vote may not be saved.
#[tokio::test]
async fn with_the_apps_computer_off_the_last_answer_shows() {
    let mut t = trio(true).await;
    let app = posted(&mut t).await;
    ask(&mut t, 0, &app, json!({"do": "start"})).await.unwrap();
    ask(&mut t, 1, &app, vote("thai")).await.unwrap();

    let port = t.b.app.tunnel_channel_port();
    let (read, refused) = tokio::join!(
        port.page_app(&t.channel, &app.0, &app.1, Action::Read { since: None }),
        port.page_app(
            &t.channel,
            &app.0,
            &app.1,
            serde_json::from_value(vote("pizza")).unwrap()
        ),
    );
    let read = read.unwrap();
    assert_eq!(votes(&read), ["thai"]);
    assert_eq!(read["offline"], true);
    assert!(read["at"].is_string());
    assert!(refused.unwrap_err().contains("may not be saved"));
}
