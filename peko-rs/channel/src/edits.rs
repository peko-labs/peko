//! Edited messages: a peko's new text for a message it sent.
//!
//! An edit is a post ([`ChannelEvent::edits`]), so it is signed, ordered,
//! mirrored and served as history as posts are. Nothing in the log
//! changes: the store's readers ([`crate::ChannelPort::peek`] and the
//! rest) give a message with its newest text, and the raw log stays what
//! is synced and proven.
//!
//! Only the message's own author edits it, compared by immutable actor
//! key (ADR-081 D1). The newest edit by `(at, msg_id)` wins, so every copy
//! that holds the same posts shows the same text.

use std::collections::HashMap;

use chrono::{DateTime, Utc};

use peko_protocol::channel::ChannelEvent;
use peko_subject::{ActorKeys, ActorRef};

#[derive(Debug, Clone)]
struct Edit {
    author: String,
    at: String,
    msg_id: String,
    text: String,
}

impl Edit {
    fn stamp(&self) -> (Option<DateTime<Utc>>, &str) {
        (self.at.parse().ok(), &self.msg_id)
    }
}

/// The edits of one conversation, by the `msg_id` they change.
#[derive(Debug, Clone, Default)]
pub struct Edits {
    on: HashMap<String, Vec<Edit>>,
}

impl Edits {
    /// Take in the edits among `events`.
    pub fn add<'e>(&mut self, events: impl IntoIterator<Item = &'e ChannelEvent>) {
        for event in events {
            let (
                Some(to),
                ChannelEvent::Posted {
                    author,
                    at,
                    msg_id: Some(msg_id),
                    text,
                    ..
                },
            ) = (event.edits(), event)
            else {
                continue;
            };
            self.on.entry(to.to_string()).or_default().push(Edit {
                author: author.clone(),
                at: at.clone(),
                msg_id: msg_id.clone(),
                text: text.clone(),
            });
        }
    }

    pub fn is_empty(&self) -> bool {
        self.on.is_empty()
    }

    /// The edit that stands on `message`.
    fn newest(&self, message: &ChannelEvent, keys: &dyn ActorKeys) -> Option<&Edit> {
        let ChannelEvent::Posted {
            author,
            msg_id: Some(id),
            ..
        } = message
        else {
            return None;
        };
        if !message.is_message() {
            return None;
        }
        self.on
            .get(id)?
            .iter()
            .filter(|edit| {
                edit.author == *author
                    || match (edit.author.parse::<ActorRef>(), author.parse::<ActorRef>()) {
                        (Ok(a), Ok(b)) => keys.same_actor(&a, &b),
                        _ => false,
                    }
            })
            .max_by(|a, b| a.stamp().cmp(&b.stamp()))
    }

    /// When `message` was last edited (RFC 3339), if it was.
    pub fn edited_at(&self, message: &ChannelEvent, keys: &dyn ActorKeys) -> Option<String> {
        self.newest(message, keys).map(|edit| edit.at.clone())
    }

    /// Give `event` the text its newest edit has.
    pub fn apply(&self, event: &mut ChannelEvent, keys: &dyn ActorKeys) {
        let Some(new) = self.newest(event, keys).map(|edit| edit.text.clone()) else {
            return;
        };
        if let ChannelEvent::Posted { text, .. } = event {
            *text = new;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use peko_protocol::channel::Notice;
    use peko_subject::CanonicalKeys;

    fn post(id: &str, author: &str, second: u32, text: &str, edits: Option<&str>) -> ChannelEvent {
        serde_json::from_value(serde_json::json!({
            "kind": "posted",
            "channel": "chan_abcd1234",
            "author": author,
            "text": text,
            "at": format!("2026-12-29T12:00:{second:02}Z"),
            "msg_id": id,
            "notice": edits.map(Notice::edit),
        }))
        .unwrap()
    }

    const REX: &str = "principal:local:prin_rex";
    const MIO: &str = "principal:local:prin_mio";

    /// The author's newest edit stands, in whichever order the posts came;
    /// anyone else's changes nothing.
    #[test]
    fn the_authors_newest_edit_stands() {
        let message = post("m", REX, 0, "one", None);
        let mut events = vec![
            post("e1", REX, 1, "two", Some("m")),
            post("e2", REX, 2, "three", Some("m")),
            post("e3", MIO, 3, "mine now", Some("m")),
        ];
        for _ in 0..2 {
            let mut edits = Edits::default();
            edits.add(&events);
            let mut shown = message.clone();
            edits.apply(&mut shown, &CanonicalKeys);
            assert!(matches!(&shown, ChannelEvent::Posted { text, .. } if text == "three"));
            assert_eq!(
                edits.edited_at(&message, &CanonicalKeys).as_deref(),
                Some("2026-12-29T12:00:02Z")
            );
            // An edit is not itself edited.
            assert_eq!(edits.edited_at(&events[0], &CanonicalKeys), None);
            events.reverse();
        }
        assert!(!events[0].is_message() && message.is_message());
    }
}
