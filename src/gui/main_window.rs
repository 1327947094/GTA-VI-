//! VeyraSub 0.6.0 — main application window.
//!
//! A fixed 1040x690 (logical) borderless popup, fully self-drawn with
//! Direct2D + DirectWrite. Everything is laid out in logical 96-DPI pixels
//! multiplied by the window DPI scale, so drawing and hit-testing always
//! agree in physical client pixels.
//!
//! The window owns the message loop, global hotkeys, the single-instance
//! window lookup target, the backend snapshot polling timer, the editor
//! outcome pump and the optional QA test API (see [`crate::gui::test_api`]).

use std::cell::RefCell;
use std::collections::hash_map::DefaultHasher;
use std::ffi::c_void;
use std::hash::{Hash, Hasher};
use std::mem::size_of;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_IGNORE, D2D1_COLOR_F, D2D1_PIXEL_FORMAT, D2D_SIZE_U,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1Factory, ID2D1HwndRenderTarget, ID2D1StrokeStyle, D2D1_FACTORY_TYPE_SINGLE_THREADED,
    D2D1_FEATURE_LEVEL_DEFAULT, D2D1_HWND_RENDER_TARGET_PROPERTIES, D2D1_PRESENT_OPTIONS_NONE,
    D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE_DEFAULT, D2D1_RENDER_TARGET_USAGE_NONE,
};
use windows::Win32::Graphics::DirectWrite::{DWriteCreateFactory, IDWriteFactory, DWRITE_FACTORY_TYPE_SHARED};
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWM_WINDOW_CORNER_PREFERENCE, DWMWA_USE_IMMERSIVE_DARK_MODE,
    DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    BeginPaint, ClientToScreen, EndPaint, GetMonitorInfoW, HBRUSH, InvalidateRect, MonitorFromPoint,
    MonitorFromWindow, UpdateWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTOPRIMARY, PAINTSTRUCT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForSystem;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, ReleaseCapture, TrackMouseEvent, UnregisterHotKey, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT,
    TME_LEAVE, TRACKMOUSEEVENT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyWindow, DispatchMessageW, GetClientRect, GetMessageW,
    GetSystemMetrics, GetWindowRect, HICON, IsIconic, IsWindowVisible, KillTimer, LoadCursorW, PostMessageW, PostQuitMessage,
    RegisterClassExW, SendMessageW, SetForegroundWindow, SetTimer, ShowWindow, TranslateMessage, CS_HREDRAW,
    CS_VREDRAW, HTCAPTION, ICON_BIG, ICON_SMALL, IDC_ARROW, MSG, SM_CXICON, SM_CXSMICON, SW_HIDE, SW_MINIMIZE,
    SW_RESTORE, SW_SHOW, SW_SHOWNORMAL, WM_APP, WM_CLOSE, WM_COMMAND, WM_DESTROY, WM_DPICHANGED, WM_ERASEBKGND, WM_HOTKEY,
    WM_KEYDOWN, WM_LBUTTONDOWN, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCLBUTTONDOWN, WM_PAINT, WM_SETICON, WM_SIZE,
    WM_TIMER, WNDCLASSEXW, WS_EX_APPWINDOW, WS_MINIMIZEBOX, WS_POPUP, WS_SYSMENU, MessageBoxW, IDYES,
    MB_ICONQUESTION, MB_YESNO,
};

use super::backend::{BackendConfig, BackendHandle, BackendSnapshot, BackendStatus, Device, DEFAULT_DEVICE_LABEL};
use super::editor::{self, EditorOutcome};
use super::folder_picker;
use super::test_api::{self, Hit, SharedGuiState};
use super::{draw, theme, tray};
use crate::config;
use crate::resources;

const TIMER_ID: usize = 0x5A01;
const HOTKEY_SETTINGS: i32 = 1;
const HOTKEY_TOGGLE: i32 = 2;
const HOTKEY_QUIT: i32 = 3;
/// Posted (never sent) when the main window is ready to be destroyed, so the
/// actual `DestroyWindow` runs in a fresh message with no outstanding borrow.
const WM_APP_DESTROY: u32 = WM_APP + 0x51;
/// `WM_MOUSELEAVE` lives in `Win32::UI::Controls` in windows 0.62, a feature
/// this crate does not enable; the message number is stable ABI.
const WM_MOUSELEAVE: u32 = 0x02A3;

/// Everything `app::run` hands to the main window thread.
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

#[derive(Default)]
struct RenderState {
    d2d: Option<ID2D1Factory>,
    dwrite: Option<IDWriteFactory>,
    rt: Option<ID2D1HwndRenderTarget>,
    stroke: Option<ID2D1StrokeStyle>,
}

/// Cheap identity of `config.json` on disk: modified time + byte length.
/// Compared to notice edits made outside this window (the settings page).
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
    hwnd: HWND,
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
    /// 0.6.0: Shell_NotifyIconW(NIM_ADD) succeeded and the tray icon is ours.
    tray_installed: bool,
    /// When the tray icon was last (re)install-attempted while missing.
    tray_last_try: Option<Instant>,
    /// HICON raw handles loaded for the window class (`WM_SETICON`); released
    /// after the window is destroyed.
    icon_big: isize,
    icon_small: isize,
    hits: Vec<Hit>,
    render: RenderState,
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
}

impl AppCtx {
    fn new(init: AppInit) -> Self {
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
        Self {
            hwnd: HWND::default(),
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
            icon_big: 0,
            icon_small: 0,
            hits: Vec::new(),
            render: RenderState::default(),
            scale: 1.0,
            client_w: 0,
            client_h: 0,
            last_fp: 0,
            started_at: Instant::now(),
            verbose,
            device_id,
            device_label,
        }
    }
}

thread_local! {
    static CTX: RefCell<Option<Box<AppCtx>>> = const { RefCell::new(None) };
}

fn with_ctx<R>(f: impl FnOnce(&mut AppCtx) -> R) -> R {
    CTX.with(|cell| {
        let mut borrow = cell.borrow_mut();
        let ctx = borrow.as_mut().expect("VeyraSubAppClass context missing");
        f(ctx)
    })
}

/// True while the UI thread currently holds the thread-local context borrow.
/// A Win32 call made inside `with_ctx` can dispatch a nested window message;
/// that nested call must go to the default procedure instead of borrowing the
/// RefCell a second time (which would panic and, with panic=abort, kill the app).
fn context_is_borrowed() -> bool {
    CTX.with(|cell| cell.try_borrow().is_err())
}

// ---------------------------------------------------------------------------
// Small helpers
// ---------------------------------------------------------------------------

fn invalidate(hwnd: HWND) {
    unsafe {
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

fn lparam_xy(lparam: LPARAM) -> (i32, i32) {
    let x = (lparam.0 & 0xFFFF) as i16 as i32;
    let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
    (x, y)
}

fn make_lparam(x: i32, y: i32) -> LPARAM {
    let lo = (x as u32) & 0xFFFF;
    let hi = (y as u32) & 0xFFFF;
    LPARAM(((hi << 16) | lo) as isize)
}

fn system_scale() -> f32 {
    (unsafe { GetDpiForSystem() } as f32 / 96.0).max(0.5)
}

fn primary_work_area() -> RECT {
    unsafe {
        let hmon = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
        let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        if !hmon.0.is_null() && GetMonitorInfoW(hmon, &mut mi).as_bool() {
            mi.rcWork
        } else {
            RECT { left: 0, top: 0, right: 1920, bottom: 1080 }
        }
    }
}

/// Work area (physical screen pixels, without taskbar) of the monitor that
/// contains `hwnd`.
fn work_area(hwnd: HWND) -> RECT {
    unsafe {
        if hwnd.0.is_null() {
            return primary_work_area();
        }
        let hmon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        if !hmon.0.is_null() && GetMonitorInfoW(hmon, &mut mi).as_bool() {
            mi.rcWork
        } else {
            primary_work_area()
        }
    }
}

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
            } else if let Some(e) = ctx.snapshot.last_error.as_deref().filter(|e| !e.trim().is_empty()) {
                e.to_string()
            } else {
                "核心进程未能启动，请检查本地运行环境".to_string()
            };
            Some(("启动失败".to_string(), detail))
        }
        _ => {
            if let Some(e) = ctx.local_error.as_deref().filter(|e| !e.trim().is_empty()) {
                Some(("需要注意".to_string(), e.to_string()))
            } else if let Some(e) = ctx.snapshot.last_error.as_deref().filter(|e| !e.trim().is_empty()) {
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
// Window creation and message loop
// ---------------------------------------------------------------------------

pub fn run(init: AppInit) -> i32 {
    let shared = init.shared.clone();
    let app_dir = init.app_dir.clone();
    CTX.with(|cell| {
        *cell.borrow_mut() = Some(Box::new(AppCtx::new(init)));
    });

    let scale = system_scale();
    let work = primary_work_area();
    let width = (theme::LOGICAL_W * scale).round() as i32;
    let height = (theme::LOGICAL_H * scale).round() as i32;
    let x = work.left + ((work.right - work.left) - width) / 2;
    let y = work.top + ((work.bottom - work.top) - height) / 2;

    // 0.6.0 window/taskbar icon: the embedded app icon at the shell's
    // standard big/small sizes. `load_app_icon` falls back to a default
    // HICON on failure, so this never blocks creating the window.
    let (big_icon, small_icon) = unsafe {
        let big = GetSystemMetrics(SM_CXICON);
        let small = GetSystemMetrics(SM_CXSMICON);
        (
            super::icon::load_app_icon(if big > 0 { big } else { 32 }),
            super::icon::load_app_icon(if small > 0 { small } else { 16 }),
        )
    };

    let hwnd = unsafe {
        let hmodule = GetModuleHandleW(None).unwrap_or_default();
        let hinst = HINSTANCE(hmodule.0);
        let cursor = LoadCursorW(None, IDC_ARROW).unwrap_or_default();
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(wndproc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinst,
            hIcon: big_icon,
            hCursor: cursor,
            hbrBackground: HBRUSH::default(),
            lpszMenuName: PCWSTR::null(),
            lpszClassName: w!("VeyraSubAppClass"),
            hIconSm: small_icon,
        };
        let _ = RegisterClassExW(&wc);
        CreateWindowExW(
            WS_EX_APPWINDOW,
            w!("VeyraSubAppClass"),
            w!("VeyraSub"),
            WS_POPUP | WS_MINIMIZEBOX | WS_SYSMENU,
            x,
            y,
            width,
            height,
            None,
            None,
            Some(hinst),
            None,
        )
    };
    let hwnd = match hwnd {
        Ok(h) if !h.0.is_null() => h,
        _ => {
            CTX.with(|cell| {
                let _ = cell.borrow_mut().take();
            });
            return 1;
        }
    };

    with_ctx(|ctx| {
        ctx.hwnd = hwnd;
    });
    with_ctx(|ctx| {
        // Released with DestroyIcon after the window is gone (see end of run).
        ctx.icon_big = big_icon.0 as isize;
        ctx.icon_small = small_icon.0 as isize;
    });
    unsafe {
        apply_dwm(hwnd);
        // The class icons are used by new taskbar buttons; WM_SETICON makes
        // sure the window we just created already shows the same icon.
        let _ = SendMessageW(hwnd, WM_SETICON, Some(WPARAM(ICON_BIG as usize)), Some(LPARAM(big_icon.0 as isize)));
        let _ = SendMessageW(hwnd, WM_SETICON, Some(WPARAM(ICON_SMALL as usize)), Some(LPARAM(small_icon.0 as isize)));
    }
    let _ = with_ctx(sync_ui);

    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = UpdateWindow(hwnd);
        let _ = SetTimer(Some(hwnd), TIMER_ID, 80, None);
        register_hotkeys(hwnd);
    }

    // 0.6.0: notification-area icon on this same HWND. If the shell is not
    // ready yet (early login) the timer retries and `TaskbarCreated` re-adds
    // the icon after Explorer restarts.
    let tray_ok = tray::install(hwnd);
    with_ctx(|ctx| {
        ctx.tray_installed = tray_ok;
        ctx.tray_last_try = Some(Instant::now());
    });

    let api = test_api::start_if_enabled(&app_dir, shared);
    with_ctx(|ctx| {
        ctx.test_api = api;
    });
    let _ = with_ctx(sync_ui);
    invalidate(hwnd);

    let mut msg = MSG::default();
    loop {
        let ret = unsafe { GetMessageW(&mut msg, None, 0, 0) };
        if ret.0 <= 0 {
            break;
        }
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    let _ = msg.wParam;

    // The message loop only ends after the window is gone. Whatever path led
    // here, make sure the backend manager and its child core are brought down
    // before the process exits; wait up to ~7 s for the shutdown confirmation,
    // then leave with success (QA asserts rc 0 and no surviving children).
    if let Some(mut ctx) = CTX.with(|cell| cell.borrow_mut().take()) {
        if !ctx.backend.snapshot().shutdown_done {
            ctx.backend.shutdown();
            for _ in 0..340 {
                if ctx.backend.snapshot().shutdown_done {
                    break;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        // Drops the loopback test server and deletes runtime\gui-test-port.txt.
        ctx.test_api = None;
        unsafe {
            for handle in [ctx.icon_big, ctx.icon_small] {
                if handle != 0 {
                    let _ = DestroyIcon(HICON(handle as *mut core::ffi::c_void));
                }
            }
        }
    }
    0
}

fn apply_dwm(hwnd: HWND) {
    let corner: DWM_WINDOW_CORNER_PREFERENCE = DWMWCP_ROUND;
    let dark: i32 = 1;
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &corner as *const _ as *const c_void,
            size_of::<DWM_WINDOW_CORNER_PREFERENCE>() as u32,
        );
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &dark as *const _ as *const c_void,
            size_of::<i32>() as u32,
        );
    }
}

fn register_hotkeys(hwnd: HWND) {
    unsafe {
        let mods = MOD_CONTROL | MOD_ALT | MOD_NOREPEAT;
        let _ = RegisterHotKey(Some(hwnd), HOTKEY_SETTINGS, mods, b'O' as u32);
        let _ = RegisterHotKey(Some(hwnd), HOTKEY_TOGGLE, mods, b'H' as u32);
        let _ = RegisterHotKey(Some(hwnd), HOTKEY_QUIT, mods, b'Q' as u32);
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // A nested message dispatched while `with_ctx` is active must not try to
    // borrow the context again (RefCell would panic; release uses panic=abort).
    if context_is_borrowed() {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    match msg {
        WM_PAINT => {
            on_paint(hwnd);
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_SIZE => {
            on_size(hwnd, lparam);
            LRESULT(0)
        }
        WM_TIMER => {
            if wparam.0 == TIMER_ID {
                on_timer(hwnd);
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            on_mouse_move(hwnd, lparam);
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            on_mouse_leave(hwnd);
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            on_lbutton_down(hwnd, lparam);
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            on_mouse_wheel(hwnd, wparam);
            LRESULT(0)
        }
        WM_KEYDOWN => {
            if wparam.0 == 0x1B {
                on_escape(hwnd);
            }
            LRESULT(0)
        }
        WM_HOTKEY => {
            on_hotkey(hwnd, wparam.0 as i32);
            LRESULT(0)
        }
        WM_DPICHANGED => {
            on_dpi_changed(hwnd, lparam);
            LRESULT(0)
        }
        WM_CLOSE => {
            request_exit(hwnd);
            LRESULT(0)
        }
        WM_APP_DESTROY => {
            // Posted by request_exit / the timer. Runs in its own message with
            // no outstanding context borrow, so the synchronous DestroyWindow
            // (and the resulting WM_DESTROY -> on_destroy) is safe here.
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            on_destroy(hwnd);
            LRESULT(0)
        }
        WM_COMMAND => {
            // Tray popup-menu commands (lParam == 0 for menu items).
            if lparam.0 == 0 {
                tray::on_command(hwnd, (wparam.0 & 0xFFFF) as u32);
            }
            LRESULT(0)
        }
        m if m == tray::WM_TRAY => {
            tray::on_callback(hwnd, lparam);
            LRESULT(0)
        }
        m if m == tray::taskbar_created_message() => {
            // Explorer (re)started: re-add our notification-area icon.
            let ok = tray::install(hwnd);
            with_ctx(|ctx| {
                ctx.tray_installed = ok;
                ctx.tray_last_try = Some(Instant::now());
            });
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn on_destroy(hwnd: HWND) {
    // 0.6.0: take the notification-area icon away before the window goes.
    // NIM_DELETE is harmless if the shell already dropped it.
    tray::remove(hwnd);
    unsafe {
        let _ = KillTimer(Some(hwnd), TIMER_ID);
        let _ = UnregisterHotKey(Some(hwnd), HOTKEY_SETTINGS);
        let _ = UnregisterHotKey(Some(hwnd), HOTKEY_TOGGLE);
        let _ = UnregisterHotKey(Some(hwnd), HOTKEY_QUIT);
        PostQuitMessage(0);
    }
    let (need_shutdown, backend) = with_ctx(|ctx| {
        (ctx.exiting == false && ctx.snapshot.shutdown_done == false, ctx.backend.clone())
    });
    if need_shutdown {
        backend.shutdown();
    }
}

fn on_size(hwnd: HWND, lparam: LPARAM) {
    let w = (lparam.0 & 0xFFFF) as i32;
    let h = ((lparam.0 >> 16) & 0x7FFF) as i32;
    with_ctx(|ctx| {
        ctx.hwnd = hwnd;
        if w > 0 && h > 0 && (ctx.client_w != w || ctx.client_h != h) {
            ctx.client_w = w;
            ctx.client_h = h;
            if let Some(rt) = ctx.render.rt.as_ref() {
                let size = D2D_SIZE_U { width: w as u32, height: h as u32 };
                let _ = unsafe { rt.Resize(&size as *const _) };
            }
        }
    });
    let _ = with_ctx(sync_ui);
    invalidate(hwnd);
}

fn on_dpi_changed(hwnd: HWND, _lparam: LPARAM) {
    // Layout uses the system DPI scale (GetDpiForSystem), which is constant
    // for the process; the window is a fixed-size popup. A monitor DPI change
    // therefore only needs a repaint, not a resize to the suggested rectangle.
    let _ = with_ctx(sync_ui);
    invalidate(hwnd);
}

fn on_mouse_move(hwnd: HWND, lparam: LPARAM) {
    let (x, y) = lparam_xy(lparam);
    let mut tme = TRACKMOUSEEVENT {
        cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
        dwFlags: TME_LEAVE,
        hwndTrack: hwnd,
        dwHoverTime: 0,
    };
    unsafe {
        let _ = TrackMouseEvent(&mut tme);
    }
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
        let _ = with_ctx(sync_ui);
        invalidate(hwnd);
    }
}

fn on_mouse_leave(hwnd: HWND) {
    let changed = with_ctx(|ctx| {
        if ctx.hover.is_some() {
            ctx.hover = None;
            true
        } else {
            false
        }
    });
    if changed {
        let _ = with_ctx(sync_ui);
        invalidate(hwnd);
    }
}

fn on_mouse_wheel(hwnd: HWND, wparam: WPARAM) {
    let delta = ((wparam.0 >> 16) & 0xFFFF) as i16 as i32;
    if delta == 0 {
        return;
    }
    let scrolled = with_ctx(|ctx| {
        if !ctx.drop_open || !matches!(ctx.snapshot.status, BackendStatus::Idle | BackendStatus::Error(_)) {
            return false;
        }
        let max_scroll = ctx.snapshot.devices.len().saturating_sub(theme::DEVICE_VISIBLE_ROWS);
        let before = ctx.drop_scroll;
        if delta > 0 {
            ctx.drop_scroll = ctx.drop_scroll.saturating_sub(1);
        } else {
            ctx.drop_scroll = (ctx.drop_scroll + 1).min(max_scroll);
        }
        ctx.drop_scroll = ctx.drop_scroll.min(max_scroll);
        ctx.hover = None;
        ctx.drop_scroll != before
    });
    if scrolled {
        let _ = with_ctx(sync_ui);
        invalidate(hwnd);
    }
}

fn on_escape(hwnd: HWND) {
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
        let _ = with_ctx(sync_ui);
        invalidate(hwnd);
    }
}

fn on_hotkey(hwnd: HWND, id: i32) {
    match id {
        HOTKEY_SETTINGS => open_settings(hwnd),
        HOTKEY_TOGGLE => toggle_captions(),
        HOTKEY_QUIT => request_exit(hwnd),
        _ => {}
    }
}

/// Show/hide the caption overlay (Ctrl+Alt+H and the tray menu's
/// "显示 / 隐藏字幕"). Only a running backend has an overlay to toggle.
fn toggle_captions() {
    let running = with_ctx(|ctx| !ctx.exiting && matches!(ctx.snapshot.status, BackendStatus::Running));
    if running {
        let backend = with_ctx(|ctx| ctx.backend.clone());
        backend.toggle_visible();
    }
}

/// 0.6.0 tray menu entry: exactly the same action as the H hotkey.
pub(crate) fn tray_toggle_captions() {
    toggle_captions();
}

// ---------------------------------------------------------------------------
// Painting
// ---------------------------------------------------------------------------

fn on_paint(hwnd: HWND) {
    unsafe {
        let mut ps = PAINTSTRUCT::default();
        let _ = BeginPaint(hwnd, &mut ps);
        let _ = with_ctx(render);
        let _ = EndPaint(hwnd, &ps);
    }
}

fn ensure_render(ctx: &mut AppCtx) -> bool {
    if ctx.client_w <= 0 || ctx.client_h <= 0 {
        return false;
    }
    if ctx.render.rt.is_some() {
        return true;
    }
    unsafe {
        if ctx.render.d2d.is_none() {
            let factory: windows::core::Result<ID2D1Factory> =
                D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None);
            match factory {
                Ok(f) => {
                    ctx.render.stroke = draw::make_round_stroke(&f);
                    ctx.render.d2d = Some(f);
                }
                Err(_) => return false,
            }
        }
        if ctx.render.dwrite.is_none() {
            match DWriteCreateFactory::<IDWriteFactory>(DWRITE_FACTORY_TYPE_SHARED) {
                Ok(f) => ctx.render.dwrite = Some(f),
                Err(_) => return false,
            }
        }
        let Some(d2d) = ctx.render.d2d.as_ref() else { return false };
        let props = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_IGNORE,
            },
            dpiX: 96.0,
            dpiY: 96.0,
            usage: D2D1_RENDER_TARGET_USAGE_NONE,
            minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
        };
        let hwnd_props = D2D1_HWND_RENDER_TARGET_PROPERTIES {
            hwnd: ctx.hwnd,
            pixelSize: D2D_SIZE_U {
                width: ctx.client_w.max(1) as u32,
                height: ctx.client_h.max(1) as u32,
            },
            presentOptions: D2D1_PRESENT_OPTIONS_NONE,
        };
        match d2d.CreateHwndRenderTarget(&props as *const _, &hwnd_props as *const _) {
            Ok(rt) => {
                ctx.render.rt = Some(rt);
                true
            }
            Err(_) => false,
        }
    }
}

fn render(ctx: &mut AppCtx) -> bool {
    if !ensure_render(ctx) {
        return false;
    }
    let rt = ctx.render.rt.take();
    let d2d = ctx.render.d2d.clone();
    let dwrite = ctx.render.dwrite.clone();
    let stroke = ctx.render.stroke.clone();
    let (Some(rt), Some(d2d), Some(dwrite), Some(stroke)) = (rt, d2d, dwrite, stroke) else {
        return false;
    };
    let mut ok = false;
    unsafe {
        rt.BeginDraw();
        draw_frame(&rt, &dwrite, &d2d, &stroke, ctx);
        ok = rt.EndDraw(None, None).is_ok();
    }
    if ok {
        ctx.render.rt = Some(rt);
    } else {
        ctx.render.rt = None;
    }
    let _ = sync_ui(ctx);
    ok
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

fn hit_at_enabled(hits: &[Hit], x: i32, y: i32) -> Option<&Hit> {
    hits.iter()
        .rev()
        .find(|h| h.disabled != Some(true) && x >= h.x && x < h.x + h.w && y >= h.y && y < h.y + h.h)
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
    unsafe {
        if !ctx.hwnd.0.is_null() {
            let mut r = RECT::default();
            if GetWindowRect(ctx.hwnd, &mut r).is_ok() {
                rect = [r.left, r.top, r.right, r.bottom];
            }
            let mut c = RECT::default();
            if GetClientRect(ctx.hwnd, &mut c).is_ok() {
                cw = (c.right - c.left).max(0) as u32;
                ch = (c.bottom - c.top).max(0) as u32;
            }
        }
    }
    st.dpi_scale = ctx.scale;
    st.main_window_rect = rect;
    st.main_window_client = (cw, ch);
    st.main_window_hwnd = ctx.hwnd.0 as isize;
    st.status = snap.status.label().to_string();
    st.backend_url = snap.backend_url.clone();
    st.backend_pid = snap.backend_pid;
    // The backend's `devices` list only contains real endpoints; the public
    // snapshot (and the dropdown indexing: option.0 = default, option.i =
    // devices[i]) starts with a synthetic "follow the Windows default" row.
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
    st.main_window_visible = unsafe { IsWindowVisible(ctx.hwnd).as_bool() };
    st.tray_installed = ctx.tray_installed;
}

fn sync_ui(ctx: &mut AppCtx) -> bool {
    let mut changed = false;
    let scale_before = ctx.scale;
    let cw_before = ctx.client_w;
    let ch_before = ctx.client_h;
    unsafe {
        if !ctx.hwnd.0.is_null() {
            // QA and the drawing geometry both use the *system* DPI scale
            // (GetDpiForSystem), never the per-window value.
            let dpi = GetDpiForSystem();
            if dpi > 0 {
                let sc = dpi as f32 / 96.0;
                if (sc - ctx.scale).abs() > 1e-4 {
                    ctx.scale = sc;
                }
            }
            let mut rc = RECT::default();
            if GetClientRect(ctx.hwnd, &mut rc).is_ok() {
                let w = rc.right - rc.left;
                let h = rc.bottom - rc.top;
                if w > 0 && h > 0 && (w != ctx.client_w || h != ctx.client_h) {
                    ctx.client_w = w;
                    ctx.client_h = h;
                }
            }
        }
    }
    if (ctx.scale - scale_before).abs() > 1e-6 || ctx.client_w != cw_before || ctx.client_h != ch_before {
        changed = true;
    }

    // A device menu can only stay open while devices can be chosen.
    let device_enabled =
        matches!(ctx.snapshot.status, BackendStatus::Idle | BackendStatus::Error(_)) && !ctx.exiting;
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
// Painting
// ---------------------------------------------------------------------------

const COL_CARD_TITLE: D2D1_COLOR_F = theme::rgba(0xDF, 0xE7, 0xF2, 1.0);
const COL_DEVICE_TEXT: D2D1_COLOR_F = theme::rgba(0xDC, 0xE4, 0xEF, 1.0);
const COL_RUNTIME_VALUE: D2D1_COLOR_F = theme::rgba(0xE1, 0xE9, 0xF3, 1.0);
const COL_PACKETS: D2D1_COLOR_F = theme::rgba(0xED, 0xF3, 0xFB, 1.0);
const COL_OPTION_TEXT: D2D1_COLOR_F = theme::rgba(0xD6, 0xDF, 0xEC, 1.0);
const COL_RESOURCE_DIM: D2D1_COLOR_F = theme::rgba(0x5A, 0x66, 0x79, 1.0);
const COL_EXIT_TEXT: D2D1_COLOR_F = theme::rgba(0xB7, 0xC2, 0xD4, 1.0);
const COL_EXIT_HOVER: D2D1_COLOR_F = theme::rgba(0xFF, 0xB0, 0xB0, 1.0);
const COL_SETTINGS_TEXT: D2D1_COLOR_F = theme::rgba(0xDF, 0xE7, 0xF2, 1.0);
const COL_ALERT_ICON: D2D1_COLOR_F = theme::rgba(0xFF, 0x9D, 0x9D, 1.0);
const COL_INK: D2D1_COLOR_F = theme::rgba(0x21, 0x15, 0x06, 1.0);

fn pill_label(status: &BackendStatus) -> &'static str {
    match status {
        BackendStatus::Idle => "未启动",
        BackendStatus::Starting => "启动中…",
        BackendStatus::Running => "运行中",
        BackendStatus::Stopping => "停止中…",
        BackendStatus::Error(_) => "出错",
    }
}

fn aux_text(status: &BackendStatus) -> &'static str {
    match status {
        BackendStatus::Idle => "还没有开始识别",
        BackendStatus::Starting => "正在连接本地字幕服务…",
        BackendStatus::Running => "字幕正在显示到桌面",
        BackendStatus::Stopping => "正在停止本地字幕服务…",
        BackendStatus::Error(_) => "启动未完成，请查看下方提示",
    }
}

fn draw_frame(
    rt: &ID2D1HwndRenderTarget,
    dwrite: &IDWriteFactory,
    d2d: &ID2D1Factory,
    stroke: &ID2D1StrokeStyle,
    ctx: &AppCtx,
) {
    let s = ctx.scale;
    let w = ctx.client_w as f32;
    let h = ctx.client_h as f32;
    if s <= 0.0 || w <= 0.0 || h <= 0.0 {
        return;
    }
    let snap = &ctx.snapshot;
    let status = &snap.status;
    let idle = matches!(status, BackendStatus::Idle);
    let starting = matches!(status, BackendStatus::Starting);
    let running = matches!(status, BackendStatus::Running);
    let stopping = matches!(status, BackendStatus::Stopping);
    let is_error = matches!(status, BackendStatus::Error(_));
    let busy = starting || stopping;
    let exiting = ctx.exiting;
    let settings_enabled = !busy && !exiting;
    let exit_enabled = !exiting;
    let device_enabled = (idle || is_error) && !exiting;
    let hover = |id: &str| ctx.hover.as_deref() == Some(id);
    let now_ms = ctx.started_at.elapsed().as_millis() as u64;
    let spin = (now_ms % 900) as f32 / 900.0;

    // ---- background --------------------------------------------------------
    draw::clear(rt, theme::BG_TOP);
    draw::fill_linear_rect(
        rt,
        0.0,
        0.0,
        w,
        h,
        (w * 0.28, 0.0),
        (w * 0.42, h),
        &[(0.0, theme::BG_TOP), (1.0, theme::BG_BOTTOM)],
    );
    draw::radial_glow(rt, 880.0 * s, 76.0 * s, 380.0 * s, 250.0 * s, theme::GLOW_WARM, theme::GLOW_EDGE_WARM);
    draw::radial_glow(rt, 10.0 * s, 690.0 * s, 520.0 * s, 330.0 * s, theme::GLOW_COOL, theme::GLOW_EDGE_COOL);

    // ---- title bar ---------------------------------------------------------
    let logo_x = 36.0 * s;
    let logo_y = 13.0 * s;
    let logo = 18.0 * s;
    draw::fill_linear_rr(rt, logo_x, logo_y, logo, logo, 6.0 * s, theme::AMBER_GRAD_TOP, theme::AMBER_GRAD_BOTTOM);
    draw::stroke_rr(rt, logo_x, logo_y, logo, logo, 6.0 * s, theme::white(0.18), 1.0 * s);
    {
        let g = logo / 20.0;
        let vp = [
            (logo_x + 5.3 * g, logo_y + 6.0 * g),
            (logo_x + 10.0 * g, logo_y + 14.1 * g),
            (logo_x + 14.7 * g, logo_y + 6.0 * g),
        ];
        draw::polyline(rt, &vp, COL_INK, 1.9 * g, stroke);
        draw::fill_circle(rt, logo_x + 15.55 * g, logo_y + 5.5 * g, 1.25 * g, COL_INK);
    }
    let brand_font = draw::bold(12.5 * s);
    draw::draw_text(rt, dwrite, "VeyraSub", 62.0 * s, 10.5 * s, 200.0 * s, 24.0 * s, brand_font, theme::TEXT1, draw::ALIGN_LEFT, true);
    let brand_w = draw::measure(dwrite, "VeyraSub", brand_font);
    let sep_x = 62.0 * s + brand_w + 8.0 * s;
    draw::fill_rect(rt, sep_x, 18.0 * s, 1.0 * s, 10.0 * s, theme::white(0.13));
    draw::draw_text(rt, dwrite, theme::VERSION, sep_x + 9.0 * s, 12.0 * s, 60.0 * s, 22.0 * s, draw::reg(10.5 * s), theme::TEXT3, draw::ALIGN_LEFT, true);

    for (id, rect, is_close) in [
        ("main.win_min", theme::WIN_MIN, false),
        ("main.win_close", theme::WIN_CLOSE, true),
    ] {
        let (bx, by, bw, bh) = phys(rect, s);
        let hov = hover(id);
        if hov {
            let bg = if is_close { theme::rgba(0xFF, 0x7A, 0x7A, 0.16) } else { theme::white(0.06) };
            draw::fill_rr(rt, bx, by, bw, bh, 8.0 * s, bg);
        }
        let cx = bx + bw / 2.0;
        let cy = by + bh / 2.0;
        let col = if is_close {
            if hov { theme::rgba(0xFF, 0xC1, 0xC1, 1.0) } else { theme::TEXT2 }
        } else if hov {
            theme::TEXT1
        } else {
            theme::TEXT2
        };
        if is_close {
            icon_close(rt, cx, cy, 5.0 * s, col, 1.5 * s, stroke);
        } else {
            icon_minimize(rt, cx, cy, 5.0 * s, col, 1.4 * s, stroke);
        }
    }

    // ---- hero --------------------------------------------------------------
    draw::stroke_circle(rt, 41.0 * s, 73.0 * s, 5.6 * s, theme::with_a(theme::AMBER, 0.22), 1.0 * s, stroke);
    draw::fill_circle(rt, 41.0 * s, 73.0 * s, 3.2 * s, theme::AMBER);
    draw::draw_text(rt, dwrite, "本地字幕 · Windows 桌面端", 54.0 * s, 62.0 * s, 360.0 * s, 22.0 * s, draw::reg(11.0 * s), theme::EYEBROW, draw::ALIGN_LEFT, true);

    let h1_font = draw::bold(36.0 * s);
    let mut hx = 36.0 * s;
    for (part, col) in [
        ("游戏里的", theme::TEXT1),
        ("每一句话", theme::H1_AMBER),
        ("，都不该被错过。", theme::TEXT1),
    ] {
        let pw = draw::measure(dwrite, part, h1_font);
        draw::draw_text(rt, dwrite, part, hx, 88.0 * s, pw + 2.0 * s, 50.0 * s, h1_font, col, draw::ALIGN_LEFT, true);
        hx += pw;
    }
    draw::draw_text(
        rt,
        dwrite,
        "识别与字幕都在本机完成。把电台、歌词与对白，放在画面合适的位置。",
        36.0 * s,
        144.0 * s,
        780.0 * s,
        22.0 * s,
        draw::reg(13.5 * s),
        theme::SUBTITLE,
        draw::ALIGN_LEFT,
        true,
    );
    draw::draw_text(rt, dwrite, "字幕状态", 804.0 * s, 55.0 * s, 200.0 * s, 22.0 * s, draw::reg(11.0 * s), theme::TEXT3, draw::ALIGN_RIGHT, true);

    // ---- status pill -------------------------------------------------------
    let (pbg, pbd, ptc) = if starting || stopping {
        (theme::with_a(theme::AMBER, 0.10), theme::with_a(theme::AMBER, 0.32), theme::AMBER_TEXT)
    } else if running {
        (theme::with_a(theme::SUCCESS, 0.095), theme::with_a(theme::SUCCESS, 0.32), theme::SUCCESS_TEXT)
    } else if is_error {
        (theme::with_a(theme::DANGER, 0.10), theme::with_a(theme::DANGER, 0.32), theme::ERROR_TEXT)
    } else {
        (theme::white(0.047), theme::white(0.12), theme::IDLE_TEXT)
    };
    let (px, py, pw, ph) = phys((864.0, 80.0, 140.0, 40.0), s);
    draw::fill_rr(rt, px, py, pw, ph, 20.0 * s, pbg);
    draw::stroke_rr(rt, px, py, pw, ph, 20.0 * s, pbd, 1.0 * s);
    let dcx = 888.0 * s;
    let dcy = 100.0 * s;
    if starting || stopping {
        draw::stroke_circle(rt, dcx, dcy, 6.0 * s, theme::with_a(theme::AMBER, 0.25), 1.8 * s, stroke);
        let pts = draw::arc_points(dcx, dcy, 6.0 * s, 6.0 * s, -90.0 + spin * 360.0, 265.0, 20);
        draw::polyline(rt, &pts, theme::AMBER, 1.8 * s, stroke);
    } else if running {
        draw::fill_circle(rt, dcx, dcy, 9.5 * s, theme::with_a(theme::SUCCESS, 0.10));
        draw::stroke_circle(rt, dcx, dcy, 6.5 * s, theme::with_a(theme::SUCCESS, 0.22), 1.0 * s, stroke);
        draw::fill_circle(rt, dcx, dcy, 4.2 * s, theme::RUNNING_DOT);
    } else if is_error {
        draw::fill_circle(rt, dcx, dcy, 8.4 * s, theme::with_a(theme::DANGER, 0.10));
        draw::fill_circle(rt, dcx, dcy, 4.2 * s, theme::DANGER);
    } else {
        draw::fill_circle(rt, dcx, dcy, 8.4 * s, theme::with_a(theme::IDLE_DOT, 0.10));
        draw::fill_circle(rt, dcx, dcy, 4.2 * s, theme::IDLE_DOT);
    }
    draw::draw_text(rt, dwrite, pill_label(status), 904.0 * s, py, 94.0 * s, ph, draw::bold(15.0 * s), ptc, draw::ALIGN_LEFT, true);
    draw::draw_text(rt, dwrite, aux_text(status), 664.0 * s, 126.0 * s, 340.0 * s, 22.0 * s, draw::reg(11.5 * s), theme::TEXT3, draw::ALIGN_RIGHT, true);

    // ---- audio source card -------------------------------------------------
    {
        let (cx, cy, cw, ch) = phys(theme::AUDIO_CARD, s);
        draw::fill_rr(rt, cx, cy, cw, ch, 20.0 * s, theme::CARD);
        draw::stroke_rr(rt, cx, cy, cw, ch, 20.0 * s, theme::white(0.085), 1.0 * s);
    }
    draw::fill_rr(rt, 58.0 * s, 239.0 * s, 40.0 * s, 40.0 * s, 12.0 * s, theme::with_a(theme::AMBER, 0.105));
    draw::stroke_rr(rt, 58.0 * s, 239.0 * s, 40.0 * s, 40.0 * s, 12.0 * s, theme::with_a(theme::AMBER, 0.22), 1.0 * s);
    icon_waveform(rt, 78.0 * s, 259.5 * s, 23.0 * s, theme::AMBER, stroke);
    draw::draw_text(rt, dwrite, "音频来源", 112.0 * s, 231.0 * s, 220.0 * s, 22.0 * s, draw::bold(13.0 * s), COL_CARD_TITLE, draw::ALIGN_LEFT, true);
    let device_desc = if starting {
        "正在启动，暂时不能切换设备"
    } else if running || stopping {
        "运行中不可切换设备，请先停止字幕"
    } else {
        "从所选设备采集声音，仅在本机处理"
    };
    draw::draw_text(rt, dwrite, device_desc, 112.0 * s, 255.0 * s, 360.0 * s, 22.0 * s, draw::reg(11.5 * s), theme::TEXT3, draw::ALIGN_LEFT, true);

    {
        let (x, y, ww, hh) = phys(theme::DEVICE_SELECT, s);
        let dev_hover = device_enabled && hover("main.device");
        let dev_open = ctx.drop_open && device_enabled;
        let bg = if dev_hover || dev_open { theme::rgba(0x0F, 0x16, 0x22, 1.0) } else { theme::FIELD };
        let bd = if !device_enabled {
            theme::white(0.055)
        } else if dev_hover || dev_open {
            theme::white(0.22)
        } else {
            theme::white(0.10)
        };
        draw::fill_rr(rt, x, y, ww, hh, 12.0 * s, bg);
        draw::stroke_rr(rt, x, y, ww, hh, 12.0 * s, bd, 1.0 * s);
        let tf = draw::reg(13.0 * s);
        let raw = device_label_text(ctx);
        let txt = draw::truncate(dwrite, &raw, tf, 272.0 * s);
        let tc = if device_enabled { COL_DEVICE_TEXT } else { theme::DEVICE_DISABLED_TEXT };
        draw::draw_text(rt, dwrite, &txt, 634.0 * s, y, 272.0 * s, hh, tf, tc, draw::ALIGN_LEFT, true);
        icon_chevron(rt, 916.5 * s, 260.0 * s, 11.0 * s, if device_enabled { theme::TEXT2 } else { theme::DEVICE_DISABLED_CHEVRON }, 1.5 * s, stroke, dev_open);
    }
    {
        let (x, y, ww, hh) = phys(theme::DEVICE_REFRESH, s);
        let hov = device_enabled && hover("main.device.refresh");
        let bg = if !device_enabled { theme::white(0.012) } else if hov { theme::white(0.06) } else { theme::white(0.028) };
        let bd = if !device_enabled { theme::white(0.035) } else if hov { theme::white(0.16) } else { theme::white(0.07) };
        let ic = if !device_enabled { theme::REFRESH_DISABLED } else if hov { theme::TEXT1 } else { theme::TEXT2 };
        draw::fill_rr(rt, x, y, ww, hh, 10.0 * s, bg);
        draw::stroke_rr(rt, x, y, ww, hh, 10.0 * s, bd, 1.0 * s);
        let cx = 964.0 * s;
        let cy = 259.0 * s;
        if snap.devices_loading {
            draw_spinner(rt, cx, cy, 6.0 * s, 1.6 * s, spin, ic, theme::with_a(ic, 0.22), stroke);
        } else {
            icon_refresh(rt, cx, cy, 6.4 * s, ic, 1.5 * s, stroke);
        }
    }

    // ---- action row --------------------------------------------------------
    {
        let (x, y, bw, bh) = phys(theme::BTN_MAIN, s);
        let label = if starting {
            "启动中…"
        } else if stopping {
            "停止中…"
        } else if running {
            "停止字幕"
        } else {
            "启动字幕"
        };
        let font = draw::bold(15.0 * s);
        let tw = draw::measure(dwrite, label, font);
        let slot = 15.0 * s;
        let gap = 10.0 * s;
        let start_x = x + (bw - (slot + gap + tw)) / 2.0;
        let cy = y + bh / 2.0;
        let icon_cx = start_x + slot / 2.0;
        if !busy {
            let hov = (hover("main.start_stop") || hover("main.stop")) && !exiting;
            let (top, bot) = if hov {
                (theme::rgba(0xFF, 0xE0, 0xA0, 1.0), theme::rgba(0xFF, 0xC7, 0x67, 1.0))
            } else {
                (theme::AMBER_GRAD_TOP, theme::AMBER_GRAD_BOTTOM)
            };
            draw::fill_linear_rr(rt, x, y, bw, bh, 16.0 * s, top, bot);
            draw::stroke_rr(rt, x, y, bw, bh, 16.0 * s, theme::white(0.16), 1.0 * s);
            if running {
                icon_stop(rt, icon_cx, cy, slot, theme::TEXT_INVERSE);
            } else {
                icon_play(rt, d2d, icon_cx, cy, slot, theme::TEXT_INVERSE);
            }
            draw::draw_text(rt, dwrite, label, start_x + slot + gap, y, tw + 2.0 * s, bh, font, theme::TEXT_INVERSE, draw::ALIGN_LEFT, true);
        } else {
            draw::fill_rr(rt, x, y, bw, bh, 16.0 * s, theme::AMBER_DISABLED_BG);
            draw::stroke_rr(rt, x, y, bw, bh, 16.0 * s, theme::with_a(theme::AMBER, 0.22), 1.0 * s);
            draw_spinner(rt, icon_cx, cy, 6.5 * s, 1.8 * s, spin, theme::AMBER_DISABLED_TEXT, theme::with_a(theme::AMBER_DISABLED_TEXT, 0.22), stroke);
            draw::draw_text(rt, dwrite, label, start_x + slot + gap, y, tw + 2.0 * s, bh, font, theme::AMBER_DISABLED_TEXT, draw::ALIGN_LEFT, true);
        }
    }
    // 识别模式预设：与识别区域编辑器底部的预设胶囊同款样式，当前配置恰好
    // 等于某个预设时高亮；不可编辑（运行中/导入中/编辑器打开）时整体变暗。
    {
        let presets_enabled = matches!(status, BackendStatus::Idle | BackendStatus::Error(_))
            && !exiting
            && !ctx.editor_open
            && ctx.resource_import.is_none();
        let active_preset = ctx.config.recognition_preset();
        for preset in [config::RecognitionPreset::Music, config::RecognitionPreset::Game] {
            let (x, y, bw, bh) = phys(preset_rect(preset), s);
            let active = active_preset == Some(preset);
            let hov = presets_enabled && hover(preset_hit_id(preset));
            let dim = if presets_enabled { 1.0 } else { 0.42 };
            let tint = if active { theme::AMBER } else { theme::TEXT1 };
            let bg_a = if active { 0.17 } else if hov { 0.12 } else { 0.04 };
            let bd_a = if active { 0.48 } else if hov { 0.22 } else { 0.12 };
            let ink = if active { theme::AMBER_TEXT } else { theme::TEXT1 };
            let font = if active { draw::bold(13.0 * s) } else { draw::reg(13.0 * s) };
            draw::fill_rr(rt, x, y, bw, bh, 16.0 * s, theme::with_a(tint, bg_a * dim));
            draw::stroke_rr(rt, x, y, bw, bh, 16.0 * s, theme::with_a(tint, bd_a * dim), 1.0 * s);
            draw::draw_text(rt, dwrite, preset.label(), x, y, bw, bh, font, theme::with_a(ink, dim), draw::ALIGN_CENTER, true);
        }
    }
    {
        let (x, y, bw, bh) = phys(theme::BTN_SETTINGS, s);
        let enabled = settings_enabled;
        let hov = enabled && hover("main.settings");
        let dim = if enabled { 1.0 } else { 0.42 };
        let bg = if hov { theme::mix(theme::BTN, theme::WHITE, 0.06) } else { theme::BTN };
        let bd = if hov { theme::white(0.16) } else { theme::white(0.10) };
        let tc = if hov { theme::TEXT1 } else { COL_SETTINGS_TEXT };
        draw::fill_rr(rt, x, y, bw, bh, 16.0 * s, theme::with_a(bg, dim));
        draw::stroke_rr(rt, x, y, bw, bh, 16.0 * s, theme::with_a(bd, bd.a * dim), 1.0 * s);
        let font = draw::bold(14.0 * s);
        let tw = draw::measure(dwrite, "设置", font);
        let slot = 16.0 * s;
        let gap = 9.0 * s;
        let start_x = x + (bw - (slot + gap + tw)) / 2.0;
        let cy = y + bh / 2.0;
        let kb = if enabled { bg } else { theme::mix(theme::BG_TOP, theme::BTN, 0.42) };
        let tc_dim = theme::with_a(tc, dim);
        icon_sliders(rt, start_x, cy - 8.0 * s, 16.0 * s, tc_dim, kb, stroke);
        draw::draw_text(rt, dwrite, "设置", start_x + slot + gap, y, tw + 2.0 * s, bh, font, tc_dim, draw::ALIGN_LEFT, true);
    }
    {
        let (x, y, bw, bh) = phys(theme::BTN_EXIT, s);
        let enabled = exit_enabled;
        let hov = enabled && hover("main.exit");
        let dim = if enabled { 1.0 } else { 0.42 };
        let bg = if hov { theme::rgba(0xFF, 0x7A, 0x7A, 0.10) } else { theme::white(0.015) };
        let bd = if hov { theme::rgba(0xFF, 0x7A, 0x7A, 0.32) } else { theme::white(0.055) };
        let tc = if hov { COL_EXIT_HOVER } else { COL_EXIT_TEXT };
        let ic = if hov { COL_EXIT_HOVER } else { theme::TEXT2 };
        draw::fill_rr(rt, x, y, bw, bh, 16.0 * s, theme::with_a(bg, bg.a * dim));
        draw::stroke_rr(rt, x, y, bw, bh, 16.0 * s, theme::with_a(bd, bd.a * dim), 1.0 * s);
        let font = draw::reg(14.0 * s);
        let tw = draw::measure(dwrite, "退出", font);
        let slot = 15.0 * s;
        let gap = 9.0 * s;
        let start_x = x + (bw - (slot + gap + tw)) / 2.0;
        let cy = y + bh / 2.0;
        icon_power(rt, start_x + slot / 2.0, cy, slot, theme::with_a(ic, dim), 1.7 * s, stroke);
        draw::draw_text(rt, dwrite, "退出", start_x + slot + gap, y, tw + 2.0 * s, bh, font, theme::with_a(tc, dim), draw::ALIGN_LEFT, true);
    }
    // 0.6.0: hide the main window to the notification area. Same neutral
    // ghost skin as the exit button (without the red hover), enabled on the
    // same terms (only exiting disables it).
    {
        let (x, y, bw, bh) = phys(theme::BTN_TRAY, s);
        let enabled = exit_enabled;
        let hov = enabled && (hover("main.tray") || hover("main.hide_tray"));
        let dim = if enabled { 1.0 } else { 0.42 };
        let bg = if hov { theme::white(0.065) } else { theme::white(0.015) };
        let bd = if hov { theme::white(0.16) } else { theme::white(0.055) };
        let tc = if hov { theme::TEXT1 } else { COL_EXIT_TEXT };
        let ic = if hov { theme::TEXT1 } else { theme::TEXT2 };
        draw::fill_rr(rt, x, y, bw, bh, 16.0 * s, theme::with_a(bg, bg.a * dim));
        draw::stroke_rr(rt, x, y, bw, bh, 16.0 * s, theme::with_a(bd, bd.a * dim), 1.0 * s);
        let font = draw::reg(14.0 * s);
        let tw = draw::measure(dwrite, "隐藏到托盘", font);
        let slot = 16.0 * s;
        let gap = 8.0 * s;
        let start_x = x + (bw - (slot + gap + tw)) / 2.0;
        let cy = y + bh / 2.0;
        icon_tray(rt, start_x + slot / 2.0, cy, slot, theme::with_a(ic, dim), 1.55 * s, stroke);
        draw::draw_text(rt, dwrite, "隐藏到托盘", start_x + slot + gap, y, tw + 2.0 * s, bh, font, theme::with_a(tc, dim), draw::ALIGN_LEFT, true);
    }

    // ---- status cards ------------------------------------------------------
    for rect in [theme::CARD_RESOURCES, theme::CARD_RUNTIME, theme::CARD_HOTKEYS] {
        let (x, y, cw, ch) = phys(rect, s);
        draw::fill_rr(rt, x, y, cw, ch, 20.0 * s, theme::CARD);
        draw::stroke_rr(rt, x, y, cw, ch, 20.0 * s, theme::white(0.08), 1.0 * s);
    }

    // Card 1 — recognition resources
    {
        draw::draw_text(rt, dwrite, "识别资源", 58.0 * s, 407.0 * s, 180.0 * s, 22.0 * s, draw::reg(12.0 * s), theme::CARD_HEAD, draw::ALIGN_LEFT, true);
        let total = snap.resources_total;
        let loaded = snap.resources_loaded.min(if total > 0 { total } else { snap.resources_loaded });
        let all_ready = total > 0 && loaded >= total;
        let importing = ctx.resource_import.is_some();
        // While a run is warming up, the core reports the resource count a
        // moment after the backend URL is up. That is "loading", not a
        // missing-resource problem (which only matters at rest).
        let warming_up = starting || running || stopping;
        // 0.5.0: the worker only loads the categories enabled in
        // `Config.enabled_kinds`, so it may truthfully report 2/2 loaded.
        // "全部就绪" therefore only describes the all-category setup; a subset
        // reads "已启用 N 类" instead of sounding like resources are missing.
        let enabled_kinds = ctx.config.enabled_region_keys().len();
        let (label, dotcolor, textcolor) = if importing {
            ("正在导入…".to_string(), theme::AMBER, theme::AMBER)
        } else if let Some(preset) = ctx.config.recognition_preset().filter(|_| all_ready) {
            (preset.label().to_string(), theme::SUCCESS, theme::SUCCESS_SOFT_TEXT)
        } else if all_ready && enabled_kinds > 0 && enabled_kinds < 4 {
            (format!("已启用 {} 类", enabled_kinds), theme::SUCCESS, theme::SUCCESS_SOFT_TEXT)
        } else if all_ready {
            ("全部就绪".to_string(), theme::SUCCESS, theme::SUCCESS_SOFT_TEXT)
        } else if warming_up {
            ("加载中".to_string(), theme::WAITING_DOT, theme::TEXT3)
        } else if total == 0 {
            ("未配置资源".to_string(), theme::AMBER, theme::AMBER)
        } else {
            ("资源不完整".to_string(), theme::AMBER, theme::AMBER)
        };
        let f = draw::reg(11.0 * s);
        let tw = draw::measure(dwrite, &label, f);
        draw::draw_text(rt, dwrite, &label, 342.0 * s - tw - 2.0 * s, 407.0 * s, tw + 2.0 * s, 22.0 * s, f, textcolor, draw::ALIGN_RIGHT, true);
        draw::fill_circle(rt, 342.0 * s - tw - 9.0 * s, 418.0 * s, 2.6 * s, dotcolor);

        let num = format!("{} / {}", loaded, total);
        let nf = draw::bold(27.0 * s);
        let nw = draw::measure(dwrite, &num, nf);
        draw::draw_text(rt, dwrite, &num, 58.0 * s, 430.0 * s, nw + 4.0 * s, 40.0 * s, nf, theme::TEXT1, draw::ALIGN_LEFT, true);
        draw::draw_text(rt, dwrite, "类资源可用", 58.0 * s + nw + 9.0 * s, 442.0 * s, 140.0 * s, 22.0 * s, draw::reg(11.5 * s), theme::TEXT3, draw::ALIGN_LEFT, true);

        // Category chips: clickable toggles for Config.enabled_kinds. A
        // selected chip gets a soft accent tint + dot; an unselected one is
        // dim. They share the resource buttons' gating, so they are disabled
        // while Starting/Running/Stopping, exiting, editor open or importing.
        let buttons_enabled = matches!(status, BackendStatus::Idle | BackendStatus::Error(_))
            && !exiting
            && !ctx.editor_open
            && !importing;
        for key in config::RegionKey::ALL {
            let i = key.index();
            let (rx, ry, rw, rh) = phys(theme::KIND_CHIPS[i], s);
            let selected = ctx.config.is_region_enabled(key);
            let accent = theme::RESOURCE_DOTS[i];
            let hov = buttons_enabled && hover(&kind_hit_id(key));
            if selected {
                let a = if !buttons_enabled {
                    0.05
                } else if hov {
                    0.20
                } else {
                    0.10
                };
                let bd = if !buttons_enabled {
                    0.18
                } else if hov {
                    0.62
                } else {
                    0.32
                };
                draw::fill_rr(rt, rx, ry, rw, rh, 12.0 * s, theme::with_a(accent, a));
                draw::stroke_rr(rt, rx, ry, rw, rh, 12.0 * s, theme::with_a(accent, bd), 1.0 * s);
            } else {
                let (bg, bd) = if hov {
                    (theme::white(0.075), theme::white(0.22))
                } else {
                    (theme::white(0.022), theme::white(0.055))
                };
                draw::fill_rr(rt, rx, ry, rw, rh, 12.0 * s, bg);
                draw::stroke_rr(rt, rx, ry, rw, rh, 12.0 * s, bd, 1.0 * s);
            }
            let dot = if selected { accent } else { COL_RESOURCE_DIM };
            draw::fill_circle(rt, rx + 11.5 * s, ry + rh / 2.0, 3.0 * s, dot);
            let tc = if selected {
                if hov && buttons_enabled { theme::WHITE } else { COL_OPTION_TEXT }
            } else if hov {
                COL_OPTION_TEXT
            } else {
                COL_RESOURCE_DIM
            };
            draw::draw_text(rt, dwrite, kind_label(key), rx + 19.0 * s, ry, 42.0 * s, rh, draw::reg(11.0 * s), tc, draw::ALIGN_LEFT, true);
        }

        let configured = ctx.config.resource_dir.trim().to_string();
        let app_dir = ctx.app_dir.clone();
        let dir_line = match resources::resolve_resource_root(&app_dir, &configured) {
            Some(root) => {
                if resources::config_value_for_root(&app_dir, &root) == "data" {
                    "目录：data（应用根目录下，默认）".to_string()
                } else {
                    format!("目录：{}", root.display())
                }
            }
            None => {
                if configured.is_empty() {
                    "目录：data（默认；尚未找到识别资源）".to_string()
                } else {
                    format!("目录：{configured}（未找到识别资源）")
                }
            }
        };
        let df = draw::reg(9.5 * s);
        let dir_shown = draw::truncate(dwrite, &dir_line, df, 282.0 * s);
        draw::draw_text(rt, dwrite, &dir_shown, 58.0 * s, 499.0 * s, 286.0 * s, 17.0 * s, df, theme::TEXT3, draw::ALIGN_LEFT, true);

        let resource_buttons: [(&str, (f32, f32, f32, f32), &str); 2] = [
            ("main.resources.choose", theme::RESOURCES_CHOOSE, "选择目录"),
            ("main.resources.import", theme::RESOURCES_IMPORT, if importing { "导入中…" } else { "导入资源" }),
        ];
        for (id, rect, text) in resource_buttons {
            let (bx, by, bw, bh) = phys(rect, s);
            let hov = buttons_enabled && hover(id);
            let bg = if hov { theme::rgba(0xFF, 0xC1, 0x5A, 0.16) } else { theme::white(0.045) };
            let bd = if hov { theme::rgba(0xFF, 0xC1, 0x5A, 0.55) } else { theme::white(0.10) };
            let tc = if !buttons_enabled {
                theme::TEXT4
            } else if hov {
                theme::AMBER_HOVER
            } else {
                theme::TEXT1
            };
            draw::fill_rr(rt, bx, by, bw, bh, 9.0 * s, bg);
            draw::stroke_rr(rt, bx, by, bw, bh, 9.0 * s, bd, 1.0 * s);
            draw::draw_text(rt, dwrite, text, bx, by, bw, bh, draw::reg(10.5 * s), tc, draw::ALIGN_CENTER, true);
        }
    }

    // Card 2 — runtime state
    {
        draw::draw_text(rt, dwrite, "运行状态", 400.0 * s, 410.0 * s, 180.0 * s, 22.0 * s, draw::reg(12.0 * s), theme::CARD_HEAD, draw::ALIGN_LEFT, true);
        draw::draw_text(rt, dwrite, "本机", 600.0 * s, 410.0 * s, 96.0 * s, 22.0 * s, draw::reg(10.5 * s), theme::CARD_MICRO, draw::ALIGN_RIGHT, true);

        let (title, worker_text): (&str, String) = match status {
            BackendStatus::Idle => ("等待开始", "worker 未启动".to_string()),
            BackendStatus::Starting => ("正在启动", "worker 启动中".to_string()),
            BackendStatus::Running => {
                let all_ready = snap.resources_total > 0
                    && snap.resources_loaded >= snap.resources_total;
                if all_ready {
                    ("识别进行中", "worker 已连接 · 本地识别".to_string())
                } else {
                    let detail = snap.worker_detail.trim();
                    let line = if detail.is_empty() {
                        "worker 已连接 · 正在加载资源".to_string()
                    } else {
                        format!("worker 已连接 · {detail}")
                    };
                    ("识别进行中", line)
                }
            }
            BackendStatus::Stopping => ("正在停止", "worker 正在退出".to_string()),
            BackendStatus::Error(_) => ("启动失败", "worker 未运行".to_string()),
        };
        let dot_c = if running {
            theme::SUCCESS
        } else if is_error {
            theme::DANGER
        } else {
            theme::WAITING_DOT
        };
        if running {
            draw::fill_circle(rt, 403.0 * s, 459.0 * s, 7.0 * s, theme::with_a(theme::SUCCESS, 0.10));
            draw::stroke_circle(rt, 403.0 * s, 459.0 * s, 5.6 * s, theme::with_a(theme::SUCCESS, 0.22), 1.0 * s, stroke);
        } else if is_error {
            draw::fill_circle(rt, 403.0 * s, 459.0 * s, 7.0 * s, theme::with_a(theme::DANGER, 0.10));
        }
        draw::fill_circle(rt, 403.0 * s, 459.0 * s, 3.6 * s, dot_c);
        draw::draw_text(rt, dwrite, title, 416.0 * s, 443.0 * s, 260.0 * s, 28.0 * s, draw::bold(18.0 * s), if is_error { theme::ERROR_TEXT } else { theme::TEXT1 }, draw::ALIGN_LEFT, true);
        draw::draw_text(rt, dwrite, &worker_text, 400.0 * s, 475.0 * s, 300.0 * s, 22.0 * s, draw::reg(11.5 * s), if running { theme::SUCCESS_SOFT_TEXT } else { theme::TEXT3 }, draw::ALIGN_LEFT, true);
        draw::fill_rect(rt, 400.0 * s, 501.0 * s, 296.0 * s, 1.0 * s, theme::white(0.065));

        draw::draw_text(rt, dwrite, "输出设备", 400.0 * s, 506.0 * s, 120.0 * s, 22.0 * s, draw::reg(11.5 * s), theme::TEXT3, draw::ALIGN_LEFT, true);
        let dev_short = if snap.selected_device.is_none() || snap.selected_device_name.trim().is_empty() {
            "系统默认输出".to_string()
        } else {
            snap.selected_device_name.clone()
        };
        let dev_short = draw::truncate(dwrite, &dev_short, draw::reg(12.0 * s), 190.0 * s);
        draw::draw_text(rt, dwrite, &dev_short, 506.0 * s, 506.0 * s, 190.0 * s, 22.0 * s, draw::reg(12.0 * s), COL_RUNTIME_VALUE, draw::ALIGN_RIGHT, true);

        draw::draw_text(rt, dwrite, "已发送", 400.0 * s, 528.0 * s, 120.0 * s, 22.0 * s, draw::reg(11.5 * s), theme::TEXT3, draw::ALIGN_LEFT, true);
        let packets = format!("{} packets", draw::thousands(snap.packets_sent));
        let pf = if running { draw::bold(12.0 * s) } else { draw::reg(12.0 * s) };
        draw::draw_text(rt, dwrite, &packets, 506.0 * s, 528.0 * s, 190.0 * s, 22.0 * s, pf, COL_PACKETS, draw::ALIGN_RIGHT, true);
    }

    // Card 3 — global hotkeys
    {
        draw::draw_text(rt, dwrite, "快捷键", 754.0 * s, 410.0 * s, 150.0 * s, 22.0 * s, draw::reg(12.0 * s), theme::CARD_HEAD, draw::ALIGN_LEFT, true);
        draw::draw_text(rt, dwrite, "全局", 882.0 * s, 410.0 * s, 100.0 * s, 22.0 * s, draw::reg(10.5 * s), theme::CARD_MICRO, draw::ALIGN_RIGHT, true);
        let rows: [([&str; 3], &str); 3] = [
            (["Ctrl", "Alt", "O"], "打开设置"),
            (["Ctrl", "Alt", "H"], "显示 / 隐藏字幕"),
            (["Ctrl", "Alt", "Q"], "退出 VeyraSub"),
        ];
        let centers = [455.0f32, 485.0, 515.0];
        let kf = draw::bold(10.5 * s);
        for (i, (keys, desc)) in rows.iter().enumerate() {
            let cy = centers[i] * s;
            let mut kx = 754.0 * s;
            for key in keys.iter() {
                let kw = draw::measure(dwrite, key, kf) + 12.0 * s;
                draw::fill_rr(rt, kx, cy - 11.0 * s, kw, 22.0 * s, 6.0 * s, theme::KEYCAP);
                draw::stroke_rr(rt, kx, cy - 11.0 * s, kw, 22.0 * s, 6.0 * s, theme::white(0.12), 1.0 * s);
                draw::draw_text(rt, dwrite, key, kx, cy - 11.0 * s, kw, 22.0 * s, kf, theme::KEYCAP_TEXT, draw::ALIGN_CENTER, true);
                kx += kw + 3.0 * s;
            }
            draw::draw_text(rt, dwrite, desc, kx + 7.0 * s, cy - 11.0 * s, 150.0 * s, 22.0 * s, draw::reg(12.0 * s), theme::HINT_TEXT, draw::ALIGN_LEFT, true);
        }
    }

    // ---- error bar ---------------------------------------------------------
    if let Some((title, msg)) = error_bar(ctx) {
        let (x, y, bw, bh) = phys(theme::ERROR_BAR, s);
        draw::fill_rr(rt, x, y, bw, bh, 14.0 * s, theme::rgba(0xFF, 0x7A, 0x7A, 0.09));
        draw::stroke_rr(rt, x, y, bw, bh, 14.0 * s, theme::rgba(0xFF, 0x7A, 0x7A, 0.30), 1.0 * s);
        icon_alert(rt, 62.0 * s, 590.0 * s, 16.0 * s, COL_ALERT_ICON, 1.45 * s, stroke);
        let tf = draw::bold(12.5 * s);
        let tw = draw::measure(dwrite, &title, tf);
        draw::draw_text(rt, dwrite, &title, 78.0 * s, 576.0 * s, tw + 2.0 * s, 28.0 * s, tf, theme::DANGER_TEXT, draw::ALIGN_LEFT, true);
        let bx = 78.0 * s + tw + 8.0 * s;
        let avail = 990.0 * s - bx;
        if avail > 10.0 * s {
            let bf = draw::reg(12.5 * s);
            let body = draw::truncate(dwrite, &msg, bf, avail);
            draw::draw_text(rt, dwrite, &body, bx, 576.0 * s, avail, 28.0 * s, bf, theme::DANGER_SOFT_TEXT, draw::ALIGN_LEFT, true);
        }
    }

    // ---- footer ------------------------------------------------------------
    draw::fill_rect(rt, 36.0 * s, 628.0 * s, 968.0 * s, 1.0 * s, theme::white(0.065));
    icon_shield(rt, 44.0 * s, 649.5 * s, 16.0 * s, theme::FOOTER, 1.4 * s, stroke);
    draw::draw_text(rt, dwrite, "本地处理 · 不上传音频", 58.0 * s, 639.0 * s, 300.0 * s, 22.0 * s, draw::reg(11.5 * s), theme::FOOTER, draw::ALIGN_LEFT, true);
    draw::draw_text(rt, dwrite, &format!("版本 {}", theme::VERSION), 804.0 * s, 639.0 * s, 200.0 * s, 22.0 * s, draw::reg(11.5 * s), theme::FOOTER, draw::ALIGN_RIGHT, true);

    // ---- device dropdown overlay ------------------------------------------
    if ctx.drop_open && device_enabled {
        let g = dropdown_geom(ctx);
        draw_dropdown(rt, dwrite, stroke, ctx, &g, spin);
    }

    // keep the unused-variable checker honest about state booleans that are
    // only meaningful to readers of this layout
    let _ = (idle, exit_enabled, w, h);
}

fn draw_dropdown(
    rt: &ID2D1HwndRenderTarget,
    dwrite: &IDWriteFactory,
    stroke: &ID2D1StrokeStyle,
    ctx: &AppCtx,
    g: &DropdownGeom,
    spin: f32,
) {
    let s = ctx.scale;
    let snap = &ctx.snapshot;
    // soft two-layer shadow + popover body
    draw::fill_rr(rt, g.x - 1.0 * s, g.y + 8.0 * s, g.w + 2.0 * s, g.h + 2.0 * s, 18.0 * s, theme::black(0.18));
    draw::fill_rr(rt, g.x - 2.0 * s, g.y + 16.0 * s, g.w + 4.0 * s, g.h + 6.0 * s, 24.0 * s, theme::black(0.14));
    draw::fill_rr(rt, g.x, g.y, g.w, g.h, 14.0 * s, theme::POPOVER);
    draw::stroke_rr(rt, g.x, g.y, g.w, g.h, 14.0 * s, theme::white(0.14), 1.0 * s);

    let rf = draw::reg(13.0 * s);

    // row 0 — system default
    {
        let (ox, oy, ow, oh) = g.option0;
        let sel = is_default_selected(ctx);
        let hov = ctx.hover.as_deref() == Some("main.device.option.0");
        if sel {
            draw::fill_rr(rt, ox, oy, ow, oh, 10.0 * s, theme::with_a(theme::AMBER, 0.10));
        } else if hov {
            draw::fill_rr(rt, ox, oy, ow, oh, 10.0 * s, theme::white(0.06));
        }
        let tc = if sel { theme::AMBER_TEXT } else if hov { theme::TEXT1 } else { COL_OPTION_TEXT };
        let avail = ow - 24.0 * s - 30.0 * s;
        let txt = draw::truncate(dwrite, DEFAULT_DEVICE_LABEL, rf, avail);
        draw::draw_text(rt, dwrite, &txt, ox + 12.0 * s, oy, avail, oh, rf, tc, draw::ALIGN_LEFT, true);
        if sel {
            icon_check(rt, ox + ow - 20.0 * s, oy + oh / 2.0, 16.0 * s, theme::AMBER, 1.8 * s, stroke);
        }
    }
    draw::fill_rect(rt, g.x + 10.0 * s, g.sep_y, g.w - 20.0 * s, 1.0 * s, theme::white(0.08));

    if let Some((sx, sy, sw, sh)) = g.status {
        let cf = draw::reg(11.5 * s);
        if snap.devices_loading {
            draw_spinner(rt, sx + 22.0 * s, sy + sh / 2.0, 6.0 * s, 1.6 * s, spin, theme::AMBER, theme::with_a(theme::AMBER, 0.25), stroke);
            draw::draw_text(rt, dwrite, "正在查找播放设备…", sx + 40.0 * s, sy, sw - 48.0 * s, sh, draw::reg(12.0 * s), theme::TEXT3, draw::ALIGN_LEFT, true);
        } else {
            draw::draw_text(rt, dwrite, "未检测到其他播放设备", sx + 12.0 * s, sy, sw - 24.0 * s, sh, cf, theme::TEXT3, draw::ALIGN_LEFT, true);
        }
    }

    for row in &g.rows {
        let Some(dev) = snap.devices.get(row.dev_index) else { continue };
        let hid = format!("main.device.option.{}", row.abs_index);
        let hov = ctx.hover.as_deref() == Some(hid.as_str());
        let sel = match snap.selected_device.as_deref() {
            Some(v) if !v.is_empty() => v == dev.id.as_str(),
            _ => false,
        };
        if sel {
            draw::fill_rr(rt, row.x, row.y, row.w, row.h, 10.0 * s, theme::with_a(theme::AMBER, 0.10));
        } else if hov {
            draw::fill_rr(rt, row.x, row.y, row.w, row.h, 10.0 * s, theme::white(0.06));
        }
        let tc = if sel { theme::AMBER_TEXT } else if hov { theme::TEXT1 } else { COL_OPTION_TEXT };
        let avail = row.w - 24.0 * s - 30.0 * s;
        let txt = draw::truncate(dwrite, &dev.name, rf, avail);
        let tw = draw::measure(dwrite, &txt, rf);
        draw::draw_text(rt, dwrite, &txt, row.x + 12.0 * s, row.y, avail, row.h, rf, tc, draw::ALIGN_LEFT, true);
        if dev.is_default {
            let cf = draw::reg(10.5 * s);
            let cw = draw::measure(dwrite, "默认", cf) + 12.0 * s;
            let cx = row.x + 12.0 * s + tw + 8.0 * s;
            if cx + cw <= row.x + row.w - 34.0 * s {
                let cy = row.y + (row.h - 18.0 * s) / 2.0;
                draw::fill_rr(rt, cx, cy, cw, 18.0 * s, 9.0 * s, theme::white(0.06));
                draw::stroke_rr(rt, cx, cy, cw, 18.0 * s, 9.0 * s, theme::white(0.10), 1.0 * s);
                draw::draw_text(rt, dwrite, "默认", cx, cy, cw, 18.0 * s, cf, theme::CARD_MICRO, draw::ALIGN_CENTER, true);
            }
        }
        if sel {
            icon_check(rt, row.x + row.w - 20.0 * s, row.y + row.h / 2.0, 16.0 * s, theme::AMBER, 1.8 * s, stroke);
        }
    }

    if let (Some(track), Some(thumb)) = (g.track, g.thumb) {
        draw::fill_rr(rt, track.0, track.1, track.2, track.3, 1.5 * s, theme::white(0.06));
        draw::fill_rr(rt, thumb.0, thumb.1, thumb.2, thumb.3, 1.5 * s, theme::white(0.22));
    }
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

fn on_lbutton_down(hwnd: HWND, lparam: LPARAM) {
    let (x, y) = lparam_xy(lparam);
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
        if (y as f32) < theme::TITLEBAR_H * ctx.scale {
            return ClickAction::Drag;
        }
        ClickAction::Consumed
    });
    match action {
        ClickAction::Hit(id) => {
            if let Some(idx) = option_index(&id) {
                choose_device_option(hwnd, idx);
            } else {
                match id.as_str() {
                    "main.win_min" | "main.win.minimize" => unsafe {
                        let _ = ShowWindow(hwnd, SW_MINIMIZE);
                    },
                    "main.win_close" | "main.win.close" | "main.exit" => request_exit(hwnd),
                    "main.tray" | "main.hide_tray" => hide_to_tray(hwnd),
                    "main.start_stop" | "main.stop" => primary_click(hwnd),
                    "main.settings" => open_settings(hwnd),
                    "main.device" => toggle_dropdown(hwnd),
                    "main.resources.choose" => choose_resource_dir(hwnd),
                    "main.resources.import" => import_resource_dir(hwnd),
                    "main.device.refresh" => {
                        let b = with_ctx(|ctx| ctx.backend.clone());
                        b.refresh_devices();
                    }
                    _ => {
                        if let Some(key) = kind_from_hit(&id) {
                            toggle_kind(hwnd, key);
                        } else if let Some(preset) = preset_from_hit(&id) {
                            set_preset(hwnd, preset);
                        }
                    }
                }
            }
            let _ = with_ctx(sync_ui);
            invalidate(hwnd);
        }
        ClickAction::ToggleDevice => toggle_dropdown(hwnd),
        ClickAction::Drag => start_drag(hwnd, lparam),
        ClickAction::Consumed | ClickAction::None => {
            let _ = with_ctx(sync_ui);
            invalidate(hwnd);
        }
    }
}

fn start_drag(hwnd: HWND, lparam: LPARAM) {
    let (cx, cy) = lparam_xy(lparam);
    let mut pt = POINT { x: cx, y: cy };
    let ok = unsafe { ClientToScreen(hwnd, &mut pt).as_bool() };
    let lp = if ok { make_lparam(pt.x, pt.y) } else { lparam };
    with_ctx(|ctx| {
        ctx.hover = None;
    });
    unsafe {
        let _ = ReleaseCapture();
        SendMessageW(hwnd, WM_NCLBUTTONDOWN, Some(WPARAM(HTCAPTION as usize)), Some(lp));
    }
    let _ = with_ctx(sync_ui);
    invalidate(hwnd);
}

fn toggle_dropdown(hwnd: HWND) {
    with_ctx(|ctx| {
        if ctx.drop_open {
            ctx.drop_open = false;
            ctx.drop_scroll = 0;
            ctx.hover = None;
        } else if !ctx.exiting && matches!(ctx.snapshot.status, BackendStatus::Idle | BackendStatus::Error(_)) {
            ctx.drop_open = true;
            ctx.drop_scroll = 0;
        }
    });
    let _ = with_ctx(sync_ui);
    invalidate(hwnd);
}

fn choose_device_option(hwnd: HWND, idx: usize) {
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
    let _ = with_ctx(sync_ui);
    invalidate(hwnd);
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

fn same_resource_root(left: &Path, right: &Path) -> bool {
    fn norm(path: &Path) -> String {
        let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
        absolute
            .to_string_lossy()
            .trim_end_matches(['\\', '/'])
            .replace('/', "\\")
            .to_ascii_lowercase()
    }
    norm(left) == norm(right)
}

fn resources_editable(ctx: &AppCtx) -> bool {
    matches!(ctx.snapshot.status, BackendStatus::Idle | BackendStatus::Error(_))
        && !ctx.exiting
        && !ctx.editor_open
        && ctx.resource_import.is_none()
}

fn apply_resource_dir(hwnd: HWND, root: PathBuf) {
    let (path, mut cfg, app_dir) = with_ctx(|ctx| (ctx.config_path.clone(), ctx.config.clone(), ctx.app_dir.clone()));
    // 0.6.0: the default root (app_dir\data) is stored as the relative value
    // "data", so moving the whole app folder keeps resolving to its own data.
    // A user-chosen external directory is still stored as its absolute path.
    cfg.resource_dir = resources::config_value_for_root(&app_dir, &root);
    if let Err(err) = config::save(&path, &cfg) {
        with_ctx(|ctx| {
            ctx.local_error = Some(format!("保存资源目录失败：{err}"));
        });
        let _ = with_ctx(sync_ui);
        invalidate(hwnd);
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
    let _ = with_ctx(sync_ui);
    invalidate(hwnd);
}

/// Flip one recognition category in `Config.enabled_kinds` and persist it.
///
/// Takes effect at the next Start: the worker is never restarted from here
/// (and the chips are only clickable while Idle/Error anyway). The last
/// enabled category cannot be switched off — the toggle is then a no-op.
fn toggle_kind(hwnd: HWND, key: config::RegionKey) {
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
    let _ = with_ctx(sync_ui);
    invalidate(hwnd);
}

/// 主窗口直接切换识别模式预设（音乐模式 / 游戏模式）：只改 enabled_kinds
/// 并保存，和设置里选同一个预设等价；运行中不可编辑（与类别芯片同一门控）。
fn set_preset(hwnd: HWND, preset: config::RecognitionPreset) {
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
    let _ = with_ctx(sync_ui);
    invalidate(hwnd);
}

fn choose_resource_dir(hwnd: HWND) {
    if !with_ctx(|ctx| resources_editable(ctx)) {
        return;
    }
    let Some(dir) = folder_picker::pick_folder(hwnd, "选择识别资源目录（GameSub，包含 .distribution\\resources.json）") else {
        return;
    };
    match resources::inspect_dir(&dir) {
        Ok(info) => apply_resource_dir(hwnd, info.root),
        Err(err) => {
            with_ctx(|ctx| {
                ctx.local_error = Some(format!("识别资源目录不可用：{err}"));
            });
            let _ = with_ctx(sync_ui);
            invalidate(hwnd);
        }
    }
}

fn confirm_import_overwrite(hwnd: HWND, dest: &Path) -> bool {
    let message = wide(&format!(
        "软件数据目录中已经有识别资源：\n{}\n\n继续导入会用所选目录中的同名文件覆盖它们，是否继续？",
        dest.display()
    ));
    let title = wide("导入识别资源");
    unsafe {
        MessageBoxW(
            Some(hwnd),
            PCWSTR(message.as_ptr()),
            PCWSTR(title.as_ptr()),
            MB_YESNO | MB_ICONQUESTION,
        ) == IDYES
    }
}

fn import_resource_dir(hwnd: HWND) {
    if !with_ctx(|ctx| resources_editable(ctx)) {
        return;
    }
    let Some(dir) = folder_picker::pick_folder(hwnd, "选择要导入的识别资源目录（GameSub 或包含 resources.json 的位置）") else {
        return;
    };
    let info = match resources::inspect_dir(&dir) {
        Ok(info) => info,
        Err(err) => {
            with_ctx(|ctx| {
                ctx.local_error = Some(format!("识别资源目录不可用：{err}"));
            });
            let _ = with_ctx(sync_ui);
            invalidate(hwnd);
            return;
        }
    };
    let app_dir = with_ctx(|ctx| ctx.app_dir.clone());
    let dest = resources::default_resource_root(&app_dir);
    if same_resource_root(&info.root, &dest) {
        apply_resource_dir(hwnd, info.root);
        return;
    }
    if resources::find_manifest(&dest).is_some() && !confirm_import_overwrite(hwnd, &dest) {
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
    let _ = with_ctx(sync_ui);
    invalidate(hwnd);
}

fn poll_resource_import(hwnd: HWND) {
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
            Ok(info) => apply_resource_dir(hwnd, info.root),
            Err(err) => {
                with_ctx(|ctx| {
                    ctx.local_error = Some(format!("导入识别资源失败：{err}"));
                });
                let _ = with_ctx(sync_ui);
                invalidate(hwnd);
            }
        }
    }
}

fn primary_click(hwnd: HWND) {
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
    let _ = with_ctx(sync_ui);
    invalidate(hwnd);
}

/// 0.6.0: hide the main window to the notification area. This is the only
/// click that hides instead of exiting: the backend, the core and the caption
/// overlay keep running, the timer keeps polling, and the tray icon stays.
/// If the editor is open its unsaved draft is closed first (nothing is saved).
fn hide_to_tray(hwnd: HWND) {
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
    unsafe {
        let _ = ShowWindow(hwnd, SW_HIDE);
    }
    let _ = with_ctx(sync_ui);
    invalidate(hwnd);
}

/// 0.6.0: bring the main window back from the tray (or from minimized) and
/// make it the foreground window. Shared by the tray click handler, the
/// "显示主窗口" menu item and the second-instance path in `gui::mod`.
pub(crate) fn show_main_window(hwnd: HWND) {
    unsafe {
        // SW_SHOWNORMAL reveals a window hidden with SW_HIDE and restores a
        // minimized one to its normal size/position.
        let _ = ShowWindow(hwnd, SW_SHOWNORMAL);
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        let _ = SetForegroundWindow(hwnd);
    }
    let _ = with_ctx(sync_ui);
    invalidate(hwnd);
}

pub(crate) fn request_exit(hwnd: HWND) {
    let already = with_ctx(|ctx| ctx.exiting);
    if already {
        return;
    }
    editor::close();
    let status = with_ctx(|ctx| {
        ctx.exiting = true;
        ctx.exit_started = Some(Instant::now());
        ctx.exit_posted = false;
        ctx.drop_open = false;
        ctx.drop_scroll = 0;
        ctx.hover = None;
        ctx.editor_open = false;
        ctx.snapshot.status.clone()
    });
    match status {
        BackendStatus::Idle | BackendStatus::Error(_) => {
            // Nothing is running. The timer finishes the exit after a short
            // grace period: the mouse-up of the click that triggered this is
            // posted a few milliseconds later and must still reach a live
            // window (automation and fast users both rely on that).
        }
        // Starting / Running / Stopping: stop the core first; the timer posts
        // the destroy request as soon as the manager reports Idle (or Error).
        BackendStatus::Starting | BackendStatus::Running | BackendStatus::Stopping => {
            let backend = with_ctx(|ctx| ctx.backend.clone());
            backend.stop();
        }
    }
    let _ = with_ctx(sync_ui);
    invalidate(hwnd);
}

fn open_settings(hwnd: HWND) {
    let allowed = with_ctx(|ctx| {
        !ctx.exiting && !matches!(ctx.snapshot.status, BackendStatus::Starting | BackendStatus::Stopping)
    });
    if !allowed {
        return;
    }
    if editor::is_open() {
        editor::focus();
        return;
    }
    let cfg = with_ctx(|ctx| ctx.config.clone());
    let rect = work_area(hwnd);
    // 0.5.0: while a run is starting/running/stopping the category selection
    // is locked inside the editor (region geometry and linger stay editable);
    // at rest the editor can toggle the same four categories as the chips.
    let categories_locked = with_ctx(|ctx| {
        matches!(
            ctx.snapshot.status,
            BackendStatus::Starting | BackendStatus::Running | BackendStatus::Stopping
        )
    });
    match editor::open(hwnd, cfg, rect, system_scale(), categories_locked) {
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
    let _ = with_ctx(sync_ui);
    invalidate(hwnd);
}

fn handle_editor_outcome(hwnd: HWND, outcome: EditorOutcome) {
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
                let _ = editor::open(hwnd, cfg, work_area(hwnd), system_scale(), categories_locked);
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
    unsafe {
        let _ = SetForegroundWindow(hwnd);
    }
    let _ = with_ctx(sync_ui);
    invalidate(hwnd);
}

fn on_timer(hwnd: HWND) {
    poll_resource_import(hwnd);
    let (snap, editor_open, outcome) = {
        let backend = with_ctx(|ctx| ctx.backend.clone());
        (backend.snapshot(), editor::is_open(), editor::take_outcome())
    };
    if let Some(outcome) = outcome {
        handle_editor_outcome(hwnd, outcome);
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
                // The editor closed itself (e.g. Esc handled in its window
                // procedure): return the foreground to the main window.
                need_focus = true;
            }
        }
        animating = matches!(ctx.snapshot.status, BackendStatus::Starting | BackendStatus::Stopping)
            || ctx.snapshot.devices_loading;
        if ctx.exiting && !ctx.exit_posted {
            let elapsed = ctx.exit_started.map(|t| t.elapsed()).unwrap_or(Duration::ZERO);
            let timed_out = elapsed >= Duration::from_secs(12);
            // Give the matching button-up message time to arrive before the
            // window is destroyed; a core that is still stopping usually takes
            // longer than this anyway, so the extra wait is not noticeable.
            let settled = matches!(ctx.snapshot.status, BackendStatus::Idle | BackendStatus::Error(_))
                && elapsed >= Duration::from_millis(180);
            if settled || timed_out {
                post_destroy = true;
            }
        }
    });
    if post_destroy {
        // Post (never send): DestroyWindow runs later, outside this borrow.
        let posted = unsafe { PostMessageW(Some(hwnd), WM_APP_DESTROY, WPARAM(0), LPARAM(0)) }.is_ok();
        with_ctx(|ctx| ctx.exit_posted = posted);
        return;
    }
    if need_focus {
        unsafe {
            let _ = SetForegroundWindow(hwnd);
        }
    }
    // 0.6.0: retry installing the tray icon while it is missing (shell not
    // ready at launch). At most once every 2 s.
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
        let ok = tray::install(hwnd);
        with_ctx(|ctx| ctx.tray_installed = ok);
    }
    let config_changed = poll_external_config();
    let changed = with_ctx(sync_ui);
    if changed || animating || config_changed {
        invalidate(hwnd);
    }
}

/// Pick up `config.json` edits made outside this window (the settings page
/// saves the same file). Polled from the UI timer at ~2.5 Hz: only metadata is
/// read until the file changes; a changed file is loaded and sanitized once.
/// Skipped while the editor owns the draft, during an import and while exiting.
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
    // A foreign write that does not parse (or breaks a validation rule) is
    // ignored until the next change instead of replacing the working config
    // with defaults.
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
        // A resource directory changed elsewhere must also refresh the
        // backend's manifest totals, exactly like picking one here does.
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

// ---------------------------------------------------------------------------
// Vector icons (Direct2D geometry, physical pixels)
// ---------------------------------------------------------------------------

fn draw_spinner(
    rt: &ID2D1HwndRenderTarget,
    cx: f32,
    cy: f32,
    r: f32,
    thick: f32,
    t: f32,
    color: D2D1_COLOR_F,
    base: D2D1_COLOR_F,
    stroke: &ID2D1StrokeStyle,
) {
    draw::stroke_circle(rt, cx, cy, r, base, thick, stroke);
    let pts = draw::arc_points(cx, cy, r, r, -90.0 + t * 360.0, 250.0, 18);
    draw::polyline(rt, &pts, color, thick, stroke);
}

fn icon_minimize(rt: &ID2D1HwndRenderTarget, cx: f32, cy: f32, half: f32, color: D2D1_COLOR_F, thick: f32, stroke: &ID2D1StrokeStyle) {
    draw::line(rt, cx - half, cy, cx + half, cy, color, thick, stroke);
}

fn icon_close(rt: &ID2D1HwndRenderTarget, cx: f32, cy: f32, half: f32, color: D2D1_COLOR_F, thick: f32, stroke: &ID2D1StrokeStyle) {
    draw::line(rt, cx - half, cy - half, cx + half, cy + half, color, thick, stroke);
    draw::line(rt, cx - half, cy + half, cx + half, cy - half, color, thick, stroke);
}

fn icon_play(rt: &ID2D1HwndRenderTarget, d2d: &ID2D1Factory, cx: f32, cy: f32, size: f32, color: D2D1_COLOR_F) {
    let w = size * 0.80;
    let h = size * 0.92;
    let x0 = cx - w * 0.44;
    draw::fill_triangle(rt, d2d, (x0, cy - h * 0.5), (x0 + w, cy + 0.01 * size), (x0, cy + h * 0.5), color);
}

fn icon_stop(rt: &ID2D1HwndRenderTarget, cx: f32, cy: f32, size: f32, color: D2D1_COLOR_F) {
    let side = size * 0.613;
    draw::fill_rr(rt, cx - side / 2.0, cy - side / 2.0, side, side, size * 0.147, color);
}

fn icon_chevron(rt: &ID2D1HwndRenderTarget, cx: f32, cy: f32, width: f32, color: D2D1_COLOR_F, thick: f32, stroke: &ID2D1StrokeStyle, up: bool) {
    let half = width * 0.42;
    let hh = width * 0.27;
    let pts = if up {
        [(cx - half, cy + hh), (cx, cy - hh), (cx + half, cy + hh)]
    } else {
        [(cx - half, cy - hh), (cx, cy + hh), (cx + half, cy - hh)]
    };
    draw::polyline(rt, &pts, color, thick, stroke);
}

fn icon_check(rt: &ID2D1HwndRenderTarget, cx: f32, cy: f32, size: f32, color: D2D1_COLOR_F, thick: f32, stroke: &ID2D1StrokeStyle) {
    let k = size / 16.0;
    let pts = [
        (cx - 4.4 * k, cy + 0.2 * k),
        (cx - 1.3 * k, cy + 3.3 * k),
        (cx + 4.6 * k, cy - 3.6 * k),
    ];
    draw::polyline(rt, &pts, color, thick, stroke);
}

fn icon_refresh(rt: &ID2D1HwndRenderTarget, cx: f32, cy: f32, r: f32, color: D2D1_COLOR_F, thick: f32, stroke: &ID2D1StrokeStyle) {
    let start = -50.0f32;
    let sweep = 282.0f32;
    let pts = draw::arc_points(cx, cy, r, r, start, sweep, 22);
    draw::polyline(rt, &pts, color, thick, stroke);
    let end = (start + sweep).to_radians();
    let tip = (cx + r * end.cos(), cy + r * end.sin());
    let back = end - std::f32::consts::FRAC_PI_2;
    for d in [-0.62f32, 0.62] {
        let a = back + d;
        draw::line(rt, tip.0, tip.1, tip.0 + r * 0.55 * a.cos(), tip.1 + r * 0.55 * a.sin(), color, thick, stroke);
    }
}

fn icon_power(rt: &ID2D1HwndRenderTarget, cx: f32, cy: f32, size: f32, color: D2D1_COLOR_F, thick: f32, stroke: &ID2D1StrokeStyle) {
    let r = size * 0.36;
    let pts = draw::arc_points(cx, cy, r, r, -52.0, 284.0, 24);
    draw::polyline(rt, &pts, color, thick, stroke);
    draw::line(rt, cx, cy - r * 1.32, cx, cy - r * 0.12, color, thick, stroke);
}

/// Down-arrow into an open tray (hide-to-tray). Drawn on the same 16-unit
/// grid as the other action-row glyphs.
fn icon_tray(rt: &ID2D1HwndRenderTarget, cx: f32, cy: f32, size: f32, color: D2D1_COLOR_F, thick: f32, stroke: &ID2D1StrokeStyle) {
    let k = size / 16.0;
    draw::line(rt, cx, cy - 6.6 * k, cx, cy - 0.2 * k, color, thick, stroke);
    let head = [(cx - 3.2 * k, cy - 3.0 * k), (cx, cy + 0.4 * k), (cx + 3.2 * k, cy - 3.0 * k)];
    draw::polyline(rt, &head, color, thick, stroke);
    let tray = [
        (cx - 6.6 * k, cy + 2.4 * k),
        (cx - 6.6 * k, cy + 6.4 * k),
        (cx + 6.6 * k, cy + 6.4 * k),
        (cx + 6.6 * k, cy + 2.4 * k),
    ];
    draw::polyline(rt, &tray, color, thick, stroke);
}

fn icon_sliders(rt: &ID2D1HwndRenderTarget, x: f32, y: f32, size: f32, color: D2D1_COLOR_F, bg: D2D1_COLOR_F, stroke: &ID2D1StrokeStyle) {
    let k = size / 16.0;
    for yy in [4.0f32, 8.0, 12.0] {
        draw::line(rt, x + 1.0 * k, y + yy * k, x + 15.0 * k, y + yy * k, color, 1.4 * k, stroke);
    }
    for (kx, ky) in [(9.8f32, 4.0f32), (5.0, 8.0), (10.5, 12.0)] {
        let px = x + kx * k;
        let py = y + ky * k;
        let rr = 2.1 * k;
        draw::fill_circle(rt, px, py, rr, bg);
        draw::stroke_circle(rt, px, py, rr, color, 1.35 * k, stroke);
    }
}

fn icon_waveform(rt: &ID2D1HwndRenderTarget, cx: f32, cy: f32, size: f32, color: D2D1_COLOR_F, stroke: &ID2D1StrokeStyle) {
    let offs = [-0.34f32, -0.17, 0.0, 0.17, 0.34];
    let hs = [0.36f32, 0.66, 0.94, 0.58, 0.28];
    let thick = (size * 0.105).max(1.2);
    for i in 0..5 {
        let x = cx + offs[i] * size;
        let hh = hs[i] * size;
        draw::line(rt, x, cy - hh / 2.0, x, cy + hh / 2.0, color, thick, stroke);
    }
}

fn icon_alert(rt: &ID2D1HwndRenderTarget, cx: f32, cy: f32, size: f32, color: D2D1_COLOR_F, thick: f32, stroke: &ID2D1StrokeStyle) {
    let hw = size * 0.44;
    let hh = size * 0.40;
    let pts = [
        (cx, cy - hh),
        (cx + hw, cy + hh * 0.82),
        (cx - hw, cy + hh * 0.82),
        (cx, cy - hh),
    ];
    draw::polyline(rt, &pts, color, thick, stroke);
    draw::line(rt, cx, cy - hh * 0.24, cx, cy + hh * 0.28, color, thick, stroke);
    draw::fill_circle(rt, cx, cy + hh * 0.58, thick * 0.62, color);
}

fn icon_shield(rt: &ID2D1HwndRenderTarget, cx: f32, cy: f32, size: f32, color: D2D1_COLOR_F, thick: f32, stroke: &ID2D1StrokeStyle) {
    let k = size / 16.0;
    let pts = [
        (cx - 5.9 * k, cy - 5.6 * k),
        (cx, cy - 7.2 * k),
        (cx + 5.9 * k, cy - 5.6 * k),
        (cx + 5.9 * k, cy + 0.6 * k),
        (cx + 3.4 * k, cy + 4.4 * k),
        (cx, cy + 6.9 * k),
        (cx - 3.4 * k, cy + 4.4 * k),
        (cx - 5.9 * k, cy + 0.6 * k),
        (cx - 5.9 * k, cy - 5.6 * k),
    ];
    draw::polyline(rt, &pts, color, thick, stroke);
    let ck = [
        (cx - 2.6 * k, cy + 0.1 * k),
        (cx - 0.6 * k, cy + 2.2 * k),
        (cx + 3.0 * k, cy - 2.1 * k),
    ];
    draw::polyline(rt, &ck, color, thick, stroke);
}

// ---------------------------------------------------------------------------
// Tests (pure geometry helpers; the window path is covered by gui_harness.py)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lparam_xy_handles_negative_coordinates() {
        assert_eq!(lparam_xy(make_lparam(100, 200)), (100, 200));
        assert_eq!(lparam_xy(make_lparam(-5, -9)), (-5, -9));
    }

    #[test]
    fn option_ids_parse() {
        assert_eq!(option_index("main.device.option.0"), Some(0));
        assert_eq!(option_index("main.device.option.12"), Some(12));
        assert_eq!(option_index("main.device.option."), None);
        assert_eq!(option_index("main.device.option.x"), None);
        assert_eq!(option_index("main.device"), None);
    }

    #[test]
    fn dropdown_geometry_is_bounded() {
        for n in [0usize, 1, 5, 6, 7, 20, 60] {
            let s = 1.0f32;
            let g = compute_dropdown(s, n, 0);
            assert!((g.x - 620.0).abs() < 0.01);
            assert!((g.y - 287.0).abs() < 0.01);
            assert!(g.h <= theme::DEVICE_DROPDOWN_MAX_H + 0.01);
            assert!(g.option0.0 >= g.x && g.option0.0 + g.option0.2 <= g.x + g.w + 0.01);
            if n == 0 {
                assert!(g.rows.is_empty());
                assert!(g.status.is_some());
            } else {
                assert!(g.status.is_none());
                assert_eq!(g.rows.len(), n.min(theme::DEVICE_VISIBLE_ROWS));
                // every row stays inside the popover and they do not overlap
                let mut last_bottom = 0.0f32;
                for r in &g.rows {
                    assert!(r.y >= g.y);
                    assert!(r.y + r.h <= g.y + g.h + 0.01);
                    assert!(r.y >= last_bottom);
                    last_bottom = r.y + r.h;
                }
            }
            if n > theme::DEVICE_VISIBLE_ROWS {
                assert!(g.thumb.is_some());
            }
        }
        // Scrolling clamps to the last page and keeps absolute indices stable.
        let g = compute_dropdown(1.0, 20, 999);
        assert_eq!(g.rows.len(), 6);
        assert_eq!(g.rows[0].abs_index, 20 - 6 + 1);
        assert_eq!(g.rows[5].dev_index, 19);
        let g2 = compute_dropdown(1.0, 20, 3);
        assert_eq!(g2.rows[0].abs_index, 4);
    }

    #[test]
    fn hit_lookup_uses_topmost_enabled_rect() {
        let mut a = Hit::new("a", 0, 0, 100, 100, "a", "button", None, false);
        a.on = Some(false);
        let b = Hit::new("b", 10, 10, 20, 20, "b", "button", None, false);
        let c = Hit::new("c", 10, 10, 20, 20, "c", "button", None, true);
        let hits = vec![a, b, c];
        assert_eq!(hit_at_enabled(&hits, 15, 15).map(|h| h.id.as_str()), Some("b"));
        assert_eq!(hit_at_enabled(&hits, 50, 50).map(|h| h.id.as_str()), Some("a"));
        assert!(hit_at_enabled(&hits, 200, 200).is_none());
        // padding is inclusive on the top-left and exclusive on the bottom-right
        assert!(hit_at_enabled(&hits, 100, 50).is_none());
        assert!(hit_at_enabled(&hits, 99, 99).is_some());
    }

    #[test]
    fn hit_rects_follow_dpi_scale() {
        let h = scaled_hit("main.start_stop", theme::BTN_MAIN, 1.25, "启动字幕", "primary", Some("#FFC15A"), None, false);
        // Edges are rounded independently (322 * 1.25 = 402.5 -> 403; the
        // drawn button starts at the same physical pixel).
        assert_eq!((h.x, h.y), (45, 403));
        assert_eq!((h.w, h.h), (230, 72));
        let h1 = scaled_hit("main.start_stop", theme::BTN_MAIN, 1.0, "启动字幕", "primary", None, None, false);
        assert_eq!((h1.x, h1.y, h1.w, h1.h), (36, 322, 184, 58));
        assert_eq!(h1.disabled, Some(false));
    }

    #[test]
    fn kind_chip_ids_labels_and_version_cover_the_four_regions() {
        for key in config::RegionKey::ALL {
            let id = kind_hit_id(key);
            assert!(id.starts_with("main.kind."));
            assert_eq!(kind_from_hit(&id), Some(key));
        }
        assert_eq!(kind_hit_id(config::RegionKey::Talk), "main.kind.radio");
        assert_eq!(kind_hit_id(config::RegionKey::Police), "main.kind.police");
        assert_eq!(kind_from_hit("main.kind.unknown"), None);
        assert_eq!(kind_from_hit("main.device.option.1"), None);
        let labels: Vec<&str> = config::RegionKey::ALL.iter().map(|k| kind_label(*k)).collect();
        assert_eq!(labels, vec!["电台", "音乐", "NPC", "警察"]);
        assert_eq!(theme::VERSION, "0.6.1");
    }

    #[test]
    fn chip_geometry_stays_inside_the_resources_card() {
        let (cx, cy, cw, ch) = theme::CARD_RESOURCES;
        for (i, &(x, y, w, h)) in theme::KIND_CHIPS.iter().enumerate() {
            assert!(x >= cx && y >= cy && x + w <= cx + cw && y + h <= cy + ch, "chip {i} escapes the card");
            // Chips stay above the directory line (499) and the buttons (521).
            assert!(y + h <= 499.0);
        }
        for pair in theme::KIND_CHIPS.windows(2) {
            assert!(pair[0].0 + pair[0].2 <= pair[1].0, "chips overlap");
        }
    }

    #[test]
    fn toggled_kinds_keeps_canonical_order_and_the_last_category() {
        let mut cfg = config::Config::default();
        // Turning a selected category off leaves the others in canonical order.
        let next = toggled_kinds(&cfg, config::RegionKey::Music).expect("three remain");
        assert_eq!(next, vec!["radio", "npc", "police"]);
        cfg.enabled_kinds = next;
        // Turning a dim chip on re-inserts it at its canonical position.
        let next = toggled_kinds(&cfg, config::RegionKey::Music).expect("music can come back");
        assert_eq!(next, vec!["radio", "music", "npc", "police"]);
        // Even when a stored list is out of order the result is canonical.
        cfg.enabled_kinds = vec!["police".to_string(), "radio".to_string()];
        assert_eq!(toggled_kinds(&cfg, config::RegionKey::Talk).unwrap(), vec!["police"]);
        assert_eq!(toggled_kinds(&cfg, config::RegionKey::Music).unwrap(), vec!["radio", "music", "police"]);
        // The last enabled category cannot be switched off …
        cfg.enabled_kinds = vec!["police".to_string()];
        assert_eq!(toggled_kinds(&cfg, config::RegionKey::Police), None);
        // … but any other chip can still be enabled on top of it.
        assert_eq!(toggled_kinds(&cfg, config::RegionKey::Talk).unwrap(), vec!["radio", "police"]);
    }

    #[test]
    fn tray_button_sits_left_of_exit_without_overlap() {
        let (tx, ty, tw, th) = theme::BTN_TRAY;
        let (ex, ey, _ew, eh) = theme::BTN_EXIT;
        let (sx, _sy, sw, _sh) = theme::BTN_SETTINGS;
        assert_eq!(ty, ey);
        assert_eq!(th, eh);
        assert_eq!(tx + tw + 12.0, ex, "12 px gap between tray and exit");
        assert!(sx + sw < tx, "tray button must not overlap the settings button");
        assert!(tx >= 0.0 && tx + tw <= theme::LOGICAL_W);
        // icon slot (16) + gap (8) + five CJK glyphs at 14 px must fit with padding
        let needed = 16.0 + 8.0 + 5.0 * 14.0;
        assert!(needed < tw - 10.0, "label needs {needed} px, button is {tw}");
    }

    #[test]
    fn preset_buttons_sit_between_main_and_settings() {
        use config::RecognitionPreset as P;
        let (mx, my, mw, mh) = theme::BTN_MAIN;
        let (ux, uy, uw, uh) = theme::BTN_PRESET_MUSIC;
        let (gx, gy, gw, gh) = theme::BTN_PRESET_GAME;
        let (sx, sy, sw, sh) = theme::BTN_SETTINGS;
        for (x, y, w, h) in [(ux, uy, uw, uh), (gx, gy, gw, gh), (sx, sy, sw, sh)] {
            assert_eq!(y, my);
            assert_eq!(h, mh);
            assert!(x >= mx + mw && x + w <= theme::LOGICAL_W);
        }
        assert_eq!(ux, mx + mw + 12.0, "12 px gap after the primary button");
        assert_eq!(gx, ux + uw + 8.0, "8 px gap between the two presets");
        assert_eq!(sx, gx + gw + 12.0, "settings follows the presets");
        assert!(sx + sw < theme::BTN_TRAY.0, "presets/settings must not reach the tray button");
        // 四个 13 px 汉字必须放得下（左右各留至少 5 px）
        for w in [uw, gw] {
            assert!(4.0 * 13.0 < w - 10.0, "label needs 52 px, button is {w}");
        }
        assert_eq!(preset_hit_id(P::Music), "main.preset.music");
        assert_eq!(preset_hit_id(P::Game), "main.preset.game");
        assert_eq!(preset_from_hit("main.preset.music"), Some(P::Music));
        assert_eq!(preset_from_hit("main.preset.game"), Some(P::Game));
        assert_eq!(preset_from_hit("main.preset.radio"), None);
        assert_eq!(preset_from_hit("main.settings"), None);
        // 预设与配置里的 enabled_kinds 互相推导
        let mut cfg = config::Config::default();
        cfg.enabled_kinds = P::Music.kinds().iter().map(|k| k.to_string()).collect();
        assert_eq!(cfg.recognition_preset(), Some(P::Music));
        cfg.enabled_kinds = P::Game.kinds().iter().map(|k| k.to_string()).collect();
        assert_eq!(cfg.recognition_preset(), Some(P::Game));
    }
}
