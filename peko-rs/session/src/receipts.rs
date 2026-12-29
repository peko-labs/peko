//! Which results a session has written down.
//!
//! A background task's result waits in its session's inbox, which is
//! memory, until a turn takes it in. Whoever keeps the result until then
//! learns here that the session has it.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock, PoisonError};

use tokio::sync::oneshot;

type Waiting = Mutex<HashMap<String, oneshot::Sender<()>>>;

fn waiting() -> &'static Waiting {
    static WAITING: OnceLock<Waiting> = OnceLock::new();
    WAITING.get_or_init(Waiting::default)
}

/// Resolves once a session has written down the result of `task_id`. Call
/// it before the result goes into the inbox.
pub fn expect(task_id: &str) -> oneshot::Receiver<()> {
    let (tell, told) = oneshot::channel();
    waiting()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(task_id.to_string(), tell);
    told
}

/// The result of `task_id` is in its session's record.
pub fn written(task_id: &str) {
    let tell = waiting()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .remove(task_id);
    if let Some(tell) = tell {
        let _ = tell.send(());
    }
}
