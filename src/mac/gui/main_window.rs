//! macOS 主窗口 —— Windows `src/gui/main_window.rs` 的完整移植。
//!
//! 固定 1040×690 逻辑点、无边框、自绘标题栏的主窗口；全部视觉与交互逻辑逐段对照
//! Windows 版实现（绘制代码在 [`draw_ui`]，本文件负责状态、事件、资源导入、设置
//! 编辑器联动、菜单栏状态项、全局热键与 QA 测试状态快照）。
//!
//! 平台映射：
//! * Win32 消息循环 / `wndproc` → [`MacWindow`] 的 `UiEvent` handler + AppKit 主循环；
//! * `WM_TIMER(80ms)` → `WindowOptions::with_timer_ms(80)` + [`UiEvent::Tick`]；
//! * 托盘图标 → 菜单栏 `NSStatusItem`（[`super::tray`]）；`WM_HOTKEY` → [`super::mac_window::hotkey`] 常量；
//! * `WM_CLOSE` → [`UiEvent::CloseRequested`] → [`request_exit`]（与 Windows 的 WM_CLOSE 分支一致，
//!   不是隐藏到托盘；只有「隐藏到托盘」按钮才隐藏）；
//! * `WM_APP_DESTROY` → 定时器在 core 停止后调用 `terminate_app`，`applicationWillTerminate:`
//!   中做与 Windows `on_destroy` + 消息循环之后相同的清理（移除状态项、注销热键、关闭后端并等待退出）。
//!
//! 坐标：`UiEvent` 与 `Hit` 都是物理客户端像素（左上原点，逻辑坐标 × backing scale），
//! 与 Windows 的 96-DPI 逻辑像素模型一一对应。

mod draw_ui;

use std::cell::{Cell, RefCell};
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use objc2::MainThreadMarker;
use objc2_app_kit::{NSAlert, NSAlertFirstButtonReturn, NSApplication, NSWindowStyleMask};
use objc2_foundation::NSString;

use super::backend::{
    BackendConfig, BackendHandle, BackendSnapshot, BackendStatus, Device, DEFAULT_DEVICE_LABEL,
};
use super::draw::Target;
use super::editor::{self, EditorOutcome};
use super::folder_picker;
use super::icon;
use super::mac_window::{self, hotkey, MacWindow, MouseButton, UiEvent, WindowOptions};
use super::test_api::{self, Hit, SharedGuiState};
use super::theme;
use super::tray::{self, TrayAction};
use crate::{config, resources};

/// 主窗口启动所需的全部输入（字段与 Windows `main_window::AppInit` / mac `app.rs` 对齐）。
pub struct AppInit {
    pub app_dir: PathBuf,
    pub config_path: PathBuf,
    pub config: config::Config,
    pub local_error: Option<String>,
    pub backend: BackendHandle,
    pub backend_cfg: BackendConfig,
    pub shared: Arc<Mutex<SharedGuiState>>,
    pub device_id: Option<String>,
    pub device_label: Option<String>,
    pub verbose: bool,
}

/// `config.json` 的廉价身份（修改时间 + 字节长度），用于发现窗口之外对配置的修改。
#[derive(Clone, Copy, PartialEq, Eq)]
struct FileStamp {
    modified: Option<SystemTime>,
    len: u64,
}

fn file_stamp(path: &Path) -> Option<FileStamp> {
    let md = std::fs::metadata(path).ok()?;
    Some(FileStamp { modified: md.modified().ok(), len: md.len() })
}

struct AppCtx {
    app_dir: PathBuf,
    config_path: PathBuf,
    config: config::Config,
    backend: BackendHandle,
    #[allow(dead_code)]
    backend_cfg: BackendConfig,
    shared: Arc<Mutex<SharedGuiState>>,
    test_api: Option<test_api::TestApi>,
    snapshot: BackendSnapshot,
    local_error: Option<String>,
    drop_open: bool,
    drop_scroll: usize,
    hover: Option<String>,
    exiting: bool,
    exit_started: Option<Instant>,
    exit_posted: bool,
    editor_open: bool,
    resource_import: Option<Receiver<Result<resources::ResourceInfo, String>>>,
    /// Last `config.json` stamp this window has synced with.
    config_stamp: Option<FileStamp>,
    /// When the config file was last probed for external edits.
    config_checked: Instant,
    /// 0.6.0: 菜单栏状态项安装成功，归本窗口所有。
    tray_installed: bool,
    /// When the tray icon was last (re)install-attempted while missing.
    tray_last_try: Option<Instant>,
    hits: Vec<Hit>,
    scale: f32,
    client_w: i32,
    client_h: i32,
    last_fp: u64,
    started_at: Instant,
    #[allow(dead_code)]
    verbose: bool,
    #[allow(dead_code)]
    device_id: Option<String>,
    #[allow(dead_code)]
    device_label: Option<String>,
    window: Option<MacWindow>,
    target: Rc<RefCell<Target>>,
    /// Stable non-zero pseudo handle for the QA snapshot (`main_window_hwnd` has no macOS
    /// equivalent; it exists so the shared snapshot schema stays identical to Windows).
    handle: isize,
}

impl AppCtx {
    fn new(init: AppInit, window: MacWindow, target: Rc<RefCell<Target>>, handle: isize) -> Self {
        let AppInit {
            app_dir,
            config_path,
            config,
            local_error,
            backend,
            backend_cfg,
            shared,
            device_id,
            device_label,
            verbose,
        } = init;
        let snapshot = backend.snapshot();
        let editor_open = editor::is_open();
        let config_stamp = file_stamp(&config_path);
        let scale = window.scale();
        let (cw, ch) = window.content_px();
        Self {
            app_dir,
            config_path,
            config,
            backend,
            backend_cfg,
            shared,
            test_api: None,
            snapshot,
            local_error,
            drop_open: false,
            drop_scroll: 0,
            hover: None,
            exiting: false,
            exit_started: None,
            exit_posted: false,
            editor_open,
            resource_import: None,
            config_stamp,
            config_checked: Instant::now(),
            tray_installed: false,
            tray_last_try: None,
            hits: Vec::new(),
            scale,
            client_w: cw as i32,
            client_h: ch as i32,
            last_fp: 0,
            started_at: Instant::now(),
            verbose,
            device_id,
            device_label,
            window: Some(window),
            target,
            handle,
        }
    }
}

thread_local! {
    static CTX: RefCell<Option<Box<AppCtx>>> = const { RefCell::new(None) };
    /// Set once when the terminate cleanup has run (`applicationWillTerminate:` may also be
    /// followed by the code after `run_event_loop`, and Cmd+Q/Dock quit can call it directly).
    static CLEANED: Cell<bool> = const { Cell::new(false) };
}

fn with_ctx<R>(f: impl FnOnce(&mut AppCtx) -> R) -> R {
    CTX.with(|cell| {
        let mut borrow = cell.borrow_mut();
        let ctx = borrow.as_mut().expect("VeyraSub main window context missing");
        f(ctx)
    })
}

// ---------------------------------------------------------------------------
// Small helpers (same semantics as the Windows file)
// ---------------------------------------------------------------------------

fn phys(r: (f32, f32, f32, f32), s: f32) -> (f32, f32, f32, f32) {
    (r.0 * s, r.1 * s, r.2 * s, r.3 * s)
}

fn option_index(id: &str) -> Option<usize> {
    id.strip_prefix("main.device.option.")?.parse::<usize>().ok()
}

/// Hit id of a recognition-category chip (`main.kind.radio|music|npc|police`).
fn kind_hit_id(key: config::RegionKey) -> String {
    format!("main.kind.{}", key.kind_key())
}

/// Region for a category-chip hit id.
fn kind_from_hit(id: &str) -> Option<config::RegionKey> {
    id.strip_prefix("main.kind.").and_then(config::RegionKey::from_kind_key)
}

/// 主窗口动作行里的识别模式预设按钮：`main.preset.music|game`。
fn preset_hit_id(preset: config::RecognitionPreset) -> &'static str {
    match preset {
        config::RecognitionPreset::Music => "main.preset.music",
        config::RecognitionPreset::Game => "main.preset.game",
    }
}

fn preset_from_hit(id: &str) -> Option<config::RecognitionPreset> {
    match id {
        "main.preset.music" => Some(config::RecognitionPreset::Music),
        "main.preset.game" => Some(config::RecognitionPreset::Game),
        _ => None,
    }
}

fn preset_rect(preset: config::RecognitionPreset) -> (f32, f32, f32, f32) {
    match preset {
        config::RecognitionPreset::Music => theme::BTN_PRESET_MUSIC,
        config::RecognitionPreset::Game => theme::BTN_PRESET_GAME,
    }
}

/// Chinese label shown on the chip; the same names are used by the editor
/// and the settings page for the four regions.
fn kind_label(key: config::RegionKey) -> &'static str {
    match key {
        config::RegionKey::Talk => "电台",
        config::RegionKey::Music => "音乐",
        config::RegionKey::Npc => "NPC",
        config::RegionKey::Police => "警察",
    }
}

/// Category accent as a hit `color` string (matches `theme::RESOURCE_DOTS`).
fn kind_color_hex(key: config::RegionKey) -> &'static str {
    match key {
        config::RegionKey::Talk => "#FFC15A",
        config::RegionKey::Music => "#FF9F6E",
        config::RegionKey::Npc => "#9DB7FF",
        config::RegionKey::Police => "#7BDDF2",
    }
}

/// `Config.enabled_kinds` after toggling `key`, in canonical order. `None`
/// means the toggle would leave no category enabled, which is not allowed:
/// the last remaining chip cannot be switched off.
fn toggled_kinds(cfg: &config::Config, key: config::RegionKey) -> Option<Vec<String>> {
    let mut on = [false; 4];
    for k in config::RegionKey::ALL {
        on[k.index()] = cfg.is_region_enabled(k);
    }
    on[key.index()] = !on[key.index()];
    if !on.iter().any(|v| *v) {
        return None;
    }
    Some(
        config::RegionKey::ALL
            .iter()
            .filter(|k| on[k.index()])
            .map(|k| k.kind_key().to_string())
            .collect(),
    )
}

fn is_default_selected(ctx: &AppCtx) -> bool {
    match ctx.snapshot.selected_device.as_deref() {
        None => true,
        Some(s) if s.is_empty() => true,
        _ => false,
    }
}

fn device_label_text(ctx: &AppCtx) -> String {
    let snap = &ctx.snapshot;
    if snap.selected_device.is_none() || snap.selected_device_name.trim().is_empty() {
        DEFAULT_DEVICE_LABEL.to_string()
    } else {
        snap.selected_device_name.clone()
    }
}

/// Single line shown in the error bar slot: `(title, message)`.
fn error_bar(ctx: &AppCtx) -> Option<(String, String)> {
    match &ctx.snapshot.status {
        BackendStatus::Starting | BackendStatus::Stopping => None,
        BackendStatus::Error(m) => {
            let detail = if !m.trim().is_empty() {
                m.clone()
            } else if let Some(e) =
                ctx.snapshot.last_error.as_deref().filter(|e| !e.trim().is_empty())
            {
                e.to_string()
            } else {
                "核心进程未能启动，请检查本地运行环境".to_string()
            };
            Some(("启动失败".to_string(), detail))
        }
        _ => {
            if let Some(e) = ctx.local_error.as_deref().filter(|e| !e.trim().is_empty()) {
                Some(("需要注意".to_string(), e.to_string()))
            } else if let Some(e) =
                ctx.snapshot.last_error.as_deref().filter(|e| !e.trim().is_empty())
            {
                Some(("需要注意".to_string(), e.to_string()))
            } else {
                None
            }
        }
    }
}

fn effective_error(ctx: &AppCtx) -> Option<String> {
    if let Some(e) = ctx.local_error.as_ref().filter(|e| !e.trim().is_empty()) {
        return Some(e.clone());
    }
    if let BackendStatus::Error(m) = &ctx.snapshot.status {
        if !m.trim().is_empty() {
            return Some(m.clone());
        }
    }
    ctx.snapshot.last_error.as_ref().filter(|e| !e.trim().is_empty()).cloned()
}

// ---------------------------------------------------------------------------
// Lifecycle: terminate cleanup, request_exit, public tray helpers
// ---------------------------------------------------------------------------

/// 退出清理（幂等）：关闭设置编辑器、移除菜单栏状态项、注销全局热键、关闭后端并
/// 等待 core 结束（最长约 6.8 s），并释放 QA 测试服务器（删除端口文件）。
///
/// 由 `mac_window::set_terminate_handler` 注册到 `applicationWillTerminate:`：Cmd+Q、
/// Dock 退出和 [`request_exit`] 都不会回到 `run()` 之后的代码，所以清理必须在这里做。
fn cleanup_on_terminate() {
    if CLEANED.with(|c| c.replace(true)) {
        return;
    }
    editor::close();
    let backend = CTX.with(|cell| {
        let mut borrow = cell.borrow_mut();
        match borrow.as_mut() {
            Some(ctx) => {
                // Drop the loopback test server and delete the runtime port file.
                ctx.test_api = None;
                Some(ctx.backend.clone())
            }
            None => None,
        }
    });
    tray::remove();
    crate::mac_sys::hotkeys::unregister_all();
    if let Some(backend) = backend {
        if !backend.snapshot().shutdown_done {
            backend.shutdown();
            // Windows waits up to 340 × 20 ms for the shutdown confirmation.
            let deadline = Instant::now() + Duration::from_millis(6800);
            while !backend.snapshot().shutdown_done && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    }
}

/// 以「完成退出」收尾：对应 Windows 定时器里的 `PostMessage(WM_APP_DESTROY)` →
/// `DestroyWindow` → `PostQuitMessage`。macOS 上调用 `NSApp.terminate`，由
/// `applicationWillTerminate:` 执行 [`cleanup_on_terminate`]；AppKit 随后结束事件循环。
fn finish_exit(win: &MacWindow) {
    let _ = win;
    editor::close();
    if let Some(mtm) = MainThreadMarker::new() {
        mac_window::terminate_app(mtm);
    } else {
        cleanup_on_terminate();
        std::process::exit(0);
    }
}

/// 退出应用（等价 Windows 主窗的 `request_exit(hwnd)`）：与 Windows 相同，先进入
/// `exiting` 状态、关闭编辑器并停止 core；定时器在 core 回到 Idle/Error 且至少 180 ms
/// 的宽限期后（或 12 s 超时）再真正结束进程。可在事件回调之外调用（需在主线程）。
/// 退出进行中重复调用是空操作。
pub fn request_exit() {
    // Windows: `if already { return; } editor::close(); ...` — close the editor before the
    // exiting state is published, so its "Cancelled" outcome can never be consumed afterwards.
    let already = CTX.with(|cell| cell.borrow().as_ref().map(|ctx| ctx.exiting).unwrap_or(false));
    if already {
        return;
    }
    editor::close();
    let action = CTX.with(|cell| {
        let mut borrow = cell.borrow_mut();
        let Some(ctx) = borrow.as_mut() else {
            return None;
        };
        if ctx.exiting {
            return Some(None);
        }
        ctx.exiting = true;
        ctx.exit_started = Some(Instant::now());
        ctx.exit_posted = false;
        ctx.drop_open = false;
        ctx.drop_scroll = 0;
        ctx.hover = None;
        ctx.editor_open = false;
        Some(Some((ctx.snapshot.status.clone(), ctx.backend.clone(), ctx.window.clone())))
    });
    match action {
        Some(Some((status, backend, window))) => {
            match status {
                BackendStatus::Idle | BackendStatus::Error(_) => {
                    // 没有在运行：定时器在短暂宽限期后结束退出（确保触发本次退出的
                    // mouse-up 仍能到达仍存活的窗口）。
                }
                BackendStatus::Starting | BackendStatus::Running | BackendStatus::Stopping => {
                    backend.stop();
                }
            }
            if let Some(win) = window {
                win.set_hand_cursor(false);
                redraw(&win);
            }
        }
        Some(None) => {}
        None => {
            // Called before run() populated the context (or from a non-main thread).
            if let Some(mtm) = MainThreadMarker::new() {
                cleanup_on_terminate();
                mac_window::terminate_app(mtm);
            } else {
                std::process::exit(0);
            }
        }
    }
}

/// 托盘 / 全局热键“显示 / 隐藏字幕”入口：投递到窗口事件队列，由统一的 handler 处理。
pub fn tray_toggle_captions() {
    let win = CTX.with(|cell| cell.borrow().as_ref().and_then(|ctx| ctx.window.clone()));
    if let Some(win) = win {
        win.post_event(UiEvent::Tray(TrayAction::ToggleCaptions));
    }
}

/// 托盘“显示主窗口”入口：投递 `UiEvent::Tray(TrayAction::Show)`。
pub fn tray_show_main_window() {
    let win = CTX.with(|cell| cell.borrow().as_ref().and_then(|ctx| ctx.window.clone()));
    if let Some(win) = win {
        win.post_event(UiEvent::Tray(TrayAction::Show));
    }
}

// ---------------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------------

/// 运行主窗口事件循环（阻塞到应用退出），返回进程退出码。必须在主线程调用。
pub fn run(init: AppInit) -> i32 {
    let Some(mtm) = MainThreadMarker::new() else {
        eprintln!("VeyraSub: 图形界面必须在主线程启动（AppKit 要求）");
        return 1;
    };
    CLEANED.with(|c| c.set(false));

    let app = mac_window::init_app(mtm);
    // 退出清理注册在 applicationWillTerminate:（Cmd+Q / Dock 退出 / terminate_app 都覆盖）。
    mac_window::set_terminate_handler(cleanup_on_terminate);
    let _ = icon::install_dock_icon(mtm);

    let shared = init.shared.clone();
    let app_dir = init.app_dir.clone();

    let opts = WindowOptions::borderless(theme::LOGICAL_W as u32, theme::LOGICAL_H as u32, "VeyraSub")
        .with_timer_ms(80)
        .with_poll_hotkeys(true);
    let Some(win) = MacWindow::new(mtm, opts) else {
        eprintln!("VeyraSub: 创建主窗口失败");
        // 后端管理器在 app::run 里已经启动；窗口创建失败时也要把它带下来。
        if !init.backend.snapshot().shutdown_done {
            init.backend.shutdown();
            let deadline = Instant::now() + Duration::from_millis(6800);
            while !init.backend.snapshot().shutdown_done && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        return 1;
    };

    let scale = win.scale();
    let target =
        Rc::new(RefCell::new(Target::new(theme::LOGICAL_W as u32, theme::LOGICAL_H as u32, scale)));
    let handle = CTX.with(|cell| cell as *const _ as isize);
    let ctx = AppCtx::new(init, win.clone(), target, handle);
    CTX.with(|cell| {
        *cell.borrow_mut() = Some(Box::new(ctx));
    });

    // 全局热键（主线程注册一次；由窗口定时器轮询 take_pressed() 转成 UiEvent::Hotkey）。
    crate::mac_sys::hotkeys::register();
    // 先注册 handler 再 show：set_handler 会排空此前排队的事件（如首次 Resize）。
    win.set_handler(on_event);

    // 第一帧：先同步 UI 快照与命中区，再把位图呈现到窗口内容视图。
    let _ = sync_ui(&win);
    redraw(&win);
    win.show_and_activate();

    // 菜单栏状态项：动作以 UiEvent::Tray(..) 进入同一个事件队列。
    let tray_ok = tray::install_for_window(&win);
    with_ctx(|ctx| {
        ctx.tray_installed = tray_ok;
        ctx.tray_last_try = Some(Instant::now());
    });
    if !tray_ok {
        eprintln!("VeyraSub: 安装菜单栏状态项失败（稍后重试，仅减少托盘入口）");
    }

    let api = test_api::start_if_enabled(&app_dir, shared);
    with_ctx(|ctx| {
        ctx.test_api = api;
    });
    let _ = sync_ui(&win);
    redraw(&win);

    // 主事件循环（阻塞，直到 NSApp terminate）。
    mac_window::run_event_loop(&app);

    // 正常情况下 terminate_app / Cmd+Q 不会回到这里（NSApp terminate 会结束进程）；
    // 若 run_event_loop 返回，做一次幂等清理并正常返回 0。
    cleanup_on_terminate();
    0
}

// ---------------------------------------------------------------------------
// Event handler (the UiEvent replacement for wndproc)
// ---------------------------------------------------------------------------

fn on_event(win: &MacWindow, ev: UiEvent) {
    match ev {
        UiEvent::Tick => on_timer(win),
        UiEvent::Resize { .. } => {
            // backing scale may have changed (window moved to another screen): sync_ui picks
            // up the new scale, resize_target rebuilds the bitmap, and draw_frame uses it.
            redraw(win);
        }
        UiEvent::MouseMove { x, y } => on_mouse_move(win, x, y),
        UiEvent::MouseLeave => on_mouse_leave(win),
        UiEvent::MouseDown { button: MouseButton::Left, x, y, .. } => on_lbutton_down(win, x, y),
        UiEvent::Scroll { dy, .. } => on_mouse_wheel(win, dy),
        UiEvent::KeyDown { key_code: 53, .. } => on_escape(win),
        UiEvent::Hotkey(id) => match id {
            hotkey::QUIT => request_exit(),
            hotkey::TOGGLE_CAPTIONS => toggle_captions(),
            hotkey::OPEN_SETTINGS => open_settings(win),
            _ => {}
        },
        UiEvent::CloseRequested => {
            // Windows main_window's WM_CLOSE branch calls request_exit(hwnd); follow the real
            // Windows implementation (the base-window doc comment's "hide to tray" note is
            // stale — hiding is only the "隐藏到托盘" button / main.tray hit).
            request_exit();
        }
        UiEvent::Tray(action) => match action {
            TrayAction::Show => show_main_window(win),
            TrayAction::ToggleCaptions => toggle_captions(),
            TrayAction::Exit => request_exit(),
        },
        // The main window owns no text input: clipboard commands, other mouse buttons,
        // mouse-up/drag and other keys have no behavior in the Windows main window either.
        UiEvent::MouseUp { .. }
        | UiEvent::MouseDrag { .. }
        | UiEvent::MouseDown { .. }
        | UiEvent::KeyDown { .. }
        | UiEvent::Copy
        | UiEvent::Cut
        | UiEvent::Paste(_)
        | UiEvent::SelectAll
        | UiEvent::FocusChanged(_)
        | UiEvent::Closed => {}
    }
}

fn on_mouse_move(win: &MacWindow, x: f32, y: f32) {
    let changed = with_ctx(|ctx| {
        let next = if ctx.exiting {
            None
        } else {
            hit_at_enabled(&ctx.hits, x, y).map(|h| h.id.clone())
        };
        if ctx.hover != next {
            ctx.hover = next;
            true
        } else {
            false
        }
    });
    if changed {
        redraw(win);
    }
}

fn on_mouse_leave(win: &MacWindow) {
    let changed = with_ctx(|ctx| {
        if ctx.hover.is_some() {
            ctx.hover = None;
            true
        } else {
            false
        }
    });
    if changed {
        redraw(win);
    }
}

fn on_mouse_wheel(win: &MacWindow, dy: f32) {
    if dy == 0.0 {
        return;
    }
    let scrolled = with_ctx(|ctx| {
        if !ctx.drop_open
            || !matches!(ctx.snapshot.status, BackendStatus::Idle | BackendStatus::Error(_))
        {
            return false;
        }
        let max_scroll = ctx.snapshot.devices.len().saturating_sub(theme::DEVICE_VISIBLE_ROWS);
        let before = ctx.drop_scroll;
        if dy > 0.0 {
            ctx.drop_scroll = ctx.drop_scroll.saturating_sub(1);
        } else {
            ctx.drop_scroll = (ctx.drop_scroll + 1).min(max_scroll);
        }
        ctx.drop_scroll = ctx.drop_scroll.min(max_scroll);
        ctx.hover = None;
        ctx.drop_scroll != before
    });
    if scrolled {
        redraw(win);
    }
}

fn on_escape(win: &MacWindow) {
    let changed = with_ctx(|ctx| {
        if ctx.drop_open {
            ctx.drop_open = false;
            ctx.drop_scroll = 0;
            ctx.hover = None;
            true
        } else {
            false
        }
    });
    if changed {
        redraw(win);
    }
}

/// Show/hide the caption overlay (⌃⌥H and the tray menu's "显示 / 隐藏字幕").
/// Only a running backend has an overlay to toggle.
fn toggle_captions() {
    let running = with_ctx(|ctx| {
        !ctx.exiting && matches!(ctx.snapshot.status, BackendStatus::Running)
    });
    if running {
        let backend = with_ctx(|ctx| ctx.backend.clone());
        backend.toggle_visible();
    }
}

// ---------------------------------------------------------------------------
// Painting glue
// ---------------------------------------------------------------------------

/// Sync UI state and repaint the window content view. This is the mac equivalent of
/// `invalidate(hwnd)` + `WM_PAINT` (immediate rather than deferred, since the base window
/// presents from an in-memory bitmap).
fn redraw(win: &MacWindow) {
    let _ = sync_ui(win);
    let hand = CTX.with(|cell| cell.borrow().as_ref().map(|ctx| ctx.hover.is_some()).unwrap_or(false));
    win.set_hand_cursor(hand);
    let target = CTX.with(|cell| cell.borrow().as_ref().map(|ctx| ctx.target.clone()));
    let Some(target) = target else { return };
    // Nested run-loop ticks (NSOpenPanel / NSAlert modal loops) could have a paint in
    // flight; skipping is harmless there and avoids a second mutable borrow.
    let Ok(mut tgt) = target.try_borrow_mut() else { return };
    // Size/scale changes rebuild the backing bitmap (idempotent when unchanged).
    win.resize_target(&mut tgt);
    let drawn = CTX.with(|cell| {
        let borrow = cell.borrow();
        let Some(ctx) = borrow.as_ref() else { return false };
        draw_ui::draw_frame(&tgt, ctx);
        true
    });
    if drawn {
        win.present(&tgt);
    }
}

// ---------------------------------------------------------------------------
// UI state: hit-testing, shared QA state, invalidation fingerprint
// ---------------------------------------------------------------------------

fn fhit(
    id: &str,
    r: (f32, f32, f32, f32),
    label: &str,
    kind: &str,
    color: Option<&str>,
    on: Option<bool>,
    disabled: bool,
) -> Hit {
    let l = r.0.round() as i32;
    let t = r.1.round() as i32;
    let rr = (r.0 + r.2).round() as i32;
    let bb = (r.1 + r.3).round() as i32;
    let mut h = Hit::new(id, l, t, (rr - l).max(1), (bb - t).max(1), label, kind, color, disabled);
    h.on = on;
    h
}

fn scaled_hit(
    id: &str,
    r: (f32, f32, f32, f32),
    s: f32,
    label: &str,
    kind: &str,
    color: Option<&str>,
    on: Option<bool>,
    disabled: bool,
) -> Hit {
    let (x, y, w, h) = phys(r, s);
    fhit(id, (x, y, w, h), label, kind, color, on, disabled)
}

/// Topmost enabled hit containing the physical client point. macOS mouse coordinates
/// arrive as `f32` physical pixels; compare in `f32` but against the same rounded rects
/// that Windows hit-tests (top-left inclusive, bottom-right exclusive).
fn hit_at_enabled(hits: &[Hit], x: f32, y: f32) -> Option<&Hit> {
    hits.iter().rev().find(|h| {
        h.disabled != Some(true)
            && x >= h.x as f32
            && x < (h.x + h.w) as f32
            && y >= h.y as f32
            && y < (h.y + h.h) as f32
    })
}

fn build_hits(ctx: &AppCtx) -> Vec<Hit> {
    let s = ctx.scale;
    let snap = &ctx.snapshot;
    let busy = matches!(snap.status, BackendStatus::Starting | BackendStatus::Stopping);
    let running = matches!(snap.status, BackendStatus::Running);
    let device_enabled =
        matches!(snap.status, BackendStatus::Idle | BackendStatus::Error(_)) && !ctx.exiting;
    let exiting = ctx.exiting;
    let mut hits: Vec<Hit> = Vec::with_capacity(24);

    // Window buttons: canonical ids plus the dotted aliases, same rectangle.
    // Aliases first, canonical (QA-facing) ids last: hit_at_enabled walks the
    // list in reverse, so hover/press always report the canonical id.
    hits.push(scaled_hit("main.win.minimize", theme::WIN_MIN, s, "最小化", "icon", None, None, false));
    hits.push(scaled_hit("main.win_min", theme::WIN_MIN, s, "最小化", "icon", None, None, false));
    hits.push(scaled_hit("main.win.close", theme::WIN_CLOSE, s, "关闭", "icon", None, None, false));
    hits.push(scaled_hit("main.win_close", theme::WIN_CLOSE, s, "关闭", "icon", None, None, false));

    let dev_label = device_label_text(ctx);
    hits.push(scaled_hit(
        "main.device",
        theme::DEVICE_SELECT,
        s,
        &dev_label,
        "device_trigger",
        None,
        Some(ctx.drop_open && device_enabled),
        !device_enabled,
    ));
    hits.push(scaled_hit(
        "main.device.refresh",
        theme::DEVICE_REFRESH,
        s,
        "刷新设备",
        "icon",
        None,
        None,
        !device_enabled,
    ));

    let main_label = match snap.status {
        BackendStatus::Starting => "启动中…",
        BackendStatus::Stopping => "停止中…",
        BackendStatus::Running => "停止字幕",
        _ => "启动字幕",
    };
    let main_disabled = busy || exiting;
    hits.push(scaled_hit(
        "main.start_stop",
        theme::BTN_MAIN,
        s,
        main_label,
        "primary",
        Some("#FFC15A"),
        None,
        main_disabled,
    ));
    if running {
        // Alias with the same rectangle while running (the stable id remains
        // `main.start_stop`; QA may also look for `main.stop`).
        hits.push(scaled_hit(
            "main.stop",
            theme::BTN_MAIN,
            s,
            "停止字幕",
            "primary",
            Some("#FFC15A"),
            None,
            exiting,
        ));
    }
    hits.push(scaled_hit(
        "main.settings",
        theme::BTN_SETTINGS,
        s,
        "设置",
        "button",
        None,
        None,
        busy || exiting,
    ));
    hits.push(scaled_hit(
        "main.exit",
        theme::BTN_EXIT,
        s,
        "退出",
        "button",
        Some("#FF7A7A"),
        None,
        exiting,
    ));
    // 0.6.0: "隐藏到托盘" sits directly left of exit. `main.hide_tray` is an
    // alias; `main.tray` is canonical (pushed last so hover reports it).
    hits.push(scaled_hit(
        "main.hide_tray",
        theme::BTN_TRAY,
        s,
        "隐藏到托盘",
        "button",
        None,
        None,
        exiting,
    ));
    hits.push(scaled_hit(
        "main.tray",
        theme::BTN_TRAY,
        s,
        "隐藏到托盘",
        "button",
        None,
        None,
        exiting,
    ));
    let resources_enabled = matches!(snap.status, BackendStatus::Idle | BackendStatus::Error(_))
        && !exiting
        && !ctx.editor_open
        && ctx.resource_import.is_none();
    // 识别模式预设：与下方类别芯片同一套可编辑门控（仅静止时），始终显示，
    // 不可用时置灰；点击后直接改写 enabled_kinds 并保存，与编辑器里选预设等价。
    let active_preset = ctx.config.recognition_preset();
    for preset in [config::RecognitionPreset::Music, config::RecognitionPreset::Game] {
        hits.push(scaled_hit(
            preset_hit_id(preset),
            preset_rect(preset),
            s,
            preset.label(),
            "segment",
            None,
            Some(active_preset == Some(preset)),
            !resources_enabled,
        ));
    }
    hits.push(scaled_hit(
        "main.resources.choose",
        theme::RESOURCES_CHOOSE,
        s,
        "选择目录",
        "button",
        None,
        None,
        !resources_enabled,
    ));
    hits.push(scaled_hit(
        "main.resources.import",
        theme::RESOURCES_IMPORT,
        s,
        "导入资源",
        "button",
        None,
        None,
        !resources_enabled,
    ));
    // Recognition category chips. They share the resource buttons' gating:
    // only at rest (Idle/Error), not exiting, not while the editor is open
    // and not while an import is running. `on` always reports the configured
    // selection (from Config.enabled_kinds), so a disabled chip still shows
    // what the next Start will use.
    for key in config::RegionKey::ALL {
        hits.push(scaled_hit(
            &kind_hit_id(key),
            theme::KIND_CHIPS[key.index()],
            s,
            kind_label(key),
            "kind_option",
            Some(kind_color_hex(key)),
            Some(ctx.config.is_region_enabled(key)),
            !resources_enabled,
        ));
    }

    if ctx.drop_open && device_enabled {
        let g = compute_dropdown(s, snap.devices.len(), ctx.drop_scroll);
        let (ox, oy, ow, oh) = g.option0;
        let sel0 = is_default_selected(ctx);
        hits.push(fhit(
            "main.device.option.0",
            (ox, oy, ow, oh),
            DEFAULT_DEVICE_LABEL,
            "device_option",
            None,
            Some(sel0),
            false,
        ));
        for row in &g.rows {
            if let Some(dev) = snap.devices.get(row.dev_index) {
                let sel = match snap.selected_device.as_deref() {
                    Some(v) if !v.is_empty() => v == dev.id.as_str(),
                    _ => false,
                };
                let id = format!("main.device.option.{}", row.abs_index);
                hits.push(fhit(
                    &id,
                    (row.x, row.y, row.w, row.h),
                    &dev.name,
                    "device_option",
                    None,
                    Some(sel),
                    false,
                ));
            }
        }
    }
    hits
}

fn fingerprint(ctx: &AppCtx) -> u64 {
    let mut h = DefaultHasher::new();
    let snap = &ctx.snapshot;
    snap.status.label().hash(&mut h);
    if let BackendStatus::Error(m) = &snap.status {
        m.hash(&mut h);
    }
    snap.last_error.hash(&mut h);
    snap.devices_loading.hash(&mut h);
    for d in &snap.devices {
        d.id.hash(&mut h);
        d.name.hash(&mut h);
        d.is_default.hash(&mut h);
    }
    snap.selected_device.hash(&mut h);
    snap.selected_device_name.hash(&mut h);
    snap.resources_loaded.hash(&mut h);
    snap.resources_total.hash(&mut h);
    snap.packets_sent.hash(&mut h);
    snap.worker.hash(&mut h);
    snap.worker_detail.hash(&mut h);
    snap.generation.hash(&mut h);
    ctx.local_error.hash(&mut h);
    ctx.config.resource_dir.hash(&mut h);
    ctx.config.enabled_kinds.hash(&mut h);
    ctx.resource_import.is_some().hash(&mut h);
    ctx.drop_open.hash(&mut h);
    ctx.drop_scroll.hash(&mut h);
    ctx.hover.hash(&mut h);
    ctx.exiting.hash(&mut h);
    ctx.editor_open.hash(&mut h);
    ctx.scale.to_bits().hash(&mut h);
    ctx.client_w.hash(&mut h);
    ctx.client_h.hash(&mut h);
    h.finish()
}

fn publish(ctx: &AppCtx) {
    let Ok(mut st) = ctx.shared.lock() else { return };
    let snap = &ctx.snapshot;
    let mut rect = [0i32; 4];
    let mut cw = ctx.client_w.max(0) as u32;
    let mut ch = ctx.client_h.max(0) as u32;
    let mut visible = false;
    if let Some(win) = ctx.window.as_ref() {
        let f = win.frame();
        let screen = mac_window::main_screen_bounds();
        if screen.width > 0.0 && screen.height > 0.0 && f.width > 0.0 && f.height > 0.0 {
            let scale = ctx.scale as f64;
            // Cocoa screen coordinates: origin bottom-left, points. The QA snapshot uses
            // physical pixels with a top-left origin (same as Windows' GetWindowRect).
            let left = f.x * scale;
            let top = (screen.height - (f.y + f.height)) * scale;
            let right = (f.x + f.width) * scale;
            let bottom = (screen.height - f.y) * scale;
            rect = [
                left.round() as i32,
                top.round() as i32,
                right.round() as i32,
                bottom.round() as i32,
            ];
        }
        let (pw, ph) = win.content_px();
        cw = pw;
        ch = ph;
        visible = win.is_visible();
    }
    st.dpi_scale = ctx.scale;
    st.main_window_rect = rect;
    st.main_window_client = (cw, ch);
    st.main_window_hwnd = ctx.handle;
    st.status = snap.status.label().to_string();
    st.backend_url = snap.backend_url.clone();
    st.backend_pid = snap.backend_pid;
    // The public snapshot (and the dropdown indexing: option.0 = default,
    // option.i = devices[i]) starts with a synthetic "follow the system default" row.
    let mut devices = Vec::with_capacity(snap.devices.len() + 1);
    devices.push(Device {
        id: String::new(),
        name: DEFAULT_DEVICE_LABEL.to_string(),
        is_default: true,
    });
    devices.extend(snap.devices.iter().cloned());
    st.devices = devices;
    st.devices_loading = snap.devices_loading;
    // The default selection is published as the empty string, not null.
    st.selected_device = Some(snap.selected_device.clone().unwrap_or_default());
    st.selected_device_name = snap.selected_device_name.clone();
    st.config = serde_json::to_value(&ctx.config).unwrap_or(serde_json::Value::Null);
    st.last_error = effective_error(ctx);
    st.hits = ctx.hits.clone();
    st.resources_loaded = snap.resources_loaded;
    st.resources_total = snap.resources_total;
    st.packets_sent = snap.packets_sent;
    st.worker = snap.worker.clone();
    st.worker_detail = snap.worker_detail.clone();
    st.generation = snap.generation;
    st.updated_ms = test_api::now_ms();
    // 0.6.0 tray state (extras for QA; existing fields are unchanged).
    st.main_window_visible = visible;
    st.tray_installed = ctx.tray_installed;
}

fn sync_ui(win: &MacWindow) -> bool {
    let scale = win.scale();
    let (cw, ch) = win.content_px();
    let (cw, ch) = (cw as i32, ch as i32);
    CTX.with(|cell| {
        let mut borrow = cell.borrow_mut();
        let Some(ctx) = borrow.as_mut() else { return false };
        let mut changed = false;
        if (scale - ctx.scale).abs() > 1e-4 {
            ctx.scale = scale;
            changed = true;
        }
        if cw > 0 && ch > 0 && (cw != ctx.client_w || ch != ctx.client_h) {
            ctx.client_w = cw;
            ctx.client_h = ch;
            changed = true;
        }

        // A device menu can only stay open while devices can be chosen.
        let device_enabled = matches!(ctx.snapshot.status, BackendStatus::Idle | BackendStatus::Error(_))
            && !ctx.exiting;
        if ctx.drop_open && !device_enabled {
            ctx.drop_open = false;
            ctx.drop_scroll = 0;
            if ctx.hover.as_deref().map(|h| h.starts_with("main.device.option.")).unwrap_or(false) {
                ctx.hover = None;
            }
        }
        let max_scroll = ctx.snapshot.devices.len().saturating_sub(theme::DEVICE_VISIBLE_ROWS);
        if ctx.drop_scroll > max_scroll {
            ctx.drop_scroll = max_scroll;
        }

        ctx.hits = build_hits(ctx);
        let fp = fingerprint(ctx);
        if fp != ctx.last_fp {
            ctx.last_fp = fp;
            changed = true;
        }
        publish(ctx);
        changed
    })
}

// ---------------------------------------------------------------------------
// Self-drawn device dropdown geometry (shared by painting and hit testing)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct DropRow {
    abs_index: usize,
    dev_index: usize,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

struct DropdownGeom {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    option0: (f32, f32, f32, f32),
    sep_y: f32,
    rows: Vec<DropRow>,
    status: Option<(f32, f32, f32, f32)>,
    track: Option<(f32, f32, f32, f32)>,
    thumb: Option<(f32, f32, f32, f32)>,
    #[allow(dead_code)]
    scroll: usize,
    #[allow(dead_code)]
    total: usize,
}

fn compute_dropdown(s: f32, device_count: usize, scroll: usize) -> DropdownGeom {
    let x = theme::DEVICE_DROPDOWN_X * s;
    let w = theme::DEVICE_DROPDOWN_W * s;
    let y = (theme::DEVICE_SELECT.1 + theme::DEVICE_SELECT.3 + theme::DEVICE_DROPDOWN_Y_OFFSET) * s;
    let pad = 6.0 * s;
    let row_h = theme::DEVICE_ROW_H * s;
    let sep_h = 1.0 * s;
    let n = device_count;
    let max_scroll = n.saturating_sub(theme::DEVICE_VISIBLE_ROWS);
    let scroll = scroll.min(max_scroll);
    let shown = n.min(theme::DEVICE_VISIBLE_ROWS);
    let content_h = if n == 0 { 44.0 * s } else { shown as f32 * row_h };
    let h = (pad + row_h + sep_h + content_h + pad).min(theme::DEVICE_DROPDOWN_MAX_H * s);
    let option0 = (x + pad, y + pad, w - 2.0 * pad, row_h);
    let sep_y = y + pad + row_h;
    let rows_start = sep_y + sep_h;
    let mut rows = Vec::with_capacity(shown);
    for k in 0..shown {
        let di = scroll + k;
        rows.push(DropRow {
            abs_index: di + 1,
            dev_index: di,
            x: x + pad,
            y: rows_start + k as f32 * row_h,
            w: w - 2.0 * pad,
            h: row_h,
        });
    }
    let status = if n == 0 { Some((x + pad, rows_start, w - 2.0 * pad, 44.0 * s)) } else { None };
    let (track, thumb) = if n > theme::DEVICE_VISIBLE_ROWS {
        let tw = 3.0 * s;
        let tx = x + w - 6.0 * s - tw;
        let ty = rows_start + 3.0 * s;
        let th = (shown as f32 * row_h - 6.0 * s).max(8.0 * s);
        let ratio = shown as f32 / n as f32;
        let thumb_h = (th * ratio).max(16.0 * s).min(th);
        let pos = if max_scroll == 0 { 0.0 } else { scroll as f32 / max_scroll as f32 };
        let thumb_y = ty + (th - thumb_h) * pos;
        (Some((tx, ty, tw, th)), Some((tx, thumb_y, tw, thumb_h)))
    } else {
        (None, None)
    };
    DropdownGeom { x, y, w, h, option0, sep_y, rows, status, track, thumb, scroll, total: n }
}

fn dropdown_geom(ctx: &AppCtx) -> DropdownGeom {
    compute_dropdown(ctx.scale, ctx.snapshot.devices.len(), ctx.drop_scroll)
}

// ---------------------------------------------------------------------------
// Interaction
// ---------------------------------------------------------------------------

enum ClickAction {
    None,
    Hit(String),
    ToggleDevice,
    Drag,
    Consumed,
}

fn on_lbutton_down(win: &MacWindow, x: f32, y: f32) {
    let action = with_ctx(|ctx| -> ClickAction {
        if ctx.exiting {
            return ClickAction::None;
        }
        let hit = hit_at_enabled(&ctx.hits, x, y).map(|h| h.id.clone());
        if ctx.drop_open {
            if let Some(id) = &hit {
                if option_index(id).is_some() {
                    return ClickAction::Hit(id.clone());
                }
                if id == "main.device" {
                    return ClickAction::ToggleDevice;
                }
            }
            // Clicking anywhere outside the menu closes it and consumes the click.
            ctx.drop_open = false;
            ctx.drop_scroll = 0;
            ctx.hover = None;
            return ClickAction::Consumed;
        }
        if let Some(id) = hit {
            return ClickAction::Hit(id);
        }
        if y < theme::TITLEBAR_H * ctx.scale {
            return ClickAction::Drag;
        }
        ClickAction::Consumed
    });
    match action {
        ClickAction::Hit(id) => {
            if let Some(idx) = option_index(&id) {
                choose_device_option(win, idx);
            } else {
                match id.as_str() {
                    "main.win_min" | "main.win.minimize" => minimize_main_window(win),
                    "main.win_close" | "main.win.close" | "main.exit" => request_exit(),
                    "main.tray" | "main.hide_tray" => hide_to_tray(win),
                    "main.start_stop" | "main.stop" => primary_click(win),
                    "main.settings" => open_settings(win),
                    "main.device" => toggle_dropdown(win),
                    "main.resources.choose" => choose_resource_dir(win),
                    "main.resources.import" => import_resource_dir(win),
                    "main.device.refresh" => {
                        let b = with_ctx(|ctx| ctx.backend.clone());
                        b.refresh_devices();
                    }
                    _ => {
                        if let Some(key) = kind_from_hit(&id) {
                            toggle_kind(win, key);
                        } else if let Some(preset) = preset_from_hit(&id) {
                            set_preset(win, preset);
                        }
                    }
                }
            }
            // Windows: every click ends with sync_ui + invalidate. Even if the dispatched
            // action already redrew (or, for request_exit, the app is about to terminate),
            // repaint so the hover/disabled state is consistent.
            redraw(win);
        }
        ClickAction::ToggleDevice => toggle_dropdown(win),
        ClickAction::Drag => start_drag(win),
        ClickAction::Consumed | ClickAction::None => {
            redraw(win);
        }
    }
}

fn minimize_main_window(win: &MacWindow) {
    // The base window is an NSWindow with NSWindowStyleMaskBorderless, which does not
    // include Miniaturizable; `-[NSWindow miniaturize:]` is documented to do nothing
    // without it. Add the flag on the live NSWindow (the window that received the click
    // is the key window) before asking the base to miniaturize. The window stays
    // borderless — no titlebar flag is added and its size/position are untouched.
    if let Some(mtm) = MainThreadMarker::new() {
        let app = NSApplication::sharedApplication(mtm);
        let target = app.keyWindow().or_else(|| app.mainWindow());
        if let Some(w) = target {
            let mask = w.styleMask();
            if !mask.contains(NSWindowStyleMask::Miniaturizable) {
                w.setStyleMask(mask | NSWindowStyleMask::Miniaturizable);
            }
        }
    }
    win.miniaturize();
}

fn start_drag(win: &MacWindow) {
    with_ctx(|ctx| {
        ctx.hover = None;
    });
    win.begin_window_drag();
    redraw(win);
}

fn toggle_dropdown(win: &MacWindow) {
    with_ctx(|ctx| {
        if ctx.drop_open {
            ctx.drop_open = false;
            ctx.drop_scroll = 0;
            ctx.hover = None;
        } else if !ctx.exiting
            && matches!(ctx.snapshot.status, BackendStatus::Idle | BackendStatus::Error(_))
        {
            ctx.drop_open = true;
            ctx.drop_scroll = 0;
        }
    });
    redraw(win);
}

fn choose_device_option(win: &MacWindow, idx: usize) {
    let backend = with_ctx(|ctx| {
        ctx.drop_open = false;
        ctx.drop_scroll = 0;
        ctx.hover = None;
        if idx == 0 {
            ctx.backend.select_device(None, Some(DEFAULT_DEVICE_LABEL.to_string()));
        } else if let Some(dev) = ctx.snapshot.devices.get(idx - 1).cloned() {
            ctx.backend.select_device(Some(dev.id), Some(dev.name));
        }
        ctx.backend.clone()
    });
    let _ = backend;
    redraw(win);
}

fn same_resource_root(left: &Path, right: &Path) -> bool {
    fn norm(path: &Path) -> String {
        let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
        absolute
            .to_string_lossy()
            .trim_end_matches(['/', '\\'])
            .to_ascii_lowercase()
    }
    // macOS volumes are case-insensitive by default (and `resources::import_dir`
    // compares paths the same way).
    norm(left) == norm(right)
}

fn resources_editable(ctx: &AppCtx) -> bool {
    matches!(ctx.snapshot.status, BackendStatus::Idle | BackendStatus::Error(_))
        && !ctx.exiting
        && !ctx.editor_open
        && ctx.resource_import.is_none()
}

fn apply_resource_dir(win: &MacWindow, root: PathBuf) {
    let (path, mut cfg, app_dir) =
        with_ctx(|ctx| (ctx.config_path.clone(), ctx.config.clone(), ctx.app_dir.clone()));
    // 0.6.0: the default root (app_dir/data) is stored as the relative value "data", so
    // moving the whole app folder keeps resolving to its own data. A user-chosen
    // external directory is still stored as its absolute path.
    cfg.resource_dir = resources::config_value_for_root(&app_dir, &root);
    if let Err(err) = config::save(&path, &cfg) {
        with_ctx(|ctx| {
            ctx.local_error = Some(format!("保存资源目录失败：{err}"));
        });
        redraw(win);
        return;
    }
    let stamp = file_stamp(&path);
    let backend = with_ctx(|ctx| {
        ctx.config = cfg;
        ctx.local_error = None;
        ctx.config_stamp = stamp;
        ctx.drop_open = false;
        ctx.backend.clone()
    });
    backend.set_resource_dir(Some(root));
    redraw(win);
}

/// Flip one recognition category in `Config.enabled_kinds` and persist it.
///
/// Takes effect at the next Start: the worker is never restarted from here
/// (and the chips are only clickable while Idle/Error anyway). The last
/// enabled category cannot be switched off — the toggle is then a no-op.
fn toggle_kind(win: &MacWindow, key: config::RegionKey) {
    if !with_ctx(|ctx| resources_editable(ctx)) {
        return;
    }
    let Some(next) = with_ctx(|ctx| toggled_kinds(&ctx.config, key)) else {
        return;
    };
    let (path, mut cfg) = with_ctx(|ctx| (ctx.config_path.clone(), ctx.config.clone()));
    cfg.enabled_kinds = next;
    if let Err(err) = config::save(&path, &cfg) {
        with_ctx(|ctx| {
            ctx.local_error = Some(format!("保存识别类别失败：{err}"));
        });
    } else {
        let stamp = file_stamp(&path);
        with_ctx(|ctx| {
            ctx.config = cfg;
            ctx.local_error = None;
            ctx.config_stamp = stamp;
        });
    }
    redraw(win);
}

/// 主窗口直接切换识别模式预设（音乐模式 / 游戏模式）：只改 enabled_kinds
/// 并保存，和设置里选同一个预设等价；运行中不可编辑（与类别芯片同一门控）。
fn set_preset(win: &MacWindow, preset: config::RecognitionPreset) {
    if !with_ctx(|ctx| resources_editable(ctx)) {
        return;
    }
    let next: Vec<String> = preset.kinds().iter().map(|k| k.to_string()).collect();
    if with_ctx(|ctx| ctx.config.enabled_kinds == next) {
        return;
    }
    let (path, mut cfg) = with_ctx(|ctx| (ctx.config_path.clone(), ctx.config.clone()));
    cfg.enabled_kinds = next;
    if let Err(err) = config::save(&path, &cfg) {
        with_ctx(|ctx| {
            ctx.local_error = Some(format!("保存识别模式失败：{err}"));
        });
    } else {
        let stamp = file_stamp(&path);
        with_ctx(|ctx| {
            ctx.config = cfg;
            ctx.local_error = None;
            ctx.config_stamp = stamp;
        });
    }
    redraw(win);
}

fn choose_resource_dir(win: &MacWindow) {
    if !with_ctx(|ctx| resources_editable(ctx)) {
        return;
    }
    let Some(dir) = folder_picker::pick_folder(
        win,
        "选择识别资源目录（GameSub，包含 .distribution/resources.json）",
    ) else {
        return;
    };
    match resources::inspect_dir(&dir) {
        Ok(info) => apply_resource_dir(win, info.root),
        Err(err) => {
            with_ctx(|ctx| {
                ctx.local_error = Some(format!("识别资源目录不可用：{err}"));
            });
            redraw(win);
        }
    }
}

/// Windows `MessageBoxW(MB_YESNO | MB_ICONQUESTION, "导入识别资源", …)` → NSAlert.
fn confirm_import_overwrite(dest: &Path) -> bool {
    let Some(mtm) = MainThreadMarker::new() else {
        return false;
    };
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str("导入识别资源"));
    alert.setInformativeText(&NSString::from_str(&format!(
        "软件数据目录中已经有识别资源：\n{}\n\n继续导入会用所选目录中的同名文件覆盖它们，是否继续？",
        dest.display()
    )));
    alert.addButtonWithTitle(&NSString::from_str("继续导入"));
    alert.addButtonWithTitle(&NSString::from_str("取消"));
    alert.runModal() == NSAlertFirstButtonReturn
}

fn import_resource_dir(win: &MacWindow) {
    if !with_ctx(|ctx| resources_editable(ctx)) {
        return;
    }
    let Some(dir) = folder_picker::pick_folder(
        win,
        "选择要导入的识别资源目录（GameSub 或包含 resources.json 的位置）",
    ) else {
        return;
    };
    let info = match resources::inspect_dir(&dir) {
        Ok(info) => info,
        Err(err) => {
            with_ctx(|ctx| {
                ctx.local_error = Some(format!("识别资源目录不可用：{err}"));
            });
            redraw(win);
            return;
        }
    };
    let app_dir = with_ctx(|ctx| ctx.app_dir.clone());
    let dest = resources::default_resource_root(&app_dir);
    if same_resource_root(&info.root, &dest) {
        apply_resource_dir(win, info.root);
        return;
    }
    if resources::find_manifest(&dest).is_some() && !confirm_import_overwrite(&dest) {
        return;
    }
    let (tx, rx) = mpsc::channel();
    let source_root = info.root.clone();
    let dest_root = dest.clone();
    let spawned = std::thread::Builder::new()
        .name("resource-import".into())
        .spawn(move || {
            let _ = tx.send(resources::import_dir(&source_root, &dest_root));
        });
    match spawned {
        Ok(_) => {
            with_ctx(|ctx| {
                ctx.resource_import = Some(rx);
                ctx.local_error = None;
                ctx.drop_open = false;
            });
        }
        Err(err) => {
            with_ctx(|ctx| {
                ctx.local_error = Some(format!("无法启动资源导入：{err}"));
            });
        }
    }
    redraw(win);
}

fn poll_resource_import(win: &MacWindow) {
    let outcome = with_ctx(|ctx| {
        let received = ctx.resource_import.as_ref().map(|rx| rx.try_recv());
        match received {
            Some(Ok(result)) => {
                ctx.resource_import = None;
                Some(result)
            }
            Some(Err(TryRecvError::Disconnected)) => {
                ctx.resource_import = None;
                Some(Err("资源导入线程意外结束".to_string()))
            }
            Some(Err(TryRecvError::Empty)) | None => None,
        }
    });
    if let Some(result) = outcome {
        match result {
            Ok(info) => apply_resource_dir(win, info.root),
            Err(err) => {
                with_ctx(|ctx| {
                    ctx.local_error = Some(format!("导入识别资源失败：{err}"));
                });
                redraw(win);
            }
        }
    }
}

fn primary_click(win: &MacWindow) {
    let st = with_ctx(|ctx| ctx.snapshot.status.clone());
    match st {
        BackendStatus::Idle | BackendStatus::Error(_) => {
            let b = with_ctx(|ctx| ctx.backend.clone());
            b.start();
        }
        BackendStatus::Running => {
            let b = with_ctx(|ctx| ctx.backend.clone());
            b.stop();
        }
        _ => {}
    }
    redraw(win);
}

/// 0.6.0: hide the main window to the notification area (the macOS menu-bar status item).
/// This is the only click that hides instead of exiting: the backend, the core and the
/// caption overlay keep running, the timer keeps polling, and the tray icon stays.
/// If the editor is open its unsaved draft is closed first (nothing is saved).
fn hide_to_tray(win: &MacWindow) {
    if with_ctx(|ctx| ctx.exiting) {
        return;
    }
    if editor::is_open() {
        editor::close();
    }
    with_ctx(|ctx| {
        ctx.editor_open = false;
        ctx.drop_open = false;
        ctx.drop_scroll = 0;
        ctx.hover = None;
    });
    win.hide();
    win.set_hand_cursor(false);
    redraw(win);
}

/// 0.6.0: bring the main window back from the tray (or from minimized) and make it the
/// foreground window. Shared by the tray "显示主窗口" item and [`tray_show_main_window`].
fn show_main_window(win: &MacWindow) {
    // SW_SHOWNORMAL + SW_RESTORE when iconic: on macOS deminiaturize restores a Dock-
    // minimized window; show_and_activate orders the window front and activates the app.
    win.deminiaturize();
    win.show_and_activate();
    redraw(win);
}

fn focus_main_window(win: &MacWindow) {
    // Windows: SetForegroundWindow(hwnd) after the editor closed. Don't un-hide the main
    // window if the user hid it (the editor is already closed when hiding to tray).
    if win.is_visible() {
        win.make_key();
        mac_window::activate_app();
    }
}

fn open_settings(win: &MacWindow) {
    let allowed = with_ctx(|ctx| {
        !ctx.exiting
            && !matches!(ctx.snapshot.status, BackendStatus::Starting | BackendStatus::Stopping)
    });
    if !allowed {
        return;
    }
    if editor::is_open() {
        editor::focus();
        return;
    }
    let (cfg, categories_locked) = with_ctx(|ctx| {
        (
            ctx.config.clone(),
            matches!(
                ctx.snapshot.status,
                BackendStatus::Starting | BackendStatus::Running | BackendStatus::Stopping
            ),
        )
    });
    // macOS: the work area is in Cocoa screen points (what NSOpenPanel/editor layout
    // uses), and the editor's dpi_scale is the window's backing scale (1.0 or 2.0),
    // the mac analogue of Windows' GetDpiForSystem()/96.
    let work = win.work_area();
    let dpi_scale = win.scale();
    // 0.5.0: while a run is starting/running/stopping the category selection is locked
    // inside the editor (region geometry and linger stay editable); at rest the editor
    // can toggle the same four categories as the chips.
    match editor::open(cfg, work, dpi_scale, categories_locked) {
        Ok(()) => {
            with_ctx(|ctx| {
                ctx.editor_open = true;
            });
        }
        Err(e) => {
            with_ctx(|ctx| {
                ctx.editor_open = false;
                ctx.local_error = Some(format!("无法打开设置：{e}"));
            });
        }
    }
    redraw(win);
}

fn handle_editor_outcome(win: &MacWindow, outcome: EditorOutcome) {
    match outcome {
        EditorOutcome::Cancelled => {
            editor::close();
        }
        EditorOutcome::Saved(cfg) => {
            let path = with_ctx(|ctx| ctx.config_path.clone());
            if let Err(err) = config::save(&path, &cfg) {
                with_ctx(|ctx| {
                    ctx.local_error = Some(format!("保存配置失败：{err}"));
                });
                editor::close();
                // Let the user retry from the same working copy.
                let categories_locked = with_ctx(|ctx| {
                    matches!(
                        ctx.snapshot.status,
                        BackendStatus::Starting | BackendStatus::Running | BackendStatus::Stopping
                    )
                });
                let _ = editor::open(
                    cfg,
                    win.work_area(),
                    win.scale(),
                    categories_locked,
                );
                with_ctx(|ctx| {
                    ctx.editor_open = editor::is_open();
                });
            } else {
                let stamp = file_stamp(&path);
                let running = with_ctx(|ctx| {
                    ctx.config = cfg.clone();
                    ctx.local_error = None;
                    ctx.config_stamp = stamp;
                    matches!(ctx.snapshot.status, BackendStatus::Running)
                });
                if running {
                    let backend = with_ctx(|ctx| ctx.backend.clone());
                    backend.apply_config(cfg.clone());
                }
                editor::close();
            }
        }
    }
    // The editor just closed: give the main window the foreground back.
    focus_main_window(win);
    redraw(win);
}

fn on_timer(win: &MacWindow) {
    poll_resource_import(win);
    let (snap, editor_open, outcome) = {
        let backend = with_ctx(|ctx| ctx.backend.clone());
        (backend.snapshot(), editor::is_open(), editor::take_outcome())
    };
    if let Some(outcome) = outcome {
        handle_editor_outcome(win, outcome);
    }
    let mut animating = false;
    let mut post_destroy = false;
    let mut need_focus = false;
    with_ctx(|ctx| {
        if ctx.snapshot != snap {
            ctx.snapshot = snap;
        }
        if ctx.editor_open != editor_open {
            ctx.editor_open = editor_open;
            if !editor_open {
                // The editor closed itself (e.g. Esc handled in its window procedure):
                // return the foreground to the main window.
                need_focus = true;
            }
        }
        animating = matches!(ctx.snapshot.status, BackendStatus::Starting | BackendStatus::Stopping)
            || ctx.snapshot.devices_loading;
        if ctx.exiting && !ctx.exit_posted {
            let elapsed = ctx.exit_started.map(|t| t.elapsed()).unwrap_or(Duration::ZERO);
            let timed_out = elapsed >= Duration::from_secs(12);
            // Give the matching button-up event time to arrive before the window is
            // destroyed; a core that is still stopping usually takes longer than this
            // anyway, so the extra wait is not noticeable.
            let settled = matches!(ctx.snapshot.status, BackendStatus::Idle | BackendStatus::Error(_))
                && elapsed >= Duration::from_millis(180);
            if settled || timed_out {
                post_destroy = true;
            }
        }
    });
    if post_destroy {
        // Windows posts WM_APP_DESTROY so DestroyWindow runs later, outside this borrow.
        // On macOS the equivalent is terminating the app: applicationWillTerminate: runs
        // cleanup_on_terminate (tray/hotkeys/backend shutdown) and the loop ends.
        with_ctx(|ctx| ctx.exit_posted = true);
        finish_exit(win);
        return;
    }
    if need_focus {
        focus_main_window(win);
    }
    // 0.6.0: retry installing the tray icon while it is missing. At most once every 2 s.
    let tray_try = with_ctx(|ctx| {
        if ctx.tray_installed {
            return false;
        }
        match ctx.tray_last_try {
            Some(t) if t.elapsed() < Duration::from_secs(2) => false,
            _ => {
                ctx.tray_last_try = Some(Instant::now());
                true
            }
        }
    });
    if tray_try {
        let ok = tray::install_for_window(win);
        with_ctx(|ctx| ctx.tray_installed = ok);
    }
    let config_changed = poll_external_config();
    let changed = sync_ui(win);
    if changed || animating || config_changed {
        redraw(win);
    }
}

/// Pick up `config.json` edits made outside this window (the settings page saves the same
/// file). Polled from the UI timer at ~2.5 Hz: only metadata is read until the file
/// changes; a changed file is loaded and sanitized once. Skipped while the editor owns
/// the draft, during an import and while exiting.
fn poll_external_config() -> bool {
    let due = with_ctx(|ctx| ctx.config_checked.elapsed() >= Duration::from_millis(350));
    if !due {
        return false;
    }
    let (path, stamp, skip) = with_ctx(|ctx| {
        ctx.config_checked = Instant::now();
        (
            ctx.config_path.clone(),
            ctx.config_stamp,
            ctx.editor_open || ctx.exiting || ctx.resource_import.is_some(),
        )
    });
    if skip {
        return false;
    }
    let Some(current) = file_stamp(&path) else {
        return false;
    };
    if stamp == Some(current) {
        return false;
    }
    // A foreign write that does not parse (or breaks a validation rule) is ignored until
    // the next change instead of replacing the working config with defaults.
    let Ok(cfg) = config::load(&path) else {
        return false;
    };
    let mut changed = false;
    let mut dir_change: Option<Option<PathBuf>> = None;
    with_ctx(|ctx| {
        ctx.config_stamp = Some(current);
        if ctx.config == cfg {
            return;
        }
        changed = true;
        let old_dir = ctx.config.resource_dir.trim().to_string();
        let new_dir = cfg.resource_dir.trim().to_string();
        ctx.config = cfg;
        // A resource directory changed elsewhere must also refresh the backend's manifest
        // totals, exactly like picking one here does.
        if old_dir != new_dir {
            dir_change = Some(if new_dir.is_empty() { None } else { Some(PathBuf::from(new_dir)) });
        }
    });
    if let Some(dir) = dir_change {
        let backend = with_ctx(|ctx| ctx.backend.clone());
        backend.set_resource_dir(dir);
    }
    changed
}
