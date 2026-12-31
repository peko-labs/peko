//! PekoHub for the owner's own programs: `peko post`, `peko hub`.
//!
//! The same signed call as a peko's [`Hub`](super::hub) tool, made at once:
//! the owner, or an agent they run in their terminal, asked for it
//! themself, so nothing waits on a card. The engine takes it from the local
//! terminal only, and not from what it runs for a peko
//! (`AuthenticatedRequest::refused_for_a_peko`).

use std::path::Path;
use std::sync::Arc;

use serde_json::Value;

use super::hub::{a_path, send_carried, HubDoor};
use super::hub_card;
use crate::tunnel::hub_call::{HubAnswer, Method};

/// Most characters of an answer in one packet: JSON writes a character in
/// at most six bytes, and a packet holds 60,000.
const PIECE_CHARS: usize = 9_000;

/// What may be written, by the first parts of its path. PekoHub decides
/// what a computer's proof may do; this keeps a mistaken command from the
/// account's devices, keys and pekos, which have commands of their own.
const WRITES: [&[&str]; 14] = [
    &["posts"],
    &["deals"],
    &["seeds"],
    &["reports"],
    &["communities"],
    &["me", "friends"],
    &["me", "searches"],
    &["me", "notifications"],
    &["me", "communities"],
    &["me", "card"],
    &["me", "cards"],
    &["me", "listing"],
    &["me", "pekos"],
    &["people", "me"],
];

/// Make the call and give PekoHub's answer, whatever its status.
///
/// # Errors
/// A sentence when nothing was sent, or PekoHub could not be reached.
pub(crate) async fn call(
    method: &str,
    path: &str,
    query: Vec<(String, String)>,
    body: Option<Value>,
) -> anyhow::Result<HubAnswer> {
    let door = crate::tunnel::hub_call::caller()
        .ok_or_else(|| anyhow::anyhow!("this engine has no way to PekoHub"))?;
    call_through(door, method, path, query, body).await
}

async fn call_through(
    door: Arc<dyn HubDoor>,
    method: &str,
    path: &str,
    query: Vec<(String, String)>,
    body: Option<Value>,
) -> anyhow::Result<HubAnswer> {
    let method = match Method::parse(method) {
        Some(method) => method,
        None if method.eq_ignore_ascii_case("PUT") => Method::Put,
        None => anyhow::bail!("the method is GET, POST, PUT, PATCH or DELETE"),
    };
    let (path, mut pairs) = a_path(path).map_err(anyhow::Error::msg)?;
    pairs.extend(query);
    reach(method, &path)?;
    // Paths are absolute: the command line made them so.
    let body = match body {
        Some(Value::Object(card)) if method == Method::Patch && path == hub_card::CARD => {
            Some(hub_card::with_pictures(&card, None).await?.into())
        }
        body => body,
    };
    let carried = match &body {
        Some(body) => send_carried(&door, method, &path, body, Path::new("/"), None).await?,
        None => None,
    };
    let body = carried.map(|(body, _)| body).or(body);
    door.call(method, &path, &pairs, body.as_ref()).await
}

fn reach(method: Method, path: &str) -> anyhow::Result<()> {
    let parts: Vec<&str> = path.split('/').skip(1).collect();
    anyhow::ensure!(
        parts.len() > 1 && parts[0] == "v1",
        "a path on PekoHub starts with `/v1/`"
    );
    anyhow::ensure!(
        method == Method::Get || WRITES.iter().any(|to| parts[1..].starts_with(to)),
        "`{path}` is not changed this way. Your devices, sign-in, pekos and pages have commands \
         of their own: see `peko --help`"
    );
    Ok(())
}

/// `text` in the pieces it is sent in; one empty piece for an empty answer.
pub(crate) fn pieces(text: &str) -> impl Iterator<Item = &str> {
    let mut left = Some(text);
    std::iter::from_fn(move || {
        let text = left?;
        let end = text
            .char_indices()
            .nth(PIECE_CHARS)
            .map_or(text.len(), |(at, _)| at);
        let (piece, rest) = text.split_at(end);
        left = Some(rest).filter(|rest| !rest.is_empty());
        Some(piece)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use serde_json::json;
    use std::sync::Mutex;

    /// A PekoHub that takes everything and remembers what it was sent.
    #[derive(Default)]
    struct Taken(Mutex<Vec<(String, Option<Value>)>>);

    #[async_trait]
    impl HubDoor for Taken {
        async fn call(
            &self,
            method: Method,
            path: &str,
            _query: &[(String, String)],
            body: Option<&Value>,
        ) -> anyhow::Result<HubAnswer> {
            let line = format!("{} {path}", method.as_str());
            self.0.lock().unwrap().push((line, body.cloned()));
            Ok(HubAnswer {
                status: 201,
                text: json!({"post": {"id": "p_1"}}).to_string(),
            })
        }

        async fn upload(&self, name: &str, bytes: Vec<u8>) -> anyhow::Result<HubAnswer> {
            let sent = json!(String::from_utf8(bytes).unwrap());
            self.0
                .lock()
                .unwrap()
                .push((format!("file {name}"), Some(sent)));
            Ok(HubAnswer {
                status: 201,
                text: json!({"file": {"id": "f_0123456789abcdef"}}).to_string(),
            })
        }
    }

    #[tokio::test]
    async fn a_public_post_goes_out_at_once_with_its_files() {
        let dir = tempfile::tempdir().unwrap();
        let menu = dir.path().join("menu.txt");
        std::fs::write(&menu, "soup").unwrap();
        let hub = Arc::new(Taken::default());
        let body = json!({"title": "Soup", "body": "", "visibility": "public", "files": [menu]});
        let answer = call_through(hub.clone(), "post", "/v1/posts", vec![], Some(body))
            .await
            .unwrap();
        assert_eq!(answer.status, 201);
        let taken = hub.0.lock().unwrap();
        assert_eq!(taken[0], ("file menu.txt".into(), Some(json!("soup"))));
        assert_eq!(taken[1].0, "POST /v1/posts");
        let sent = taken[1].1.as_ref().unwrap();
        assert_eq!(sent["visibility"], "public");
        assert_eq!(sent["files"], json!(["f_0123456789abcdef"]));
        assert_eq!(taken.len(), 2);
    }

    #[tokio::test]
    async fn a_card_is_changed_at_once_with_its_pictures_made() {
        let dir = tempfile::tempdir().unwrap();
        let banner = dir.path().join("banner.svg");
        std::fs::write(
            &banner,
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="1200" height="480"><rect width="1200" height="480" fill="#2a9d8f"/></svg>"##,
        )
        .unwrap();
        let hub = Arc::new(Taken::default());
        let body = json!({"status": "out for ramen", "frame": null, "banner": [banner]});
        call_through(hub.clone(), "patch", "/v1/me/card", vec![], Some(body))
            .await
            .unwrap();
        let taken = hub.0.lock().unwrap();
        assert_eq!(taken.len(), 1);
        assert_eq!(taken[0].0, "PATCH /v1/me/card");
        let sent = taken[0].1.as_ref().unwrap();
        assert_eq!(sent["status"], "out for ramen");
        assert!(sent["frame"].is_null() && sent["frameMoving"].is_null());
        // A WebP begins with "RIFF".
        assert!(sent["banner"].as_str().unwrap().starts_with("UklGR"));
    }

    #[test]
    fn everything_is_read_and_only_what_people_do_on_pekohub_is_written() {
        for path in ["/v1/posts", "/v1/me/communities", "/v1/people/ada"] {
            assert!(reach(Method::Get, path).is_ok(), "{path}");
        }
        for (method, path) in [
            (Method::Post, "/v1/posts/p_1/replies"),
            (Method::Put, "/v1/me/friends/0b6c7a4e"),
            (Method::Post, "/v1/reports"),
            (Method::Put, "/v1/people/me/bio"),
        ] {
            assert!(reach(method, path).is_ok(), "{path}");
        }
        for path in [
            "/v1/devices",
            "/v1/me/photos",
            "/v1/me",
            "/v1/pages/a",
            "/x",
        ] {
            assert!(reach(Method::Post, path).is_err(), "{path}");
        }
    }

    #[test]
    fn an_answer_comes_in_pieces_that_fit_and_join_to_it() {
        assert_eq!(pieces("").collect::<Vec<_>>(), [""]);
        let long = "日\u{1}\"".repeat(20_000);
        assert_eq!(pieces(&long).collect::<String>(), long);
        for text in pieces(&long) {
            let packet = crate::ipc::packet::ResponsePacket::HubAnswered {
                request_id: u64::MAX,
                status: 200,
                text: text.into(),
                more: true,
            };
            assert!(packet.to_bytes().is_ok());
        }
    }
}
