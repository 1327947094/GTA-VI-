//! macOS 版桌面 GUI（AppKit 原生 + CoreGraphics/CoreText 自绘）。
//!
//! 挂载方式：`src/bin/veyrasub.rs` 在 macOS 下 `#[path = "../mac/gui/mod.rs"] mod gui;`，
//! 模块名仍为 `gui`，内部一律 `crate::gui::...`。Windows 版 `src/gui/` 只作移植参考。
//!
//! 模块地图：
//!   theme         颜色类型 `Color`（取代 `D2D1_COLOR_F`）与全部配色/布局常量
//!   draw          `Target`（CGBitmapContext RGBA8 预乘）+ 立即模式绘制函数 + CoreText 文本
//!   mac_window    AppKit 窗口/事件/定时器/菜单/应用生命周期（`MacWindow`, `UiEvent`）
//!   app           启动流程：解析路径、加载配置、启动后端、进入主窗口
//!   backend       与 core 的 HTTP 状态/子进程管理（`src/gui/backend.rs` 的 macOS 移植）
//!   main_window   主窗口（+ `main_window/draw_ui.rs` 绘制；`src/gui/main_window.rs` 的 macOS 移植）
//!   editor        设置编辑器（+ `editor/gfx.rs` 绘制；`src/gui/editor.rs` 的 macOS 移植）
//!   test_api      GUI 自动化测试接口（`VEYRASUB_GUI_TEST=1`）
//!   tray          NSStatusItem 菜单栏状态项
//!   icon          应用图标 / 托盘模板图标（assets/icons/*.png）
//!   folder_picker NSOpenPanel 目录选择
//!
//! 坐标/缩放/翻转约定、绘制 API 清单、窗口与事件用法见各模块顶部注释与 `mac_window.rs` 文档注释。

// 基座导出的一批常量/helper（theme 色板、tray/icon/folder_picker 辅助）目前只有占位演示窗口在用，
// 等 main_window / editor 完整移植落地后大部分会被用到；期间先静默 dead_code 噪声，移植完成后可删。
#![allow(dead_code)]

pub mod app;
pub mod backend;
pub mod draw;
pub mod editor;
pub mod folder_picker;
pub mod icon;
pub mod mac_window;
pub mod main_window;
pub mod test_api;
pub mod theme;
pub mod tray;

use std::ffi::OsString;
use std::path::PathBuf;

/// `Info.plist` 里的 CFBundleIdentifier（用于二次启动时激活已运行的实例）。
pub const BUNDLE_ID: &str = "com.veyrasub.app";

/// Parsed desktop-app command line（与 Windows `gui::Cli` 字段一致）。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Cli {
    pub app_dir: Option<PathBuf>,
    pub config: Option<PathBuf>,
    pub python: Option<PathBuf>,
    pub manifest: Option<PathBuf>,
    pub core: Option<PathBuf>,
    pub device_id: Option<String>,
    pub device_label: Option<String>,
    pub verbose: bool,
    pub gui: bool,
}

fn split_flag(arg: &str) -> (&str, Option<&str>) {
    match arg.split_once('=') {
        Some((name, value)) => (name, Some(value)),
        None => (arg, None),
    }
}

impl Cli {
    /// 与 Windows `gui::Cli::parse` 同一套规则；未知参数忽略。
    pub fn parse(args: &[OsString]) -> Cli {
        let mut cli = Cli::default();
        let mut i = 0usize;
        while i < args.len() {
            let text = args[i].to_string_lossy().into_owned();
            i += 1;
            let (name, inline) = split_flag(&text);
            let take_value = |inline: Option<&str>, i: &mut usize| -> Option<String> {
                if let Some(v) = inline {
                    return Some(v.to_string());
                }
                if *i < args.len() {
                    let v = args[*i].to_string_lossy().into_owned();
                    *i += 1;
                    Some(v)
                } else {
                    None
                }
            };
            match name {
                "--app-dir" => {
                    if let Some(v) = take_value(inline, &mut i) {
                        if !v.is_empty() {
                            cli.app_dir = Some(PathBuf::from(v));
                        }
                    }
                }
                "--config" => {
                    if let Some(v) = take_value(inline, &mut i) {
                        if !v.is_empty() {
                            cli.config = Some(PathBuf::from(v));
                        }
                    }
                }
                "--python" => {
                    if let Some(v) = take_value(inline, &mut i) {
                        if !v.is_empty() {
                            cli.python = Some(PathBuf::from(v));
                        }
                    }
                }
                "--manifest" => {
                    if let Some(v) = take_value(inline, &mut i) {
                        if !v.is_empty() {
                            cli.manifest = Some(PathBuf::from(v));
                        }
                    }
                }
                "--core" => {
                    if let Some(v) = take_value(inline, &mut i) {
                        if !v.is_empty() {
                            cli.core = Some(PathBuf::from(v));
                        }
                    }
                }
                "--device-id" => cli.device_id = take_value(inline, &mut i),
                "--device-label" => cli.device_label = take_value(inline, &mut i),
                "--verbose" | "-v" => cli.verbose = true,
                "--gui" => cli.gui = true,
                _ => {}
            }
        }
        cli
    }
}

/// Holds the single-instance file lock for the lifetime of the first instance.
/// （`crate::mac_sys::GuiInstanceLock`：`~/Library/Application Support/VeyraSub/.gui.lock` 上的 flock，
/// 进程退出/崩溃自动释放。）
pub struct InstanceGuard {
    /// `None` 仅在锁文件系统出错时出现（此时按“不把用户锁在门外”继续启动）。
    _lock: Option<crate::mac_sys::GuiInstanceLock>,
}

impl InstanceGuard {
    /// 锁不可用时的空 guard（不持有锁）。
    fn unlocked() -> Self {
        InstanceGuard { _lock: None }
    }
}

pub enum Instance {
    First(InstanceGuard),
    AlreadyRunning,
}

/// 尝试取得单实例锁；失败（已有实例）时尽力把已运行实例带到前台并返回 `AlreadyRunning`。
///
/// 注意：`acquire_instance()` 必须在 **NSApplication 初始化之前** 调用（`gui::run` 的顺序），
/// 二次启动激活已有实例用的是 `NSRunningApplication` + `activateWithOptions:`，不依赖本进程的
/// AppKit 状态。锁文件系统出错时按“不把用户锁在门外”的原则继续作为 First 启动。
pub fn acquire_instance() -> Instance {
    match crate::mac_sys::GuiInstanceLock::acquire() {
        Ok(Some(lock)) => Instance::First(InstanceGuard { _lock: Some(lock) }),
        Ok(None) => {
            focus_existing_instance();
            Instance::AlreadyRunning
        }
        // 锁不可用（只读目录等异常）：不阻止启动。
        Err(_) => Instance::First(InstanceGuard::unlocked()),
    }
}

/// 二次启动：把已运行的 VeyraSub 实例（无论窗口当前是否可见/最小化）带到前台。
/// 最多重试 ~1.2s，等第一个实例完成 AppKit 注册（`FinishLaunching` 之后 bundle id 才可被
/// `runningApplicationsWithBundleIdentifier` 找到）。
pub fn focus_existing_instance() {
    for attempt in 0..12 {
        if mac_window::activate_running_instances(BUNDLE_ID) {
            return;
        }
        if attempt < 11 {
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    }
}

/// Process entry for the GUI path (called from `src/bin/veyrasub.rs`).
///
/// 必须在主线程调用（AppKit 的硬性要求）。先拿单实例锁，再进入 `app::run`。
pub fn run(cli: Cli) -> i32 {
    match acquire_instance() {
        Instance::AlreadyRunning => 0,
        Instance::First(guard) => {
            let code = app::run(cli);
            drop(guard);
            code
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn os(args: &[&str]) -> Vec<OsString> {
        args.iter().map(OsString::from).collect()
    }

    #[test]
    fn parses_gui_flags_with_both_separator_styles() {
        let cli = Cli::parse(&os(&[
            "--app-dir",
            "/Users/me/App",
            "--config=/tmp/cfg.json",
            "--python",
            "/opt/py",
            "--manifest=m.json",
            "--verbose",
            "--gui",
        ]));
        assert_eq!(cli.app_dir, Some(PathBuf::from("/Users/me/App")));
        assert_eq!(cli.config, Some(PathBuf::from("/tmp/cfg.json")));
        assert_eq!(cli.python, Some(PathBuf::from("/opt/py")));
        assert_eq!(cli.manifest, Some(PathBuf::from("m.json")));
        assert!(cli.verbose);
        assert!(cli.gui);
    }

    #[test]
    fn parses_core_override_and_device_flags() {
        let cli = Cli::parse(&os(&["--core", "x", "--device-id", "id-1", "--device-label=Speakers", "-v"]));
        assert_eq!(cli.core, Some(PathBuf::from("x")));
        assert_eq!(cli.device_id.as_deref(), Some("id-1"));
        assert_eq!(cli.device_label.as_deref(), Some("Speakers"));
        assert!(cli.verbose);
    }

    #[test]
    fn empty_and_unknown_args_are_safe() {
        assert_eq!(Cli::parse(&[]), Cli::default());
        let cli = Cli::parse(&os(&["--unknown", "value", "--app-dir"]));
        assert_eq!(cli, Cli::default());
    }
}
