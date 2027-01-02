//! A new peko made from a phone (ADR-108 D23). Its owner gives it a name
//! and one of the models set up on this computer; everything else is as
//! Peko Chat creates one without a seed. A seed may run commands, so it
//! stays with the computer.

use serde_json::{json, Value};

use super::devices::arg_str;
use super::AppState;
use crate::ipc::packet::{RequestPacket, ResponsePacket};
use crate::principal::config::validate_display_name;
use crate::tunnel::devices::DeviceRecord;

/// The handle of a peko whose name has no characters for one.
const PLAIN_HANDLE: &str = "peko";
const MAX_HANDLE_CHARS: usize = 30;

/// A handle for a peko called `name` that is not in `taken`: the name in
/// small letters, and a number when that one is taken.
fn handle_for(name: &str, taken: &[String]) -> String {
    let words: Vec<String> = name
        .split(|c: char| c.is_whitespace() || c == '-')
        .filter(|word| !word.is_empty())
        .map(str::to_ascii_lowercase)
        .collect();
    let joined = words.join("-");
    let usable = joined
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        && joined.starts_with(|c: char| c.is_ascii_alphabetic())
        && joined.len() <= MAX_HANDLE_CHARS;
    let base = if usable { &joined } else { PLAIN_HANDLE };
    let free = |handle: &String| !taken.iter().any(|t| t.eq_ignore_ascii_case(handle));
    // One number more than there are names: one of them is free.
    std::iter::once(base.to_string())
        .chain((2..taken.len() + 3).map(|n| format!("{base}-{n}")))
        .find(free)
        .unwrap_or_else(|| base.to_string())
}

impl AppState {
    /// Create a peko the person owns. It writes to them first, as every
    /// new peko does, so its chat comes to the phone by itself.
    pub(super) async fn verb_peko_create(
        &self,
        device: &DeviceRecord,
        args: &Value,
    ) -> Result<Value, String> {
        let name = validate_display_name(arg_str(args, "name")?)
            .map_err(|e| format!("[bad_request] {e}"))?
            .ok_or("[bad_request] `name` is required")?;
        let model = arg_str(args, "model")?;
        if !self
            .configured_models()
            .await?
            .iter()
            .any(|m| m.id == model && m.enabled)
        {
            return Err(format!(
                "[not_found] there is no model `{model}` on this computer"
            ));
        }
        let mut taken = Vec::new();
        for peko in self.principal_manager.list_all().await {
            taken.push(peko.config.read().await.name.clone());
        }
        let handle = handle_for(&name, &taken);
        match self
            .as_local_user(RequestPacket::PrincipalCreate {
                request_id: 1,
                name: handle.clone(),
                description: None,
                model_id: model.to_string(),
                seed: None,
                seed_path: None,
                seed_from: None,
                accept_setup: false,
            })
            .await?
        {
            ResponsePacket::PrincipalCreated { .. } => {}
            _ => return Err("unexpected answer".into()),
        }
        let _ = self
            .observability
            .audit_security(
                "principal.owner_create",
                None,
                json!({ "peko": handle, "model": model, "via_device": device.device_id }),
            )
            .await;
        if name != handle {
            // The peko is there either way: it then goes by its handle.
            if let Err(e) = self
                .as_local_user(RequestPacket::PrincipalUpdate {
                    request_id: 1,
                    name: handle.clone(),
                    description: None,
                    status: None,
                    exposure: None,
                    preferred_model_id: None,
                    avatar: None,
                    display_name: Some(name.clone()),
                })
                .await
            {
                tracing::warn!(peko = %handle, "a new peko's name was not set: {e}");
            }
        }
        Ok(json!({ "peko": handle, "name": name }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_handle_comes_from_the_name() {
        let taken = vec!["Nala".to_string(), "peko".to_string(), "peko-2".to_string()];
        for (name, handle) in [
            ("Kit", "kit"),
            ("Trip Planner", "trip-planner"),
            ("Nala", "nala-2"),
            ("ミツ", "peko-3"),
            ("../etc", "peko-3"),
            ("7", "peko-3"),
            (" - ", "peko-3"),
        ] {
            assert_eq!(handle_for(name, &taken), handle, "{name}");
            crate::common::identifiers::validate_agent_name(handle).unwrap();
        }
        assert_eq!(handle_for(&"a".repeat(40), &[]), "peko");
    }
}
