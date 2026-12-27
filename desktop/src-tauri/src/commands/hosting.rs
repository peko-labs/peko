//! Beta codes: a peko on a server someone else runs (`docker/peko-host.sh`).
//!
//! A code has 16 characters. PekoHub is sent only the first six, which name
//! the place waiting on the server. The last ten are between this computer
//! and that server: with them the two prove themselves to each other when
//! the server joins the account's devices (runtime ADR-111 D3). They are
//! split here, so the window cannot send PekoHub the whole code.

use super::device::NOT_SIGNED_IN;
use super::hub_http::{host_of, hub_url, send, HubResponse};
use crate::state::AppState;

/// A typed code, in its two uses.
#[derive(PartialEq, Eq)]
struct BetaCode {
    /// What PekoHub knows it by.
    place: String,
    /// What the server and this computer prove themselves with: the secret
    /// half, under a two-character label PekoHub routes by.
    join: String,
}

/// Read a code however it is typed: any case, spaces and hyphens left out,
/// O as 0, I and L as 1. `None` when it is not one.
fn read_code(typed: &str) -> Option<BetaCode> {
    let mut code = String::new();
    for c in typed.chars() {
        match c.to_ascii_uppercase() {
            c if c == '-' || c.is_whitespace() => {}
            'O' => code.push('0'),
            'I' | 'L' => code.push('1'),
            c if c.is_ascii_alphanumeric() && c != 'U' => code.push(c),
            _ => return None,
        }
    }
    (code.len() == 16).then(|| BetaCode {
        place: code[..6].to_string(),
        join: format!("{}{}", &code[..2], &code[6..]),
    })
}

/// The answer PekoHub gives for a code it does not know.
fn not_a_code() -> HubResponse {
    HubResponse {
        status: 404,
        body: r#"{"error":"Not a beta code","code":"unknown_code"}"#.to_string(),
    }
}

async fn ask(
    state: &AppState,
    hub: &str,
    path: &str,
    body: Option<serde_json::Value>,
) -> Result<HubResponse, String> {
    let api = crate::clients::hub_origin::hub_api_base(hub);
    let token = crate::clients::hub_auth::access_token(&state.http, &api)
        .await
        .ok_or_else(|| NOT_SIGNED_IN.to_string())?;
    let url = hub_url(hub, path)?;
    let host = host_of(&url);
    let request = match body {
        Some(body) => state.http.post(url).json(&body),
        None => state.http.get(url),
    };
    send(request.bearer_auth(token), &host).await
}

/// What a beta code gives: who runs the server and until when.
#[tauri::command]
pub async fn beta_code_check(
    state: tauri::State<'_, AppState>,
    hub: String,
    code: String,
) -> Result<HubResponse, String> {
    let Some(code) = read_code(&code) else {
        return Ok(not_a_code());
    };
    let body = serde_json::json!({ "code": code.place });
    ask(&state, &hub, "/v1/hosting/check", Some(body)).await
}

/// Use a beta code for a peko called `name`. This computer first holds the
/// code's secret half, so that the server can join the moment it is told.
#[tauri::command]
pub async fn beta_code_use(
    state: tauri::State<'_, AppState>,
    hub: String,
    code: String,
    name: String,
) -> Result<HubResponse, String> {
    let Some(code) = read_code(&code) else {
        return Ok(not_a_code());
    };
    super::device::hold(&code.join).await?;
    let body = serde_json::json!({ "code": code.place, "name": name });
    ask(&state, &hub, "/v1/hosting/use", Some(body)).await
}

/// Where the account's hosted peko stands (404: it has none).
#[tauri::command]
pub async fn hosted_place(
    state: tauri::State<'_, AppState>,
    hub: String,
) -> Result<HubResponse, String> {
    ask(&state, &hub, "/v1/hosting/use", None).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_code_is_split_however_it_is_typed() {
        for typed in ["ZWTF-Q6NR-6VRQ-WC01", " zwtfq6nr 6vrq-wcoL "] {
            let code = read_code(typed).unwrap();
            assert_eq!(code.place, "ZWTFQ6");
            assert_eq!(code.join, "ZWNR6VRQWC01");
        }
    }

    #[test]
    fn what_is_not_a_code_is_refused() {
        for typed in [
            "",
            "ZWTF-Q6NR-6VRQ",
            "ZWTF-Q6NR-6VRQ-WC011",
            "ZWTF-Q6NR-6VRQ-WCU1",
            "ZWTF_Q6NR-6VRQ-WC01",
        ] {
            assert!(read_code(typed).is_none(), "{typed}");
        }
    }
}
