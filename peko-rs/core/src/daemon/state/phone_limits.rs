//! A peko that used up what its owner lets it use goes on when the owner
//! raises that from a phone (ADR-168 F8). Until then it waits for the
//! period to start again, which may be weeks.
//!
//! A phone is told the limits that are set and changes those; setting the
//! first one, or the period, stays with the computer.

use peko_quota::{QuotaConfig, QuotaState};
use serde_json::{json, Value};

use super::devices::arg_str;
use super::AppState;
use crate::ipc::packet::{RequestPacket, ResponsePacket};
use crate::tunnel::devices::DeviceRecord;

/// The limits that hold for a period: what is counted, how much of it is
/// used, and how much is allowed.
#[allow(clippy::cast_precision_loss)]
fn limits(config: &QuotaConfig, state: &QuotaState) -> Vec<(&'static str, f64, f64)> {
    [
        (
            "usd",
            state.cost_usd.unwrap_or(0.0),
            config.budget_per_cycle,
        ),
        (
            "input_tokens",
            state.input_tokens as f64,
            config.input_tokens.map(|n| n as f64),
        ),
        (
            "output_tokens",
            state.output_tokens as f64,
            config.output_tokens.map(|n| n as f64),
        ),
        (
            "requests",
            state.request_count as f64,
            config.request_count.map(|n| n as f64),
        ),
    ]
    .into_iter()
    .filter_map(|(what, used, limit)| Some((what, used, limit?)))
    .collect()
}

/// `config` with the limit on `what` at `to`.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn with_limit(mut config: QuotaConfig, what: &str, to: f64) -> QuotaConfig {
    match what {
        "usd" => config.budget_per_cycle = Some(to),
        "input_tokens" => config.input_tokens = Some(to as u64),
        "output_tokens" => config.output_tokens = Some(to as u64),
        _ => config.request_count = Some(to as u64),
    }
    config
}

impl AppState {
    pub(super) async fn verb_limits(&self) -> Result<Value, String> {
        let mut pekos = Vec::new();
        for (name, peko) in self.owned_pekos().await {
            let (state, config) = self.peko_quota(&name).await?;
            // The address a DM names this peko by (`conversations`).
            let address = self
                .channel_port
                .actor_info(&peko_subject::ActorRef::from(&peko.id))
                .await
                .address;
            pekos.push(json!({
                "peko": name,
                "address": address,
                "cycle": config.cycle,
                "starts_again_at": state.window_end,
                "limits": limits(&config, &state)
                    .into_iter()
                    .map(|(what, used, limit)| json!({ "what": what, "used": used, "limit": limit }))
                    .collect::<Vec<_>>(),
            }));
        }
        Ok(json!({ "pekos": pekos }))
    }

    /// Allow one of the owner's pekos more. What waited for it goes on by
    /// itself (`daemon::continuations`).
    pub(super) async fn verb_limit_set(
        &self,
        device: &DeviceRecord,
        args: &Value,
    ) -> Result<Value, String> {
        let name = arg_str(args, "peko")?;
        if !self
            .owned_pekos()
            .await
            .iter()
            .any(|(owned, _)| owned == name)
        {
            return Err("[forbidden] Only the peko's owner changes its limits.".into());
        }
        let what = arg_str(args, "what")?;
        let to = args
            .get("limit")
            .and_then(Value::as_f64)
            .ok_or("[bad_request] `limit` must be a number")?;
        let (state, config) = self.peko_quota(name).await?;
        let Some((_, used, from)) = limits(&config, &state)
            .into_iter()
            .find(|(set, _, _)| *set == what)
        else {
            return Err(format!("[not_found] {name} has no limit on `{what}`"));
        };
        if to <= used {
            return Err("[bad_request] `limit` must be more than what is used already".into());
        }
        self.as_local_user(RequestPacket::QuotaSet {
            request_id: 1,
            name: name.to_string(),
            is_peer: false,
            config: with_limit(config, what, to),
        })
        .await?;
        let _ = self
            .observability
            .audit_security(
                "quota.owner_change",
                None,
                json!({
                    "peko": name,
                    "what": what,
                    "from": from,
                    "to": to,
                    "via_device": device.device_id,
                }),
            )
            .await;
        self.verb_limits().await
    }

    async fn peko_quota(&self, name: &str) -> Result<(QuotaState, QuotaConfig), String> {
        match self
            .as_local_user(RequestPacket::QuotaGet {
                request_id: 1,
                name: name.to_string(),
                is_peer: false,
            })
            .await?
        {
            ResponsePacket::QuotaStatus { state, config, .. } => Ok((state, config)),
            _ => Err("unexpected answer".into()),
        }
    }
}
