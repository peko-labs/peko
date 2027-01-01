//! A peko whose model cannot be used is put right from a phone (ADR-168
//! D4): its key was refused, its `ChatGPT` sign-in ended, or the model is
//! gone. Its owner may be far from the computer, and the peko itself
//! cannot answer until this is done.
//!
//! The verbs carry out what Peko Chat does on the computer, as the owner,
//! for pekos and models on this computer. A phone is told which models
//! there are and how each is paid for, never a key.

use serde_json::{json, Value};

use super::devices::arg_str;
use super::AppState;
use crate::ipc::packet::{
    Credential, ModelSummary, ModelUpdateArgs, PlanSignInState, RequestPacket, ResponsePacket,
};
use crate::tunnel::devices::DeviceRecord;

/// Where a model's first key goes, as `peko model add --key` puts it.
const KEY_NAMESPACE: &str = "llm";
const API_KEY: &str = "api_key";

/// How a model is paid for, as a phone is told: `none`, `chatgpt` (a plan,
/// renewed by signing in again) or `key`.
fn paid_with(model: &ModelSummary, credential: Option<&Credential>) -> &'static str {
    match credential {
        Some(c) if c.metadata["oauth"] == "chatgpt_plan" => "chatgpt",
        None if !model.requires_key => "none",
        _ => "key",
    }
}

impl AppState {
    pub(super) async fn verb_models(
        &self,
        device: &DeviceRecord,
        verb: &str,
        args: &Value,
    ) -> Result<Value, String> {
        match verb {
            "models" => self.phone_models().await,
            "model_use" => self.phone_model_use(device, args).await,
            "model_key" => self.phone_model_key(device, args).await,
            _ => self.phone_model_sign_in(device, args).await,
        }
    }

    pub(super) async fn configured_models(&self) -> Result<Vec<ModelSummary>, String> {
        match self
            .as_local_user(RequestPacket::ModelList { request_id: 1 })
            .await?
        {
            ResponsePacket::ModelList { models, .. } => Ok(models),
            _ => Err("unexpected answer".into()),
        }
    }

    async fn configured_model(&self, args: &Value) -> Result<ModelSummary, String> {
        let id = arg_str(args, "model")?;
        self.configured_models()
            .await?
            .into_iter()
            .find(|m| m.id == id)
            .ok_or_else(|| format!("[not_found] there is no model `{id}` on this computer"))
    }

    /// The credential `model` names, without its secret.
    async fn model_credential(&self, model: &ModelSummary) -> Option<Credential> {
        let id = model.credential_id.clone()?;
        match self
            .as_local_user(RequestPacket::CredentialGet { request_id: 1, id })
            .await
        {
            Ok(ResponsePacket::CredentialGot { credential, .. }) => Some(credential),
            _ => None,
        }
    }

    /// The models set up here, and which each of the owner's pekos uses.
    async fn phone_models(&self) -> Result<Value, String> {
        let mut models = Vec::new();
        for model in self.configured_models().await? {
            if !model.enabled {
                continue;
            }
            let credential = self.model_credential(&model).await;
            let paid = paid_with(&model, credential.as_ref());
            models.push(json!({
                "id": model.id,
                "name": model.display_name,
                "paid_with": paid,
                "host": reqwest::Url::parse(&model.base_url)
                    .ok()
                    .and_then(|url| url.host_str().map(str::to_string)),
                "account": credential
                    .filter(|_| paid == "chatgpt")
                    .and_then(|c| c.metadata["account"].as_str().map(str::to_string)),
            }));
        }
        let mut pekos = Vec::new();
        for (name, peko) in self.owned_pekos().await {
            let model = peko.config.read().await.preferred_model_id.clone();
            // The address a DM names this peko by (`conversations`).
            let address = self
                .channel_port
                .actor_info(&peko_subject::ActorRef::from(&peko.id))
                .await
                .address;
            pekos.push(json!({ "peko": name, "address": address, "model": model }));
        }
        Ok(json!({ "models": models, "pekos": pekos }))
    }

    /// Whether `model` answers now, in the provider's own words when not.
    async fn model_answers(&self, model: &str) -> Result<Value, String> {
        match self
            .as_local_user(RequestPacket::ModelTest {
                request_id: 1,
                id: model.to_string(),
            })
            .await?
        {
            ResponsePacket::ModelTested { ok, message, .. } => {
                Ok(json!({ "ok": ok, "message": message }))
            }
            _ => Err("unexpected answer".into()),
        }
    }

    /// Have one of the owner's pekos answer with another model set up here.
    async fn phone_model_use(&self, device: &DeviceRecord, args: &Value) -> Result<Value, String> {
        let name = arg_str(args, "peko")?;
        if !self
            .owned_pekos()
            .await
            .iter()
            .any(|(owned, _)| owned == name)
        {
            return Err("[forbidden] Only the peko's owner chooses its model.".into());
        }
        let model = self.configured_model(args).await?;
        match self
            .as_local_user(RequestPacket::PrincipalUpdate {
                request_id: 1,
                name: name.to_string(),
                description: None,
                status: None,
                exposure: None,
                preferred_model_id: Some(model.id.clone()),
                avatar: None,
                display_name: None,
            })
            .await?
        {
            ResponsePacket::PrincipalUpdated { .. } => {}
            _ => return Err("unexpected answer".into()),
        }
        self.audit_model_change(device, "use", &model.id, Some(name))
            .await;
        self.model_answers(&model.id).await
    }

    /// Replace a model's key. Every model that used the old one uses the
    /// new one.
    async fn phone_model_key(&self, device: &DeviceRecord, args: &Value) -> Result<Value, String> {
        let value = arg_str(args, "value")?.trim();
        if value.is_empty() {
            return Err("[bad_request] `value` is required".into());
        }
        let model = self.configured_model(args).await?;
        let credential = self.model_credential(&model).await;
        match paid_with(&model, credential.as_ref()) {
            "key" => {}
            "chatgpt" => {
                return Err("[bad_request] this model is paid for by a ChatGPT plan".into());
            }
            _ => return Err("[bad_request] this model takes no key".into()),
        }
        let known = credential.is_some();
        let (namespace, name, kind, metadata) = match credential {
            Some(c) => (c.namespace, c.name, c.kind, Some(c.metadata)),
            None => (
                KEY_NAMESPACE.to_string(),
                model.id.clone(),
                API_KEY.to_string(),
                None,
            ),
        };
        let id = match self
            .as_local_user(RequestPacket::CredentialSet {
                request_id: 1,
                namespace,
                name,
                kind,
                material: value.to_string(),
                metadata,
                replace_on: None,
            })
            .await?
        {
            ResponsePacket::CredentialSetDone { id, .. } => id,
            _ => return Err("unexpected answer".into()),
        };
        if !known {
            self.as_local_user(RequestPacket::ModelUpdate {
                request_id: 1,
                args: ModelUpdateArgs {
                    id: model.id.clone(),
                    credential_id: Some(id),
                    ..Default::default()
                },
            })
            .await?;
        }
        self.audit_model_change(device, "key", &model.id, None)
            .await;
        self.model_answers(&model.id).await
    }

    /// Sign in again to the `ChatGPT` plan that pays for a model: without
    /// `flow`, start and answer with the address to open; with it, where
    /// that sign-in stands. The page ends on an address of this computer,
    /// which the phone cannot open, so the person hands it over as `url`.
    async fn phone_model_sign_in(
        &self,
        device: &DeviceRecord,
        args: &Value,
    ) -> Result<Value, String> {
        let model = self.configured_model(args).await?;
        let credential = self.model_credential(&model).await;
        let slot = match credential {
            Some(c) if paid_with(&model, Some(&c)) == "chatgpt" => c.name,
            _ => return Err("[bad_request] no ChatGPT plan pays for this model".into()),
        };
        let Some(flow) = args.get("flow").and_then(Value::as_str) else {
            return match self
                .as_local_user(RequestPacket::ChatgptSignInStart {
                    request_id: 1,
                    name: Some(slot),
                })
                .await?
            {
                ResponsePacket::ChatgptSignInStarted { flow_id, url, .. } => {
                    Ok(json!({ "flow": flow_id, "url": url }))
                }
                _ => Err("unexpected answer".into()),
            };
        };
        let state = match self
            .as_local_user(RequestPacket::ChatgptSignInStatus {
                request_id: 1,
                flow_id: flow.to_string(),
                pasted_url: args.get("url").and_then(Value::as_str).map(str::to_string),
            })
            .await?
        {
            ResponsePacket::ChatgptSignInState { state, .. } => state,
            _ => return Err("unexpected answer".into()),
        };
        Ok(match state {
            PlanSignInState::Waiting => json!({ "state": "waiting" }),
            PlanSignInState::Done { account, .. } => {
                self.audit_model_change(device, "sign_in", &model.id, None)
                    .await;
                let mut answer = self.model_answers(&model.id).await?;
                answer["state"] = json!("done");
                answer["account"] = json!(account);
                answer
            }
            PlanSignInState::Failed { message } => {
                json!({ "state": "failed", "message": message })
            }
            PlanSignInState::Gone => json!({ "state": "gone" }),
        })
    }

    async fn audit_model_change(
        &self,
        device: &DeviceRecord,
        change: &str,
        model: &str,
        peko: Option<&str>,
    ) {
        let _ = self
            .observability
            .audit_security(
                "model.owner_change",
                None,
                json!({
                    "change": change,
                    "model": model,
                    "peko": peko,
                    "via_device": device.device_id,
                }),
            )
            .await;
    }
}
