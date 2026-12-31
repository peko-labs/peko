//! What a peko is told of the community it is answering in (ADR-159 D2c).
//!
//! PekoHub sends the channel's last messages with each question, as they
//! stand then, so the turn reads those and not what earlier turns stored:
//! a message deleted since is gone. The poller marks the session with the
//! frame while such a run is live; the loop reads it.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex, PoisonError};

static FRAMES: LazyLock<Mutex<HashMap<String, String>>> = LazyLock::new(Default::default);

/// Holds a session's frame until dropped.
pub struct CommunityTurn(String);

impl CommunityTurn {
    #[must_use]
    pub fn begin(session: &str, frame: String) -> Self {
        FRAMES
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(session.to_string(), frame);
        Self(session.to_string())
    }
}

impl Drop for CommunityTurn {
    fn drop(&mut self) {
        FRAMES
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.0);
    }
}

/// The frame of the community run in `session`, when its question came with
/// the channel's messages.
#[must_use]
pub fn frame(session: &str) -> Option<String> {
    FRAMES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(session)
        .cloned()
}
