//! Peko Chat opens by itself when the person logs in to their computer.
//!
//! After a reboot, a power cut or an operating system update the pekos on
//! this computer are gone until the app runs again, and someone who is out
//! with only their phone cannot open it. So the app adds itself to what the
//! system starts at login, unless the person turned that off
//! (`app.open_at_login = false` in `config.toml`, the switch in Settings).
//! Started this way it shows no window, only its tray icon ([`quiet`]).
//!
//! - macOS: a launch agent that has LaunchServices open the app. The agent
//!   does not run the app itself: launchd ends what an agent's process
//!   leaves behind, which would be the app that an update starts again.
//! - Windows: a value under the person's `Run` key.
//! - Linux: a desktop entry in the autostart folder.
//!
//! An entry the person switched off in the system's own list stays there,
//! marked off by the system, and is left as it is.

use std::path::{Path, PathBuf};

/// The setting, on when absent.
pub const KEY: &str = "app.open_at_login";
/// What the system passes the app at login.
const FLAG: &str = "--at-login";

/// Set for the copy an update starts when the window was open.
const WINDOW_WAS_OPEN: &str = "PEKO_CHAT_WINDOW_WAS_OPEN";

/// Whether this copy starts without a window: the system started it at
/// login, rather than a person.
pub fn quiet() -> bool {
    starts_quiet(
        std::env::args().any(|arg| arg == FLAG),
        std::env::var_os(WINDOW_WAS_OPEN).is_some(),
    )
}

fn starts_quiet(at_login: bool, window_was_open: bool) -> bool {
    at_login && !window_was_open
}

/// An update starts the app again with the arguments it has, the one from
/// login too. The new copy shows its window if this one does, so the app
/// does not vanish from under someone who pressed Update.
pub fn keep_window(app: &tauri::AppHandle) {
    use tauri::Manager;
    let open = app
        .get_webview_window("main")
        .is_some_and(|window| window.is_visible().unwrap_or(false));
    if open {
        std::env::set_var(WINDOW_WAS_OPEN, "1");
    } else {
        std::env::remove_var(WINDOW_WAS_OPEN);
    }
}

/// Whether the person wants it: on unless they turned it off.
fn wanted(stored: Option<&str>) -> bool {
    !stored.is_some_and(|v| v.trim().eq_ignore_ascii_case("false"))
}

/// Make the system's list agree with the setting. Called when the app
/// starts, once setup is done, and when the setting changes.
pub fn apply() {
    // A build from source is not what should open at login, and before setup
    // there is nothing to start.
    if cfg!(debug_assertions) || crate::home::engine_held() {
        return;
    }
    // Settings that can't be read may hold the person's "off".
    let Ok(stored) = crate::commands::settings::settings_get(KEY.to_string()) else {
        return;
    };
    let result = match app_path() {
        _ if !wanted(stored.as_deref()) => system::remove(),
        Some(app) => system::add(&app),
        // Run from a disk image, say: it will not be there at the next login.
        None => Ok(()),
    };
    if let Err(e) = result {
        eprintln!("[peko-desktop] could not set whether the app opens at login: {e}");
    }
}

/// What the system should open: the app bundle on macOS, the AppImage, or
/// the program. `None` when this copy is somewhere temporary.
fn app_path() -> Option<PathBuf> {
    if let Some(image) = std::env::var_os("APPIMAGE").filter(|_| cfg!(target_os = "linux")) {
        return Some(image.into());
    }
    let exe = std::env::current_exe().ok()?;
    if cfg!(target_os = "macos") {
        return bundle_of(&exe);
    }
    Some(exe)
}

/// The `.app` that `exe` is in, unless it runs from a disk image or from
/// the place macOS moves an app to that was never put in a folder.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn bundle_of(exe: &Path) -> Option<PathBuf> {
    let bundle = exe
        .ancestors()
        .find(|p| p.extension().is_some_and(|e| e == "app"))?;
    let temporary = bundle
        .components()
        .any(|c| c.as_os_str() == "AppTranslocation")
        || bundle.starts_with("/Volumes/Peko Desktop");
    (!temporary).then(|| bundle.to_path_buf())
}

/// Write `text` to `path` unless it is there already.
#[cfg(unix)]
fn write_if_changed(path: &Path, text: &str) -> Result<(), String> {
    if std::fs::read_to_string(path).is_ok_and(|there| there == text) {
        return Ok(());
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    crate::storage::replace_file(path, text.as_bytes()).map_err(|e| e.to_string())
}

#[cfg(unix)]
fn remove_if_there(path: &Path) -> Result<(), String> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.to_string()),
        _ => Ok(()),
    }
}

#[cfg(target_os = "macos")]
mod system {
    use super::{remove_if_there, write_if_changed, FLAG};
    use std::path::{Path, PathBuf};

    const LABEL: &str = "com.pekobot.desktop.login";

    fn agent() -> Result<PathBuf, String> {
        let home = dirs::home_dir().ok_or("no home folder")?;
        Ok(home.join(format!("Library/LaunchAgents/{LABEL}.plist")))
    }

    pub fn add(app: &Path) -> Result<(), String> {
        write_if_changed(&agent()?, &plist(&app.to_string_lossy()))
    }

    pub fn remove() -> Result<(), String> {
        remove_if_there(&agent()?)
    }

    /// `open -g -j`: behind what the person is doing, and hidden.
    /// `AssociatedBundleIdentifiers` has System Settings list it as Peko.
    pub(super) fn plist(app: &str) -> String {
        let app = app
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;");
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>{LABEL}</string>
  <key>AssociatedBundleIdentifiers</key>
  <string>com.pekobot.desktop</string>
  <key>ProgramArguments</key>
  <array>
    <string>/usr/bin/open</string>
    <string>-g</string>
    <string>-j</string>
    <string>{app}</string>
    <string>--args</string>
    <string>{FLAG}</string>
  </array>
  <key>RunAtLoad</key>
  <true/>
</dict>
</plist>
"#
        )
    }
}

#[cfg(target_os = "linux")]
mod system {
    use super::{remove_if_there, write_if_changed, FLAG};
    use std::path::{Path, PathBuf};

    fn entry() -> Result<PathBuf, String> {
        let config = dirs::config_dir().ok_or("no configuration folder")?;
        Ok(config.join("autostart/peko-chat.desktop"))
    }

    pub fn add(app: &Path) -> Result<(), String> {
        let path = entry()?;
        // Desktops switch an entry off by writing so into it.
        if std::fs::read_to_string(&path).is_ok_and(|t| switched_off(&t)) {
            return Ok(());
        }
        write_if_changed(&path, &desktop_entry(&app.to_string_lossy()))
    }

    pub fn remove() -> Result<(), String> {
        remove_if_there(&entry()?)
    }

    pub(super) fn switched_off(entry: &str) -> bool {
        entry.lines().any(|line| {
            matches!(
                line.replace(' ', "").as_str(),
                "Hidden=true" | "X-GNOME-Autostart-enabled=false"
            )
        })
    }

    pub(super) fn desktop_entry(app: &str) -> String {
        // Inside the quotes of `Exec`, these four are escaped, and a
        // backslash once more by the file's own rules; `%` starts a code.
        let mut quoted = String::new();
        for c in app.chars() {
            match c {
                '\\' => quoted.push_str(r"\\\\"),
                '"' | '`' | '$' => {
                    quoted.push_str(r"\\");
                    quoted.push(c);
                }
                '%' => quoted.push_str("%%"),
                c => quoted.push(c),
            }
        }
        format!(
            "[Desktop Entry]\nType=Application\nName=Peko Chat\nExec=\"{quoted}\" {FLAG}\nTerminal=false\n"
        )
    }
}

#[cfg(windows)]
mod system {
    use super::FLAG;
    use std::path::Path;
    use windows_registry::CURRENT_USER;

    const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
    /// Also in `installer/hooks.nsh`, which removes it with the app.
    const NAME: &str = "Peko Chat";

    pub fn add(app: &Path) -> Result<(), String> {
        let command = format!("\"{}\" {FLAG}", app.display());
        let key = CURRENT_USER.create(RUN).map_err(|e| e.to_string())?;
        if key.get_string(NAME).is_ok_and(|there| there == command) {
            return Ok(());
        }
        key.set_string(NAME, &command).map_err(|e| e.to_string())
    }

    pub fn remove() -> Result<(), String> {
        let key = CURRENT_USER.create(RUN).map_err(|e| e.to_string())?;
        if key.get_string(NAME).is_err() {
            return Ok(());
        }
        key.remove_value(NAME).map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_is_on_unless_turned_off() {
        assert!(wanted(None));
        assert!(wanted(Some("true")));
        assert!(!wanted(Some("false")));
    }

    #[test]
    fn only_a_start_at_login_is_quiet_and_not_after_an_update_with_a_window() {
        assert!(starts_quiet(true, false));
        assert!(!starts_quiet(true, true));
        assert!(!starts_quiet(false, false));
    }

    #[test]
    fn only_an_app_in_a_lasting_place_opens_at_login() {
        let of = |exe: &str| bundle_of(Path::new(exe));
        assert_eq!(
            of("/Applications/Peko Desktop.app/Contents/MacOS/peko-desktop"),
            Some(PathBuf::from("/Applications/Peko Desktop.app"))
        );
        assert_eq!(
            of("/Volumes/Work/Apps/Peko Desktop.app/Contents/MacOS/peko-desktop"),
            Some(PathBuf::from("/Volumes/Work/Apps/Peko Desktop.app")),
            "an app on another disk"
        );
        assert_eq!(
            of("/Volumes/Peko Desktop/Peko Desktop.app/Contents/MacOS/peko-desktop"),
            None
        );
        assert_eq!(
            of("/private/var/folders/x/T/AppTranslocation/1/d/Peko Desktop.app/Contents/MacOS/p"),
            None
        );
        assert_eq!(of("/Users/ada/peko/target/release/peko-desktop"), None);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn the_launch_agent_is_one_macos_reads() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("agent.plist");
        write_if_changed(&path, &system::plist("/Apps/Tom & Jo/Peko Desktop.app")).unwrap();
        let read = |key: &str| {
            let out = std::process::Command::new("/usr/bin/plutil")
                .args(["-extract", key, "raw", "-o", "-"])
                .arg(&path)
                .output()
                .unwrap();
            String::from_utf8(out.stdout).unwrap().trim().to_string()
        };
        assert_eq!(
            read("ProgramArguments.3"),
            "/Apps/Tom & Jo/Peko Desktop.app"
        );
        assert_eq!(read("ProgramArguments.5"), FLAG);
        assert_eq!(read("RunAtLoad"), "true");
        remove_if_there(&path).unwrap();
        remove_if_there(&path).unwrap();
        assert!(!path.exists());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_linux_entry_quotes_the_path_and_keeps_being_switched_off() {
        let entry = system::desktop_entry("/opt/My Apps/100%/peko$");
        assert!(
            entry.contains(r#"Exec="/opt/My Apps/100%%/peko\\$" --at-login"#),
            "{entry}"
        );
        assert!(!system::switched_off(&entry));
        assert!(system::switched_off(&format!("{entry}Hidden=true\n")));
    }
}
