//! macOS 版桌面应用启动流程：解析路径 → 加载配置 → 启动后端管理器 → 交给主窗口。
//!
//! 与 Windows `src/gui/app.rs` 的差异（macOS 语义）：
//! * `app_dir` 默认 `~/Library/Application Support/VeyraSub`（`config::default_app_dir()`，支持
//!   `VEYRASUB_APP_DIR` 覆盖）；`config` 默认 `<app_dir>/config.json`。
//! * `python` 默认 `install_root()/runtime/bin/python3`（内置运行时是只读安装资源的一部分）；
//! * `core` 默认与 GUI 可执行文件同目录的 `veyrasub-core`（打包后两者都在 `Contents/MacOS/`），
//!   不存在再试 `install_root()/bin/veyrasub-core`、`install_root()/veyrasub-core`、
//!   `<app_dir>/bin/veyrasub-core`、`<app_dir>/veyrasub-core`；都不存在时仍返回同目录路径。
//! * `manifest` 只有显式传 `--manifest` 时才有值。

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use super::backend::{BackendConfig, BackendHandle};
use super::main_window::{self, AppInit};
use super::test_api::SharedGuiState;
use super::Cli;
use crate::config;
use crate::resources;

/// macOS 版核心可执行文件名（无扩展名）。
pub const CORE_EXE_NAME: &str = "veyrasub-core";

/// Default core executable for a desktop-app launch（macOS 版）:
/// 1. 与 GUI 可执行文件同目录的 `veyrasub-core`（`Contents/MacOS/` 打包布局 / `target/release` 开发布局）；
/// 2. `<install_root>/bin/veyrasub-core`、`<install_root>/veyrasub-core`（开发时 install_root 即源码目录）；
/// 3. `<app_dir>/bin/veyrasub-core`、`<app_dir>/veyrasub-core`；
/// 4. 都不存在时返回同目录路径，让缺失在约定的位置被报告。
fn default_core_executable(exe_dir: &Path, app_dir: &Path) -> PathBuf {
    let sibling = exe_dir.join(CORE_EXE_NAME);
    if sibling.is_file() {
        return sibling;
    }
    let install = crate::mac_sys::install_root();
    for candidate in [
        install.join("bin").join(CORE_EXE_NAME),
        install.join(CORE_EXE_NAME),
        app_dir.join("bin").join(CORE_EXE_NAME),
        app_dir.join(CORE_EXE_NAME),
    ] {
        if candidate.is_file() {
            return candidate;
        }
    }
    sibling
}

/// 内置 Python 的默认路径：`install_root()/runtime/bin/python3`。
fn default_python_executable() -> PathBuf {
    crate::mac_sys::install_root().join("runtime").join("bin").join("python3")
}

/// Resolve the GUI defaults from the CLI and the current executable（顺序同 Windows）。
///
/// * `app_dir`  — `--app-dir`, otherwise `config::default_app_dir()`
/// * `config`   — `--config`, otherwise `<app_dir>/config.json`
/// * `python`   — `--python`, otherwise `install_root()/runtime/bin/python3`
/// * `core`     — `--core`, otherwise `veyrasub-core` next to this exe / under `bin/` / in app_dir
/// * `manifest` — only when `--manifest` was passed (the core resolves its own
///   default from `app_dir` otherwise)
pub fn resolve_paths(cli: &Cli) -> (PathBuf, PathBuf, PathBuf, PathBuf, Option<PathBuf>) {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."));
    let app_dir = cli.app_dir.clone().unwrap_or_else(config::default_app_dir);
    let config_path = cli.config.clone().unwrap_or_else(|| app_dir.join("config.json"));
    let python_exe = cli.python.clone().unwrap_or_else(default_python_executable);
    let core_exe = cli.core.clone().unwrap_or_else(|| default_core_executable(&exe_dir, &app_dir));
    (app_dir, config_path, python_exe, core_exe, cli.manifest.clone())
}

/// Run the macOS GUI process. Returns the process exit code.
///
/// 必须在主线程调用（AppKit 要求）。`main_window::run(init)` 会阻塞到应用退出。
pub fn run(cli: Cli) -> i32 {
    let (app_dir, config_path, python_exe, core_exe, manifest) = resolve_paths(&cli);

    // A missing config is created by `config::load`; an unreadable or invalid
    // one is reported in the window and left untouched on disk until saved.
    let (config, load_error) = match config::load(&config_path) {
        Ok(cfg) => (cfg, None),
        Err(err) => (config::Config::default(), Some(format!("读取配置失败：{err}"))),
    };
    // Always hand the backend an absolute selection root: an empty value means
    // the app-managed `<app_dir>/data`, relative values resolve against
    // `app_dir`, and a legacy bundle resolves to its real root. An invalid
    // explicit value stays pointed at that value (never silently switches to
    // the default resources).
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

    #[test]
    fn default_core_prefers_sibling_then_install_bin() {
        // 只验证同目录优先与“都不存在时回落同目录”两条不触碰真实 install_root 的规则。
        let base = std::env::temp_dir().join(format!("veyrasub-mac-app-core-{}", std::process::id()));
        let exe_dir = base.join("MacOS");
        let app_dir = base.join("app");
        let _ = std::fs::create_dir_all(&exe_dir);
        let sibling = exe_dir.join("veyrasub-core");
        let _ = std::fs::remove_file(&sibling);
        // 若机主真的在 install_root/app_dir 下放了 core 则跳过该断言，避免误报。
        let found = default_core_executable(&exe_dir, &app_dir);
        if found == sibling {
            std::fs::write(&sibling, b"core").unwrap();
            assert_eq!(default_core_executable(&exe_dir, &app_dir), sibling);
            let _ = std::fs::remove_dir_all(&base);
        }
    }
}
