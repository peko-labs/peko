//! Work in the background that ended with the last engine.
//!
//! A helper or a long command dies with the engine, and the session that
//! promised its result used to wait for ever. When an engine starts, each
//! such session gets the work back as failed, with how to go on, and a
//! turn to act on it: what to do, and what to tell whom, is the peko's.

use std::sync::Arc;

use crate::principal::manager::PrincipalManager;

/// Tell every loaded peko's sessions what they lost. Called once, when the
/// wake handler is in place.
pub(crate) async fn tell(pm: &Arc<PrincipalManager>, inbox: &Arc<peko_session::InboxRegistry>) {
    for principal in pm.list_all().await {
        let tooling = pm.tooling();
        let executor = tooling
            .async_executor_for(&principal.id, Arc::clone(inbox))
            .await;
        let lost = executor.registry().write().await.take_lost();
        if lost.is_empty() {
            continue;
        }
        let metas = peko_session::manager::SessionManager::new()
            .with_sessions_dir_internal(principal.memory.sessions_dir())
            .list_all_sessions(false)
            .await
            .unwrap_or_default();
        tracing::info!(principal = %principal.id.0, count = lost.len(), "telling sessions what ended with the last engine");
        for task in lost {
            // A helper reads of its own lost work when whoever sent it lets
            // it go on: a turn of its own now would report to nobody.
            // A conversation's session is spawned too, and has a channel.
            let helper = metas.iter().any(|m| {
                m.session_id.to_string() == task.session
                    && m.trigger == "spawn"
                    && m.channel_id.is_none()
            });
            let wake = task.wake && !helper;
            executor
                .deliver_lost(task, principal.id.clone(), wake)
                .await;
        }
    }
}
