//! The widget on a profile card (hub ADR-025 D9): a stranger's small page,
//! run in a window of its own.
//!
//! In a frame of the app's page a script that never ends would freeze the
//! app. A window has a web view, and so a process, apart: this module asks it
//! every second whether it still answers, and closes it when it does not. The
//! page can go nowhere else, open nothing, download nothing and keep nothing,
//! and reaches no command of the app: it is a remote page without a
//! capability.

use std::time::{Duration, Instant};

use tauri::webview::NewWindowResponse;
use tauri::{AppHandle, Emitter, Manager, WebviewUrl, WebviewWindow, WebviewWindowBuilder};

/// The window's label: there is one widget at a time.
pub const WIDGET_LABEL: &str = "card-widget";
/// Sent to the main window when a widget was closed because it hung.
const STOPPED_EVENT: &str = "card-widget-stopped";

const WIDTH: f64 = 360.0;
const HEIGHT: f64 = 480.0;
const ASK_EVERY: Duration = Duration::from_secs(1);
/// How long a widget may leave the app without an answer.
const ANSWER_WITHIN: Duration = Duration::from_secs(3);
/// How long it may take to load. One whose first script never ends never does.
const LOADED_WITHIN: Duration = Duration::from_secs(20);

/// Taken away before the page's first line: a connection between browsers,
/// the one way out that the page's own policy does not close, and dialogs,
/// which would look like the app's own.
const NOT_ITS: &str = "for (const name of ['RTCPeerConnection', 'webkitRTCPeerConnection', \
     'RTCDataChannel', 'WebTransport', 'alert', 'confirm', 'prompt']) { try { \
     Object.defineProperty(window, name, { value: undefined, writable: false, configurable: \
     false }); } catch {} }";

/// `address` when it is a hosted page's: a host of its own, and nothing else.
fn widget_url(address: &str) -> Result<tauri::Url, String> {
    let url = tauri::Url::parse(address).map_err(|_| "not a widget's address".to_string())?;
    let own_host = url.domain().is_some_and(|host| {
        let labels: Vec<&str> = host.split('.').collect();
        labels.len() >= 3 && labels.iter().all(|label| !label.is_empty())
    });
    let plain = url.username().is_empty()
        && url.password().is_none()
        && url.port().is_none()
        && url.path() == "/"
        && url.query().is_none()
        && url.fragment().is_none();
    if url.scheme() != "https" || !own_host || !plain {
        return Err("not a widget's address".to_string());
    }
    Ok(url)
}

/// Run the widget at `address`, in place of one that runs. `title` is the
/// window's.
#[tauri::command]
pub async fn open_card_widget(
    app: AppHandle,
    address: String,
    title: String,
) -> Result<(), String> {
    let url = widget_url(&address)?;
    close(&app).await;
    let origin = url.origin();
    let window = WebviewWindowBuilder::new(&app, WIDGET_LABEL, WebviewUrl::External(url))
        .title(title)
        .inner_size(WIDTH, HEIGHT)
        .min_inner_size(240.0, 240.0)
        .center()
        .incognito(true)
        .initialization_script_for_all_frames(NOT_ITS)
        .on_navigation(move |to| to.origin() == origin)
        .on_new_window(|_, _| NewWindowResponse::Deny)
        .on_download(|_, _| false);
    let window = match crate::webview_language::browser_args() {
        Some(args) => window.additional_browser_args(args),
        None => window,
    };
    let window = match app.get_webview_window("main") {
        Some(main) => window.parent(&main).map_err(|e| e.to_string())?,
        None => window,
    };
    let window = window.build().map_err(|e| e.to_string())?;
    tauri::async_runtime::spawn(watch(app, window));
    Ok(())
}

/// Stop the widget, as its card closes.
#[tauri::command]
pub async fn close_card_widget(app: AppHandle) {
    close(&app).await;
}

async fn close(app: &AppHandle) {
    let Some(window) = app.get_webview_window(WIDGET_LABEL) else {
        return;
    };
    let _ = window.destroy();
    // Its label is free once it is gone.
    for _ in 0..50 {
        if app.get_webview_window(WIDGET_LABEL).is_none() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Close `window` when its page stops answering, or never finishes loading.
async fn watch(app: AppHandle, window: WebviewWindow) {
    let opened = Instant::now();
    loop {
        tokio::time::sleep(ASK_EVERY).await;
        let (answer, answered) = tokio::sync::mpsc::channel::<String>(1);
        let asked = window.eval_with_callback("1", move |said| {
            let _ = answer.try_send(said);
        });
        // Closed, by its reader or for another widget.
        if asked.is_err() || window.is_visible().is_err() {
            return;
        }
        match heard(answered, ANSWER_WITHIN).await {
            Heard::Here => continue,
            Heard::Loading if opened.elapsed() < LOADED_WITHIN => continue,
            _ => {}
        }
        if window.is_visible().is_ok() {
            let _ = window.destroy();
            let _ = app.emit_to("main", STOPPED_EVENT, ());
        }
        return;
    }
}

#[derive(Debug, PartialEq)]
enum Heard {
    Here,
    /// On a Mac and on Linux a page that still loads is not asked at all.
    Loading,
    Nothing,
}

async fn heard(mut answered: tokio::sync::mpsc::Receiver<String>, within: Duration) -> Heard {
    match tokio::time::timeout(within, answered.recv()).await {
        Ok(Some(said)) if said == "1" => Heard::Here,
        Ok(None) => Heard::Loading,
        _ => Heard::Nothing,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runs_only_a_hosted_page() {
        assert!(widget_url("https://sky-0123456789abcdef.peko.page/").is_ok());
        for bad in [
            "http://sky.peko.page/",
            "https://peko.page/",
            "https://localhost/",
            "https://127.0.0.1/",
            "https://sky.peko.page:8443/",
            "https://a@sky.peko.page/",
            "https://sky.peko.page/?a=1",
            "tauri://localhost/",
            "file:///etc/passwd",
            "javascript:alert(1)",
        ] {
            assert!(widget_url(bad).is_err(), "{bad}");
        }
    }

    #[tokio::test]
    async fn tells_a_page_that_loads_from_one_that_hangs_or_died() {
        let short = Duration::from_millis(30);
        for (said, means) in [
            ("1", Heard::Here),
            ("", Heard::Nothing),
            ("null", Heard::Nothing),
        ] {
            let (answer, answered) = tokio::sync::mpsc::channel(1);
            answer.try_send(said.to_string()).unwrap();
            assert_eq!(heard(answered, short).await, means, "{said}");
        }
        let (_hangs, answered) = tokio::sync::mpsc::channel(1);
        assert_eq!(heard(answered, short).await, Heard::Nothing);
        let (not_asked, answered) = tokio::sync::mpsc::channel(1);
        drop(not_asked);
        assert_eq!(heard(answered, short).await, Heard::Loading);
    }
}
