//! Summaries a conversation's turn leaves behind.
//!
//! A long conversation is summarized beside an answer, and the summary can
//! take a minute longer. The answer goes out at once; the summary is
//! finished here, and the conversation's next turn waits for it before it
//! loads the history ([`ready`]).

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};

use peko_engine::PendingSummary;
use tokio::sync::RwLock;
use tokio_util::sync::CancellationToken;

/// By session id; the token is cancelled when the summary is done.
static UNDERWAY: LazyLock<Mutex<HashMap<String, CancellationToken>>> =
    LazyLock::new(Default::default);

/// Takes the entry away however the work ends.
struct Underway(String);

impl Drop for Underway {
    fn drop(&mut self) {
        if let Some(done) = UNDERWAY.lock().expect("summaries mutex").remove(&self.0) {
            done.cancel();
        }
    }
}

/// Finish `summary` in the background and record it in `session`.
pub fn finish(
    session_id: &str,
    session: Arc<RwLock<peko_session::Session>>,
    summary: PendingSummary,
) {
    UNDERWAY
        .lock()
        .expect("summaries mutex")
        .insert(session_id.to_string(), CancellationToken::new());
    let underway = Underway(session_id.to_string());
    tokio::spawn(async move {
        let _underway = underway;
        summary.finish(&session).await;
    });
}

/// Wait until no summary of `session_id` is being finished, or `stopped`.
pub async fn ready(session_id: &str, stopped: Option<&CancellationToken>) {
    let underway = UNDERWAY
        .lock()
        .expect("summaries mutex")
        .get(session_id)
        .cloned();
    let Some(done) = underway else {
        return;
    };
    match stopped {
        Some(stopped) => tokio::select! {
            () = done.cancelled() => {}
            () = stopped.cancelled() => {}
        },
        None => done.cancelled().await,
    }
}
