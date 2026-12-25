//! VeyraSub 0.3.0 desktop app entry point.
//!
//! Two process shapes share this executable:
//!
//! * **Desktop app** (the default) — `gui::run` builds the native main window,
//!   owns global hotkeys and manages the subtitle core as a child process. It
//!   never opens a browser or loads `settings.html`.
//! * **Legacy core CLI passthrough** — when invoked like the old console core
//!   (or with an explicit `--core`), the arguments are forwarded verbatim to
//!   `veyrasub-core.exe` next to this exe or under `bin\` below it (0.6.0
//!   release layout: the desktop app is `VeyraSub.exe` at the root and the
//!   core is `bin\veyrasub-core.exe`), inheriting stdio and the exit code.
//!
//! Classification (case sensitive, matches ARCH_PLAN §1.1):
//!   1. `--core [exe]` / `--core=<exe>` → forward to that core (marker removed).
//!   2. `--gui` → desktop app, regardless of the remaining arguments.
//!   3. A hard core-only flag (`--demo`, `--list-devices`, `--version`, …) → forward.
//!   4. `--app-dir` or `--config` present → desktop app (it also accepts
//!      `--python`, `--manifest`, `--device-id`, `--device-label`, `--verbose`).
//!   5. Only value-taking core flags (`--python`, `--manifest`, `--device-id`,
//!      `--device-label`) → forward.
//!   6. Everything else (no args, `--verbose`/`-v`, unknown tokens) → desktop app.
//!
//! `--python` and `--manifest` are shared with the desktop app, so on their own
//! they are not a reason to forward (they used to be in the old placeholder).

#![cfg_attr(windows, windows_subsystem = "windows")]

#[path = "../config.rs"]
mod config;
#[path = "../error.rs"]
mod error;
#[path = "../manifest.rs"]
mod manifest;
#[path = "../resources.rs"]
mod resources;
#[cfg(windows)]
#[path = "../gui/mod.rs"]
mod gui;
/// macOS 原生 GUI（AppKit）实现；保持模块名 `gui`，内部 `crate::gui::...` 路径与 Windows 版一致。
#[cfg(target_os = "macos")]
#[path = "../mac/gui/mod.rs"]
mod gui;
#[cfg(target_os = "macos")]
#[path = "../mac/sys.rs"]
mod mac_sys;

use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Flags that only make sense for the console core. Any of these (unless
/// `--gui` is also given) sends the whole command line to `veyrasub-core.exe`.
const CORE_ONLY_FLAGS: &[&str] = &[
    "--demo",
    "--demo-once",
    "--no-settings-server",
    "--no-capture",
    "--no-hotkeys",
    "--open-settings",
    "--list-devices",
    "--version",
    "-V",
    "--help",
    "-h",
];

/// Value-taking flags shared by the desktop app and the old core. On their own
/// (without `--gui`, and without a GUI-only option like `--app-dir`) they still
/// mean "run the core CLI"; combined with `--gui`/`--app-dir` they are GUI
/// options (the GUI forwards `--python` and `--manifest` to its core itself).
const SHARED_CORE_FLAGS: &[&str] = &["--python", "--manifest", "--device-id", "--device-label"];

/// Options that unequivocally select the desktop app.
const GUI_ONLY_FLAGS: &[&str] = &["--app-dir", "--config"];

#[cfg(windows)]
const CORE_EXE_NAME: &str = "veyrasub-core.exe";
#[cfg(target_os = "macos")]
const CORE_EXE_NAME: &str = "veyrasub-core";

/// Where a launch should go. `ForwardCore` already has the `--core` marker (and
/// its optional value) removed from `args`.
#[derive(Debug, PartialEq)]
enum Launch {
    ForwardCore { args: Vec<OsString>, core_override: Option<PathBuf> },
    Gui,
}

/// Name part of a flag: `--config=foo` → `--config`; plain tokens are returned
/// as-is, non-flag positionals give `None` (they may be an option's value).
fn flag_name(arg: &OsString) -> Option<String> {
    let text = arg.to_string_lossy();
    if !text.starts_with('-') {
        return None;
    }
    Some(match text.split_once('=') {
        Some((name, _)) => name.to_string(),
        None => text.into_owned(),
    })
}

/// Look for `--core`, `--core <exe>`, or `--core=<exe>`. Returns the argument
/// list without the marker (and its value when it was a separate token) plus
/// the explicit core path, if any.
fn extract_core(args: &[OsString]) -> Option<(Vec<OsString>, Option<PathBuf>)> {
    let mut index = 0;
    while index < args.len() {
        let text = args[index].to_string_lossy();
        if text == "--core" {
            let mut rest: Vec<OsString> = Vec::with_capacity(args.len().saturating_sub(1));
            rest.extend(args[..index].iter().cloned());
            rest.extend(args[index + 1..].iter().cloned());
            let mut core_override = None;
            if let Some(next) = rest.first() {
                let next_text = next.to_string_lossy();
                if !next_text.starts_with('-') {
                    core_override = Some(PathBuf::from(rest.remove(0)));
                }
            }
            return Some((rest, core_override));
        }
        if let Some(value) = text.strip_prefix("--core=") {
            let mut rest: Vec<OsString> = Vec::with_capacity(args.len().saturating_sub(1));
            rest.extend(args[..index].iter().cloned());
            rest.extend(args[index + 1..].iter().cloned());
            let core_override = if value.is_empty() { None } else { Some(PathBuf::from(value)) };
            return Some((rest, core_override));
        }
        index += 1;
    }
    None
}

/// Decide between forwarding to the core and starting the desktop app.
fn classify(args: &[OsString]) -> Launch {
    // 1) Explicit core invocation has the highest priority.
    if let Some((args, core_override)) = extract_core(args) {
        return Launch::ForwardCore { args, core_override };
    }
    // 2) `--gui` forces the desktop app.
    if args.iter().any(|arg| arg.to_string_lossy() == "--gui") {
        return Launch::Gui;
    }
    let names: Vec<String> = args.iter().filter_map(flag_name).collect();
    // 3) A hard core-only flag always means the core CLI.
    if names.iter().any(|n| CORE_ONLY_FLAGS.contains(&n.as_str())) {
        return Launch::ForwardCore { args: args.to_vec(), core_override: None };
    }
    // 4) Explicit GUI options win over the shared value-taking flags.
    if names.iter().any(|n| GUI_ONLY_FLAGS.contains(&n.as_str())) {
        return Launch::Gui;
    }
    // 5) Shared value-taking flags on their own keep the old core CLI meaning.
    if names.iter().any(|n| SHARED_CORE_FLAGS.contains(&n.as_str())) {
        return Launch::ForwardCore { args: args.to_vec(), core_override: None };
    }
    // 6) No arguments, verbose only, or unknown tokens → desktop app.
    Launch::Gui
}

/// Pick a core executable inside `exe_dir`: a sibling `veyrasub-core.exe`
/// (development `target\release` layout) wins, otherwise `bin\veyrasub-core.exe`
/// (shipped root layout), and finally the sibling path as the error fallback.
fn core_candidate(exe_dir: &Path) -> PathBuf {
    let sibling = exe_dir.join(CORE_EXE_NAME);
    if sibling.is_file() {
        return sibling;
    }
    let bundled = exe_dir.join("bin").join(CORE_EXE_NAME);
    if bundled.is_file() {
        return bundled;
    }
    sibling
}

/// Core executable: explicit override first, otherwise `veyrasub-core.exe`
/// next to this executable or under `bin\` below it.
fn core_executable(core_override: Option<&Path>) -> PathBuf {
    if let Some(path) = core_override {
        return path.to_path_buf();
    }
    match std::env::current_exe() {
        Ok(exe) => match exe.parent() {
            Some(dir) => core_candidate(dir),
            None => PathBuf::from(CORE_EXE_NAME),
        },
        Err(_) => PathBuf::from(CORE_EXE_NAME),
    }
}

/// Report to stderr without panicking (the GUI subsystem may have no console).
fn report(message: &str) {
    let _ = writeln!(std::io::stderr(), "{message}");
}

/// Spawn the core with inherited stdio and return its exit code.
fn forward_to_core(args: &[OsString], core_override: Option<&Path>) -> i32 {
    let core = core_executable(core_override);

    // Guard against forwarding to ourselves (e.g. if veyrasub.exe was copied
    // over veyrasub-core.exe): that would recurse forever.
    if let Ok(current) = std::env::current_exe() {
        let same = match (std::fs::canonicalize(&current), std::fs::canonicalize(&core)) {
            (Ok(a), Ok(b)) => a == b,
            _ => current == core,
        };
        if same {
            report(&format!(
                "veyrasub: 核心程序路径指向自身（{}），无法转发；请确认同目录存在真正的 veyrasub-core.exe。",
                core.display()
            ));
            return 1;
        }
    }

    match Command::new(&core).args(args).status() {
        Ok(status) => status.code().unwrap_or(1),
        Err(err) => {
            report(&format!("veyrasub: 无法启动核心程序 {}：{err}", core.display()));
            1
        }
    }
}

fn run() -> i32 {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    match classify(&args) {
        Launch::ForwardCore { args, core_override } => forward_to_core(&args, core_override.as_deref()),
        Launch::Gui => {
            // The GUI parses `--gui`, `--app-dir`, `--config`, `--python`,
            // `--manifest`, `--core`, `--verbose`/`-v` and ignores unknown tokens.
            let cli = gui::Cli::parse(&args);
            gui::run(cli)
        }
    }
}

fn main() {
    let code = run();
    std::process::exit(code);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn os(args: &[&str]) -> Vec<OsString> {
        args.iter().map(OsString::from).collect()
    }

    fn forwarded(args: &[&str]) -> Launch {
        Launch::ForwardCore { args: os(args), core_override: None }
    }

    #[test]
    fn plain_and_gui_args_stay_in_gui() {
        assert_eq!(classify(&[]), Launch::Gui);
        assert_eq!(classify(&os(&["--app-dir", "C:\\App"])), Launch::Gui);
        assert_eq!(classify(&os(&["--config", "cfg.json"])), Launch::Gui);
        assert_eq!(classify(&os(&["--app-dir", "C:\\App", "--config=x.json", "--verbose"])), Launch::Gui);
        assert_eq!(classify(&os(&["--verbose"])), Launch::Gui);
        assert_eq!(classify(&os(&["-v"])), Launch::Gui);
        assert_eq!(classify(&os(&["--gui"])), Launch::Gui);
        assert_eq!(classify(&os(&["--unknown-flag", "value"])), Launch::Gui);
    }

    #[test]
    fn python_and_manifest_are_shared_with_the_gui() {
        // Regression: these two used to be in the core-only list by mistake.
        assert_eq!(classify(&os(&["--python", "py.exe"])), forwarded(&["--python", "py.exe"]));
        assert_eq!(classify(&os(&["--manifest", "m.json"])), forwarded(&["--manifest", "m.json"]));
        assert_eq!(
            classify(&os(&["--python", "py.exe", "--manifest=m.json"])),
            forwarded(&["--python", "py.exe", "--manifest=m.json"])
        );
        // With --gui they belong to the desktop app even without --app-dir.
        assert_eq!(classify(&os(&["--gui", "--python", "py.exe", "--manifest", "m.json"])), Launch::Gui);
        // With --app-dir/--config the GUI receives and forwards them itself.
        assert_eq!(classify(&os(&["--app-dir", "C:\\App", "--python", "py.exe", "--manifest", "m.json"])), Launch::Gui);
        assert_eq!(classify(&os(&["--verbose", "--app-dir", "C:\\App", "--manifest", "m.json"])), Launch::Gui);
    }

    #[test]
    fn hard_core_flags_forward_verbatim() {
        for flag in [
            "--demo",
            "--demo-once",
            "--no-settings-server",
            "--no-capture",
            "--no-hotkeys",
            "--open-settings",
            "--list-devices",
            "--version",
            "-V",
            "--help",
            "-h",
        ] {
            let args = os(&[flag]);
            assert_eq!(classify(&args), forwarded(&[flag]), "flag {flag} must forward to the core");
        }
        // Hard core flags win over --app-dir/--python/--manifest/--device-id.
        let combo = os(&["--list-devices", "--python", "py.exe"]);
        assert_eq!(classify(&combo), forwarded(&["--list-devices", "--python", "py.exe"]));
        let combo = os(&["--app-dir", "C:\\App", "--demo", "--no-settings-server", "--no-capture", "--verbose"]);
        assert_eq!(classify(&combo), forwarded(&["--app-dir", "C:\\App", "--demo", "--no-settings-server", "--no-capture", "--verbose"]));
        // --device-id/--device-label are shared (like --python/--manifest):
        // with --app-dir or --config present ARCH_PLAN §1.1 rule 4 gives the
        // whole command line to the GUI; without them the core CLI is meant.
        assert_eq!(classify(&os(&["--app-dir", "C:\\App", "--config", "c.json", "--device-id=device-label", "-v"])), Launch::Gui);
        assert_eq!(classify(&os(&["--device-id=device-label", "-v"])), forwarded(&["--device-id=device-label", "-v"]));
        assert_eq!(classify(&os(&["--app-dir", "C:\\App", "--device-label", "Speakers"])), Launch::Gui);
        let combo = os(&["--manifest", "m.json", "--device-label", "Speakers"]);
        assert_eq!(classify(&combo), forwarded(&["--manifest", "m.json", "--device-label", "Speakers"]));
    }

    #[test]
    fn explicit_gui_wins_over_shared_and_unknown_flags() {
        for args in [
            vec!["--gui", "--app-dir", "C:\\App", "--config", "c.json", "-v"],
            vec!["--app-dir", "C:\\App", "--config", "c.json", "-v", "--gui"],
            vec!["--gui", "--python", "py.exe"],
            vec!["--gui", "--manifest", "m.json"],
            vec!["--gui", "--device-id", "id"],
        ] {
            assert_eq!(classify(&os(&args)), Launch::Gui, "args {args:?}");
        }
    }

    #[test]
    fn explicit_core_marker_is_stripped_and_can_override_exe() {
        let args = os(&["--demo", "--core", "--no-hotkeys"]);
        assert_eq!(
            classify(&args),
            Launch::ForwardCore { args: os(&["--demo", "--no-hotkeys"]), core_override: None }
        );
        let args = os(&["--core", "--version"]);
        assert_eq!(
            classify(&args),
            Launch::ForwardCore { args: os(&["--version"]), core_override: None }
        );
        let args = os(&["--core", "C:\\tmp\\my-core.exe", "--list-devices"]);
        assert_eq!(
            classify(&args),
            Launch::ForwardCore {
                args: os(&["--list-devices"]),
                core_override: Some(PathBuf::from("C:\\tmp\\my-core.exe")),
            }
        );
        let args = os(&["--core=C:\\tmp\\my-core.exe", "--version"]);
        assert_eq!(
            classify(&args),
            Launch::ForwardCore {
                args: os(&["--version"]),
                core_override: Some(PathBuf::from("C:\\tmp\\my-core.exe")),
            }
        );
    }

    #[test]
    fn core_exe_is_sibling_of_current_exe_by_default() {
        let sibling = std::env::current_exe().unwrap().parent().unwrap().join(CORE_EXE_NAME);
        assert_eq!(core_executable(None), sibling);
        assert_eq!(core_executable(Some(Path::new("x.exe"))), PathBuf::from("x.exe"));
    }

    #[test]
    fn core_candidate_prefers_sibling_then_release_bin_layout() {
        use std::fs;
        use std::time::{SystemTime, UNIX_EPOCH};

        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let base = std::env::temp_dir().join(format!(
            "veyrasub-core-candidate-{}-{nanos}",
            std::process::id()
        ));
        let root = base.join("VeyraSub");
        fs::create_dir_all(root.join("bin")).unwrap();

        let sibling = root.join(CORE_EXE_NAME);
        assert_eq!(core_candidate(&root), sibling, "missing cores fall back to the sibling path");

        let bundled = root.join("bin").join(CORE_EXE_NAME);
        fs::write(&bundled, b"core").unwrap();
        assert_eq!(core_candidate(&root), bundled, "release root layout: <root>\\bin\\veyrasub-core.exe");

        fs::write(&sibling, b"core").unwrap();
        assert_eq!(core_candidate(&root), sibling, "development layout: sibling core wins");

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn shared_flags_stay_with_gui_when_mixed_with_verbose_only() {
        // `--verbose` is shared too: on its own it does not turn a bare
        // `--python` into a GUI launch, but with `--app-dir` it stays GUI.
        assert_eq!(classify(&os(&["--verbose", "--python", "py.exe"])), forwarded(&["--verbose", "--python", "py.exe"]));
        assert_eq!(classify(&os(&["--app-dir", "C:\\App", "--verbose", "--manifest", "m.json"])), Launch::Gui);
        // Unknown tokens do not change a forwarding decision.
        assert_eq!(classify(&os(&["--python", "py.exe", "--future-flag"])), forwarded(&["--python", "py.exe", "--future-flag"]));
    }
}
