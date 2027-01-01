//! macOS asks once before an app reads Desktop, Documents or Downloads.
//! The engine is Peko Chat's own process, so the answer given to Peko Chat
//! holds for every peko. Asked here, the owner answers while they sit at
//! the computer, not weeks later when they are out (ADR-168 D7).

use std::path::Path;

use serde::Serialize;

/// One folder macOS guards, and whether Peko may read it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FolderAccess {
    /// `desktop`, `documents` or `downloads`.
    pub folder: &'static str,
    pub allowed: bool,
}

/// Reading a folder is what makes macOS ask, and waits for the answer. One
/// that is not there is not guarded.
fn readable(path: &Path) -> bool {
    match std::fs::read_dir(path) {
        Ok(_) => true,
        Err(e) => e.kind() == std::io::ErrorKind::NotFound,
    }
}

/// Ask for the guarded folders; empty on a system that guards none.
#[tauri::command]
pub async fn folders_ask() -> Result<Vec<FolderAccess>, String> {
    if !cfg!(target_os = "macos") {
        return Ok(Vec::new());
    }
    tokio::task::spawn_blocking(|| {
        [
            ("desktop", dirs::desktop_dir()),
            ("documents", dirs::document_dir()),
            ("downloads", dirs::download_dir()),
        ]
        .into_iter()
        .filter_map(|(folder, path)| {
            Some(FolderAccess {
                folder,
                allowed: readable(&path?),
            })
        })
        .collect()
    })
    .await
    .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_that_is_not_there_needs_no_permission() {
        let dir = std::env::temp_dir();
        assert!(readable(&dir));
        assert!(readable(&dir.join("peko-no-such-folder")));
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_that_cannot_be_read_says_so() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("peko-closed-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o000)).unwrap();
        let closed = std::fs::read_dir(&dir).is_err();
        // Root reads everything.
        assert_eq!(readable(&dir), !closed);
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::remove_dir(&dir).unwrap();
    }
}
