//! The sandbox for what a peko runs on a Mac.
//!
//! A command that a peko runs is a program of the owner's user, so it can
//! do what the owner's own terminal can. With the sandbox on for a peko, its
//! `Bash` commands, workflows and the commands in its skills run under
//! macOS's own sandbox. They keep the owner's files, the network and the
//! usual tools, and lose what would let them decide in the owner's place:
//! the engine's own door, its records and keys, the rules of every peko, and
//! steering or starting other apps.
//!
//! `peko` commands reach the engine at a door of their own
//! ([`pekos_socket`]), which takes only [`takes`]. The setting is off until
//! the owner turns it on for a peko ([`set`]). It lies in the engine's
//! records, where no sandboxed command writes it.
//!
//! What it does not cover is in `docs/SECURITY_MODEL.md`.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use tokio::process::Command;

use crate::ipc::RequestPacket;

/// Whether this computer has the sandbox at all.
pub const AVAILABLE: bool = cfg!(target_os = "macos");

const PROGRAM: &str = "/usr/bin/sandbox-exec";
const FILE: &str = "sandboxed-pekos.json";

/// The door of the engine for what runs in the sandbox: beside the
/// engine's own, in a folder of its own so that the answers fit there too.
#[must_use]
pub fn pekos_socket(run_dir: &Path) -> PathBuf {
    run_dir.join("pekos").join("engine.sock")
}

fn file(runtime_dir: &Path) -> PathBuf {
    runtime_dir.join(FILE)
}

fn read(runtime_dir: &Path) -> Result<BTreeSet<String>> {
    let path = file(runtime_dir);
    match std::fs::read(&path) {
        Ok(bytes) => {
            serde_json::from_slice(&bytes).with_context(|| format!("read {}", path.display()))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(BTreeSet::new()),
        Err(e) => Err(e).with_context(|| format!("read {}", path.display())),
    }
}

/// Whether the commands of the peko with the ID `peko` run in the sandbox.
///
/// # Errors
/// When the setting cannot be read. Nothing is run then.
pub fn is_on(runtime_dir: &Path, peko: &str) -> Result<bool> {
    Ok(AVAILABLE && read(runtime_dir)?.contains(peko))
}

/// Turn the sandbox on or off for the peko with the ID `peko`.
///
/// # Errors
/// On another system than macOS, or when the setting cannot be written.
pub fn set(runtime_dir: &Path, peko: &str, on: bool) -> Result<()> {
    anyhow::ensure!(
        AVAILABLE || !on,
        "the sandbox for a peko's commands is on the Mac only for now"
    );
    let mut pekos = read(runtime_dir)?;
    let changed = if on {
        pekos.insert(peko.to_string())
    } else {
        pekos.remove(peko)
    };
    if changed {
        let path = file(runtime_dir);
        peko_fs_persistence::atomic_write_private(&path, &serde_json::to_vec_pretty(&pekos)?)
            .with_context(|| format!("write {}", path.display()))?;
    }
    Ok(())
}

/// The door of the engine that a program run for the peko with the ID `peko`
/// is told of.
pub(crate) fn socket_for(peko: &str) -> PathBuf {
    let runtime_dir = crate::common::paths::PathResolver::default().runtime_dir();
    // A setting that cannot be read runs nothing, see `command`.
    if is_on(&runtime_dir, peko).unwrap_or(true) {
        pekos_socket(&crate::common::paths::default_run_dir())
    } else {
        crate::ipc::default_socket_path()
    }
}

/// A command that runs `program` for the peko with the ID `peko`: in the
/// sandbox when that is on for it. The caller adds the arguments.
///
/// # Errors
/// When the setting cannot be read, or the folders it protects not found.
pub(crate) fn command(program: impl AsRef<std::ffi::OsStr>, peko: Option<&str>) -> Result<Command> {
    let resolver = crate::common::paths::PathResolver::default();
    let on = match peko {
        Some(peko) => is_on(&resolver.runtime_dir(), peko)?,
        None => false,
    };
    if !on {
        return Ok(Command::new(program));
    }
    let run_dir = crate::common::paths::default_run_dir();
    let mut command = Command::new(PROGRAM);
    command
        .arg("-p")
        .arg(profile(&Kept::here(&resolver, &run_dir)?))
        .arg(program)
        .env(crate::ipc::DAEMON_SOCK_ENV, pekos_socket(&run_dir));
    Ok(command)
}

/// The folders the sandbox is about, as the system names them: it goes by
/// where a path leads, not by the links on the way.
struct Kept {
    run: PathBuf,
    /// Not read and not written: the engine's folder and keys.
    closed: Vec<PathBuf>,
    /// Read all the same: the package that workflows import.
    package: PathBuf,
    /// Read but not written: settings, records, and Peko itself.
    fixed: Vec<PathBuf>,
    pekos: PathBuf,
    user: PathBuf,
}

/// `path` where it leads. A part that is not there yet keeps its name.
fn real(path: &Path) -> PathBuf {
    if let Ok(real) = path.canonicalize() {
        return real;
    }
    match (path.parent(), path.file_name()) {
        (Some(parent), Some(name)) if parent != path => real(parent).join(name),
        _ => path.to_path_buf(),
    }
}

impl Kept {
    fn here(resolver: &crate::common::paths::PathResolver, run_dir: &Path) -> Result<Self> {
        let config = resolver.config_dir();
        let data = resolver.data_dir();
        let user = dirs::home_dir().context("no home folder")?;
        // The app it is part of, or else the program alone: the folder it
        // lies in may hold the owner's other programs.
        let itself = std::env::current_exe().ok().map(|exe| {
            let app = exe
                .ancestors()
                .find(|dir| dir.extension().is_some_and(|e| e == "app"));
            app.unwrap_or(&exe).to_path_buf()
        });
        let kept = Self {
            run: real(run_dir),
            closed: vec![
                real(&resolver.runtime_dir()),
                real(&config.join("vault.enc")),
                real(&data.join("identities")),
            ],
            package: real(&resolver.runtime_dir().join("python")),
            fixed: [config, data, resolver.cache_dir()]
                .into_iter()
                .map(real)
                .chain(itself.map(|path| real(&path)))
                .collect(),
            pekos: real(&resolver.principals_root_dir()),
            user: real(&user),
        };
        // A pattern has no way to write these.
        let odd = |path: &Path| path.to_string_lossy().contains(['"', '\n']);
        anyhow::ensure!(
            !odd(&kept.pekos),
            "the sandbox cannot protect the folder {}: its name has a quote or a line break in it",
            kept.pekos.display()
        );
        Ok(kept)
    }

    /// Every folder that something protected lies in. Moving one would move
    /// it out from under its rules.
    fn above(&self) -> BTreeSet<&Path> {
        [&self.run, &self.pekos]
            .into_iter()
            .chain(&self.closed)
            .chain(&self.fixed)
            .flat_map(|path| path.ancestors())
            .filter(|path| path.parent().is_some())
            .collect()
    }
}

/// `path` as a string in a profile.
fn quoted(path: &Path) -> String {
    let text = path.to_string_lossy();
    format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""))
}

/// `text` as itself in a pattern of a profile, in upper or lower case: a
/// Mac's disk takes `policy.md` for `POLICY.md`.
fn literally(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars() {
        if c.is_ascii_alphabetic() {
            out.extend(['[', c.to_ascii_lowercase(), c.to_ascii_uppercase(), ']']);
        } else {
            if r".[]()*+?{}|^$\".contains(c) {
                out.push('\\');
            }
            out.push(c);
        }
    }
    out
}

fn profile(kept: &Kept) -> String {
    let subpath = |path: &PathBuf| format!("(subpath {})", quoted(path));
    let list = |paths: &[PathBuf]| paths.iter().map(subpath).collect::<Vec<_>>().join(" ");
    let literal = |path: &Path| format!("(literal {})", quoted(path));
    let in_home = |rest: &str| quoted(&kept.user.join(rest));
    let a_peko = format!("{}/[^/]+", literally(&kept.pekos.to_string_lossy()));
    let rules = RULES
        .iter()
        .map(|name| format!("(regex #\"^{a_peko}/{}(/|$)\")", literally(name)))
        .collect::<Vec<_>>()
        .join(" ");
    let above = kept
        .above()
        .into_iter()
        .map(literal)
        .collect::<Vec<_>>()
        .join(" ");
    let startup = [
        ".zshrc",
        ".zprofile",
        ".zshenv",
        ".zlogin",
        ".bashrc",
        ".bash_profile",
        ".profile",
    ]
    .iter()
    .map(|name| literal(&kept.user.join(name)))
    .collect::<Vec<_>>()
    .join(" ");
    format!(
        r##"(version 1)
(allow default)
; Peko's settings, its records, and Peko itself; a peko's own folder is open
(deny file-write* {fixed})
(allow file-write* (subpath {pekos}))
; its conversations, devices and keys
(deny file-read* file-write* {closed})
(allow file-read* (subpath {package}))
; the engine's own door; what runs here has one of its own
(deny network-outbound file-read* file-write* (subpath {run}))
(allow network-outbound file-read* file-write* (subpath {own_door}))
; what every peko goes by, also by moving a folder it is in
(deny file-write* {rules})
(deny file-write-unlink {above} (regex #"^{a_peko}$"))
; other apps: opened, steered, or started later by the system
(deny appleevent-send)
(deny lsopen)
(deny job-creation)
(deny mach-lookup (global-name "com.apple.coreservices.appleevents") (global-name-regex #"^com\.apple\.ae\.") (global-name "com.apple.coreservices.launchservicesd") (global-name "com.apple.coreservices.quarantine-resolver"))
(deny file-write* (subpath {agents}) {startup})
; Docker and tmux start programs outside of this
(deny network-outbound (literal "/var/run/docker.sock") (literal "/private/var/run/docker.sock") (subpath {docker}) (regex #"/tmux-[0-9]+/"))
"##,
        fixed = list(&kept.fixed),
        pekos = quoted(&kept.pekos),
        closed = list(&kept.closed),
        package = quoted(&kept.package),
        run = quoted(&kept.run),
        own_door = quoted(&kept.run.join("pekos")),
        agents = in_home("Library/LaunchAgents"),
        docker = in_home(".docker/run"),
    )
}

/// What a peko goes by or the engine runs for it, in its folder. Commands in
/// the sandbox read these; the peko's file tools still write them.
const RULES: &[&str] = &[
    "peko.toml",
    "principal.toml",
    "POLICY.md",
    "ACCESS.toml",
    "roles",
    "skills",
    "hooks",
    "mcp",
    "workflows",
    "plugins",
];

/// Why the engine does not take `packet` at the pekos' door, or `None` when
/// it does. The owner's yes is refused before this
/// (`AuthenticatedRequest::refused_for_a_peko`); here it is what would undo
/// the sandbox another way: the rules, other pekos, keys and devices, and
/// speaking as the owner. What is not named is not taken, so that a new
/// request has to be thought about.
#[must_use]
#[cfg_attr(windows, allow(dead_code))] // A Windows engine has no such door.
pub(crate) fn refused(packet: &RequestPacket) -> Option<&'static str> {
    use RequestPacket as P;
    let taken = matches!(
        packet,
        P::Ping { .. }
            | P::Status { .. }
            // With its token it is the calling workflow's own peko; without
            // one it could be any peko, with the sandbox or not.
            | P::ExecuteTool { run_token: Some(_), .. }
            | P::SystemStatus { .. }
            | P::SystemDoctor { .. }
            | P::AuditQuery { .. }
            | P::PrincipalList { .. }
            | P::PrincipalGet { .. }
            | P::PrincipalPermissions { .. }
            | P::PrincipalSetupStatus { .. }
            | P::PrincipalStop { .. }
            | P::ApprovalList { .. }
            | P::SecretList { .. }
            | P::AccessShow { .. }
            | P::TurnChanges { .. }
            | P::ModelList { .. }
            | P::ModelTest { .. }
            | P::ModelTemplates { .. }
            | P::ModelBalance { .. }
            | P::ProviderList { .. }
            | P::CredentialList { .. }
            | P::BindingList { .. }
            | P::BindingGet { .. }
            | P::QuotaGet { .. }
            | P::UsageReport { .. }
            | P::RuntimeId { .. }
            | P::RuntimeInfo { .. }
            | P::TunnelStatus { .. }
            | P::NetworkStatus { .. }
            | P::DeviceList { .. }
            | P::AuthStatus { .. }
            | P::PageList { .. }
            | P::PagePreview { .. }
            | P::PageHistory { .. }
            | P::ChannelList { .. }
            | P::ChannelInfo { .. }
            | P::ChannelMembers { .. }
            | P::ChannelPeek { .. }
            | P::ChannelWakes { .. }
            | P::ChannelBoard { .. }
            | P::ScheduledList { .. }
    );
    (!taken).then_some(
        "[forbidden] this command runs in the sandbox its owner turned on for the peko, and \
         there it cannot do this. Your owner does it in Peko Chat or in their own terminal",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_is_off_until_it_is_turned_on_for_one_peko() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!is_on(dir.path(), "prin_a").unwrap());
        if !AVAILABLE {
            assert!(set(dir.path(), "prin_a", true).is_err());
            return;
        }
        set(dir.path(), "prin_a", true).unwrap();
        assert!(is_on(dir.path(), "prin_a").unwrap());
        assert!(!is_on(dir.path(), "prin_b").unwrap());
        set(dir.path(), "prin_a", false).unwrap();
        assert!(!is_on(dir.path(), "prin_a").unwrap());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_setting_that_cannot_be_read_does_not_count_as_off() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(file(dir.path()), "not json").unwrap();
        assert!(is_on(dir.path(), "prin_a").is_err());
    }

    #[test]
    fn the_pekos_door_does_not_take_what_would_undo_the_sandbox() {
        assert!(refused(&RequestPacket::Ping { request_id: 1 }).is_none());
        let off = RequestPacket::PekoSandbox {
            request_id: 1,
            name: "scribe".into(),
            on: Some(false),
        };
        assert!(refused(&off).is_some());
        let tool = |run_token: Option<&str>| RequestPacket::ExecuteTool {
            request_id: 1,
            tool_name: "Bash".into(),
            params: serde_json::json!({"command": "true"}),
            session_key: "agent:other:cli:default".into(),
            workspace: "/".into(),
            run_token: run_token.map(str::to_string),
        };
        assert!(refused(&tool(None)).is_some());
        assert!(refused(&tool(Some("t"))).is_none());
    }

    /// A made-up Peko home, and what a command in the sandbox can do there.
    #[cfg(target_os = "macos")]
    mod on_a_mac {
        use super::*;

        struct Home(tempfile::TempDir, Kept);

        fn home() -> Home {
            let dir = tempfile::tempdir().unwrap();
            let at = real(dir.path());
            for folder in [
                "run/pekos",
                "runtime/python",
                "data",
                "pekos/scribe/kb",
                "pekos/bare",
                "user",
            ] {
                std::fs::create_dir_all(at.join(folder)).unwrap();
            }
            for file in [
                "vault.enc",
                "config.toml",
                "runtime/identity.toml",
                "runtime/python/client.py",
                "pekos/scribe/POLICY.md",
                "pekos/scribe/ACCESS.toml",
            ] {
                std::fs::write(at.join(file), "x").unwrap();
            }
            let kept = Kept {
                run: at.join("run"),
                closed: vec![at.join("runtime"), at.join("vault.enc")],
                package: at.join("runtime/python"),
                fixed: vec![at.join("data"), at.join("config.toml")],
                pekos: at.join("pekos"),
                user: at.join("user"),
            };
            Home(dir, kept)
        }

        fn runs(home: &Home, line: &str) -> bool {
            std::process::Command::new(PROGRAM)
                .arg("-p")
                .arg(profile(&home.1))
                .args(["/bin/sh", "-c", line])
                .current_dir(real(home.0.path()))
                .stderr(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .status()
                .unwrap()
                .success()
        }

        #[test]
        fn ordinary_work_goes_on() {
            let home = home();
            for line in [
                "echo x > user/a && mv user/a user/b && cat user/b && rm user/b",
                "echo x > pekos/scribe/kb/note.md && rm pekos/scribe/kb/note.md",
                "cat pekos/scribe/POLICY.md config.toml",
                "touch run/pekos/reply && rm run/pekos/reply",
                "cat runtime/python/client.py",
                "mkdir pekos/scribe/skills-notes && touch pekos/scribe/my-policy.md",
            ] {
                assert!(runs(&home, line), "{line}");
            }
        }

        #[test]
        fn the_engine_and_the_rules_are_out_of_reach() {
            let home = home();
            std::fs::write(home.0.path().join("user/x"), "x").unwrap();
            for line in [
                "cat vault.enc",
                "ln vault.enc user/v",
                "cat runtime/identity.toml",
                "ls run",
                "echo y >> config.toml",
                "touch data/x",
                "echo y >> pekos/scribe/POLICY.md",
                "echo y >> pekos/scribe/ACCESS.toml",
                "rm pekos/scribe/ACCESS.toml",
                "mv user/x pekos/scribe/POLICY.md",
                "touch pekos/bare/policy.md",
                "mkdir pekos/bare/Hooks",
                "touch runtime/python/client.py",
                "mv pekos/scribe pekos/other",
                "mv pekos elsewhere",
                "ln -s ../vault.enc user/link && cat user/link",
            ] {
                assert!(!runs(&home, line), "{line}");
            }
        }
    }
}
