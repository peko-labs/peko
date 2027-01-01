//! A computer's new version is installed from a phone (ADR-168 D5).
//!
//! Peko Chat updates itself and this engine with it, from its own button.
//! Where it can, it starts the engine with its update feed in
//! [`FEED_ENV`]; the engine reads there whether a newer version exists,
//! and passes a phone's press on as the line [`INSTALL_LINE`] on stderr,
//! beside `PEKO_VERSION=`. Peko Chat then does what its button does, with
//! the same check of the signature. An engine nobody can update this way
//! has no feed and says so.

use std::time::Duration;

use serde_json::{json, Value};

use super::AppState;
use crate::tunnel::devices::DeviceRecord;

/// The address of Peko Chat's update feed, set by a Peko Chat that can
/// replace itself.
const FEED_ENV: &str = "PEKO_UPDATE_FEED";
/// What Peko Chat reads on stderr to install the newer version.
const INSTALL_LINE: &str = "PEKO_UPDATE_INSTALL";
const FEED_TIMEOUT: Duration = Duration::from_secs(15);

/// `x.y.z` as numbers; a pre-release or build suffix does not count.
fn numbers(version: &str) -> Option<[u64; 3]> {
    let core = version.trim().trim_start_matches('v');
    let core = core.split(['-', '+']).next()?;
    let mut parts = core.split('.').map(|n| n.parse().ok());
    let out = [parts.next()??, parts.next()??, parts.next()??];
    parts.next().is_none().then_some(out)
}

/// The version `feed` offers, if newer than this one.
async fn newer(feed: &str) -> Result<Option<String>, String> {
    let unread = |e: reqwest::Error| format!("Couldn't check for updates: {e}");
    let latest: Value = peko_providers::net::client_builder()
        .timeout(FEED_TIMEOUT)
        .build()
        .map_err(unread)?
        .get(feed)
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(unread)?
        .json()
        .await
        .map_err(unread)?;
    let version = latest["version"].as_str().unwrap_or_default();
    let offered = numbers(version).ok_or("Couldn't check for updates: no version in the feed")?;
    Ok(numbers(crate::VERSION)
        .is_some_and(|own| offered > own)
        .then(|| version.trim_start_matches('v').to_string()))
}

impl AppState {
    pub(super) async fn verb_update(
        &self,
        device: &DeviceRecord,
        install: bool,
    ) -> Result<Value, String> {
        let feed = std::env::var(FEED_ENV).ok().filter(|f| !f.is_empty());
        if install {
            self.install_update(device, feed.as_deref()).await
        } else {
            Self::update_offer(feed.as_deref()).await
        }
    }

    pub(super) async fn update_offer(feed: Option<&str>) -> Result<Value, String> {
        let available = match feed {
            Some(feed) => newer(feed).await?,
            None => None,
        };
        Ok(json!({
            "current": crate::VERSION,
            "available": available,
            "can_install": feed.is_some(),
        }))
    }

    pub(super) async fn install_update(
        &self,
        device: &DeviceRecord,
        feed: Option<&str>,
    ) -> Result<Value, String> {
        let feed = feed.ok_or("[bad_request] Peko on this computer can't be updated from here.")?;
        let version = newer(feed)
            .await?
            .ok_or("[bad_request] This computer already has the newest version.")?;
        let _ = self
            .observability
            .audit_security(
                "update.owner_install",
                None,
                json!({
                    "from": crate::VERSION,
                    "to": version,
                    "via_device": device.device_id,
                }),
            )
            .await;
        eprintln!("{INSTALL_LINE}");
        Ok(json!({ "installing": version }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    /// A feed that offers `version`.
    async fn feed(version: &str) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("http://{}/latest.json", listener.local_addr().unwrap());
        let body = json!({ "version": version }).to_string();
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let _ = socket.read(&mut [0u8; 4096]).await;
                let _ = socket
                    .write_all(
                        format!(
                            "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                            body.len()
                        )
                        .as_bytes(),
                    )
                    .await;
            }
        });
        address
    }

    #[test]
    fn versions_compare_as_numbers() {
        assert!(numbers("0.22.10") > numbers("v0.22.9"));
        assert_eq!(numbers("1.2.3-rc.1+build"), Some([1, 2, 3]));
        assert_eq!(numbers("1.2"), None);
        assert_eq!(numbers("latest"), None);
    }

    #[tokio::test]
    async fn a_newer_version_is_offered_only_where_it_can_be_installed() {
        let offer = AppState::update_offer(Some(&feed("999.0.0").await))
            .await
            .unwrap();
        assert_eq!(offer["available"], "999.0.0");
        assert_eq!(offer["can_install"], true);
        assert_eq!(offer["current"], crate::VERSION);

        let same = AppState::update_offer(Some(&feed(crate::VERSION).await))
            .await
            .unwrap();
        assert_eq!(same["available"], Value::Null);

        let none = AppState::update_offer(None).await.unwrap();
        assert_eq!(none["can_install"], false);
        assert_eq!(none["available"], Value::Null);

        assert!(AppState::update_offer(Some(&feed("soon").await))
            .await
            .is_err());
    }
}
