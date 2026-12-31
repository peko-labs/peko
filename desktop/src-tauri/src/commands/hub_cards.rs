//! Profile cards on PekoHub (hub ADR-025, runtime ADR-167): how people and
//! pekos chose to look. A card holds words and finished pictures, never
//! code. The webview loads nothing from another host, so the pictures come
//! through here, and only from the address PekoHub keeps them at.

use std::time::Duration;

use base64::Engine as _;
use futures::StreamExt as _;

use super::hub_http::{host_of, hub_url, send, HubResponse};
use crate::state::AppState;

/// PekoHub's largest card picture is 400 KB.
const PICTURE_MAX_BYTES: usize = 512 * 1024;
const PICTURE_TIMEOUT: Duration = Duration::from_secs(20);
const PICTURE_PATH: &str = "/v1/cards/pictures/";
/// The most people, and the most pekos, one `hub_cards` asks about
/// (PekoHub's limit).
const PER_ASK: usize = 200;

/// The cards of the PekoHub accounts `people` and of the pekos with the
/// Hub IDs `pekos` (`POST /v1/cards/lookup`), asked as the signed-in
/// account.
#[tauri::command]
pub async fn hub_cards(
    state: tauri::State<'_, AppState>,
    hub: String,
    people: Vec<String>,
    pekos: Vec<String>,
) -> Result<HubResponse, String> {
    let api = crate::clients::hub_origin::hub_api_base(&hub);
    let token = crate::clients::hub_auth::access_token(&state.http, &api)
        .await
        .ok_or_else(|| "Sign in to PekoHub first.".to_string())?;
    let url = hub_url(&hub, "/v1/cards/lookup")?;
    let host = host_of(&url);
    let people: Vec<String> = people.into_iter().take(PER_ASK).collect();
    let pekos: Vec<String> = pekos.into_iter().take(PER_ASK).collect();
    let body = serde_json::json!({ "people": people, "pekos": pekos });
    send(state.http.post(url).bearer_auth(token).json(&body), &host).await
}

/// `address` when it is a card's picture on the hub at `hub`: only its ID
/// is taken from it, so nothing else can be asked for.
fn picture_url(hub: &str, address: &str) -> Result<reqwest::Url, String> {
    let id = address
        .rsplit_once(PICTURE_PATH)
        .map(|(_, id)| id)
        .filter(|id| id.len() == 36 && id.chars().all(|c| c.is_ascii_hexdigit() || c == '-'))
        .ok_or_else(|| "not a card's picture".to_string())?;
    let url = hub_url(hub, &format!("{PICTURE_PATH}{id}"))?;
    if url.as_str() != address {
        return Err("not a picture of this PekoHub".to_string());
    }
    Ok(url)
}

/// One of a card's pictures as a `data:` URL, or `None` when PekoHub does
/// not show it (any more).
#[tauri::command]
pub async fn hub_card_picture(
    state: tauri::State<'_, AppState>,
    hub: String,
    address: String,
) -> Result<Option<String>, String> {
    let url = picture_url(&hub, &address)?;
    let host = host_of(&url);
    let resp = state
        .http
        .get(url)
        .timeout(PICTURE_TIMEOUT)
        .send()
        .await
        .map_err(|e| format!("Couldn't reach {host}: {e}"))?;
    if matches!(resp.status().as_u16(), 404 | 410) {
        return Ok(None);
    }
    let resp = resp.error_for_status().map_err(|e| e.to_string())?;
    let mut bytes = Vec::new();
    let mut body = resp.bytes_stream();
    while let Some(chunk) = body.next().await {
        bytes.extend_from_slice(&chunk.map_err(|e| e.to_string())?);
        if bytes.len() > PICTURE_MAX_BYTES {
            return Ok(None);
        }
    }
    Ok(is_webp(&bytes).then(|| {
        format!(
            "data:image/webp;base64,{}",
            base64::engine::general_purpose::STANDARD.encode(&bytes)
        )
    }))
}

fn is_webp(bytes: &[u8]) -> bool {
    bytes.len() > 12 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WEBP"
}

/// Report a person's or a peko's profile (`POST /v1/reports`, hub ADR-025
/// D6): `target` is `@handle`, `@owner/name` or `peko:<Hub ID>`, and
/// `parts` what of the profile it is about.
#[tauri::command]
pub async fn hub_report_profile(
    state: tauri::State<'_, AppState>,
    hub: String,
    target: String,
    parts: Vec<String>,
    reason: String,
    note: Option<String>,
) -> Result<HubResponse, String> {
    let api = crate::clients::hub_origin::hub_api_base(&hub);
    let token = crate::clients::hub_auth::access_token(&state.http, &api)
        .await
        .ok_or_else(|| "Sign in to PekoHub first.".to_string())?;
    let mut body = serde_json::json!({ "target": target, "reason": reason, "parts": parts });
    if let Some(note) = note.filter(|n| !n.trim().is_empty()) {
        body["note"] = serde_json::Value::String(note);
    }
    let url = hub_url(&hub, "/v1/reports")?;
    let host = host_of(&url);
    send(state.http.post(url).bearer_auth(token).json(&body), &host).await
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "0b6c7a4e-0000-4000-8000-000000000000";

    #[test]
    fn asks_only_for_card_pictures_of_the_hub() {
        let hub = "https://api.pekohub.ai";
        let good = format!("{hub}{PICTURE_PATH}{ID}");
        assert_eq!(picture_url(hub, &good).unwrap().as_str(), good);
        for bad in [
            format!("https://elsewhere.example{PICTURE_PATH}{ID}"),
            format!("{hub}{PICTURE_PATH}{ID}?a=1"),
            format!("{hub}{PICTURE_PATH}../me"),
            format!("{hub}/v1/me/avatar"),
        ] {
            assert!(picture_url(hub, &bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn knows_a_webp() {
        assert!(is_webp(b"RIFF\0\0\0\0WEBPVP8 "));
        assert!(!is_webp(b"<svg onload=alert(1)>"));
    }
}
