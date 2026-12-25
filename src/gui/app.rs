//! Desktop app bootstrap: resolve paths, load the config, start the backend
//! manager and hand over to the main-window message loop.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use super::backend::{BackendConfig, BackendHandle};
use super::main_window::{self, AppInit};
use super::test_api::SharedGuiState;
use super::Cli;
use crate::config;
use crate::resources;

/// Default core executable for a desktop-app launch: a sibling
/// `veyrasub-core.exe` (development `target\release` layout) wins, otherwise
/// the shipped `bin\veyrasub-core.exe` below the app root, and finally the
/// sibling path so a missing core is reported at its conventional location.
fn default_core_executable(exe_dir: &Path) -> PathBuf {
    let sibling = exe_dir.join("veyrasub-core.exe");
    if sibling.is_file() {
        return sibling;
    }
    let bundled = exe_dir.join("bin").join("veyrasub-core.exe");
    if bundled.is_file() {
        return bundled;
    }
    sibling
}

/// Resolve the GUI defaults from the CLI and the current executable.
///
/// * `app_dir`  — `--app-dir`, otherwise `config::default_app_dir()`
/// * `config`   — `--config`, otherwise `<app_dir>/config.json`
/// * `python`   — `--python`, otherwise `<app_dir>/runtime/python.exe`
/// * `core`     — `--core`, otherwise `veyrasub-core.exe` next to this exe or
///   in `bin\` below it (0.6.0 release layout: `VeyraSub.exe` at the root)
/// * `manifest` — only when `--manifest` was passed (the core resolves its own
///   default from `app_dir` otherwise)
pub fn resolve_paths(cli: &Cli) -> (PathBuf, PathBuf, PathBuf, PathBuf, Option<PathBuf>) {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."));
    let app_dir = cli.app_dir.clone().unwrap_or_else(config::default_app_dir);
    let config_path = cli.config.clone().unwrap_or_else(|| app_dir.join("config.json"));
    let python_exe = cli.python.clone().unwrap_or_else(|| app_dir.join("runtime").join("python.exe"));
    let core_exe = cli.core.clone().unwrap_or_else(|| default_core_executable(&exe_dir));
    (app_dir, config_path, python_exe, core_exe, cli.manifest.clone())
}

/// Run the GUI process. Returns the process exit code.
pub fn run(cli: Cli) -> i32 {
    let (app_dir, config_path, python_exe, core_exe, manifest) = resolve_paths(&cli);

    // A missing config is created by `config::load`; an unreadable or invalid
    // one is reported in the window and left untouched on disk until saved.
    let (config, load_error) = match config::load(&config_path) {
        Ok(cfg) => (cfg, None),
        Err(err) => (
            config::Config::default(),
            Some(format!("读取配置失败：{err}")),
        ),
    };
    // Always hand the backend an absolute selection root: an empty value means
    // the app-managed `<app_dir>\data`, relative values resolve against
    // `app_dir`, and a legacy `data\GameSub` bundle resolves to its real root.
    // An invalid explicit value stays pointed at that value (never silently
    // switches to the default resources).
    let resource_dir = {
        let trimmed = config.resource_dir.trim();
        Some(
            resources::resolve_resource_root(&app_dir, trimmed)
                .unwrap_or_else(|| resources::configured_selection(&app_dir, trimmed)),
        )
    };

    let backend_cfg = BackendConfig {
        app_dir: app_dir.clone(),
        config_path: config_path.clone(),
        core_exe,
        python_exe,
        manifest,
        resource_dir,
    };
    let backend = BackendHandle::start(backend_cfg.clone());
    let shared = Arc::new(Mutex::new(SharedGuiState::default()));

    let init = AppInit {
        app_dir,
        config_path,
        config,
        local_error: load_error,
        backend,
        backend_cfg,
        shared,
        device_id: cli.device_id.clone(),
        device_label: cli.device_label.clone(),
        verbose: cli.verbose,
    };
    main_window::run(init)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn default_core_executable_uses_sibling_or_bin_layout() {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let base = std::env::temp_dir().join(format!(
            "veyrasub-app-core-{}-{nanos}",
            std::process::id()
        ));
        let root = base.join("VeyraSub");
        fs::create_dir_all(root.join("bin")).unwrap();

        // Neither candidate exists: keep the historical sibling error path.
        assert_eq!(default_core_executable(&root), root.join("veyrasub-core.exe"));

        // Release layout: veyrasub.exe at the root, core under bin\.
        let bundled = root.join("bin").join("veyrasub-core.exe");
        fs::write(&bundled, b"core").unwrap();
        assert_eq!(default_core_executable(&root), bundled);

        // Development target\release layout: sibling core wins.
        let sibling = root.join("veyrasub-core.exe");
        fs::write(&sibling, b"core").unwrap();
        assert_eq!(default_core_executable(&root), sibling);

        let _ = fs::remove_dir_all(&base);
    }
}
