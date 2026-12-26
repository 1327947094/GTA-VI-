//! VeyraSub 0.5.0 — transparent visual region editor (layered Direct2D window).
//!
//! A full-work-area, per-pixel translucent topmost window that previews the
//! four subtitle regions (radio/talk, music, NPC, police) with their real style
//! (background colour/opacity, text colour/size, soft text shadow), offers
//! floating per-region toolbars (background / text / shadow popovers, font-size
//! stepper, shadow toggle, per-region "延迟消失" linger stepper), eight resize
//! handles, drag-to-move and a bottom global bar (caption mode, overall opacity,
//! appearance delay, restore defaults, cancel, save).
//!
//! Public API (agreed with the main window / test API):
//! `open`, `is_open`, `close`, `take_outcome`, `snapshot_json`, `focus`,
//! [`EditorOutcome`]. The editor never writes config files and never talks to
//! the backend: "保存并关闭" sanitises the working copy, hides the window and
//! publishes `EditorOutcome::Saved(cfg)`; the main window persists it and
//! calls [`close`]. "取消" / Esc / WM_CLOSE publish `Cancelled`.
//!
//! Geometry: config region x/y/width/height are logical (96-DPI) pixels
//! relative to the work-area top-left; the editor scales them by the
//! `dpi_scale` handed to [`open`] and draws in physical client pixels.
//! `snapshot_json()` hits are physical client pixels.

use crate::config::{CaptionMode, Config, RegionConfig, RegionKey, MAX_LYRIC_LINES, MIN_LYRIC_LINES};
use serde_json::{json, Map, Value};
use std::ffi::c_void;
use std::mem::size_of;
use std::sync::{Mutex, MutexGuard, OnceLock};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{
    COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM,
};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_GRADIENT_STOP, D2D1_PIXEL_FORMAT, D2D_RECT_F,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, D2D1_CAP_STYLE_ROUND, D2D1_DASH_STYLE_SOLID, D2D1_DRAW_TEXT_OPTIONS_NONE,
    D2D1_EXTEND_MODE_CLAMP, D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_FEATURE_LEVEL_DEFAULT,
    D2D1_GAMMA_2_2, D2D1_LINE_JOIN_ROUND, D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES,
    D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE_DEFAULT, D2D1_RENDER_TARGET_USAGE_NONE,
    D2D1_ROUNDED_RECT, D2D1_STROKE_STYLE_PROPERTIES, D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE,
    ID2D1DCRenderTarget, ID2D1Factory, ID2D1SolidColorBrush, ID2D1StrokeStyle,
};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL,
    DWRITE_FONT_WEIGHT_BOLD, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_LINE_SPACING_METHOD_UNIFORM,
    DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_PARAGRAPH_ALIGNMENT_NEAR, DWRITE_TEXT_ALIGNMENT,
    DWRITE_TEXT_ALIGNMENT_CENTER,
    DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TEXT_ALIGNMENT_TRAILING, DWRITE_TEXT_METRICS,
    DWRITE_TRIMMING, DWRITE_TRIMMING_GRANULARITY_CHARACTER, DWRITE_WORD_WRAPPING_NO_WRAP,
    DWRITE_WORD_WRAPPING_WRAP, DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat,
    IDWriteTextLayout,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION, BeginPaint,
    CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, EndPaint, GetDC,
    HBITMAP, HDC, HGDIOBJ, PAINTSTRUCT, ReleaseDC, SelectObject,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, SetFocus, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetWindowRect, GetWindowThreadProcessId,
    HTCLIENT, IDC_ARROW, IDC_HAND, IDC_SIZENS, IDC_SIZENESW, IDC_SIZENWSE, IDC_SIZEWE, IDC_SIZEALL,
    LoadCursorW, PostMessageW, RegisterClassExW, SetCursor, SetForegroundWindow, ShowWindow,
    UpdateLayeredWindow, SW_HIDE, SW_SHOW, ULW_ALPHA, WM_CLOSE, WM_CHAR, WM_KEYDOWN, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_MOUSEMOVE, WM_SETCURSOR, WNDCLASSEXW, WS_EX_LAYERED, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_POPUP,
};
use windows_numerics::Vector2;

const CLASS_NAME: &str = "VeyraSubEditorClass";
const FONT_FAMILY: &str = "Microsoft YaHei UI";
/// `WM_MOUSELEAVE` is not re-exported by the windows crate's WindowsAndMessaging module.
const WM_MOUSELEAVE: u32 = 0x02A3;
const WM_PAINT: u32 = 0x000F;
/// Private message: destroy the editor window on its owning thread.
const WM_EDITOR_DESTROY: u32 = 0x8000 + 0x71;

/// `DestroyWindow` only works from the thread that created the window. When
/// `close()` is called from another thread, hand the request to the owner's
/// message queue instead of silently failing.
unsafe fn destroy_editor_window(hwnd: HWND) {
    unsafe {
        let tid = GetWindowThreadProcessId(hwnd, None);
        if tid == 0 || tid == GetCurrentThreadId() {
            let _ = DestroyWindow(hwnd);
        } else {
            let _ = PostMessageW(Some(hwnd), WM_EDITOR_DESTROY, WPARAM(0), LPARAM(0));
        }
    }
}

// ---- design tokens (sRGB 0..1 triples) ------------------------------------
type Rgb = (f32, f32, f32);
const AMBER: Rgb = (1.0, 0.757, 0.353); // #FFC15A
const AMBER_HOVER: Rgb = (1.0, 0.824, 0.490); // #FFD27D
const AMBER_TEXT: Rgb = (1.0, 0.890, 0.690); // #FFE3B0
const TEXT1: Rgb = (0.957, 0.969, 0.988); // #F4F7FC
const TEXT2: Rgb = (0.659, 0.702, 0.780); // #A8B3C7
const TEXT3: Rgb = (0.498, 0.549, 0.635); // #7F8CA2
const DARK_INK: Rgb = (0.129, 0.082, 0.024); // #211506
const BAR_LABEL: Rgb = (0.561, 0.608, 0.690); // #8F9BB0

// ---- palettes (identical to the UX spec / mockup) --------------------------
const BG_PALETTE: [&str; 12] = [
    "#0B0E17", "#121826", "#1B2230", "#2C3442", "#3B2C24", "#47252A", "#3B2A4A", "#1F3B5C",
    "#143C38", "#1D3A2A", "#4A3719", "#5C5043",
];
const BG_NAMES: [&str; 12] = [
    "墨夜", "藏蓝", "岩灰", "铅灰", "暖棕", "酒红", "暮紫", "靛蓝", "松石", "墨绿", "琥珀棕", "棕灰",
];
const TEXT_PALETTE: [&str; 12] = [
    "#FFFFFF", "#FFE4A3", "#DDF4FF", "#FFC15A", "#FFD27D", "#FF9F6E", "#FF8B8B", "#FFB3D1",
    "#D7C4FF", "#A8BEFF", "#8FE3F2", "#9BE7B4",
];
const TEXT_NAMES: [&str; 12] = [
    "纯白", "奶油黄", "冰蓝", "琥珀", "浅金", "杏橙", "珊瑚", "樱粉", "薰衣草", "雾蓝", "天青", "薄荷",
];
const SHADOW_PALETTE: [&str; 12] = [
    "#000000", "#0B0E17", "#161A22", "#1F1A18", "#2A1D1D", "#241C2E", "#15263A", "#11302C",
    "#16291F", "#3A2A16", "#4B3622", "#2D2D2D",
];
const SHADOW_NAMES: [&str; 12] = [
    "纯黑", "墨夜", "炭黑", "暖黑", "暗红", "暗紫", "暗蓝", "暗青", "暗绿", "暗琥珀", "棕褐", "中性灰",
];

const MODES: [CaptionMode; 4] = [
    CaptionMode::Bilingual,
    CaptionMode::ZhOnly,
    CaptionMode::ZhPriority,
    CaptionMode::SourceOnly,
];

/// Per-region "延迟消失" (linger after the cue ends) stepper.
/// `linger_ms` is stored as whole milliseconds, stepped by 100 ms and shown as
/// seconds with one decimal (0.0 s … 60.0 s).
const LINGER_STEP_MS: i64 = 100;
const LINGER_MAX_MS: i64 = 60_000;
const LINGER_LABEL_W: f32 = 48.0;
const LINGER_W: f32 = 108.0;

/// Music-only "显示歌词条数" stepper (`lyric_lines`, 1..=7). Only drawn in the
/// music region's toolbar while that region is selected; hidden otherwise.
const LYRIC_LABEL_W: f32 = 72.0;
const LYRIC_VALUE_W: f32 = 36.0;
const LYRIC_STEP_W: f32 = 28.0;
const LYRIC_W: f32 = LYRIC_STEP_W * 2.0 + LYRIC_VALUE_W;

/// "识别类别" multi-select group (radio/music/npc/police), first row of the
/// bottom bar, in the free space between the subtitle and the right buttons.
const CAT_LABEL_W: f32 = 46.0;
const CAT_GAP: f32 = 8.0;
const CAT_CHIP_W: f32 = 42.0;
const CAT_CHIP_GAP: f32 = 5.0;
const CAT_CHIP_H: f32 = 28.0;
const CAT_GROUP_W: f32 = CAT_LABEL_W + CAT_GAP + 4.0 * CAT_CHIP_W + 3.0 * CAT_CHIP_GAP;
const CAT_HINT: &str = "停止识别后可切换模式和类别";

// ---- public API ------------------------------------------------------------

#[derive(Clone, Debug)]
pub enum EditorOutcome {
    Saved(Config),
    Cancelled,
}

/// Open the editor for `cfg` on the work area of the display that hosts the
/// main window. `work_area` is in physical screen coordinates; `dpi_scale` is
/// physical pixels per 96-DPI logical pixel. `categories_locked` is true while
/// recognition is active: the four "识别类别" toggles then show the current
/// selection but are disabled (geometries, styles and linger stay editable).
/// If an unsubmitted editor is already open this is a no-op (`Ok(())`).
pub fn open(
    app_hwnd: HWND,
    cfg: Config,
    work_area: RECT,
    dpi_scale: f32,
    categories_locked: bool,
) -> Result<(), String> {
    let ww = (work_area.right - work_area.left) as i64;
    let wh = (work_area.bottom - work_area.top) as i64;
    if ww < 64 || wh < 64 || ww > 32000 || wh > 32000 {
        return Err("编辑器：工作区尺寸无效".to_string());
    }
    let scale = if dpi_scale.is_finite() && (0.25..=4.0).contains(&dpi_scale) { dpi_scale } else { 1.0 };

    // Already open: ignore. A submitted-but-not-yet-closed editor is replaced.
    let stale = {
        let mut slot = lock_slot();
        if slot.editor.as_ref().is_some_and(|e| e.open) {
            return Ok(());
        }
        let old = slot.editor.take().map(|e| e.hwnd);
        slot.outcome = None;
        old
    };
    if let Some(h) = stale {
        unsafe {
            destroy_editor_window(h);
        }
    }

    unsafe {
        let instance = GetModuleHandleW(None).map_err(|e| format!("GetModuleHandleW 失败：{e}"))?;
        let hinstance = HINSTANCE(instance.0);
        let class_w = wide(CLASS_NAME);
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wndproc),
            hInstance: hinstance,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: PCWSTR(class_w.as_ptr()),
            ..Default::default()
        };
        let atom = RegisterClassExW(&wc);
        if atom == 0 {
            let err = windows::core::Error::from_thread();
            if err.code() != windows::Win32::Foundation::ERROR_CLASS_ALREADY_EXISTS.to_hresult() {
                return Err(format!("注册编辑器窗口类失败：{err}"));
            }
        }
        let title = wide("VeyraSub · 布局与样式");
        let ex_style = WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW;
        let hwnd = CreateWindowExW(
            ex_style,
            PCWSTR(class_w.as_ptr()),
            PCWSTR(title.as_ptr()),
            WS_POPUP,
            work_area.left,
            work_area.top,
            ww as i32,
            wh as i32,
            None,
            None,
            Some(hinstance),
            None,
        )
        .map_err(|e| format!("创建编辑器窗口失败：{e}"))?;

        let mut draft = cfg;
        draft.sanitize();
        let wl = ww as f32 / scale;
        let hl = wh as f32 / scale;
        clamp_all_geometry(&mut draft, wl, hl);
        let name_w = match measure_name_widths(scale) {
            Ok(w) => w,
            Err(e) => {
                destroy_editor_window(hwnd);
                return Err(e);
            }
        };
        let editor = Editor {
            hwnd,
            draft,
            work: work_area,
            cw: ww as f32,
            ch: wh as f32,
            scale,
            selected: RegionKey::Talk,
            popover: None,
            drag: None,
            hover: None,
            input: None,
            folded: false,
            cursor: CursorKind::Arrow,
            name_w,
            render: None,
            open: true,
            categories_locked,
            _app: app_hwnd,
        };
        {
            let mut slot = lock_slot();
            slot.outcome = None;
            slot.editor = Some(editor);
        }
        let painted = {
            let mut slot = lock_slot();
            match slot.editor.as_mut() {
                Some(ed) if ed.hwnd == hwnd => paint(ed),
                _ => Ok(()),
            }
        };
        if let Err(e) = painted {
            let mut slot = lock_slot();
            slot.editor = None;
            drop(slot);
            destroy_editor_window(hwnd);
            return Err(format!("绘制编辑器失败：{e}"));
        }
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(Some(hwnd));
    }
    Ok(())
}

/// True while the editor window is open and has not submitted a result yet.
pub fn is_open() -> bool {
    match STATE.get() {
        Some(m) => match m.try_lock() {
            Ok(slot) => slot.editor.as_ref().is_some_and(|e| e.open),
            Err(_) => true,
        },
        None => false,
    }
}

/// Destroy the editor window and clear all state (including a pending outcome).
pub fn close() {
    let hwnd = {
        let mut slot = lock_slot();
        let old = slot.editor.take().map(|e| e.hwnd);
        slot.outcome = None;
        old
    };
    if let Some(h) = hwnd {
        unsafe {
            destroy_editor_window(h);
        }
    }
}

/// Take the pending result, if any (Saved carries the sanitised working copy).
pub fn take_outcome() -> Option<EditorOutcome> {
    lock_slot().outcome.take()
}

/// Bring the (already open) editor back to the foreground and give it focus.
pub fn focus() {
    let hwnd = {
        let slot = lock_slot();
        slot.editor.as_ref().filter(|e| e.open).map(|e| e.hwnd)
    };
    if let Some(h) = hwnd {
        unsafe {
            let _ = ShowWindow(h, SW_SHOW);
            let _ = SetForegroundWindow(h);
            let _ = SetFocus(Some(h));
        }
    }
}

/// JSON snapshot for the main window's test API (`/api/gui-state`). Returns
/// `None` when no editor is open or after it has submitted its outcome.
pub fn snapshot_json() -> Option<Value> {
    let slot = lock_slot();
    let ed = slot.editor.as_ref()?;
    if !ed.open {
        return None;
    }
    Some(snapshot(ed))
}

// ---- state -----------------------------------------------------------------

struct Editor {
    hwnd: HWND,
    draft: Config,
    work: RECT,
    cw: f32,
    ch: f32,
    scale: f32,
    selected: RegionKey,
    popover: Option<PopoverState>,
    drag: Option<DragState>,
    hover: Option<String>,
    input: Option<NumberEdit>,
    folded: bool,
    cursor: CursorKind,
    /// Measured widths (physical px) of the four toolbar name texts.
    name_w: [f32; 4],
    /// Cached layered-window surface (DIB + Direct2D DC render target);
    /// recreated only when the client size changes, so a redraw is cheap.
    render: Option<RenderCache>,
    open: bool,
    /// Recognition is running: the category toggles show their state but
    /// cannot be changed.
    categories_locked: bool,
    _app: HWND,
}

// HWND is just a handle owned by the GUI thread; the state is only ever used
// from the UI thread and (read-only, short) from the HTTP timer thread.
unsafe impl Send for Editor {}

struct Slot {
    editor: Option<Editor>,
    outcome: Option<EditorOutcome>,
}

static STATE: OnceLock<Mutex<Slot>> = OnceLock::new();

fn slot() -> &'static Mutex<Slot> {
    STATE.get_or_init(|| Mutex::new(Slot { editor: None, outcome: None }))
}

fn lock_slot() -> MutexGuard<'static, Slot> {
    slot().lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct PopoverState {
    kind: PopKind,
    anchor: R,
    toolbar: R,
    key: RegionKey,
}

#[derive(Clone, Copy, Debug)]
enum DragMode {
    Move,
    Resize(Dir),
}

#[derive(Clone, Debug)]
struct DragState {
    key: RegionKey,
    mode: DragMode,
    start_mx: f32,
    start_my: f32,
    x0: f32,
    y0: f32,
    w0: f32,
    h0: f32,
    active: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CursorKind {
    Arrow,
    Hand,
    SizeAll,
    SizeNS,
    SizeWE,
    SizeNWSE,
    SizeNESW,
}

// ---- geometry primitives ---------------------------------------------------

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct R {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

impl R {
    fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }
    fn r(&self) -> f32 {
        self.x + self.w
    }
    fn b(&self) -> f32 {
        self.y + self.h
    }
    fn cx(&self) -> f32 {
        self.x + self.w * 0.5
    }
    fn cy(&self) -> f32 {
        self.y + self.h * 0.5
    }
    fn contains(&self, px: f32, py: f32) -> bool {
        px >= self.x && px < self.r() && py >= self.y && py < self.b()
    }
    fn expand(&self, d: f32) -> R {
        R::new(self.x - d, self.y - d, self.w + 2.0 * d, self.h + 2.0 * d)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Dir {
    Nw,
    N,
    Ne,
    E,
    Se,
    S,
    Sw,
    W,
}

impl Dir {
    const ALL: [Dir; 8] = [Dir::Nw, Dir::N, Dir::Ne, Dir::E, Dir::Se, Dir::S, Dir::Sw, Dir::W];
    fn id(self) -> &'static str {
        match self {
            Dir::Nw => "nw",
            Dir::N => "n",
            Dir::Ne => "ne",
            Dir::E => "e",
            Dir::Se => "se",
            Dir::S => "s",
            Dir::Sw => "sw",
            Dir::W => "w",
        }
    }
    fn dx(self) -> i32 {
        match self {
            Dir::Nw | Dir::Sw | Dir::W => -1,
            Dir::Ne | Dir::Se | Dir::E => 1,
            _ => 0,
        }
    }
    fn dy(self) -> i32 {
        match self {
            Dir::Nw | Dir::N | Dir::Ne => -1,
            Dir::Sw | Dir::S | Dir::Se => 1,
            _ => 0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PopKind {
    Bg,
    Text,
    Shadow,
}

impl PopKind {
    fn id(self) -> &'static str {
        match self {
            PopKind::Bg => "bgpop",
            PopKind::Text => "textpop",
            PopKind::Shadow => "shadowpop",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Ctl {
    Edit(Number),
    Bg,
    Text,
    FontMinus,
    FontPlus,
    ShadowToggle,
    ShadowMore,
    LingerMinus,
    LingerPlus,
    LyricMinus,
    LyricPlus,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Field {
    BgOpacity,
    ShOpacity,
    ShBlur,
    ShOffX,
    ShOffY,
}

impl Field {
    fn id(self) -> &'static str {
        match self {
            Field::BgOpacity => "bgpop.opacity",
            Field::ShOpacity => "shadowpop.opacity",
            Field::ShBlur => "shadowpop.blur",
            Field::ShOffX => "shadowpop.offset_x",
            Field::ShOffY => "shadowpop.offset_y",
        }
    }
    fn label(self) -> &'static str {
        match self {
            Field::BgOpacity => "背景不透明度",
            Field::ShOpacity => "不透明度",
            Field::ShBlur => "模糊",
            Field::ShOffX => "水平偏移",
            Field::ShOffY => "垂直偏移",
        }
    }
    fn is_shadow(self) -> bool {
        !matches!(self, Field::BgOpacity)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PopCtl {
    Edit(Number),
    Swatch(usize),
    Step(Field, i32),
    EnableShadow,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BotCtl {
    Edit(Number),
    Fold,
    Restore,
    Cancel,
    Save,
    Mode(CaptionMode),
    Opacity(i32),
    Delay(i32),
    /// Toggle one recognition category in `draft.enabled_kinds`.
    Category(RegionKey),
    Preset(RecognitionPreset),
    /// Non-interactive note drawn when the categories are locked (hit kind "note").
    CategoryHint,
}

#[derive(Clone, Debug, PartialEq)]
enum Act {
    Move(RegionKey),
    Resize(RegionKey, Dir),
    Toolbar(RegionKey, Ctl),
    Pop(RegionKey, PopCtl),
    Bottom(BotCtl),
}

#[derive(Clone, Debug)]
struct Hit {
    id: String,
    rect: R,
    act: Act,
    kind: &'static str,
    label: Option<String>,
    region: Option<RegionKey>,
    color: Option<String>,
    on: Option<bool>,
    value: Option<String>,
    disabled: bool,
}

impl Hit {
    fn new(id: String, rect: R, act: Act, kind: &'static str) -> Self {
        Self {
            id,
            rect,
            act,
            kind,
            label: None,
            region: None,
            color: None,
            on: None,
            value: None,
            disabled: false,
        }
    }
    fn label(mut self, s: impl Into<String>) -> Self {
        self.label = Some(s.into());
        self
    }
    fn region(mut self, k: RegionKey) -> Self {
        self.region = Some(k);
        self
    }
    fn color(mut self, s: &str) -> Self {
        self.color = Some(s.to_string());
        self
    }
    fn on(mut self, b: bool) -> Self {
        self.on = Some(b);
        self
    }
    fn value(mut self, s: impl Into<String>) -> Self {
        self.value = Some(s.into());
        self
    }
    fn disabled(mut self, b: bool) -> Self {
        self.disabled = b;
        self
    }
}

#[derive(Clone, Debug, Default)]
struct ToolbarGeom {
    rect: R,
    name: R,
    bg: R,
    text: R,
    font: R,
    font_minus: R,
    font_plus: R,
    shadow: R,
    more: R,
    linger_label: R,
    linger: StepGeom,
    lyrics_label: R,
    lyrics: StepGeom,
}

#[derive(Clone, Copy, Debug, Default)]
struct StepGeom {
    rect: R,
    minus: R,
    plus: R,
    value: R,
}

#[derive(Clone, Copy, Debug, Default)]
struct BarGeom {
    rect: R,
    restore: R,
    cancel: R,
    save: R,
    categories_label: R,
    categories: [R; 4],
    categories_hint: R,
    mode_slot: R,
    mode_segs: [R; 4],
    opacity: StepGeom,
    delay: StepGeom,
}

#[derive(Clone, Copy, Debug, Default)]
struct StepRow {
    minus: R,
    plus: R,
}

#[derive(Clone, Debug)]
struct PopGeom {
    kind: PopKind,
    rect: R,
    swatches: Vec<R>,
    enabled: Option<R>,
    rows: Vec<(Field, StepRow)>,
}

// ---- small helpers ---------------------------------------------------------

fn clamp_f(v: f32, lo: f32, hi: f32) -> f32 {
    if hi < lo {
        hi
    } else if v.is_nan() {
        lo
    } else {
        v.clamp(lo, hi)
    }
}

fn round_to(v: f32, decimals: i32) -> f32 {
    let p = 10f32.powi(decimals);
    (v * p).round() / p
}

fn parse_hex(hex: &str) -> Option<Rgb> {
    let s = hex.trim().strip_prefix('#')?;
    if s.len() != 6 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let r = u8::from_str_radix(&s[0..2], 16).ok()?;
    let g = u8::from_str_radix(&s[2..4], 16).ok()?;
    let b = u8::from_str_radix(&s[4..6], 16).ok()?;
    Some((r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0))
}

fn col(rgb: Rgb, alpha: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F { r: rgb.0, g: rgb.1, b: rgb.2, a: alpha.clamp(0.0, 1.0) }
}

fn rgba(r: f32, g: f32, b: f32, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F { r, g, b, a: a.clamp(0.0, 1.0) }
}

fn hexc(hex: &str, alpha: f32) -> D2D1_COLOR_F {
    let rgb = parse_hex(hex).unwrap_or((1.0, 1.0, 1.0));
    col(rgb, alpha)
}

fn wide(s: &str) -> Vec<u16> {
    // NUL-terminated UTF-16 for the Win32 / DirectWrite / Direct2D W APIs.
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// UTF-16 without a terminator, for DirectWrite layout calls that take a length.
fn utext(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

fn accent_rgb(k: RegionKey) -> Rgb {
    match k {
        RegionKey::Talk => (1.0, 0.757, 0.353),  // #FFC15A
        RegionKey::Music => (1.0, 0.624, 0.431), // #FF9F6E
        RegionKey::Npc => (0.616, 0.718, 1.0),   // #9DB7FF
        RegionKey::Police => (1.0, 0.549, 0.502), // #FF8C80 — warm red
    }
}

fn name_text_rgb(k: RegionKey) -> Rgb {
    match k {
        RegionKey::Talk => (1.0, 0.890, 0.690),  // #FFE3B0
        RegionKey::Music => (1.0, 0.843, 0.753), // #FFD7C0
        RegionKey::Npc => (0.855, 0.890, 1.0),   // #DAE3FF
        RegionKey::Police => (1.0, 0.867, 0.824), // #FFDDD2
    }
}

/// Toolbar name pill text (drawing).
fn toolbar_name(k: RegionKey) -> &'static str {
    match k {
        RegionKey::Talk => "电台",
        RegionKey::Music => "音乐",
        RegionKey::Npc => "NPC",
        RegionKey::Police => "警察",
    }
}

/// Semantic pill inside the preview card.
fn semantic_label(k: RegionKey) -> &'static str {
    match k {
        RegionKey::Talk => "电台",
        RegionKey::Music => "音乐",
        RegionKey::Npc => "NPC",
        RegionKey::Police => "警察",
    }
}

fn mode_id(m: CaptionMode) -> &'static str {
    match m {
        CaptionMode::Bilingual => "bilingual",
        CaptionMode::ZhOnly => "zh_only",
        CaptionMode::ZhPriority => "zh_priority",
        CaptionMode::SourceOnly => "source_only",
    }
}

fn mode_label(m: CaptionMode) -> &'static str {
    match m {
        CaptionMode::Bilingual => "双语",
        CaptionMode::ZhOnly => "仅中文",
        CaptionMode::ZhPriority => "中文优先",
        CaptionMode::SourceOnly => "仅原文",
    }
}

// ---- pure geometry ---------------------------------------------------------

fn region_rect(ed: &Editor, k: RegionKey) -> R {
    let rc = ed.draft.region(k);
    let s = ed.scale;
    R::new(rc.x * s, rc.y * s, rc.width * s, rc.height * s)
}

fn handle_center(reg: R, d: Dir) -> (f32, f32) {
    let x = match d.dx() {
        -1 => reg.x,
        1 => reg.r(),
        _ => reg.cx(),
    };
    let y = match d.dy() {
        -1 => reg.y,
        1 => reg.b(),
        _ => reg.cy(),
    };
    (x, y)
}

/// Z-order for drawing cards / toolbars: non-selected first, selected last.
fn paint_order(sel: RegionKey) -> [RegionKey; 4] {
    let mut out = [RegionKey::Talk; 4];
    let mut i = 0;
    for k in RegionKey::ALL {
        if k != sel {
            out[i] = k;
            i += 1;
        }
    }
    out[i] = sel;
    out
}

/// Z-order for hit testing: selected first, then the others top-most first.
fn top_hit_order(sel: RegionKey) -> [RegionKey; 4] {
    let mut out = [RegionKey::Talk; 4];
    out[0] = sel;
    let mut i = 1;
    for k in RegionKey::ALL.into_iter().rev() {
        if k != sel {
            out[i] = k;
            i += 1;
        }
    }
    out
}

fn toolbar_geom_for(
    s: f32,
    cw: f32,
    ch: f32,
    rc: &RegionConfig,
    name_text_w: f32,
    show_lyrics: bool,
) -> ToolbarGeom {
    let name_w = 32.0 * s + name_text_w;
    let mut tw = 16.0 * s + name_w + 9.0 * s + 62.0 * s + 6.0 * s + 62.0 * s + 9.0 * s
        + 112.0 * s + 9.0 * s + 78.0 * s + 6.0 * s + 56.0 * s
        + 9.0 * s + LINGER_LABEL_W * s + 4.0 * s + LINGER_W * s;
    if show_lyrics {
        // Music-only "显示歌词条数" group immediately after the linger stepper.
        tw += 9.0 * s + LYRIC_LABEL_W * s + 4.0 * s + LYRIC_W * s;
    }
    let th = 48.0 * s;
    let (rx, ry) = (rc.x * s, rc.y * s);
    // Attach above the region when there is room (y >= 104 logical, UX §4.4),
    // otherwise sit inside the card's top-left corner.
    let (mut gx, mut gy) = if rc.y >= 104.0 {
        (rx, ry - 58.0 * s)
    } else {
        (rx + 10.0 * s, ry + 10.0 * s)
    };
    gx = clamp_f(gx, 8.0 * s, (cw - 8.0 * s - tw).max(8.0 * s));
    gy = clamp_f(gy, 8.0 * s, (ch - 8.0 * s - th).max(8.0 * s));
    let y0 = gy;
    let mut x = gx + 8.0 * s;
    let name = R::new(x, y0 + 6.0 * s, name_w, 36.0 * s);
    x = name.r() + 9.0 * s;
    let bg = R::new(x, y0 + 7.0 * s, 62.0 * s, 34.0 * s);
    x = bg.r() + 6.0 * s;
    let text = R::new(x, y0 + 7.0 * s, 62.0 * s, 34.0 * s);
    x = text.r() + 9.0 * s;
    let font = R::new(x, y0 + 6.0 * s, 112.0 * s, 36.0 * s);
    let font_minus = R::new(font.x, font.y, 31.0 * s, 36.0 * s);
    let font_plus = R::new(font.r() - 31.0 * s, font.y, 31.0 * s, 36.0 * s);
    x = font.r() + 9.0 * s;
    let shadow = R::new(x, y0 + 6.0 * s, 78.0 * s, 36.0 * s);
    x = shadow.r() + 6.0 * s;
    let more = R::new(x, y0 + 7.0 * s, 56.0 * s, 34.0 * s);
    x = more.r() + 9.0 * s;
    let linger_label = R::new(x, y0 + 6.0 * s, LINGER_LABEL_W * s, 36.0 * s);
    x = linger_label.r() + 4.0 * s;
    let linger = R::new(x, y0 + 6.0 * s, LINGER_W * s, 36.0 * s);
    let linger = StepGeom {
        rect: linger,
        minus: R::new(linger.x, linger.y, 28.0 * s, 36.0 * s),
        plus: R::new(linger.r() - 28.0 * s, linger.y, 28.0 * s, 36.0 * s),
        value: R::new(linger.x + 28.0 * s, linger.y, 52.0 * s, 36.0 * s),
    };
    let (lyrics_label, lyrics) = if show_lyrics {
        x = linger.rect.r() + 9.0 * s;
        let label = R::new(x, y0 + 6.0 * s, LYRIC_LABEL_W * s, 36.0 * s);
        x = label.r() + 4.0 * s;
        let lr = R::new(x, y0 + 6.0 * s, LYRIC_W * s, 36.0 * s);
        let step = StepGeom {
            rect: lr,
            minus: R::new(lr.x, lr.y, LYRIC_STEP_W * s, 36.0 * s),
            plus: R::new(lr.r() - LYRIC_STEP_W * s, lr.y, LYRIC_STEP_W * s, 36.0 * s),
            value: R::new(lr.x + LYRIC_STEP_W * s, lr.y, LYRIC_VALUE_W * s, 36.0 * s),
        };
        (label, step)
    } else {
        (R::default(), StepGeom::default())
    };
    ToolbarGeom {
        rect: R::new(gx, gy, tw, th),
        name,
        bg,
        text,
        font,
        font_minus,
        font_plus,
        shadow,
        more,
        linger_label,
        linger,
        lyrics_label,
        lyrics,
    }
}

fn toolbar_geom(ed: &Editor, k: RegionKey) -> ToolbarGeom {
    // The music "显示歌词条数" stepper is only offered while music is selected.
    let show_lyrics = k == RegionKey::Music && ed.selected == RegionKey::Music;
    toolbar_geom_for(
        ed.scale,
        ed.cw,
        ed.ch,
        ed.draft.region(k),
        ed.name_w[k.index()],
        show_lyrics,
    )
}

fn bar_geom_for(s: f32, cw: f32, ch: f32) -> BarGeom {
    let w = ((cw - 32.0 * s).min(1180.0 * s)).max(1.0);
    let h = 112.0 * s;
    let x = (cw - w) * 0.5;
    let y = ch - 20.0 * s - h;
    let rect = R::new(x, y, w, h);
    let save = R::new(rect.r() - 24.0 * s - 134.0 * s, y + 14.0 * s, 134.0 * s, 36.0 * s);
    let cancel = R::new(save.x - 8.0 * s - 70.0 * s, save.y, 70.0 * s, 36.0 * s);
    let restore = R::new(cancel.x - 8.0 * s - 98.0 * s, save.y, 98.0 * s, 36.0 * s);
    let mode_slot = R::new(x + 92.0 * s, y + 63.0 * s, 278.0 * s, 34.0 * s);
    let mut mode_segs = [R::default(); 4];
    let mut i = 0;
    while i < 4 {
        mode_segs[i] = R::new(
            mode_slot.x + (2.0 + 69.0 * i as f32) * s,
            mode_slot.y + 2.0 * s,
            67.0 * s,
            30.0 * s,
        );
        i += 1;
    }
    let delay = R::new(rect.r() - 24.0 * s - 152.0 * s, y + 63.0 * s, 152.0 * s, 34.0 * s);
    let opacity = R::new(delay.x - 80.0 * s - 132.0 * s, y + 63.0 * s, 132.0 * s, 34.0 * s);
    let delay_step = StepGeom {
        rect: delay,
        minus: R::new(delay.x, delay.y, 30.0 * s, 34.0 * s),
        plus: R::new(delay.r() - 30.0 * s, delay.y, 30.0 * s, 34.0 * s),
        value: R::new(delay.x + 30.0 * s, delay.y, 92.0 * s, 34.0 * s),
    };
    let opacity_step = StepGeom {
        rect: opacity,
        minus: R::new(opacity.x, opacity.y, 30.0 * s, 34.0 * s),
        plus: R::new(opacity.r() - 30.0 * s, opacity.y, 30.0 * s, 34.0 * s),
        value: R::new(opacity.x + 30.0 * s, opacity.y, 72.0 * s, 34.0 * s),
    };
    // Category toggles live in the first row's free gap: after the title /
    // subtitle block and before the right-hand button group.
    let cat_y = y + 19.0 * s;
    let free_l = rect.x + 284.0 * s;
    let free_r = restore.x - 12.0 * s;
    let group_w = CAT_GROUP_W * s;
    let cat_x = if free_r - free_l >= group_w {
        free_l + (free_r - free_l - group_w) * 0.5
    } else {
        (free_r - group_w).max(rect.x + 16.0 * s)
    };
    let categories_label = R::new(cat_x, cat_y, CAT_LABEL_W * s, CAT_CHIP_H * s);
    let mut categories = [R::default(); 4];
    for (i, slot) in categories.iter_mut().enumerate() {
        *slot = R::new(
            cat_x + (CAT_LABEL_W + CAT_GAP + i as f32 * (CAT_CHIP_W + CAT_CHIP_GAP)) * s,
            cat_y,
            CAT_CHIP_W * s,
            CAT_CHIP_H * s,
        );
    }
    // Text rect used by the "categories locked" note, which replaces the
    // subtitle while recognition is running.
    let hint_x = rect.x + 116.0 * s;
    let categories_hint = R::new(
        hint_x,
        y + 22.0 * s,
        (cat_x - 10.0 * s - hint_x).max(10.0 * s),
        20.0 * s,
    );
    BarGeom {
        rect,
        restore,
        cancel,
        save,
        categories_label,
        categories,
        categories_hint,
        mode_slot,
        mode_segs,
        opacity: opacity_step,
        delay: delay_step,
    }
}

include!("../editor_controls.rs");

fn pop_geom(ed: &Editor) -> Option<PopGeom> {
    let pop = ed.popover?;
    let s = ed.scale;
    let (lw, lh) = match pop.kind {
        PopKind::Bg => (264.0, 190.0),
        PopKind::Text => (264.0, 132.0),
        PopKind::Shadow => (264.0, 312.0),
    };
    let (pw, ph) = (lw * s, lh * s);
    let min_x = 8.0 * s;
    let max_x = (ed.cw - 8.0 * s - pw).max(min_x);
    let x = clamp_f(pop.anchor.x, min_x, max_x);
    let below = pop.toolbar.b() + 8.0 * s;
    let limit = ed.ch - (20.0 + 112.0 + 8.0) * s;
    let y = if below + ph <= limit {
        below
    } else {
        let above = pop.toolbar.y - 8.0 * s - ph;
        if above >= 8.0 * s {
            above
        } else {
            clamp_f(below, 8.0 * s, (ed.ch - 8.0 * s - ph).max(8.0 * s))
        }
    };
    let rect = R::new(x, y, pw, ph);
    let mut swatches = Vec::with_capacity(12);
    match pop.kind {
        PopKind::Bg | PopKind::Text => {
            for i in 0..12 {
                let c = (i % 6) as f32;
                let r = (i / 6) as f32;
                swatches.push(R::new(
                    x + (16.0 + c * 40.0) * s,
                    y + (44.0 + r * 40.0) * s,
                    32.0 * s,
                    32.0 * s,
                ));
            }
        }
        PopKind::Shadow => {
            // 6 columns of 28px; gaps spread so the grid spans the 232px inner width.
            let step = 28.0 + (232.0 - 6.0 * 28.0) / 5.0;
            for i in 0..12 {
                let c = (i % 6) as f32;
                let r = (i / 6) as f32;
                swatches.push(R::new(
                    x + (16.0 + c * step) * s,
                    y + (66.0 + r * 36.0) * s,
                    28.0 * s,
                    28.0 * s,
                ));
            }
        }
    }
    let mut rows = Vec::new();
    let mut enabled = None;
    match pop.kind {
        PopKind::Bg => {
            rows.push((
                Field::BgOpacity,
                StepRow {
                    minus: R::new(x + 128.0 * s, y + 142.0 * s, 30.0 * s, 30.0 * s),
                    plus: R::new(x + 218.0 * s, y + 142.0 * s, 30.0 * s, 30.0 * s),
                },
            ));
        }
        PopKind::Shadow => {
            enabled = Some(R::new(
                x + (264.0 - 16.0 - 36.0 - 4.0) * s,
                y + 13.0 * s,
                44.0 * s,
                28.0 * s,
            ));
            for (i, field) in [Field::ShOpacity, Field::ShBlur, Field::ShOffX, Field::ShOffY]
                .into_iter()
                .enumerate()
            {
                let cy = y + (170.0 + 37.0 * i as f32) * s;
                rows.push((
                    field,
                    StepRow {
                        minus: R::new(x + 128.0 * s, cy - 14.0 * s, 30.0 * s, 28.0 * s),
                        plus: R::new(x + 218.0 * s, cy - 14.0 * s, 30.0 * s, 28.0 * s),
                    },
                ));
            }
        }
        PopKind::Text => {}
    }
    Some(PopGeom { kind: pop.kind, rect, swatches, enabled, rows })
}

// ---- text width measurement used by the layout (no drawing) ----------------

fn measure_name_widths(scale: f32) -> Result<[f32; 4], String> {
    unsafe {
        let dw = &globals()?.dw;
        let mut out = [0.0f32; 4];
        for k in RegionKey::ALL {
            out[k.index()] = measure_text(&dw, toolbar_name(k), 11.5 * scale, true);
        }
        Ok(out)
    }
}

unsafe fn measure_text(dw: &IDWriteFactory, text: &str, size: f32, bold: bool) -> f32 {
    unsafe {
        let fam = wide(FONT_FAMILY);
        let Ok(fmt) = dw.CreateTextFormat(
            PCWSTR(fam.as_ptr()),
            None,
            if bold { DWRITE_FONT_WEIGHT_BOLD } else { DWRITE_FONT_WEIGHT_NORMAL },
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            size.max(1.0),
            w!("zh-CN"),
        ) else {
            return text.chars().count() as f32 * size * 0.9;
        };
        let _ = fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
        let units = utext(text);
        let Ok(lay) = dw.CreateTextLayout(&units, &fmt, 4000.0, size * 4.0) else {
            return text.chars().count() as f32 * size * 0.9;
        };
        let mut m = DWRITE_TEXT_METRICS::default();
        let _ = lay.GetMetrics(&mut m);
        if m.width.is_finite() && m.width > 0.0 {
            m.width
        } else {
            text.chars().count() as f32 * size * 0.9
        }
    }
}

// ---- pure editing maths ----------------------------------------------------

fn clamp_all_geometry(cfg: &mut Config, wl: f32, hl: f32) {
    let wl = wl.max(1.0);
    let hl = hl.max(1.0);
    for k in RegionKey::ALL {
        let rc = cfg.region_mut(k);
        let w = rc.width.min(wl).max(200.0_f32.min(wl));
        let h = rc.height.min(hl).max(100.0_f32.min(hl));
        rc.width = w;
        rc.height = h;
        rc.x = clamp_f(rc.x, 0.0, (wl - w).max(0.0));
        rc.y = clamp_f(rc.y, 0.0, (hl - h).max(0.0));
    }
}

/// New (x, y, w, h) after a move / resize gesture. `dx`, `dy` are the logical
/// deltas from the gesture start; the original rectangle is `(x0,y0,w0,h0)`.
/// All results are rounded logical integers, inside `wl × hl` and at least
/// 200×100 (unless the work area itself is smaller).
fn drag_geometry(
    mode: DragMode,
    x0: f32,
    y0: f32,
    w0: f32,
    h0: f32,
    dx: f32,
    dy: f32,
    wl: f32,
    hl: f32,
) -> (f32, f32, f32, f32) {
    match mode {
        DragMode::Move => {
            let x = clamp_f((x0 + dx).round(), 0.0, (wl - w0).max(0.0));
            let y = clamp_f((y0 + dy).round(), 0.0, (hl - h0).max(0.0));
            (x, y, w0, h0)
        }
        DragMode::Resize(dir) => {
            let min_w = 200.0_f32.min(wl);
            let min_h = 100.0_f32.min(hl);
            let mut x = x0;
            let mut y = y0;
            let mut w = w0;
            let mut h = h0;
            match dir.dx() {
                -1 => {
                    let hi = (x0 + w0 - min_w).max(0.0);
                    let nx = clamp_f((x0 + dx).round(), 0.0, hi);
                    x = nx;
                    w = x0 + w0 - nx;
                }
                1 => {
                    let lo = min_w.min((wl - x0).max(0.0));
                    let hi = (wl - x0).max(lo);
                    w = clamp_f((w0 + dx).round(), lo, hi);
                }
                _ => {}
            }
            match dir.dy() {
                -1 => {
                    let hi = (y0 + h0 - min_h).max(0.0);
                    let ny = clamp_f((y0 + dy).round(), 0.0, hi);
                    y = ny;
                    h = y0 + h0 - ny;
                }
                1 => {
                    let lo = min_h.min((hl - y0).max(0.0));
                    let hi = (hl - y0).max(lo);
                    h = clamp_f((h0 + dy).round(), lo, hi);
                }
                _ => {}
            }
            (x, y, w, h)
        }
    }
}

fn field_value(rc: &RegionConfig, f: Field) -> f32 {
    match f {
        Field::BgOpacity => rc.background_opacity,
        Field::ShOpacity => rc.shadow_opacity,
        Field::ShBlur => rc.shadow_blur,
        Field::ShOffX => rc.shadow_offset_x,
        Field::ShOffY => rc.shadow_offset_y,
    }
}

fn set_field(rc: &mut RegionConfig, f: Field, v: f32) {
    match f {
        Field::BgOpacity => rc.background_opacity = v,
        Field::ShOpacity => rc.shadow_opacity = v,
        Field::ShBlur => rc.shadow_blur = v,
        Field::ShOffX => rc.shadow_offset_x = v,
        Field::ShOffY => rc.shadow_offset_y = v,
    }
}

/// One stepper press (`dir` = -1 or +1): rounded to sensible precision and
/// clamped. font_size is handled separately (integer, step 2).
fn stepped(f: Field, cur: f32, dir: i32) -> f32 {
    let d = dir as f32;
    match f {
        Field::BgOpacity | Field::ShOpacity => {
            round_to(clamp_f(cur + 0.05 * d, 0.0, 1.0), 2)
        }
        Field::ShBlur => clamp_f((cur + d).round(), 0.0, 16.0),
        Field::ShOffX | Field::ShOffY => round_to(clamp_f(cur + 0.5 * d, -8.0, 8.0), 1),
    }
}

fn field_disabled(rc: &RegionConfig, f: Field, dir: i32) -> bool {
    if f.is_shadow() && !rc.shadow_enabled {
        return true;
    }
    let v = field_value(rc, f);
    let eps = 1e-4;
    match f {
        Field::BgOpacity | Field::ShOpacity => {
            if dir < 0 {
                v <= eps
            } else {
                v >= 1.0 - eps
            }
        }
        Field::ShBlur => {
            if dir < 0 {
                v <= eps
            } else {
                v >= 16.0 - eps
            }
        }
        Field::ShOffX | Field::ShOffY => {
            if dir < 0 {
                v <= -8.0 + eps
            } else {
                v >= 8.0 - eps
            }
        }
    }
}

fn field_value_text(f: Field, rc: &RegionConfig) -> String {
    let v = field_value(rc, f);
    match f {
        Field::BgOpacity | Field::ShOpacity => format!("{:.0}%", (v * 100.0).round()),
        Field::ShBlur => format!("{:.0} px", v),
        Field::ShOffX | Field::ShOffY => format!("{:.1} px", v),
    }
}

fn font_disabled(rc: &RegionConfig, plus: bool) -> bool {
    if plus {
        rc.font_size.round() >= 96.0
    } else {
        rc.font_size.round() <= 16.0
    }
}

/// One press of a region's "延迟消失" stepper: +/− 100 ms, clamped to
/// 0..=60 000 ms. Kept as an integer; never touches the global `delay_ms`.
fn linger_stepped(cur_ms: u32, dir: i32) -> u32 {
    let v = cur_ms as i64 + LINGER_STEP_MS * dir as i64;
    v.clamp(0, LINGER_MAX_MS) as u32
}

fn linger_disabled(ms: u32, dir: i32) -> bool {
    if dir < 0 {
        ms == 0
    } else {
        ms as i64 >= LINGER_MAX_MS
    }
}

/// "1.0 s" style label for the linger stepper (0.1 s resolution).
fn linger_text(ms: u32) -> String {
    format!("{:.1} s", ms as f32 / 1000.0)
}

/// One press of the music-only "显示歌词条数" stepper: ±1 entry, clamped to
/// `MIN_LYRIC_LINES..=MAX_LYRIC_LINES` (1..=7).
fn lyric_stepped(cur: u32, dir: i32) -> u32 {
    let v = cur as i64 + dir as i64;
    v.clamp(MIN_LYRIC_LINES as i64, MAX_LYRIC_LINES as i64) as u32
}

fn lyric_disabled(lines: u32, dir: i32) -> bool {
    if dir < 0 {
        lines <= MIN_LYRIC_LINES
    } else {
        lines >= MAX_LYRIC_LINES
    }
}

/// "3 条" style value shown between the − / + buttons.
fn lyric_text(lines: u32) -> String {
    format!("{lines} 条")
}

/// `Config.enabled_kinds` after flipping `key`, in canonical order
/// (radio, music, npc, police). `None` means the flip would leave no category
/// enabled — the last selected category cannot be switched off.
fn toggled_kinds(cfg: &Config, key: RegionKey) -> Option<Vec<String>> {
    let mut on = [false; 4];
    for k in RegionKey::ALL {
        on[k.index()] = cfg.is_region_enabled(k);
    }
    on[key.index()] = !on[key.index()];
    if !on.iter().any(|v| *v) {
        return None;
    }
    Some(
        RegionKey::ALL
            .iter()
            .filter(|k| on[k.index()])
            .map(|k| k.kind_key().to_string())
            .collect(),
    )
}

/// Category toggles are disabled while recognition runs, and the last
/// remaining enabled category cannot be switched off even when unlocked.
fn category_toggle_disabled(ed: &Editor, key: RegionKey) -> bool {
    if ed.categories_locked {
        return true;
    }
    ed.draft.is_region_enabled(key) && ed.draft.enabled_region_keys().len() <= 1
}

// ---- hits ------------------------------------------------------------------

fn build_hits(ed: &Editor) -> Vec<Hit> {
    let mut hits: Vec<Hit> = Vec::new();
    let s = ed.scale;

    // Region bodies (always present, every region is draggable).
    for k in RegionKey::ALL {
        let r = region_rect(ed, k);
        hits.push(
            Hit::new(format!("region.{}.move", k.key()), r, Act::Move(k), "move")
                .label(toolbar_name(k))
                .region(k),
        );
    }

    // Handles: only for the selected region, 24×24 logical hit boxes.
    let sel_r = region_rect(ed, ed.selected);
    for d in Dir::ALL {
        let (cx, cy) = handle_center(sel_r, d);
        let hit_r = R::new(cx - 12.0 * s, cy - 12.0 * s, 24.0 * s, 24.0 * s);
        hits.push(
            Hit::new(
                format!("region.{}.resize.{}", ed.selected.key(), d.id()),
                hit_r,
                Act::Resize(ed.selected, d),
                "resize",
            )
            .label(format!("缩放手柄 {}", d.id()))
            .region(ed.selected),
        );
    }

    // Toolbars, in paint order (selected toolbar last / on top).
    for k in paint_order(ed.selected) {
        push_toolbar_hits(ed, k, &mut hits);
    }

    // Bottom global bar.
    push_bar_hits(ed, &mut hits);

    // Popover (top-most), only when open.
    if let Some(pg) = pop_geom(ed) {
        push_pop_hits(ed, &pg, &mut hits);
    }
    hits
}

fn push_toolbar_hits(ed: &Editor, k: RegionKey, out: &mut Vec<Hit>) {
    let tg = toolbar_geom(ed, k);
    let rc = ed.draft.region(k);
    push_region_inputs(ed, k, &tg, out);
    let p = format!("toolbar.{}.", k.key());
    out.push(
        Hit::new(format!("{p}bg"), tg.bg, Act::Toolbar(k, Ctl::Bg), "button")
            .label("背景")
            .region(k)
            .color(rc.background_color.as_str()),
    );
    out.push(
        Hit::new(format!("{p}text"), tg.text, Act::Toolbar(k, Ctl::Text), "button")
            .label("文字")
            .region(k)
            .color(rc.color.as_str()),
    );
    let fs_val = format!("{} px", rc.font_size.round() as i32);
    out.push(
        Hit::new(format!("{p}font.minus"), tg.font_minus, Act::Toolbar(k, Ctl::FontMinus), "stepper")
            .label("减小字号")
            .region(k)
            .value(fs_val.clone())
            .disabled(font_disabled(rc, false)),
    );
    out.push(
        Hit::new(format!("{p}font.plus"), tg.font_plus, Act::Toolbar(k, Ctl::FontPlus), "stepper")
            .label("增大字号")
            .region(k)
            .value(fs_val)
            .disabled(font_disabled(rc, true)),
    );
    out.push(
        Hit::new(format!("{p}shadow.toggle"), tg.shadow, Act::Toolbar(k, Ctl::ShadowToggle), "toggle")
            .label("阴影")
            .region(k)
            .on(rc.shadow_enabled),
    );
    out.push(
        Hit::new(format!("{p}shadow.more"), tg.more, Act::Toolbar(k, Ctl::ShadowMore), "button")
            .label("更多阴影选项")
            .region(k),
    );
    let lv = linger_text(rc.linger_ms);
    out.push(
        Hit::new(format!("{p}linger.minus"), tg.linger.minus, Act::Toolbar(k, Ctl::LingerMinus), "stepper")
            .label("减少延迟消失")
            .region(k)
            .value(lv.clone())
            .disabled(linger_disabled(rc.linger_ms, -1)),
    );
    out.push(
        Hit::new(format!("{p}linger.plus"), tg.linger.plus, Act::Toolbar(k, Ctl::LingerPlus), "stepper")
            .label("增加延迟消失")
            .region(k)
            .value(lv)
            .disabled(linger_disabled(rc.linger_ms, 1)),
    );
    if k == RegionKey::Music && ed.selected == RegionKey::Music {
        let lv = lyric_text(rc.lyric_lines);
        out.push(
            Hit::new(format!("{p}lyrics.minus"), tg.lyrics.minus, Act::Toolbar(k, Ctl::LyricMinus), "stepper")
                .label("减少显示歌词条数")
                .region(k)
                .value(lv.clone())
                .disabled(lyric_disabled(rc.lyric_lines, -1)),
        );
        out.push(
            Hit::new(format!("{p}lyrics.plus"), tg.lyrics.plus, Act::Toolbar(k, Ctl::LyricPlus), "stepper")
                .label("增加显示歌词条数")
                .region(k)
                .value(lv)
                .disabled(lyric_disabled(rc.lyric_lines, 1)),
        );
    }
}

fn push_bar_hits(ed: &Editor, out: &mut Vec<Hit>) {
    if dragging(ed) { return; }
    let b = bar_geom(ed);
    push_bar_inputs(ed, &b, out);
    if ed.folded { return; }
    out.push(Hit::new("editor.restore_defaults".into(), b.restore, Act::Bottom(BotCtl::Restore), "button").label("恢复默认"));
    out.push(Hit::new("editor.cancel".into(), b.cancel, Act::Bottom(BotCtl::Cancel), "button").label("取消"));
    out.push(Hit::new("editor.save".into(), b.save, Act::Bottom(BotCtl::Save), "button").label("保存并关闭"));
    for (i, m) in MODES.into_iter().enumerate() {
        out.push(
            Hit::new(format!("editor.mode.{}", mode_id(m)), b.mode_segs[i], Act::Bottom(BotCtl::Mode(m)), "segment")
                .label(mode_label(m))
                .on(ed.draft.mode == m),
        );
    }
    for k in RegionKey::ALL {
        out.push(
            Hit::new(
                format!("editor.category.{}", k.kind_key()),
                b.categories[k.index()],
                Act::Bottom(BotCtl::Category(k)),
                "toggle",
            )
            .label(toolbar_name(k))
            .on(ed.draft.is_region_enabled(k))
            .disabled(category_toggle_disabled(ed, k)),
        );
    }
    if ed.categories_locked {
        out.push(
            Hit::new(
                "editor.categories.hint".into(),
                b.categories_hint,
                Act::Bottom(BotCtl::CategoryHint),
                "note",
            )
            .label(CAT_HINT)
            .disabled(true),
        );
    }
    let op = ed.draft.opacity;
    let opv = format!("{:.0}%", (op * 100.0).round());
    out.push(
        Hit::new("editor.opacity.minus".into(), b.opacity.minus, Act::Bottom(BotCtl::Opacity(-1)), "stepper")
            .label("减小整体不透明度")
            .value(opv.clone())
            .disabled(op <= 0.2001),
    );
    out.push(
        Hit::new("editor.opacity.plus".into(), b.opacity.plus, Act::Bottom(BotCtl::Opacity(1)), "stepper")
            .label("增大整体不透明度")
            .value(opv)
            .disabled(op >= 0.9999),
    );
    let d = ed.draft.delay_ms;
    let dv = format!("{d} ms");
    out.push(
        Hit::new("editor.delay.minus".into(), b.delay.minus, Act::Bottom(BotCtl::Delay(-1)), "stepper")
            .label("减少字幕延迟")
            .value(dv.clone())
            .disabled(d <= 0),
    );
    out.push(
        Hit::new("editor.delay.plus".into(), b.delay.plus, Act::Bottom(BotCtl::Delay(1)), "stepper")
            .label("增加字幕延迟")
            .value(dv)
            .disabled(d >= 2000),
    );
}

fn push_pop_hits(ed: &Editor, pg: &PopGeom, out: &mut Vec<Hit>) {
    let k = ed.selected;
    let rc = ed.draft.region(k);
    let (pal, names): (&[&str; 12], &[&str; 12]) = match pg.kind {
        PopKind::Bg => (&BG_PALETTE, &BG_NAMES),
        PopKind::Text => (&TEXT_PALETTE, &TEXT_NAMES),
        PopKind::Shadow => (&SHADOW_PALETTE, &SHADOW_NAMES),
    };
    let cur = match pg.kind {
        PopKind::Bg => rc.background_color.as_str(),
        PopKind::Text => rc.color.as_str(),
        PopKind::Shadow => rc.shadow_color.as_str(),
    };
    for i in 0..12 {
        let mut h = Hit::new(
            format!("{}.swatch.{}", pg.kind.id(), i),
            pg.swatches[i],
            Act::Pop(k, PopCtl::Swatch(i)),
            "swatch",
        )
        .label(names[i])
        .region(k)
        .color(pal[i])
        .on(cur.eq_ignore_ascii_case(pal[i]));
        if pg.kind == PopKind::Shadow && !rc.shadow_enabled {
            h = h.disabled(true);
        }
        out.push(h);
    }
    if let Some(en) = pg.enabled {
        out.push(
            Hit::new("shadowpop.enabled".into(), en, Act::Pop(k, PopCtl::EnableShadow), "toggle")
                .label("启用阴影")
                .region(k)
                .on(rc.shadow_enabled),
        );
    }
    for (field, row) in &pg.rows {
        let n = Number::Style(k, *field);
        out.push(Hit::new(format!("{}.value", field.id()), between(row.minus, row.plus),
            Act::Pop(k, PopCtl::Edit(n)), "input").label(field.label()).region(k)
            .value(n.value(&ed.draft)).disabled(field.is_shadow() && !rc.shadow_enabled));
        for dir in [-1i32, 1i32] {
            let rect = if dir < 0 { row.minus } else { row.plus };
            let dis = field_disabled(rc, *field, dir);
            let mut h = Hit::new(
                format!("{}.{}", field.id(), if dir < 0 { "minus" } else { "plus" }),
                rect,
                Act::Pop(k, PopCtl::Step(*field, dir)),
                "stepper",
            )
            .label(field.label())
            .region(k)
            .value(field_value_text(*field, rc));
            if dis {
                h = h.disabled(true);
            }
            out.push(h);
        }
    }
}

/// Top-most enabled control under the pointer, respecting layer priority:
/// popover → bottom bar → selected toolbar → other toolbars → handles →
/// region bodies. `None` when the pointer is over blank space, over a
/// toolbar/bar background, over a disabled control or outside an open popover.
fn hit_test(ed: &Editor, mx: f32, my: f32) -> Option<Hit> {
    let hits = build_hits(ed);
    if let Some(pg) = pop_geom(ed) {
        if pg.rect.contains(mx, my) {
            return hits
                .iter()
                .find(|h| {
                    matches!(h.act, Act::Pop(..)) && !h.disabled && h.rect.contains(mx, my)
                })
                .cloned();
        }
        return None;
    }
    if bar_geom(ed).rect.contains(mx, my) {
        return hits
            .iter()
            .find(|h| {
                matches!(h.act, Act::Bottom(_)) && !h.disabled && h.rect.contains(mx, my)
            })
            .cloned();
    }
    for k in top_hit_order(ed.selected) {
        if toolbar_geom(ed, k).rect.contains(mx, my) {
            return hits
                .iter()
                .find(|h| {
                    matches!(h.act, Act::Toolbar(kk, _) if kk == k)
                        && !h.disabled
                        && h.rect.contains(mx, my)
                })
                .cloned();
        }
    }
    if let Some(h) = hits.iter().find(|h| {
        matches!(h.act, Act::Resize(kk, _) if kk == ed.selected) && h.rect.contains(mx, my)
    }) {
        return Some(h.clone());
    }
    for k in top_hit_order(ed.selected) {
        if region_rect(ed, k).contains(mx, my) {
            return hits
                .iter()
                .find(|h| h.act == Act::Move(k) && h.rect.contains(mx, my))
                .cloned();
        }
    }
    None
}

// ---- interactions ----------------------------------------------------------

fn start_drag(ed: &mut Editor, key: RegionKey, mode: DragMode, mx: f32, my: f32) {
    let rc = ed.draft.region(key);
    ed.drag = Some(DragState {
        key,
        mode,
        start_mx: mx,
        start_my: my,
        x0: rc.x,
        y0: rc.y,
        w0: rc.width,
        h0: rc.height,
        active: false,
    });
    ed.hover = None;
}

fn update_drag(ed: &mut Editor, mx: f32, my: f32) -> bool {
    let Some(d) = ed.drag.clone() else {
        return false;
    };
    let s = ed.scale;
    if !d.active {
        if (mx - d.start_mx).abs() < 3.0 * s && (my - d.start_my).abs() < 3.0 * s {
            return false;
        }
    }
    let wl = ed.cw / s;
    let hl = ed.ch / s;
    let dx = (mx - d.start_mx) / s;
    let dy = (my - d.start_my) / s;
    let (nx, ny, nw, nh) = drag_geometry(d.mode, d.x0, d.y0, d.w0, d.h0, dx, dy, wl, hl);
    let rc = ed.draft.region_mut(d.key);
    rc.x = nx;
    rc.y = ny;
    rc.width = nw;
    rc.height = nh;
    if let Some(st) = ed.drag.as_mut() {
        st.active = true;
    }
    ed.hover = None;
    true
}

fn toggle_pop(ed: &mut Editor, k: RegionKey, kind: PopKind) {
    if let Some(p) = ed.popover {
        if p.key == k && p.kind == kind {
            ed.popover = None;
            return;
        }
    }
    let tg = toolbar_geom(ed, k);
    let anchor = match kind {
        PopKind::Bg => tg.bg,
        PopKind::Text => tg.text,
        PopKind::Shadow => tg.more,
    };
    ed.selected = k;
    ed.popover = Some(PopoverState { kind, anchor, toolbar: tg.rect, key: k });
}

fn finish(ed: &mut Editor, save: bool) -> EditorOutcome {
    ed.open = false;
    ed.drag = None;
    ed.popover = None;
    ed.hover = None;
    ed.render = None;
    if save {
        let wl = ed.cw / ed.scale;
        let hl = ed.ch / ed.scale;
        clamp_all_geometry(&mut ed.draft, wl, hl);
        ed.draft.sanitize();
        EditorOutcome::Saved(ed.draft.clone())
    } else {
        EditorOutcome::Cancelled
    }
}

/// Apply a control action. Returns `Some(outcome)` when the editor finished.
fn dispatch(ed: &mut Editor, act: &Act) -> Option<EditorOutcome> {
    match *act {
        Act::Toolbar(k, ctl) => {
            ed.selected = k;
            match ctl {
                Ctl::Edit(n) => begin_number(ed, n),
                Ctl::Bg => toggle_pop(ed, k, PopKind::Bg),
                Ctl::Text => toggle_pop(ed, k, PopKind::Text),
                Ctl::FontMinus => {
                    let rc = ed.draft.region_mut(k);
                    rc.font_size = (rc.font_size.round() - 2.0).clamp(16.0, 96.0);
                }
                Ctl::FontPlus => {
                    let rc = ed.draft.region_mut(k);
                    rc.font_size = (rc.font_size.round() + 2.0).clamp(16.0, 96.0);
                }
                Ctl::ShadowToggle => {
                    let rc = ed.draft.region_mut(k);
                    rc.shadow_enabled = !rc.shadow_enabled;
                }
                Ctl::ShadowMore => toggle_pop(ed, k, PopKind::Shadow),
                Ctl::LingerMinus => {
                    let rc = ed.draft.region_mut(k);
                    rc.linger_ms = linger_stepped(rc.linger_ms, -1);
                }
                Ctl::LingerPlus => {
                    let rc = ed.draft.region_mut(k);
                    rc.linger_ms = linger_stepped(rc.linger_ms, 1);
                }
                Ctl::LyricMinus => {
                    if k == RegionKey::Music {
                        let rc = ed.draft.region_mut(k);
                        rc.lyric_lines = lyric_stepped(rc.lyric_lines, -1);
                    }
                }
                Ctl::LyricPlus => {
                    if k == RegionKey::Music {
                        let rc = ed.draft.region_mut(k);
                        rc.lyric_lines = lyric_stepped(rc.lyric_lines, 1);
                    }
                }
            }
            None
        }
        Act::Pop(k, pctl) => {
            ed.selected = k;
            match pctl {
                PopCtl::Edit(n) => begin_number(ed, n),
                PopCtl::EnableShadow => {
                    let rc = ed.draft.region_mut(k);
                    rc.shadow_enabled = !rc.shadow_enabled;
                }
                PopCtl::Swatch(i) => {
                    let i = i.min(11);
                    match ed.popover.map(|p| p.kind) {
                        Some(PopKind::Bg) => {
                            ed.draft.region_mut(k).background_color = BG_PALETTE[i].to_string();
                        }
                        Some(PopKind::Text) => {
                            ed.draft.region_mut(k).color = TEXT_PALETTE[i].to_string();
                            ed.popover = None;
                        }
                        Some(PopKind::Shadow) => {
                            if ed.draft.region(k).shadow_enabled {
                                ed.draft.region_mut(k).shadow_color = SHADOW_PALETTE[i].to_string();
                            }
                        }
                        None => {}
                    }
                }
                PopCtl::Step(field, dir) => {
                    if !field_disabled(ed.draft.region(k), field, dir) {
                        let rc = ed.draft.region_mut(k);
                        let nv = stepped(field, field_value(rc, field), dir);
                        set_field(rc, field, nv);
                    }
                }
            }
            None
        }
        Act::Bottom(ctl) => {
            match ctl {
                BotCtl::Edit(n) => begin_number(ed, n),
                BotCtl::Fold => ed.folded = !ed.folded,
                BotCtl::Restore => {
                    let wl = ed.cw / ed.scale;
                    let hl = ed.ch / ed.scale;
                    // While recognition runs the category selection is locked,
                    // so "恢复默认" resets everything else but keeps it.
                    let locked_kinds = if ed.categories_locked {
                        Some(ed.draft.enabled_kinds.clone())
                    } else {
                        None
                    };
                    ed.draft = Config::default();
                    clamp_all_geometry(&mut ed.draft, wl, hl);
                    if let Some(kinds) = locked_kinds {
                        ed.draft.enabled_kinds = kinds;
                    }
                    ed.popover = None;
                    ed.drag = None;
                    ed.hover = None;
                }
                BotCtl::Cancel => return Some(finish(ed, false)),
                BotCtl::Save => return Some(finish(ed, true)),
                BotCtl::Mode(m) => ed.draft.mode = m,
                BotCtl::Opacity(d) => {
                    ed.draft.opacity = round_to((ed.draft.opacity + 0.05 * d as f32).clamp(0.20, 1.0), 2);
                }
                BotCtl::Delay(d) => {
                    ed.draft.delay_ms = (ed.draft.delay_ms + 50 * d).clamp(0, 2000);
                }
                BotCtl::Category(k) => {
                    if !ed.categories_locked {
                        if let Some(next) = toggled_kinds(&ed.draft, k) {
                            ed.draft.enabled_kinds = next;
                        }
                    }
                }
                BotCtl::Preset(preset) => {
                    if !ed.categories_locked {
                        ed.draft.enabled_kinds = preset.kinds().iter().map(|k| k.to_string()).collect();
                    }
                }
                BotCtl::CategoryHint => {}
            }
            None
        }
        _ => None,
    }
}

fn on_mouse_down(ed: &mut Editor, mx: f32, my: f32) -> Option<EditorOutcome> {
    commit_number(ed);
    let hits = build_hits(ed);

    // 1. An open popover is modal: clicks inside it go to its controls only;
    //    clicks outside close it and are consumed — except toolbar and global buttons,
    //    which close the old popover and perform their own action.
    if let Some(pg) = pop_geom(ed) {
        if pg.rect.contains(mx, my) {
            if let Some(h) = hits
                .iter()
                .find(|h| matches!(h.act, Act::Pop(..)) && h.rect.contains(mx, my))
            {
                if !h.disabled {
                    return dispatch(ed, &h.act);
                }
            }
            return None;
        }
        ed.popover = None;
        if !bar_geom(ed).rect.contains(mx, my) {
            return toolbar_button_at(&hits, ed.selected, mx, my)
                .filter(|h| !h.disabled)
                .and_then(|h| dispatch(ed, &h.act));
        }
    }

    // 2. Bottom bar (it sits above cards/handles).
    if bar_geom(ed).rect.contains(mx, my) {
        if let Some(h) = hits
            .iter()
            .find(|h| matches!(h.act, Act::Bottom(_)) && h.rect.contains(mx, my))
        {
            if !h.disabled {
                return dispatch(ed, &h.act);
            }
        }
        return None;
    }

    // 3. Toolbars: selected one first, then the others.
    for k in top_hit_order(ed.selected) {
        if toolbar_geom(ed, k).rect.contains(mx, my) {
            if let Some(h) = hits
                .iter()
                .find(|h| matches!(h.act, Act::Toolbar(kk, _) if kk == k) && h.rect.contains(mx, my))
            {
                if !h.disabled {
                    return dispatch(ed, &h.act);
                }
            }
            return None;
        }
    }

    // 4. Handles of the selected region.
    if let Some(h) = hits
        .iter()
        .find(|h| matches!(h.act, Act::Resize(kk, _) if kk == ed.selected) && h.rect.contains(mx, my))
    {
        if let Act::Resize(k, d) = h.act {
            ed.selected = k;
            start_drag(ed, k, DragMode::Resize(d), mx, my);
        }
        return None;
    }

    // 5. Region bodies, top-most first (selected region first).
    for k in top_hit_order(ed.selected) {
        if region_rect(ed, k).contains(mx, my) {
            ed.selected = k;
            start_drag(ed, k, DragMode::Move, mx, my);
            return None;
        }
    }
    None
}

fn toolbar_button_at<'a>(hits: &'a [Hit], selected: RegionKey, mx: f32, my: f32) -> Option<&'a Hit> {
    for k in top_hit_order(selected) {
        if let Some(h) = hits
            .iter()
            .find(|h| matches!(h.act, Act::Toolbar(kk, _) if kk == k) && h.rect.contains(mx, my))
        {
            return Some(h);
        }
    }
    None
}

// ---- cursor helpers --------------------------------------------------------

fn apply_cursor(kind: CursorKind) {
    let name = match kind {
        CursorKind::Arrow => IDC_ARROW,
        CursorKind::Hand => IDC_HAND,
        CursorKind::SizeAll => IDC_SIZEALL,
        CursorKind::SizeNS => IDC_SIZENS,
        CursorKind::SizeWE => IDC_SIZEWE,
        CursorKind::SizeNWSE => IDC_SIZENWSE,
        CursorKind::SizeNESW => IDC_SIZENESW,
    };
    unsafe {
        if let Ok(h) = LoadCursorW(None, name) {
            SetCursor(Some(h));
        }
    }
}

fn cursor_for_hit(ed: &Editor, hit: Option<&Hit>) -> CursorKind {
    match hit.map(|h| &h.act) {
        Some(Act::Move(k)) => {
            if *k == ed.selected {
                CursorKind::SizeAll
            } else {
                CursorKind::Hand
            }
        }
        Some(Act::Resize(_, d)) => match (d.dx(), d.dy()) {
            (-1, -1) | (1, 1) => CursorKind::SizeNWSE,
            (1, -1) | (-1, 1) => CursorKind::SizeNESW,
            (0, _) => CursorKind::SizeNS,
            _ => CursorKind::SizeWE,
        },
        _ => CursorKind::Arrow,
    }
}

/// Stores the cursor for the hit in `ed.cursor`. The actual `SetCursor` call is
/// made by the window procedure *after* the state lock has been dropped
/// (`SetCursor` can synchronously send `WM_SETCURSOR` back to the window).
fn set_cursor_for(ed: &mut Editor, hit: Option<&Hit>) -> CursorKind {
    let c = cursor_for_hit(ed, hit);
    ed.cursor = c;
    c
}

// ---- snapshot --------------------------------------------------------------

fn num(v: f32) -> Value {
    json!(((v as f64) * 100.0).round() / 100.0)
}

fn hit_json(h: &Hit) -> Value {
    let mut m = Map::new();
    m.insert("id".into(), json!(h.id));
    m.insert("window".into(), json!("editor"));
    m.insert("x".into(), num(h.rect.x));
    m.insert("y".into(), num(h.rect.y));
    m.insert("w".into(), num(h.rect.w));
    m.insert("h".into(), num(h.rect.h));
    if let Some(l) = &h.label {
        m.insert("label".into(), json!(l));
    }
    m.insert("kind".into(), json!(h.kind));
    if let Some(k) = h.region {
        m.insert("region".into(), json!(k.key()));
    }
    if let Some(c) = &h.color {
        m.insert("color".into(), json!(c));
    }
    if let Some(on) = h.on {
        m.insert("on".into(), json!(on));
    }
    if let Some(v) = &h.value {
        m.insert("value".into(), json!(v));
    }
    if h.disabled {
        m.insert("disabled".into(), json!(true));
    }
    Value::Object(m)
}

fn snapshot(ed: &Editor) -> Value {
    let mut wr = RECT::default();
    let got = unsafe { GetWindowRect(ed.hwnd, &mut wr) }.is_ok() && wr.right > wr.left && wr.bottom > wr.top;
    let (l, t, r, b) = if got {
        (wr.left, wr.top, wr.right, wr.bottom)
    } else {
        (ed.work.left, ed.work.top, ed.work.right, ed.work.bottom)
    };
    let hits: Vec<Value> = build_hits(ed).iter().map(hit_json).collect();
    let draft = clean_json_numbers(serde_json::to_value(&ed.draft).unwrap_or(Value::Null));
    json!({
        "window_rect": [l, t, r, b],
        "editor_rect": [l, t, r, b],
        "client": [ed.cw.round() as i64, ed.ch.round() as i64],
        "draft": draft,
        "hits": hits,
        "popover": ed.popover.map(|p| p.kind.id()),
        "selected": ed.selected.key(),
        "editor_hwnd": ed.hwnd.0 as isize as i64,
        "open": true,
    })
}

/// `serde_json` widens `f32` fields to `f64`, which turns 0.81 into
/// 0.8100000023…; present tidy decimals to API consumers (integer fields and
/// the real `Config`/`draft` values stay untouched).
fn clean_json_numbers(v: Value) -> Value {
    match v {
        Value::Number(n) => {
            if n.is_i64() || n.is_u64() {
                return Value::Number(n);
            }
            match n.as_f64() {
                Some(x) => {
                    let r = (x * 10_000.0).round() / 10_000.0;
                    serde_json::Number::from_f64(r).map(Value::Number).unwrap_or(Value::Null)
                }
                None => Value::Number(n),
            }
        }
        Value::Array(a) => Value::Array(a.into_iter().map(clean_json_numbers).collect()),
        Value::Object(m) => {
            Value::Object(m.into_iter().map(|(k, v)| (k, clean_json_numbers(v))).collect())
        }
        other => other,
    }
}

// ---- Direct2D canvas helpers ----------------------------------------------

struct Txt {
    layout: IDWriteTextLayout,
    w: f32,
    h: f32,
}

struct Canvas<'a> {
    rt: &'a ID2D1DCRenderTarget,
    dw: &'a IDWriteFactory,
    brush: ID2D1SolidColorBrush,
    stroke: ID2D1StrokeStyle,
    s: f32,
    w: f32,
    h: f32,
}

impl<'a> Canvas<'a> {
    fn set(&self, c: D2D1_COLOR_F) {
        unsafe {
            let _ = self.brush.SetColor(&c);
        }
    }
    fn fill_rect(&self, r: R, c: D2D1_COLOR_F) {
        unsafe {
            self.set(c);
            let d = D2D_RECT_F { left: r.x, top: r.y, right: r.r(), bottom: r.b() };
            let _ = self.rt.FillRectangle(&d, &self.brush);
        }
    }
    fn fill_rr(&self, r: R, radius: f32, c: D2D1_COLOR_F) {
        unsafe {
            self.set(c);
            let rad = radius.max(0.0).min(r.w * 0.5).min(r.h * 0.5);
            let rr = rr(r, rad);
            let _ = self.rt.FillRoundedRectangle(&rr, &self.brush);
        }
    }
    fn stroke_rr(&self, r: R, radius: f32, c: D2D1_COLOR_F, width: f32) {
        unsafe {
            self.set(c);
            let rad = radius.max(0.0).min(r.w * 0.5).min(r.h * 0.5);
            let rr = rr(r, rad);
            let _ = self.rt.DrawRoundedRectangle(&rr, &self.brush, width, None);
        }
    }
    fn fill_circle(&self, cx: f32, cy: f32, radius: f32, c: D2D1_COLOR_F) {
        unsafe {
            self.set(c);
            let e = D2D1_ELLIPSE {
                point: Vector2::new(cx, cy),
                radiusX: radius.max(0.0),
                radiusY: radius.max(0.0),
            };
            let _ = self.rt.FillEllipse(&e, &self.brush);
        }
    }
    fn stroke_circle(&self, cx: f32, cy: f32, radius: f32, width: f32, c: D2D1_COLOR_F) {
        unsafe {
            self.set(c);
            let e = D2D1_ELLIPSE {
                point: Vector2::new(cx, cy),
                radiusX: radius.max(0.0),
                radiusY: radius.max(0.0),
            };
            let _ = self.rt.DrawEllipse(&e, &self.brush, width, None);
        }
    }
    fn line(&self, x1: f32, y1: f32, x2: f32, y2: f32, c: D2D1_COLOR_F, width: f32) {
        unsafe {
            self.set(c);
            let _ = self
                .rt
                .DrawLine(Vector2::new(x1, y1), Vector2::new(x2, y2), &self.brush, width, &self.stroke);
        }
    }
    fn polyline(&self, pts: &[(f32, f32)], c: D2D1_COLOR_F, width: f32) {
        for w in pts.windows(2) {
            self.line(w[0].0, w[0].1, w[1].0, w[1].1, c, width);
        }
    }

    /// Soft shadow approximated by nested translucent rounded rectangles.
    fn soft_shadow(&self, r: R, radius: f32, dy: f32, blur: f32, rgb: Rgb, alpha: f32) {
        let layers = 7;
        for i in (0..layers).rev() {
            let t = (i as f32 + 1.0) / layers as f32;
            let grow = blur * t * 0.5;
            let a = alpha * 0.22 * (1.0 - 0.55 * t);
            let rr = R::new(r.x - grow, r.y - grow + dy, r.w + grow * 2.0, r.h + grow * 2.0);
            self.fill_rr(rr, radius + grow, col(rgb, a));
        }
    }

    fn fill_grad_rr(&self, r: R, radius: f32, top: D2D1_COLOR_F, bottom: D2D1_COLOR_F) {
        unsafe {
            let stops = [
                D2D1_GRADIENT_STOP { position: 0.0, color: top },
                D2D1_GRADIENT_STOP { position: 1.0, color: bottom },
            ];
            let Ok(coll) = self.rt.CreateGradientStopCollection(&stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP) else {
                self.fill_rr(r, radius, top);
                return;
            };
            let props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                startPoint: Vector2::new(r.x, r.y),
                endPoint: Vector2::new(r.x, r.b()),
            };
            let Ok(gb) = self.rt.CreateLinearGradientBrush(&props, None, &coll) else {
                self.fill_rr(r, radius, top);
                return;
            };
            let rad = radius.max(0.0).min(r.w * 0.5).min(r.h * 0.5);
            let rr = rr(r, rad);
            let _ = self.rt.FillRoundedRectangle(&rr, &gb);
        }
    }

    fn format(
        &self,
        size: f32,
        bold: bool,
        align: DWRITE_TEXT_ALIGNMENT,
        wrap: bool,
    ) -> Result<IDWriteTextFormat, String> {
        unsafe {
            let fam = wide(FONT_FAMILY);
            let fmt = self
                .dw
                .CreateTextFormat(
                    PCWSTR(fam.as_ptr()),
                    None,
                    if bold { DWRITE_FONT_WEIGHT_BOLD } else { DWRITE_FONT_WEIGHT_NORMAL },
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    size.max(1.0),
                    w!("zh-CN"),
                )
                .map_err(|e| format!("CreateTextFormat: {e}"))?;
            let _ = fmt.SetTextAlignment(align);
            let _ = fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);
            let _ = fmt.SetWordWrapping(if wrap {
                DWRITE_WORD_WRAPPING_WRAP
            } else {
                DWRITE_WORD_WRAPPING_NO_WRAP
            });
            let _ = fmt.SetLineSpacing(
                DWRITE_LINE_SPACING_METHOD_UNIFORM,
                (size * 1.34).max(1.0),
                size * 1.04,
            );
            Ok(fmt)
        }
    }

    fn layout_with(
        &self,
        text: &str,
        size: f32,
        bold: bool,
        max_w: f32,
        max_h: f32,
        center: bool,
        wrap: bool,
    ) -> Result<Txt, String> {
        unsafe {
            let align = if center { DWRITE_TEXT_ALIGNMENT_CENTER } else { DWRITE_TEXT_ALIGNMENT_LEADING };
            let fmt = self.format(size, bold, align, wrap)?;
            // Preview layouts are measured from their top edge (their max
            // height is effectively unbounded); `format` centres vertically
            // only for the fixed-height single-line labels drawn by `text_in`.
            let _ = fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_NEAR);
            let units = utext(text);
            let lay = self
                .dw
                .CreateTextLayout(&units, &fmt, max_w.max(1.0), max_h.max(1.0))
                .map_err(|e| format!("CreateTextLayout: {e}"))?;
            if let Ok(ell) = self.dw.CreateEllipsisTrimmingSign(&fmt) {
                let trim = DWRITE_TRIMMING {
                    granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                    delimiter: 0,
                    delimiterCount: 0,
                };
                let _ = lay.SetTrimming(&trim, &ell);
            }
            let mut m = DWRITE_TEXT_METRICS::default();
            let _ = lay.GetMetrics(&mut m);
            Ok(Txt { layout: lay, w: m.width, h: m.height })
        }
    }

    /// Single-line text vertically centred in `rect`.
    fn text_in(
        &self,
        text: &str,
        rect: R,
        size: f32,
        bold: bool,
        color: D2D1_COLOR_F,
        align: DWRITE_TEXT_ALIGNMENT,
    ) -> Result<(), String> {
        unsafe {
            let fmt = self.format(size, bold, align, false)?;
            let units = utext(text);
            let lay = self
                .dw
                .CreateTextLayout(&units, &fmt, rect.w.max(1.0), rect.h.max(1.0))
                .map_err(|e| format!("CreateTextLayout: {e}"))?;
            if let Ok(ell) = self.dw.CreateEllipsisTrimmingSign(&fmt) {
                let trim = DWRITE_TRIMMING {
                    granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                    delimiter: 0,
                    delimiterCount: 0,
                };
                let _ = lay.SetTrimming(&trim, &ell);
            }
            self.set(color);
            let _ = self.rt.DrawTextLayout(
                Vector2::new(rect.x, rect.y),
                &lay,
                &self.brush,
                D2D1_DRAW_TEXT_OPTIONS_NONE,
            );
            Ok(())
        }
    }

    fn measure(&self, text: &str, size: f32, bold: bool) -> f32 {
        match self.layout_with(text, size, bold, 4000.0, size * 4.0, false, false) {
            Ok(t) => t.w,
            Err(_) => text.chars().count() as f32 * size * 0.9,
        }
    }
}

use windows::Win32::Graphics::Direct2D::D2D1_ELLIPSE;

fn rr(r: R, radius: f32) -> D2D1_ROUNDED_RECT {
    D2D1_ROUNDED_RECT {
        rect: D2D_RECT_F { left: r.x, top: r.y, right: r.r(), bottom: r.b() },
        radiusX: radius,
        radiusY: radius,
    }
}

// ---- shadow sampling -------------------------------------------------------

#[derive(Clone, Copy, Debug)]
struct ShSample {
    dx: f32,
    dy: f32,
    alpha: f32,
}

/// Same centre + ring sampling as `overlay.rs::shadow_samples` so the preview
/// matches the real overlay.
fn shadow_samples(rc: &RegionConfig) -> Vec<ShSample> {
    if !rc.shadow_enabled {
        return Vec::new();
    }
    let opacity = if rc.shadow_opacity.is_finite() { rc.shadow_opacity.clamp(0.0, 1.0) } else { 0.86 };
    if opacity <= 0.0 {
        return Vec::new();
    }
    let blur = if rc.shadow_blur.is_finite() { rc.shadow_blur.clamp(0.0, 16.0) } else { 2.0 };
    let ox = if rc.shadow_offset_x.is_finite() { rc.shadow_offset_x.clamp(-8.0, 8.0) } else { 1.5 };
    let oy = if rc.shadow_offset_y.is_finite() { rc.shadow_offset_y.clamp(-8.0, 8.0) } else { 2.0 };
    let ring_count: usize = if blur <= 0.0 {
        4
    } else if blur <= 4.0 {
        8
    } else if blur <= 9.0 {
        12
    } else {
        16
    };
    const CENTRE_WEIGHT: f32 = 1.0;
    const RING_WEIGHT: f32 = 0.35;
    let total_weight = CENTRE_WEIGHT + RING_WEIGHT * ring_count as f32;
    let alpha_for = |w: f32| 1.0 - (1.0 - opacity).powf(w / total_weight);
    let mut out = Vec::with_capacity(ring_count + 1);
    out.push(ShSample { dx: ox, dy: oy, alpha: alpha_for(CENTRE_WEIGHT) });
    let step = std::f32::consts::TAU / ring_count as f32;
    for i in 0..ring_count {
        let a = step * i as f32;
        out.push(ShSample {
            dx: ox + blur * a.cos(),
            dy: oy + blur * a.sin(),
            alpha: alpha_for(RING_WEIGHT),
        });
    }
    out
}

fn draw_preview_text(
    cv: &Canvas,
    layout: &IDWriteTextLayout,
    x: f32,
    y: f32,
    rgb: Rgb,
    text_alpha: f32,
    rc: &RegionConfig,
    opa: f32,
    samples: &[ShSample],
) {
    unsafe {
        if !samples.is_empty() {
            let srgb = parse_hex(&rc.shadow_color).unwrap_or((0.0, 0.0, 0.0));
            for sm in samples {
                cv.set(col(srgb, sm.alpha * opa));
                let _ = cv.rt.DrawTextLayout(
                    Vector2::new(x + sm.dx * cv.s, y + sm.dy * cv.s),
                    layout,
                    &cv.brush,
                    D2D1_DRAW_TEXT_OPTIONS_NONE,
                );
            }
        }
        cv.set(col(rgb, text_alpha * opa));
        let _ = cv.rt.DrawTextLayout(
            Vector2::new(x, y),
            layout,
            &cv.brush,
            D2D1_DRAW_TEXT_OPTIONS_NONE,
        );
    }
}

// ---- preview cards ---------------------------------------------------------

fn region_pill(cv: &Canvas, rc: &RegionConfig, x: f32, y: f32, label: &str, opa: f32) -> (f32, f32) {
    let s = cv.s;
    let fs = 13.0 * s;
    let rgb = parse_hex(&rc.color).unwrap_or((1.0, 1.0, 1.0));
    let tw = cv.measure(label, fs, true);
    let pw = tw + 18.0 * s;
    let ph = fs * 1.45 + 2.0 * s;
    cv.fill_rr(R::new(x, y, pw, ph), ph * 0.5, col(rgb, 0.17 * opa));
    let _ = cv.text_in(
        label,
        R::new(x + 9.0 * s, y + 1.0 * s, (pw - 10.0 * s).max(1.0), ph),
        fs,
        true,
        col(rgb, opa),
        DWRITE_TEXT_ALIGNMENT_LEADING,
    );
    (pw, ph)
}

fn draw_region(cv: &Canvas, ed: &Editor, k: RegionKey) -> Result<(), String> {
    let s = cv.s;
    let rc = ed.draft.region(k);
    let r = region_rect(ed, k);
    let opa = if ed.draft.opacity.is_finite() { ed.draft.opacity.clamp(0.2, 1.0) } else { 0.94 };
    let rad = 18.0 * s;
    cv.soft_shadow(r, rad, 5.0 * s, 18.0 * s, (0.0, 0.0, 0.0), 0.26);
    cv.fill_rr(r, rad, hexc(&rc.background_color, rc.background_opacity.clamp(0.0, 1.0) * opa));
    let hovered = k != ed.selected
        && ed.hover.as_deref() == Some(format!("region.{}.move", k.key()).as_str());
    cv.stroke_rr(r, rad, rgba(1.0, 1.0, 1.0, if hovered { 0.20 } else { 0.10 } * opa), 1.0 * s);
    match k {
        RegionKey::Talk => draw_caption_preview(
            cv,
            rc,
            r,
            semantic_label(k),
            "跟我上楼，别出声。",
            "Stay quiet. Follow me.",
            opa,
        )?,
        RegionKey::Npc => draw_caption_preview(
            cv,
            rc,
            r,
            semantic_label(k),
            "你也听见了吗？楼上有动静。",
            "Did you hear that? Something's upstairs.",
            opa,
        )?,
        RegionKey::Police => draw_caption_preview(
            cv,
            rc,
            r,
            semantic_label(k),
            "站住，别动！",
            "Police. Stay right there.",
            opa,
        )?,
        RegionKey::Music => {
            // The floating toolbar is painted above every region. When it sits
            // inside this card's top edge, keep the lyric column below it so
            // the extra 5/7 rows are not hidden behind the toolbar.
            let tb = toolbar_geom(ed, k);
            let mut guard = r.y;
            if tb.rect.b() > r.y && tb.rect.b() < r.y + r.h && tb.rect.x < r.r() && tb.rect.r() > r.x {
                guard = tb.rect.b() + 8.0 * s;
            }
            draw_music_preview(cv, rc, r, opa, guard)?
        }
    }
    Ok(())
}

fn draw_caption_preview(
    cv: &Canvas,
    rc: &RegionConfig,
    r: R,
    label: &str,
    main: &str,
    sec: &str,
    opa: f32,
) -> Result<(), String> {
    let s = cv.s;
    let pad_x = (30.0 * s).min(r.w * 0.10).max(4.0);
    let pad_y = (17.0 * s).min(r.h * 0.09).max(3.0);
    let text_w = (r.w - 2.0 * pad_x).max(10.0);
    let (_, pill_h) = region_pill(cv, rc, r.x + pad_x, r.y + pad_y, label, opa);
    let top = r.y + pad_y + pill_h + 7.0 * s;
    let bottom = r.y + r.h - pad_y;
    let avail = (bottom - top).max(0.0);
    if avail < 5.0 * s {
        return Ok(());
    }
    let rgb = parse_hex(&rc.color).unwrap_or((1.0, 1.0, 1.0));
    let fs0 = (rc.font_size * s).max(6.0);
    let gap = 9.0 * s;
    let mut f = 1.0f32;
    let mut main_l: Option<Txt> = None;
    let mut sec_l: Option<Txt> = None;
    for _ in 0..24 {
        let fs = (fs0 * f).max(5.0);
        let sfs = (fs * 0.72).max(4.0);
        let ml = cv.layout_with(main, fs, true, text_w, 100000.0, true, true)?;
        let sl = cv.layout_with(sec, sfs, false, text_w, 100000.0, true, true)?;
        let fits = ml.h + gap + sl.h <= avail;
        main_l = Some(ml);
        sec_l = Some(sl);
        if fits || f <= 0.34 {
            break;
        }
        f -= 0.05;
    }
    let (Some(ml), Some(sl)) = (main_l, sec_l) else {
        return Ok(());
    };
    let samples = shadow_samples(rc);
    if ml.h + gap + sl.h <= avail {
        draw_preview_text(cv, &ml.layout, r.x + pad_x, top, rgb, 0.98, rc, opa, &samples);
        draw_preview_text(cv, &sl.layout, r.x + pad_x, top + ml.h + gap, rgb, 0.80, rc, opa, &samples);
    } else {
        // Extremely small card: clip the main line to the available height.
        let fs = (fs0 * f).max(5.0);
        let ml2 = cv.layout_with(main, fs, true, text_w, avail.max(1.0), true, true)?;
        draw_preview_text(cv, &ml2.layout, r.x + pad_x, top, rgb, 0.98, rc, opa, &samples);
    }
    Ok(())
}

/// Preview slot counts for the music sample column: the highlighted MAIN+SEC
/// entry sits at slot `N / 2` (same rule as `music::focus_slot`), so
/// `above = N / 2` neighbours precede it and the rest follow below.
fn music_preview_slots(lines: u32) -> (usize, usize) {
    let n = (lines as usize).clamp(MIN_LYRIC_LINES as usize, MAX_LYRIC_LINES as usize);
    let above = n / 2;
    (above, n - 1 - above)
}

/// Vertical boxes for the preview column, in client pixels. `focus_h` is the
/// MAIN+SEC block; `above_h` is in top-to-bottom draw order (nearest last),
/// `below_h` is nearest first. The focused block stays centred on `center_y`
/// and every neighbour is stacked with its actual measured height and `gap`
/// between blocks (mirrors `overlay::lyric_slot_layout`).
/// Returns `(main_top, above_tops, below_tops)`.
fn music_preview_boxes(
    center_y: f32,
    focus_h: f32,
    above_h: &[f32],
    below_h: &[f32],
    gap: f32,
) -> (f32, Vec<f32>, Vec<f32>) {
    let main_top = center_y - focus_h * 0.5;
    let mut above_tops = vec![0.0; above_h.len()];
    let mut cursor = main_top;
    for i in (0..above_h.len()).rev() {
        let bottom = cursor - gap;
        above_tops[i] = bottom - above_h[i];
        cursor = above_tops[i];
    }
    let mut below_tops = vec![0.0; below_h.len()];
    let mut cursor = main_top + focus_h;
    for i in 0..below_h.len() {
        below_tops[i] = cursor + gap;
        cursor = below_tops[i] + below_h[i];
    }
    (main_top, above_tops, below_tops)
}

// Neighbour sample pool for the music preview (nearest first). MAIN + SEC is
// always the focus entry; only as many neighbours as `lyric_lines` asks for
// are drawn. `MAX_LYRIC_LINES / 2 == 3`, so three samples each way cover 1..=7.
const MUSIC_PREVIEW_ABOVE: [&str; 3] = [
    "把旧街的灯，留在身后",
    "雨声把站台，写得漫长",
    "谁在路灯下，等一句晚安",
];
const MUSIC_PREVIEW_BELOW: [&str; 3] = [
    "下一站，仍是未熄灭的夜",
    "心事被折成一张旧车票",
    "天亮之前，谁也没有说再见",
];

fn draw_music_preview(
    cv: &Canvas,
    rc: &RegionConfig,
    r: R,
    opa: f32,
    safe_top: f32,
) -> Result<(), String> {
    const MAIN: &str = "晚风刚好，替我说了再见";
    const SEC: &str = "The evening breeze said goodbye for me";
    let s = cv.s;
    let rgb = parse_hex(&rc.color).unwrap_or((1.0, 0.75, 0.64));
    let pad_x = (30.0 * s).min(r.w * 0.10).max(4.0);
    let pad_y = (17.0 * s).min(r.h * 0.09).max(3.0);
    let text_w = (r.w - 2.0 * pad_x).max(10.0);
    let (pill_w, pill_h) = region_pill(cv, rc, r.x + pad_x, r.y + pad_y, "音乐", opa);
    let tfs = 13.0 * s;
    let title = "夜航 · 林屿";
    let tw = cv.measure(title, tfs, false);
    let tx = r.x + pad_x + pill_w + 10.0 * s;
    let avail_tw = (r.x + r.w - pad_x - tx).max(0.0);
    if avail_tw > 4.0 * s {
        let _ = cv.text_in(
            title,
            R::new(tx, r.y + pad_y + 1.0 * s, avail_tw.min(tw + 8.0 * s), pill_h),
            tfs,
            false,
            col(rgb, 0.62 * opa),
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );
    }
    let top = (r.y + pad_y + pill_h + 8.0 * s).max(safe_top);
    let bottom = r.y + r.h - pad_y;
    if bottom - top < 8.0 * s {
        return Ok(());
    }
    let center = (top + bottom) * 0.5;
    let avail = bottom - top;
    let (n_above, n_below) = music_preview_slots(rc.lyric_lines);
    // `ABOVE` is nearest-first, while draw order is top-to-bottom: reverse the
    // selected prefix so the closest previous line sits directly above MAIN.
    let above_texts: Vec<&str> = MUSIC_PREVIEW_ABOVE[..n_above].iter().rev().copied().collect();
    let below_texts: Vec<&str> = MUSIC_PREVIEW_BELOW[..n_below].iter().copied().collect();
    let fs0 = (rc.font_size * s).max(6.0);
    let gap4 = 4.0 * s;
    // Same 8 px role gap as overlay.rs's rolling lyric column.
    let role_gap = 8.0 * s;
    let eps = 2.0 * s;
    let mut f = 1.0f32;
    // (main layout, secondary layout, above layouts top→bottom, below layouts
    // nearest-first, chosen font size)
    let mut built: Option<(Txt, Txt, Vec<Txt>, Vec<Txt>, f32)> = None;
    for _ in 0..24 {
        let fs = (fs0 * f).max(5.0);
        let sfs = (fs * 0.66).max(4.0);
        let nfs = (fs * 0.72).max(4.0);
        let ml = cv.layout_with(MAIN, fs, true, text_w, 100000.0, true, false)?;
        let sl = cv.layout_with(SEC, sfs, false, text_w, 100000.0, true, false)?;
        let mut above: Vec<Txt> = Vec::with_capacity(above_texts.len());
        for t in &above_texts {
            above.push(cv.layout_with(t, nfs, false, text_w, 100000.0, true, false)?);
        }
        let mut below: Vec<Txt> = Vec::with_capacity(below_texts.len());
        for t in &below_texts {
            below.push(cv.layout_with(t, nfs, false, text_w, 100000.0, true, false)?);
        }
        let block_h = ml.h + gap4 + sl.h;
        let above_extent: f32 = above.iter().map(|l| l.h + role_gap).sum();
        let below_extent: f32 = below.iter().map(|l| l.h + role_gap).sum();
        // Focus block centred: measure how far the neighbours reach from it.
        let fits_h = block_h * 0.5 + above_extent <= avail * 0.5 + eps
            && block_h * 0.5 + below_extent <= avail * 0.5 + eps;
        // Keep the single-line neighbour samples on one line while there is
        // room; shrink everything in 5% steps when the stack does not fit.
        let mut widest = cv.measure(MAIN, fs, true).max(cv.measure(SEC, sfs, false));
        for t in above_texts.iter().chain(below_texts.iter()) {
            widest = widest.max(cv.measure(t, nfs, false));
        }
        let fits_w = widest <= text_w + 0.5;
        let at_floor = f <= 0.34;
        built = Some((ml, sl, above, below, fs));
        if (fits_h && fits_w) || at_floor {
            break;
        }
        f -= 0.05;
    }
    let Some((ml, sl, above, below, fs)) = built else {
        return Ok(());
    };
    let block_h = ml.h + gap4 + sl.h;
    let main_top = center - block_h * 0.5;
    let main_bottom = main_top + block_h;
    let samples = shadow_samples(rc);
    if main_top < top - eps || main_bottom > bottom + eps {
        // Extremely small card: keep only the clipped main line, like the talk
        // preview's height guard. No neighbour can be visible in this case.
        let ml2 = cv.layout_with(MAIN, fs, true, text_w, avail.max(1.0), true, false)?;
        if ml2.h <= avail + eps {
            draw_preview_text(cv, &ml2.layout, r.x + pad_x, top, rgb, 0.98, rc, opa, &samples);
        }
        return Ok(());
    }
    let above_h: Vec<f32> = above.iter().map(|l| l.h).collect();
    let below_h: Vec<f32> = below.iter().map(|l| l.h).collect();
    let (main_top, above_tops, below_tops) =
        music_preview_boxes(center, block_h, &above_h, &below_h, role_gap);
    // Neighbours first (same layer order as before), then the bright focus.
    // Rows that would leave the lyric box at the tiny-card floor are skipped;
    // none are ever drawn past it.
    for (i, l) in above.iter().enumerate() {
        let y = above_tops[i];
        if y >= top - eps && y + l.h <= bottom + eps {
            draw_preview_text(cv, &l.layout, r.x + pad_x, y, rgb, 0.42, rc, opa, &samples);
        }
    }
    for (i, l) in below.iter().enumerate() {
        let y = below_tops[i];
        if y >= top - eps && y + l.h <= bottom + eps {
            draw_preview_text(cv, &l.layout, r.x + pad_x, y, rgb, 0.42, rc, opa, &samples);
        }
    }
    draw_preview_text(cv, &ml.layout, r.x + pad_x, main_top, rgb, 0.98, rc, opa, &samples);
    draw_preview_text(
        cv,
        &sl.layout,
        r.x + pad_x,
        main_top + ml.h + gap4,
        rgb,
        0.80,
        rc,
        opa,
        &samples,
    );
    Ok(())
}

fn draw_selection(cv: &Canvas, ed: &Editor) {
    let s = cv.s;
    let r = region_rect(ed, ed.selected);
    let rad = 18.0 * s;
    cv.stroke_rr(r.expand(2.5 * s), rad + 2.5 * s, col(AMBER, 0.16), 5.0 * s);
    cv.stroke_rr(r.expand(2.5 * s), rad + 2.5 * s, col(AMBER, 1.0), 2.0 * s);
    for d in Dir::ALL {
        let (cx, cy) = handle_center(r, d);
        let hovered = ed.hover.as_deref()
            == Some(format!("region.{}.resize.{}", ed.selected.key(), d.id()).as_str());
        if hovered {
            cv.fill_circle(cx, cy, 10.0 * s, col(AMBER, 0.22));
        }
        cv.fill_circle(cx, cy + 0.5 * s, 6.0 * s, rgba(0.0, 0.0, 0.0, 0.36));
        cv.fill_circle(cx, cy, 6.0 * s, rgba(1.0, 0.973, 0.918, 1.0));
        cv.stroke_circle(cx, cy, 5.0 * s, 2.0 * s, rgba(1.0, 0.710, 0.282, 1.0));
    }
}

include!("../editor_controls_draw.rs");

fn draw_hint(cv: &Canvas, ed: &Editor) {
    let s = cv.s;
    let hint = &editor_hint(ed);
    let fs = 11.5 * s;
    let tw = cv.measure(hint, fs, false);
    let w = tw + 30.0 * s;
    let h = 24.0 * s;
    if w > cv.w - 16.0 * s {
        return;
    }
    let r = R::new((cv.w - w) * 0.5, 10.0 * s, w, h);
    cv.fill_rr(r, h * 0.5, rgba(0.039, 0.063, 0.098, 0.80));
    cv.stroke_rr(r, h * 0.5, rgba(1.0, 1.0, 1.0, 0.08), 1.0 * s);
    let _ = cv.text_in(hint, r, fs, false, col(TEXT2, 1.0), DWRITE_TEXT_ALIGNMENT_CENTER);
}

// ---- toolbars --------------------------------------------------------------

fn draw_toolbar_button(cv: &Canvas, r: R, hot: bool, active: bool) {
    let s = cv.s;
    let (fill, edge) = if active {
        (col(AMBER, 0.12), col(AMBER, 0.36))
    } else if hot {
        (rgba(1.0, 1.0, 1.0, 0.06), rgba(1.0, 1.0, 1.0, 0.14))
    } else {
        (rgba(1.0, 1.0, 1.0, 0.035), rgba(1.0, 1.0, 1.0, 0.075))
    };
    cv.fill_rr(r, 10.0 * s, fill);
    cv.stroke_rr(r, 10.0 * s, edge, 1.0 * s);
}

fn draw_shadow_icon(cv: &Canvas, x: f32, y: f32, size: f32, color: Rgb) {
    let u = size / 14.0;
    cv.fill_rr(R::new(x + 4.0 * u, y + 4.0 * u, 10.0 * u, 10.0 * u), 2.5 * u, col(color, 0.45));
    cv.fill_rr(R::new(x, y, 10.0 * u, 10.0 * u), 2.5 * u, col(color, 1.0));
}

fn draw_toolbar(cv: &Canvas, ed: &Editor, k: RegionKey) -> Result<(), String> {
    let s = cv.s;
    let tg = toolbar_geom(ed, k);
    let rc = ed.draft.region(k);
    let sel = k == ed.selected;
    let pop_here = ed.popover.filter(|p| p.key == k).map(|p| p.kind);
    let accent = accent_rgb(k);
    let nrgb = name_text_rgb(k);

    cv.soft_shadow(tg.rect, 16.0 * s, 10.0 * s, 26.0 * s, (0.0, 0.0, 0.0), 0.45);
    cv.fill_rr(tg.rect, 16.0 * s, hexc("#101722", 0.97));
    let edge = if sel { col(AMBER, 0.28) } else { rgba(1.0, 1.0, 1.0, 0.125) };
    cv.stroke_rr(tg.rect, 16.0 * s, edge, 1.0 * s);

    // name pill
    cv.fill_rr(tg.name, 10.0 * s, col(accent, 0.105));
    cv.stroke_rr(tg.name, 10.0 * s, col(accent, 0.22), 1.0 * s);
    cv.fill_circle(tg.name.x + 13.0 * s, tg.name.cy(), 3.1 * s, col(accent, 0.95));
    let _ = cv.text_in(
        toolbar_name(k),
        R::new(tg.name.x + 22.0 * s, tg.name.y, (tg.name.w - 26.0 * s).max(1.0), tg.name.h),
        11.5 * s,
        true,
        col(nrgb, 1.0),
        DWRITE_TEXT_ALIGNMENT_LEADING,
    );

    // separators
    for x in [
        tg.name.r() + 4.5 * s,
        tg.text.r() + 4.5 * s,
        tg.font.r() + 4.5 * s,
        tg.more.r() + 4.5 * s,
    ] {
        cv.line(x, tg.rect.y + 16.0 * s, x, tg.rect.y + 32.0 * s, rgba(1.0, 1.0, 1.0, 0.09), 1.0 * s);
    }

    let pfx = format!("toolbar.{}.", k.key());
    let hv = ed.hover.as_deref();

    // 背景
    let hot = hv == Some(format!("{pfx}bg").as_str());
    let act = pop_here == Some(PopKind::Bg);
    draw_toolbar_button(cv, tg.bg, hot, act);
    let sw = R::new(tg.bg.x + 9.0 * s, tg.bg.y + 10.0 * s, 14.0 * s, 14.0 * s);
    cv.fill_rr(sw, 4.5 * s, hexc(&rc.background_color, 1.0));
    cv.stroke_rr(sw, 4.5 * s, rgba(1.0, 1.0, 1.0, 0.30), 1.0 * s);
    let _ = cv.text_in(
        "背景",
        R::new(tg.bg.x + 29.0 * s, tg.bg.y, 30.0 * s, tg.bg.h),
        12.0 * s,
        false,
        if act { col(AMBER_TEXT, 1.0) } else { col(TEXT1, 0.90) },
        DWRITE_TEXT_ALIGNMENT_LEADING,
    );

    // 文字
    let hot = hv == Some(format!("{pfx}text").as_str());
    let act = pop_here == Some(PopKind::Text);
    draw_toolbar_button(cv, tg.text, hot, act);
    let sw = R::new(tg.text.x + 9.0 * s, tg.text.y + 10.0 * s, 14.0 * s, 14.0 * s);
    cv.fill_rr(sw, 4.5 * s, hexc(&rc.color, 1.0));
    cv.stroke_rr(sw, 4.5 * s, rgba(1.0, 1.0, 1.0, 0.30), 1.0 * s);
    let trgb = parse_hex(&rc.color).unwrap_or((1.0, 1.0, 1.0));
    let lum = 0.2126 * trgb.0 + 0.7152 * trgb.1 + 0.0722 * trgb.2;
    let ink = if lum > 0.60 { (0.043, 0.055, 0.090) } else { (1.0, 0.973, 0.918) };
    let _ = cv.text_in("A", sw, 9.5 * s, true, col(ink, 1.0), DWRITE_TEXT_ALIGNMENT_CENTER);
    let _ = cv.text_in(
        "文字",
        R::new(tg.text.x + 29.0 * s, tg.text.y, 30.0 * s, tg.text.h),
        12.0 * s,
        false,
        if act { col(AMBER_TEXT, 1.0) } else { col(TEXT1, 0.90) },
        DWRITE_TEXT_ALIGNMENT_LEADING,
    );

    // 字号 stepper
    cv.fill_rr(tg.font, 11.0 * s, hexc("#0A1019", 1.0));
    cv.stroke_rr(tg.font, 11.0 * s, rgba(1.0, 1.0, 1.0, 0.08), 1.0 * s);
    let minus_dis = font_disabled(rc, false);
    let plus_dis = font_disabled(rc, true);
    let hot_minus = hv == Some(format!("{pfx}font.minus").as_str()) && !minus_dis;
    let hot_plus = hv == Some(format!("{pfx}font.plus").as_str()) && !plus_dis;
    if hot_minus {
        cv.fill_rr(R::new(tg.font_minus.x + 0.5 * s, tg.font.y + 3.0 * s, 30.0 * s, 30.0 * s), 8.0 * s, rgba(1.0, 1.0, 1.0, 0.06));
    }
    if hot_plus {
        cv.fill_rr(R::new(tg.font_plus.x, tg.font.y + 3.0 * s, 30.0 * s, 30.0 * s), 8.0 * s, rgba(1.0, 1.0, 1.0, 0.06));
    }
    let cy = tg.font.cy();
    let half = 4.5 * s;
    let mc = if minus_dis { rgba(0.275, 0.322, 0.392, 1.0) } else { rgba(0.765, 0.808, 0.867, 1.0) };
    let pc = if plus_dis { rgba(0.275, 0.322, 0.392, 1.0) } else { rgba(0.945, 0.961, 0.984, 1.0) };
    cv.line(tg.font_minus.cx() - half, cy, tg.font_minus.cx() + half, cy, mc, 1.6 * s);
    cv.line(tg.font_plus.cx() - half, cy, tg.font_plus.cx() + half, cy, pc, 1.6 * s);
    cv.line(tg.font_plus.cx(), cy - half, tg.font_plus.cx(), cy + half, pc, 1.6 * s);
    let _ = cv.text_in(
        &format!("{} px", rc.font_size.round() as i32),
        R::new(tg.font.x + 31.0 * s, tg.font.y, 50.0 * s, tg.font.h),
        12.0 * s,
        true,
        rgba(0.929, 0.949, 0.980, 1.0),
        DWRITE_TEXT_ALIGNMENT_CENTER,
    );

    // 阴影 toggle
    let on = rc.shadow_enabled;
    if on {
        cv.fill_rr(tg.shadow, 10.0 * s, col(AMBER, 0.10));
        cv.stroke_rr(tg.shadow, 10.0 * s, col(AMBER, 0.28), 1.0 * s);
    } else {
        cv.fill_rr(tg.shadow, 10.0 * s, rgba(1.0, 1.0, 1.0, 0.03));
        cv.stroke_rr(tg.shadow, 10.0 * s, rgba(1.0, 1.0, 1.0, 0.08), 1.0 * s);
    }
    let icon_rgb = if on { (1.0, 0.827, 0.541) } else { (0.549, 0.600, 0.678) };
    draw_shadow_icon(cv, tg.shadow.x + 9.0 * s, tg.shadow.y + 11.0 * s, 14.0 * s, icon_rgb);
    let _ = cv.text_in(
        "阴影",
        R::new(tg.shadow.x + 29.0 * s, tg.shadow.y, 26.0 * s, tg.shadow.h),
        12.0 * s,
        false,
        if on { col((1.0, 0.886, 0.690), 1.0) } else { rgba(0.729, 0.776, 0.847, 1.0) },
        DWRITE_TEXT_ALIGNMENT_LEADING,
    );
    let _ = cv.text_in(
        if on { "开" } else { "关" },
        R::new(tg.shadow.x + 52.0 * s, tg.shadow.y, (tg.shadow.w - 61.0 * s).max(1.0), tg.shadow.h),
        11.0 * s,
        true,
        if on { col(AMBER_HOVER, 1.0) } else { rgba(0.459, 0.510, 0.596, 1.0) },
        DWRITE_TEXT_ALIGNMENT_TRAILING,
    );

    // 更多
    let hot = hv == Some(format!("{pfx}shadow.more").as_str());
    let act = pop_here == Some(PopKind::Shadow);
    draw_toolbar_button(cv, tg.more, hot, act);
    let mcol: Rgb = if act { AMBER_TEXT } else { (0.659, 0.702, 0.780) };
    let _ = cv.text_in(
        "更多",
        R::new(tg.more.x + 9.0 * s, tg.more.y, 26.0 * s, tg.more.h),
        12.0 * s,
        false,
        col(mcol, 1.0),
        DWRITE_TEXT_ALIGNMENT_LEADING,
    );
    let cxc = tg.more.x + 42.0 * s;
    let cyc = tg.more.cy();
    cv.polyline(
        &[(cxc - 4.5 * s, cyc - 2.2 * s), (cxc, cyc + 2.4 * s), (cxc + 4.5 * s, cyc - 2.2 * s)],
        col(mcol, 1.0),
        1.6 * s,
    );

    // 延迟消失 — per-region linger_ms stepper (0.0 s … 60.0 s, 100 ms steps)
    let lr = tg.linger;
    cv.fill_rr(lr.rect, 11.0 * s, hexc("#0A1019", 1.0));
    cv.stroke_rr(lr.rect, 11.0 * s, rgba(1.0, 1.0, 1.0, 0.08), 1.0 * s);
    let lminus_dis = linger_disabled(rc.linger_ms, -1);
    let lplus_dis = linger_disabled(rc.linger_ms, 1);
    let hot_lminus = hv == Some(format!("{pfx}linger.minus").as_str()) && !lminus_dis;
    let hot_lplus = hv == Some(format!("{pfx}linger.plus").as_str()) && !lplus_dis;
    if hot_lminus {
        cv.fill_rr(
            R::new(lr.minus.x + 1.0 * s, lr.minus.y + 4.0 * s, lr.minus.w - 2.0 * s, lr.minus.h - 8.0 * s),
            8.0 * s,
            rgba(1.0, 1.0, 1.0, 0.06),
        );
    }
    if hot_lplus {
        cv.fill_rr(
            R::new(lr.plus.x + 1.0 * s, lr.plus.y + 4.0 * s, lr.plus.w - 2.0 * s, lr.plus.h - 8.0 * s),
            8.0 * s,
            rgba(1.0, 1.0, 1.0, 0.06),
        );
    }
    let lcy = lr.rect.cy();
    let lmcol = if lminus_dis { rgba(0.275, 0.322, 0.392, 1.0) } else { rgba(0.765, 0.808, 0.867, 1.0) };
    let lpcol = if lplus_dis { rgba(0.275, 0.322, 0.392, 1.0) } else { rgba(0.945, 0.961, 0.984, 1.0) };
    draw_plus_minus(cv, lr.minus.cx(), lcy, false, lmcol, s);
    draw_plus_minus(cv, lr.plus.cx(), lcy, true, lpcol, s);
    let _ = cv.text_in(
        &linger_text(rc.linger_ms),
        lr.value,
        12.0 * s,
        true,
        rgba(0.929, 0.949, 0.980, 1.0),
        DWRITE_TEXT_ALIGNMENT_CENTER,
    );
    let _ = cv.text_in(
        "延迟消失",
        tg.linger_label,
        11.5 * s,
        false,
        col(BAR_LABEL, 1.0),
        DWRITE_TEXT_ALIGNMENT_LEADING,
    );

    // 显示歌词条数 — music-only stepper (1..=7 entries). Only present in the
    // music toolbar while music is the selected region; other regions and
    // unselected toolbars never reserve the space or draw the controls.
    if k == RegionKey::Music && sel {
        let yr = tg.lyrics;
        cv.line(
            tg.linger.rect.r() + 4.5 * s,
            tg.rect.y + 16.0 * s,
            tg.linger.rect.r() + 4.5 * s,
            tg.rect.y + 32.0 * s,
            rgba(1.0, 1.0, 1.0, 0.09),
            1.0 * s,
        );
        cv.fill_rr(yr.rect, 11.0 * s, hexc("#0A1019", 1.0));
        cv.stroke_rr(yr.rect, 11.0 * s, rgba(1.0, 1.0, 1.0, 0.08), 1.0 * s);
        let yminus_dis = lyric_disabled(rc.lyric_lines, -1);
        let yplus_dis = lyric_disabled(rc.lyric_lines, 1);
        let hot_yminus = hv == Some(format!("{pfx}lyrics.minus").as_str()) && !yminus_dis;
        let hot_yplus = hv == Some(format!("{pfx}lyrics.plus").as_str()) && !yplus_dis;
        if hot_yminus {
            cv.fill_rr(
                R::new(yr.minus.x + 1.0 * s, yr.minus.y + 4.0 * s, yr.minus.w - 2.0 * s, yr.minus.h - 8.0 * s),
                8.0 * s,
                rgba(1.0, 1.0, 1.0, 0.06),
            );
        }
        if hot_yplus {
            cv.fill_rr(
                R::new(yr.plus.x + 1.0 * s, yr.plus.y + 4.0 * s, yr.plus.w - 2.0 * s, yr.plus.h - 8.0 * s),
                8.0 * s,
                rgba(1.0, 1.0, 1.0, 0.06),
            );
        }
        let ycy = yr.rect.cy();
        let ymcol = if yminus_dis { rgba(0.275, 0.322, 0.392, 1.0) } else { rgba(0.765, 0.808, 0.867, 1.0) };
        let ypcol = if yplus_dis { rgba(0.275, 0.322, 0.392, 1.0) } else { rgba(0.945, 0.961, 0.984, 1.0) };
        draw_plus_minus(cv, yr.minus.cx(), ycy, false, ymcol, s);
        draw_plus_minus(cv, yr.plus.cx(), ycy, true, ypcol, s);
        let _ = cv.text_in(
            &lyric_text(rc.lyric_lines),
            yr.value,
            12.0 * s,
            true,
            rgba(0.929, 0.949, 0.980, 1.0),
            DWRITE_TEXT_ALIGNMENT_CENTER,
        );
        let _ = cv.text_in(
            "显示歌词条数",
            tg.lyrics_label,
            11.5 * s,
            false,
            col(BAR_LABEL, 1.0),
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );
    }
    Ok(())
}

// ---- bottom global bar -----------------------------------------------------

fn draw_plus_minus(cv: &Canvas, cx: f32, cy: f32, plus: bool, color: D2D1_COLOR_F, unit: f32) {
    let h = 4.5 * unit;
    cv.line(cx - h, cy, cx + h, cy, color, 1.6 * unit);
    if plus {
        cv.line(cx, cy - h, cx, cy + h, color, 1.6 * unit);
    }
}

fn draw_reset_icon(cv: &Canvas, cx: f32, cy: f32, size: f32, color: D2D1_COLOR_F) {
    let rad = size * 0.34;
    let start = -50.0f32.to_radians();
    let end = 235.0f32.to_radians();
    let n = 16;
    let mut pts: Vec<(f32, f32)> = Vec::new();
    for i in 0..=n {
        let a = start + (end - start) * i as f32 / n as f32;
        pts.push((cx + rad * a.cos(), cy + rad * a.sin()));
    }
    cv.polyline(&pts, color, 1.6 * size / 14.0);
    // arrowhead at the start of the arc, pointing back along the tangent
    let e = pts[0];
    let tangent = (e.0 - pts[1].0, e.1 - pts[1].1);
    let tl = (tangent.0 * tangent.0 + tangent.1 * tangent.1).sqrt().max(0.001);
    let tx = tangent.0 / tl;
    let ty = tangent.1 / tl;
    let nx = -ty;
    let ny = tx;
    let l = size * 0.30;
    let w = size * 0.22;
    cv.line(e.0, e.1, e.0 + tx * l + nx * w, e.1 + ty * l + ny * w, color, 1.6 * size / 14.0);
    cv.line(e.0, e.1, e.0 + tx * l - nx * w, e.1 + ty * l - ny * w, color, 1.6 * size / 14.0);
}

fn draw_check(cv: &Canvas, cx: f32, cy: f32, size: f32, color: D2D1_COLOR_F) {
    let s = size / 14.0;
    cv.polyline(
        &[(cx - 6.5 * s, cy + 0.4 * s), (cx - 2.0 * s, cy + 4.8 * s), (cx + 6.5 * s, cy - 4.6 * s)],
        color,
        1.9 * s,
    );
}

fn draw_bar_step(
    cv: &Canvas,
    ed: &Editor,
    sg: &StepGeom,
    value: &str,
    is_opacity: bool,
) {
    let s = cv.s;
    cv.fill_rr(sg.rect, 10.0 * s, hexc("#0A1019", 1.0));
    cv.stroke_rr(sg.rect, 10.0 * s, rgba(1.0, 1.0, 1.0, 0.08), 1.0 * s);
    let hv = ed.hover.as_deref();
    let minus_dis = if is_opacity { ed.draft.opacity <= 0.2001 } else { ed.draft.delay_ms <= 0 };
    let plus_dis = if is_opacity { ed.draft.opacity >= 0.9999 } else { ed.draft.delay_ms >= 2000 };
    let pre = if is_opacity { "editor.opacity" } else { "editor.delay" };
    let hot_m = hv == Some(format!("{pre}.minus").as_str()) && !minus_dis;
    let hot_p = hv == Some(format!("{pre}.plus").as_str()) && !plus_dis;
    if hot_m {
        cv.fill_rr(R::new(sg.minus.x + 2.0 * s, sg.minus.y + 2.0 * s, sg.minus.w - 4.0 * s, sg.minus.h - 4.0 * s), 8.0 * s, rgba(1.0, 1.0, 1.0, 0.07));
    }
    if hot_p {
        cv.fill_rr(R::new(sg.plus.x + 2.0 * s, sg.plus.y + 2.0 * s, sg.plus.w - 4.0 * s, sg.plus.h - 4.0 * s), 8.0 * s, rgba(1.0, 1.0, 1.0, 0.07));
    }
    let cy = sg.rect.cy();
    let mcol = if minus_dis { rgba(0.275, 0.322, 0.392, 1.0) } else { rgba(0.765, 0.808, 0.867, 1.0) };
    let pcol = if plus_dis { rgba(0.275, 0.322, 0.392, 1.0) } else { rgba(0.945, 0.961, 0.984, 1.0) };
    draw_plus_minus(cv, sg.minus.cx(), cy, false, mcol, s);
    draw_plus_minus(cv, sg.plus.cx(), cy, true, pcol, s);
    let _ = cv.text_in(
        value,
        sg.value,
        12.5 * s,
        true,
        rgba(0.945, 0.961, 0.984, 1.0),
        DWRITE_TEXT_ALIGNMENT_CENTER,
    );
}

fn draw_bottom_bar(cv: &Canvas, ed: &Editor) -> Result<(), String> {
    let s = cv.s;
    if dragging(ed) { return Ok(()); }
    let bg = bar_geom(ed);
    if ed.folded { draw_fold_button(cv, ed, &bg); return Ok(()); }
    let r = bg.rect;
    let hv = ed.hover.as_deref();

    cv.soft_shadow(r, 24.0 * s, 18.0 * s, 38.0 * s, (0.0, 0.0, 0.0), 0.55);
    cv.fill_grad_rr(r, 24.0 * s, hexc("#111925", 0.975), hexc("#0C121D", 0.975));
    cv.stroke_rr(r, 24.0 * s, rgba(1.0, 1.0, 1.0, 0.105), 1.0 * s);

    draw_fold_button(cv, ed, &bg);
    let sub_x = r.x + 122.0 * s;
    let sub_w = (bg.categories_label.x - 8.0 * s - sub_x).max(10.0 * s);
    if ed.categories_locked {
        // The subtitle slot becomes the lock notice while recognition runs.
        let _ = cv.text_in(
            CAT_HINT,
            R::new(sub_x, r.y + 22.0 * s, sub_w, 20.0 * s),
            11.0 * s,
            false,
            col((1.0, 0.78, 0.55), 0.95),
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );
    } else {
        draw_presets(cv, ed, &bg);
    }

    // 识别类别: four multi-select toggles (radio / music / npc / police) in
    // the first row's free space. Locked (recognition running) they keep
    // showing the current selection but are dimmed and not interactive.
    let locked = ed.categories_locked;
    let _ = cv.text_in(
        "识别类别",
        bg.categories_label,
        11.5 * s,
        false,
        col(BAR_LABEL, if locked { 0.62 } else { 1.0 }),
        DWRITE_TEXT_ALIGNMENT_LEADING,
    );
    for k in RegionKey::ALL {
        let cr = bg.categories[k.index()];
        let on = ed.draft.is_region_enabled(k);
        let id = format!("editor.category.{}", k.kind_key());
        let hot = ed.hover.as_deref() == Some(id.as_str()) && !category_toggle_disabled(ed, k);
        let a = accent_rgb(k);
        let dim = if locked { 0.55 } else { 1.0 };
        if on {
            cv.fill_rr(cr, 9.0 * s, col(a, (if hot { 0.24 } else { 0.12 }) * dim));
            cv.stroke_rr(cr, 9.0 * s, col(a, (if hot { 0.72 } else { 0.36 }) * dim), 1.0 * s);
            cv.fill_circle(cr.x + 9.5 * s, cr.cy(), 2.6 * s, col(a, 0.95 * dim));
        } else if hot {
            cv.fill_rr(cr, 9.0 * s, rgba(1.0, 1.0, 1.0, 0.085));
            cv.stroke_rr(cr, 9.0 * s, rgba(1.0, 1.0, 1.0, 0.26), 1.0 * s);
            cv.fill_circle(cr.x + 9.5 * s, cr.cy(), 2.6 * s, rgba(1.0, 1.0, 1.0, 0.42));
        } else {
            cv.fill_rr(cr, 9.0 * s, rgba(1.0, 1.0, 1.0, 0.03 * dim));
            cv.stroke_rr(cr, 9.0 * s, rgba(1.0, 1.0, 1.0, 0.08 * dim), 1.0 * s);
            cv.fill_circle(cr.x + 9.5 * s, cr.cy(), 2.6 * s, rgba(1.0, 1.0, 1.0, 0.26 * dim));
        }
        let tc: Rgb = if on {
            if hot { (1.0, 0.98, 0.94) } else { name_text_rgb(k) }
        } else {
            (0.66, 0.70, 0.78)
        };
        let ta = if locked { 0.58 } else if on { 1.0 } else { 0.96 };
        let _ = cv.text_in(
            toolbar_name(k),
            R::new(cr.x + 15.5 * s, cr.y, cr.w - 17.0 * s, cr.h),
            11.0 * s,
            on,
            col(tc, ta),
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );
    }

    // 恢复默认 (ghost)
    let hot = hv == Some("editor.restore_defaults");
    if hot {
        cv.fill_rr(bg.restore, 11.0 * s, col(AMBER, 0.08));
    }
    let label = "恢复默认";
    let rfs = 12.5 * s;
    let lw = cv.measure(label, rfs, false);
    let total = 14.0 * s + 5.0 * s + lw;
    let sx = bg.restore.x + (bg.restore.w - total) * 0.5;
    let c: Rgb = if hot { (1.0, 0.851, 0.557) } else { (0.706, 0.749, 0.820) };
    draw_reset_icon(cv, sx + 7.0 * s, bg.restore.cy(), 14.0 * s, col(c, 1.0));
    let _ = cv.text_in(label, R::new(sx + 19.0 * s, bg.restore.y, lw + 6.0 * s, bg.restore.h), rfs, false, col(c, 1.0), DWRITE_TEXT_ALIGNMENT_LEADING);

    // 取消
    let hot = hv == Some("editor.cancel");
    cv.fill_rr(bg.cancel, 11.0 * s, rgba(1.0, 1.0, 1.0, if hot { 0.075 } else { 0.04 }));
    cv.stroke_rr(bg.cancel, 11.0 * s, rgba(1.0, 1.0, 1.0, if hot { 0.16 } else { 0.085 }), 1.0 * s);
    let _ = cv.text_in("取消", bg.cancel, 13.0 * s, false, rgba(0.847, 0.878, 0.933, 1.0), DWRITE_TEXT_ALIGNMENT_CENTER);

    // 保存并关闭 (amber primary)
    let hot = hv == Some("editor.save");
    cv.soft_shadow(bg.save, 11.0 * s, 6.0 * s, 16.0 * s, (1.0, 0.658, 0.259), 0.22);
    if hot {
        cv.fill_grad_rr(bg.save, 11.0 * s, hexc("#FFE0A0", 1.0), hexc("#FFC767", 1.0));
    } else {
        cv.fill_grad_rr(bg.save, 11.0 * s, hexc("#FFD27D", 1.0), hexc("#FFB84D", 1.0));
    }
    cv.stroke_rr(bg.save, 11.0 * s, rgba(1.0, 1.0, 1.0, 0.16), 1.0 * s);
    let label = "保存并关闭";
    let sfs = 13.0 * s;
    let lw = cv.measure(label, sfs, true);
    let total = 14.0 * s + 6.0 * s + lw;
    let sx = bg.save.cx() - total * 0.5;
    draw_check(cv, sx + 7.0 * s, bg.save.cy(), 14.0 * s, col(DARK_INK, 1.0));
    let _ = cv.text_in(label, R::new(sx + 20.0 * s, bg.save.y, lw + 6.0 * s, bg.save.h), sfs, true, col(DARK_INK, 1.0), DWRITE_TEXT_ALIGNMENT_LEADING);

    // subtitle: 字幕模式 + segmented slot
    let _ = cv.text_in("字幕模式", R::new(r.x + 24.0 * s, bg.mode_slot.y, 64.0 * s, 34.0 * s), 12.0 * s, false, col(BAR_LABEL, 1.0), DWRITE_TEXT_ALIGNMENT_LEADING);
    cv.fill_rr(bg.mode_slot, 10.0 * s, hexc("#0A1019", 1.0));
    cv.stroke_rr(bg.mode_slot, 10.0 * s, rgba(1.0, 1.0, 1.0, 0.08), 1.0 * s);
    for (i, m) in MODES.into_iter().enumerate() {
        let sr = bg.mode_segs[i];
        let on = ed.draft.mode == m;
        let id = format!("editor.mode.{}", mode_id(m));
        let hot = hv == Some(id.as_str());
        let (fill, edge, tc, bold) = if on {
            (col(AMBER, 0.14), col(AMBER, 0.32), (1.0, 0.886, 0.690), true)
        } else if hot {
            (rgba(1.0, 1.0, 1.0, 0.04), rgba(1.0, 1.0, 1.0, 0.0), TEXT1, false)
        } else {
            (rgba(1.0, 1.0, 1.0, 0.0), rgba(1.0, 1.0, 1.0, 0.0), TEXT2, false)
        };
        cv.fill_rr(sr, 8.0 * s, fill);
        if on {
            cv.stroke_rr(sr, 8.0 * s, edge, 1.0 * s);
        }
        let _ = cv.text_in(mode_label(m), sr, 12.0 * s, bold, col(tc, 1.0), DWRITE_TEXT_ALIGNMENT_CENTER);
    }

    // right group: opacity stepper + delay stepper, labels to their left
    let op = ed.draft.opacity;
    let op_val = format!("{:.0}%", (op * 100.0).round());
    let label_w = 72.0 * s;
    let _ = cv.text_in(
        "整体不透明度",
        R::new(bg.opacity.rect.x - 8.0 * s - label_w, bg.opacity.rect.y, label_w, bg.opacity.rect.h),
        12.0 * s,
        false,
        col(BAR_LABEL, 1.0),
        DWRITE_TEXT_ALIGNMENT_LEADING,
    );
    draw_bar_step(cv, ed, &bg.opacity, &op_val, true);
    let d = ed.draft.delay_ms;
    let d_val = format!("{d} ms");
    let dl_w = 48.0 * s;
    let _ = cv.text_in(
        "字幕延迟",
        R::new(bg.delay.rect.x - 8.0 * s - dl_w, bg.delay.rect.y, dl_w, bg.delay.rect.h),
        12.0 * s,
        false,
        col(BAR_LABEL, 1.0),
        DWRITE_TEXT_ALIGNMENT_LEADING,
    );
    draw_bar_step(cv, ed, &bg.delay, &d_val, false);
    Ok(())
}

// ---- popovers --------------------------------------------------------------

fn draw_switch(cv: &Canvas, track: R, on: bool, dim: f32) {
    let s = cv.s;
    cv.fill_rr(track, track.h * 0.5, if on { col(AMBER, dim) } else { rgba(1.0, 1.0, 1.0, 0.13 * dim) });
    let kr = 8.0 * s;
    let kx = if on { track.r() - 10.0 * s } else { track.x + 10.0 * s };
    let kc = if on { col(DARK_INK, dim) } else { rgba(0.659, 0.702, 0.780, dim) };
    cv.fill_circle(kx, track.cy(), kr, kc);
}

fn draw_pop_step_btn(cv: &Canvas, r: R, plus: bool, hot: bool, enabled: bool, dim: f32) {
    let s = cv.s;
    let a = if dim < 0.999 { dim } else { 1.0 };
    let fill = rgba(1.0, 1.0, 1.0, (if hot && enabled { 0.09 } else { 0.045 }) * a);
    cv.fill_rr(r, 8.0 * s, fill);
    cv.stroke_rr(r, 8.0 * s, rgba(1.0, 1.0, 1.0, 0.085 * a), 1.0 * s);
    let c = if enabled {
        if plus { rgba(0.945, 0.961, 0.984, 1.0) } else { rgba(0.765, 0.808, 0.867, 1.0) }
    } else {
        rgba(0.275, 0.322, 0.392, a)
    };
    draw_plus_minus(cv, r.cx(), r.cy(), plus, c, s);
}

fn draw_popover(cv: &Canvas, ed: &Editor, pg: &PopGeom) -> Result<(), String> {
    let s = cv.s;
    let r = pg.rect;
    let k = ed.selected;
    let rc = ed.draft.region(k);
    let hv = ed.hover.as_deref();

    cv.soft_shadow(r, 16.0 * s, 18.0 * s, 36.0 * s, (0.0, 0.0, 0.0), 0.55);
    cv.fill_rr(r, 16.0 * s, hexc("#141B27", 0.985));
    cv.stroke_rr(r, 16.0 * s, rgba(1.0, 1.0, 1.0, 0.14), 1.0 * s);

    let (title, hex): (&str, &str) = match pg.kind {
        PopKind::Bg => ("卡片背景", rc.background_color.as_str()),
        PopKind::Text => ("文字颜色", rc.color.as_str()),
        PopKind::Shadow => ("文字阴影", rc.shadow_color.as_str()),
    };
    let _ = cv.text_in(title, R::new(r.x + 16.0 * s, r.y + 13.0 * s, 170.0 * s, 24.0 * s), 13.0 * s, true, col(TEXT1, 1.0), DWRITE_TEXT_ALIGNMENT_LEADING);
    let hexs = hex.to_uppercase();
    let _ = cv.text_in(&hexs, R::new(r.x + 150.0 * s, r.y + 13.0 * s, (r.w - 150.0 * s - 16.0 * s).max(1.0), 24.0 * s), 11.0 * s, false, hexc("#8E9BAF", 1.0), DWRITE_TEXT_ALIGNMENT_TRAILING);

    let (pal, cur, base_dim): (&[&str; 12], &str, f32) = match pg.kind {
        PopKind::Bg => (&BG_PALETTE, rc.background_color.as_str(), 1.0),
        PopKind::Text => (&TEXT_PALETTE, rc.color.as_str(), 1.0),
        PopKind::Shadow => (
            &SHADOW_PALETTE,
            rc.shadow_color.as_str(),
            if rc.shadow_enabled { 1.0 } else { 0.36 },
        ),
    };
    let sw_rad = if pg.kind == PopKind::Shadow { 8.0 * s } else { 9.0 * s };
    let cur_upper = cur.to_ascii_uppercase();
    for (i, sw) in pg.swatches.iter().enumerate() {
        let base = pal.get(i).copied().unwrap_or("#000000");
        let selected = cur_upper.eq_ignore_ascii_case(base);
        let hovered = base_dim >= 1.0 && hv == Some(format!("{}.swatch.{}", pg.kind.id(), i).as_str());
        cv.fill_rr(*sw, sw_rad, hexc(base, base_dim));
        cv.stroke_rr(
            *sw,
            sw_rad,
            rgba(1.0, 1.0, 1.0, if hovered { 0.45 } else { 0.24 } * base_dim),
            if hovered { 1.6 * s } else { 1.0 * s },
        );
        if selected {
            cv.stroke_rr(sw.expand(3.0 * s), sw_rad + 3.0 * s, col(AMBER_HOVER, 0.95 * base_dim), 2.2 * s);
            let rgb = parse_hex(base).unwrap_or((0.0, 0.0, 0.0));
            let lum = 0.2126 * rgb.0 + 0.7152 * rgb.1 + 0.0722 * rgb.2;
            let cc: Rgb = if lum > 0.60 { (0.043, 0.055, 0.090) } else { (1.0, 0.973, 0.918) };
            draw_check(cv, sw.cx(), sw.cy(), 14.0 * s, col(cc, base_dim));
        }
    }

    // 阴影 popover: enabled row + colour label + divider (above the rows)
    if pg.kind == PopKind::Shadow {
        let track = R::new(r.r() - 16.0 * s - 36.0 * s, r.y + 17.0 * s, 36.0 * s, 20.0 * s);
        draw_switch(cv, track, rc.shadow_enabled, 1.0);
        let _ = cv.text_in("启用", R::new(track.x - 8.0 * s - 42.0 * s, r.y + 16.0 * s, 42.0 * s, 22.0 * s), 11.5 * s, false, col(TEXT2, 1.0), DWRITE_TEXT_ALIGNMENT_TRAILING);
        let dim = if rc.shadow_enabled { 1.0 } else { 0.36 };
        let _ = cv.text_in("阴影颜色", R::new(r.x + 16.0 * s, r.y + 44.0 * s, 120.0 * s, 20.0 * s), 12.0 * s, false, col(TEXT2, dim), DWRITE_TEXT_ALIGNMENT_LEADING);
        cv.line(r.x + 16.0 * s, r.y + 144.0 * s, r.r() - 16.0 * s, r.y + 144.0 * s, rgba(1.0, 1.0, 1.0, 0.075 * dim), 1.0 * s);
    }

    // stepper rows (bgpop opacity / shadowpop 4 rows)
    let dim = if pg.kind == PopKind::Shadow && !rc.shadow_enabled { 0.36 } else { 1.0 };
    for (field, row) in &pg.rows {
        let cy = row.minus.cy();
        let _ = cv.text_in(field.label(), R::new(r.x + 16.0 * s, cy - 10.0 * s, 104.0 * s, 20.0 * s), 12.0 * s, false, col(TEXT2, dim), DWRITE_TEXT_ALIGNMENT_LEADING);
        let val = field_value_text(*field, rc);
        let _ = cv.text_in(&val, R::new(row.minus.r(), row.minus.y, row.plus.x - row.minus.r(), row.minus.h), if pg.kind == PopKind::Shadow { 12.5 * s } else { 12.5 * s }, true, col((0.945, 0.961, 0.984), dim), DWRITE_TEXT_ALIGNMENT_CENTER);
        for dir in [-1i32, 1i32] {
            let rect = if dir < 0 { row.minus } else { row.plus };
            let enabled = dim >= 0.999 && !field_disabled(rc, *field, dir);
            let id = format!("{}.{}", field.id(), if dir < 0 { "minus" } else { "plus" });
            let hot = enabled && hv == Some(id.as_str());
            draw_pop_step_btn(cv, rect, dir > 0, hot, enabled, dim);
        }
    }
    Ok(())
}

// ---- top-level paint -------------------------------------------------------

fn draw_editor(cv: &Canvas, ed: &Editor) -> Result<(), String> {
    // 1. full-screen scrim: the desktop/game stays visible underneath.
    cv.fill_rect(R::new(0.0, 0.0, cv.w, cv.h), rgba(4.0 / 255.0, 7.0 / 255.0, 12.0 / 255.0, 0.60));
    // 2. preview cards (selected last, on top)
    for k in paint_order(ed.selected) {
        draw_region(cv, ed, k)?;
    }
    // 3. selection ring + 8 handles, then the hint capsule
    draw_selection(cv, ed);
    if dragging(ed) { return Ok(()); }
    draw_hint(cv, ed);
    // 4. toolbars (selected last, on top)
    for k in paint_order(ed.selected) {
        draw_toolbar(cv, ed, k)?;
    }
    // 5. bottom global bar
    draw_bottom_bar(cv, ed)?;
    // 6. popover, top-most
    if let Some(pg) = pop_geom(ed) {
        draw_popover(cv, ed, &pg)?;
    }
    draw_number_focus(cv, ed);
    Ok(())
}

// ---- cached rendering resources --------------------------------------------

/// Process-wide Direct2D / DirectWrite objects. Creating any of these costs
/// tens to hundreds of milliseconds, so they are created once and reused.
struct Globals {
    d2d: ID2D1Factory,
    dw: IDWriteFactory,
    stroke: ID2D1StrokeStyle,
}

// COM interface pointers owned by this process; only used on the UI thread
// (under the `STATE` lock or during `GLOBALS` initialisation).
unsafe impl Send for Globals {}
unsafe impl Sync for Globals {}

static GLOBALS: OnceLock<Result<Globals, String>> = OnceLock::new();

fn globals() -> Result<&'static Globals, String> {
    let r = GLOBALS.get_or_init(|| unsafe {
        let d2d: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)
            .map_err(|e| format!("D2D1CreateFactory: {e}"))?;
        let dw: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)
            .map_err(|e| format!("DWriteCreateFactory: {e}"))?;
        let sp = D2D1_STROKE_STYLE_PROPERTIES {
            startCap: D2D1_CAP_STYLE_ROUND,
            endCap: D2D1_CAP_STYLE_ROUND,
            dashCap: D2D1_CAP_STYLE_ROUND,
            lineJoin: D2D1_LINE_JOIN_ROUND,
            miterLimit: 10.0,
            dashStyle: D2D1_DASH_STYLE_SOLID,
            dashOffset: 0.0,
        };
        let stroke: ID2D1StrokeStyle = d2d
            .CreateStrokeStyle(&sp, None)
            .map_err(|e| format!("CreateStrokeStyle: {e}"))?;
        Ok(Globals { d2d, dw, stroke })
    });
    r.as_ref().map_err(|e| e.clone())
}

/// A layered-window surface that can be redrawn many times: a top-down
/// 32-bpp DIB section selected into a memory DC, plus a Direct2D DC render
/// target and one reusable solid brush bound to it.
struct RenderCache {
    w: i32,
    h: i32,
    memdc: HDC,
    hbmp: HBITMAP,
    old: HGDIOBJ,
    target: Option<(ID2D1DCRenderTarget, ID2D1SolidColorBrush)>,
}

impl RenderCache {
    unsafe fn new(d2d: &ID2D1Factory, w: i32, h: i32) -> Result<Self, String> {
        unsafe {
            let memdc = CreateCompatibleDC(None);
            if memdc.is_invalid() {
                return Err("CreateCompatibleDC 失败".into());
            }
            let mut bmi = BITMAPINFO::default();
            bmi.bmiHeader = BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            };
            let mut bits: *mut c_void = std::ptr::null_mut();
            let hbmp = match CreateDIBSection(Some(memdc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) {
                Ok(b) => b,
                Err(e) => {
                    let _ = DeleteDC(memdc);
                    return Err(format!("CreateDIBSection 失败：{e}"));
                }
            };
            let old = SelectObject(memdc, HGDIOBJ(hbmp.0));
            let mut rc = Self { w, h, memdc, hbmp, old, target: None };
            let props = D2D1_RENDER_TARGET_PROPERTIES {
                r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: 96.0,
                dpiY: 96.0,
                usage: D2D1_RENDER_TARGET_USAGE_NONE,
                minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
            };
            let rt: ID2D1DCRenderTarget = d2d
                .CreateDCRenderTarget(&props)
                .map_err(|e| format!("CreateDCRenderTarget: {e}"))?;
            let brush = rt
                .CreateSolidColorBrush(&D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 1.0 }, None)
                .map_err(|e| format!("CreateSolidColorBrush: {e}"))?;
            rc.target = Some((rt, brush));
            Ok(rc)
        }
    }

    fn target(&self) -> (&ID2D1DCRenderTarget, &ID2D1SolidColorBrush) {
        let (rt, brush) = self.target.as_ref().expect("RenderCache target");
        (rt, brush)
    }
}

impl Drop for RenderCache {
    fn drop(&mut self) {
        unsafe {
            // Release the Direct2D objects while the DC and bitmap are alive.
            drop(self.target.take());
            let _ = SelectObject(self.memdc, self.old);
            let _ = DeleteObject(HGDIOBJ(self.hbmp.0));
            let _ = DeleteDC(self.memdc);
        }
    }
}

fn paint(ed: &mut Editor) -> Result<(), String> {
    unsafe {
        let g = globals()?;
        let w = ed.cw.max(1.0) as i32;
        let h = ed.ch.max(1.0) as i32;
        let needs_new = match ed.render.as_ref() {
            Some(r) => r.w != w || r.h != h,
            None => true,
        };
        if needs_new {
            ed.render = None;
            ed.render = Some(RenderCache::new(&g.d2d, w, h)?);
        }
        let rc = ed.render.as_ref().expect("render cache");
        let (rt, brush) = rc.target();
        let bind = RECT { left: 0, top: 0, right: w, bottom: h };
        rt.BindDC(rc.memdc, &bind).map_err(|e| format!("BindDC: {e}"))?;
        let _ = rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
        rt.BeginDraw();
        let transparent = D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.0 };
        let _ = rt.Clear(Some(&transparent));
        let cv = Canvas {
            rt,
            dw: &g.dw,
            brush: brush.clone(),
            stroke: g.stroke.clone(),
            s: ed.scale,
            w: w as f32,
            h: h as f32,
        };
        let drawn = draw_editor(&cv, ed);
        let ended = if drawn.is_ok() {
            rt.EndDraw(None, None).map_err(|e| format!("Direct2D EndDraw 失败：{e}"))
        } else {
            // Close the Direct2D frame even when drawing bailed out early.
            let _ = rt.EndDraw(None, None);
            Ok(())
        };
        drop(cv);
        if let Err(e) = drawn.and(ended) {
            // Start from a fresh target next time (e.g. D2DERR_RECREATE_TARGET).
            ed.render = None;
            return Err(e);
        }
        let rc = ed.render.as_ref().expect("render cache");
        let screen_dc = GetDC(None);
        let dst = POINT { x: ed.work.left, y: ed.work.top };
        let size = SIZE { cx: w, cy: h };
        let src = POINT { x: 0, y: 0 };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        let up = UpdateLayeredWindow(
            ed.hwnd,
            Some(screen_dc),
            Some(&dst),
            Some(&size),
            Some(rc.memdc),
            Some(&src),
            COLORREF(0),
            Some(&blend),
            ULW_ALPHA,
        );
        let _ = ReleaseDC(None, screen_dc);
        up.map_err(|e| format!("UpdateLayeredWindow 失败：{e}"))
    }
}

// ---- window procedure ------------------------------------------------------

#[derive(Default)]
struct Post {
    hide: bool,
    set_capture: bool,
    release_capture: bool,
}

fn lp_xy(lparam: LPARAM) -> (f32, f32) {
    let x = (lparam.0 & 0xFFFF) as i16 as f32;
    let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
    (x, y)
}

fn track_leave(hwnd: HWND) {
    unsafe {
        let mut t = TRACKMOUSEEVENT {
            cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
            dwFlags: TME_LEAVE,
            hwndTrack: hwnd,
            dwHoverTime: 0,
        };
        let _ = TrackMouseEvent(&mut t);
    }
}

fn handle_ui_message(
    ed: &mut Editor,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> (Option<EditorOutcome>, Post) {
    let mut post = Post::default();
    match msg {
        WM_LBUTTONDOWN => {
            let (x, y) = lp_xy(lparam);
            if let Some(o) = on_mouse_down(ed, x, y) {
                post.hide = true;
                post.release_capture = true;
                return (Some(o), post);
            }
            if ed.drag.is_some() {
                post.set_capture = true;
            }
            let hit = hit_test(ed, x, y);
            let nh = hit.as_ref().filter(|h| !h.disabled).map(|h| h.id.clone());
            set_cursor_for(ed, hit.as_ref());
            ed.hover = nh;
            let _ = paint(ed);
        }
        WM_MOUSEMOVE => {
            let (x, y) = lp_xy(lparam);
            let left = (wparam.0 & 0x0001) != 0;
            if ed.drag.is_some() {
                if left {
                    if update_drag(ed, x, y) {
                        let _ = paint(ed);
                    }
                } else {
                    end_drag(ed);
                    let _ = paint(ed);
                }
            } else {
                let hit = hit_test(ed, x, y);
                let nh = hit.as_ref().filter(|h| !h.disabled).map(|h| h.id.clone());
                set_cursor_for(ed, hit.as_ref());
                if nh != ed.hover {
                    ed.hover = nh;
                    let _ = paint(ed);
                }
            }
            track_leave(ed.hwnd);
        }
        WM_LBUTTONUP => {
            if end_drag(ed) {
                post.release_capture = true;
                let (x, y) = lp_xy(lparam);
                let hit = hit_test(ed, x, y);
                let nh = hit.as_ref().filter(|h| !h.disabled).map(|h| h.id.clone());
                set_cursor_for(ed, hit.as_ref());
                ed.hover = nh;
                let _ = paint(ed);
            }
        }
        WM_CHAR => {
            if let Some(c) = char::from_u32(wparam.0 as u32) {
                if c != '\u{1b}' && (ed.input.is_some() || c == '\t') {
                    editor_key(ed, c);
                    let _ = paint(ed);
                }
            }
        }
        WM_KEYDOWN => {
            if wparam.0 == 0x2E && ed.input.is_some() {
                editor_key(ed, '\u{7f}');
                let _ = paint(ed);
            }
            if wparam.0 == 0x1B {
                if editor_key(ed, '\u{1b}') {
                    let _ = paint(ed);
                    return (None, post);
                }
                let o = finish(ed, false);
                post.hide = true;
                post.release_capture = true;
                return (Some(o), post);
            }
        }
        WM_CLOSE => {
            let o = finish(ed, false);
            post.hide = true;
            post.release_capture = true;
            return (Some(o), post);
        }
        WM_MOUSELEAVE => {
            if ed.drag.is_none() {
                if ed.hover.take().is_some() {
                    let _ = paint(ed);
                }
                set_cursor_for(ed, None);
            }
        }
        _ => {}
    }
    (None, post)
}

unsafe extern "system" fn wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        if msg == WM_EDITOR_DESTROY {
            let _ = DestroyWindow(hwnd);
            return LRESULT(0);
        }
        if msg == WM_PAINT {
            let mut ps = PAINTSTRUCT::default();
            let _ = BeginPaint(hwnd, &mut ps);
            {
                let mut slot = lock_slot();
                if let Some(ed) = slot.editor.as_mut() {
                    if ed.hwnd == hwnd && ed.open {
                        let _ = paint(ed);
                    }
                }
            }
            let _ = EndPaint(hwnd, &ps);
            return LRESULT(0);
        }
        if msg == WM_SETCURSOR {
            if ((lparam.0 & 0xFFFF) as u32) != HTCLIENT {
                return DefWindowProcW(hwnd, msg, wparam, lparam);
            }
            let cursor = {
                let slot = lock_slot();
                slot.editor
                    .as_ref()
                    .filter(|e| e.hwnd == hwnd && e.open)
                    .map(|e| e.cursor)
            };
            return match cursor {
                Some(c) => {
                    apply_cursor(c);
                    LRESULT(1)
                }
                None => DefWindowProcW(hwnd, msg, wparam, lparam),
            };
        }
        let is_ui = matches!(
            msg,
            WM_LBUTTONDOWN | WM_MOUSEMOVE | WM_LBUTTONUP | WM_CHAR | WM_KEYDOWN | WM_CLOSE | WM_MOUSELEAVE
        );
        if !is_ui {
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }
        // Blocking lock, NOT try_lock: while the API thread is serialising a
        // snapshot, a user's click must wait a millisecond, not be dropped.
        // Nothing in this critical section calls a public function that locks
        // the same mutex, and every message-sending side effect (ShowWindow,
        // SetCursor, SetCapture, ReleaseCapture) runs after the guard is gone,
        // so a nested WM_SETCURSOR/WM_PAINT sent from inside those calls can
        // take the lock again without deadlocking.
        let mut outcome: Option<EditorOutcome> = None;
        let mut post = Post::default();
        let mut cursor = CursorKind::Arrow;
        let mut matched = false;
        {
            let mut guard = lock_slot();
            if let Some(ed) = guard.editor.as_mut() {
                if ed.hwnd == hwnd && ed.open {
                    matched = true;
                    let (o, p) = handle_ui_message(ed, msg, wparam, lparam);
                    outcome = o;
                    post = p;
                    cursor = ed.cursor;
                }
            }
            if let Some(o) = outcome {
                guard.outcome = Some(o);
            }
        }
        if post.hide {
            let _ = ShowWindow(hwnd, SW_HIDE);
        }
        if post.release_capture {
            let _ = ReleaseCapture();
        }
        if post.set_capture {
            SetCapture(hwnd);
        }
        if matched {
            if matches!(msg, WM_LBUTTONDOWN | WM_MOUSEMOVE | WM_LBUTTONUP | WM_MOUSELEAVE) {
                apply_cursor(cursor);
            }
            return LRESULT(0);
        }
        DefWindowProcW(hwnd, msg, wparam, lparam)
    }
}

// ---- tests -----------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::DEFAULT_LYRIC_LINES;

    fn region(rc: RegionConfig) -> RegionConfig {
        rc
    }

    #[test]
    fn hex_colors_parse_and_fall_back() {
        let amber = parse_hex("#FFC15A").unwrap();
        assert!((amber.0 - 1.0).abs() < 1e-6 && (amber.1 - 0.757).abs() < 1e-3 && (amber.2 - 0.353).abs() < 1e-3);
        let night = parse_hex(" #0B0E17 ").unwrap();
        assert!((night.0 - 11.0 / 255.0).abs() < 1e-6 && (night.1 - 14.0 / 255.0).abs() < 1e-6 && (night.2 - 23.0 / 255.0).abs() < 1e-6);
        assert_eq!(parse_hex("#GGGGGG"), None);
        assert_eq!(parse_hex("FFC15A"), None);
        assert_eq!(parse_hex("#12345"), None);
    }

    #[test]
    fn open_clamp_keeps_regions_inside_the_work_area() {
        let mut cfg = Config::default();
        cfg.regions.talk.x = 5000.0;
        cfg.regions.talk.y = 5000.0;
        cfg.regions.talk.width = 5000.0;
        cfg.regions.talk.height = 5000.0;
        cfg.regions.music.x = -100.0;
        cfg.regions.music.y = -50.0;
        clamp_all_geometry(&mut cfg, 1366.0, 768.0);
        let t = &cfg.regions.talk;
        assert_eq!((t.x, t.y, t.width, t.height), (0.0, 0.0, 1366.0, 768.0));
        let m = &cfg.regions.music;
        assert_eq!((m.x, m.y), (0.0, 0.0));
        assert_eq!(m.width, 1270.0);
        assert_eq!(m.height, 300.0);
        // police (888,340,430,145) already fits a 1366x768 work area
        let p = &cfg.regions.police;
        assert_eq!((p.x, p.y, p.width, p.height), (888.0, 340.0, 430.0, 145.0));
        // 1024-wide work area: 1270-wide defaults get clamped down.
        let mut cfg = Config::default();
        clamp_all_geometry(&mut cfg, 1024.0, 768.0);
        let t = &cfg.regions.talk;
        assert!(t.x + t.width <= 1024.0 && t.y + t.height <= 768.0);
        assert_eq!(t.width, 1024.0);
        let p = &cfg.regions.police;
        assert_eq!((p.x, p.y, p.width, p.height), (594.0, 340.0, 430.0, 145.0));
        assert!(p.x + p.width <= 1024.0);
        // tiny work area never panics or exceeds bounds
        let mut cfg = Config::default();
        clamp_all_geometry(&mut cfg, 150.0, 80.0);
        assert_eq!(cfg.regions.talk.width, 150.0);
        assert_eq!(cfg.regions.talk.height, 80.0);
        assert_eq!((cfg.regions.talk.x, cfg.regions.talk.y), (0.0, 0.0));
        let p = &cfg.regions.police;
        assert_eq!((p.x, p.y, p.width, p.height), (0.0, 0.0, 150.0, 80.0));
        // four regions are clamped: all of them stay inside the work area
        assert_eq!(RegionKey::ALL.len(), 4);
        for k in RegionKey::ALL {
            let rc = cfg.region(k);
            assert!(rc.x >= 0.0 && rc.y >= 0.0 && rc.x + rc.width <= 150.0 && rc.y + rc.height <= 80.0);
        }
    }

    #[test]
    fn drag_move_clamps_rounds_and_never_changes_size() {
        let (x, y, w, h) = drag_geometry(DragMode::Move, 48.0, 500.0, 300.0, 120.0, 10.4, -20.6, 1366.0, 768.0);
        assert_eq!((x, y, w, h), (58.0, 479.0, 300.0, 120.0));
        let (x, y, w, h) = drag_geometry(DragMode::Move, 48.0, 500.0, 300.0, 120.0, -9999.0, 9999.0, 1366.0, 768.0);
        assert_eq!((x, y, w, h), (0.0, 648.0, 300.0, 120.0));
        let (x, y, _, _) = drag_geometry(DragMode::Move, 48.0, 500.0, 300.0, 120.0, 9999.0, 9999.0, 1366.0, 768.0);
        assert_eq!((x, y), (1066.0, 648.0));
    }

    #[test]
    fn drag_edges_resize_from_the_start_rectangle() {
        let (x, y, w, h) = drag_geometry(DragMode::Resize(Dir::Se), 48.0, 500.0, 300.0, 120.0, 20.0, 30.0, 1366.0, 768.0);
        assert_eq!((x, y, w, h), (48.0, 500.0, 320.0, 150.0));
        let (x, y, w, h) = drag_geometry(DragMode::Resize(Dir::Nw), 48.0, 500.0, 300.0, 120.0, -20.0, -30.0, 1366.0, 768.0);
        assert_eq!((x, y, w, h), (28.0, 470.0, 320.0, 150.0));
        // left edge stays anchored while the opposite edge is fixed
        let (x, _, w, _) = drag_geometry(DragMode::Resize(Dir::W), 100.0, 0.0, 400.0, 100.0, 50.0, 0.0, 1366.0, 768.0);
        assert_eq!((x, w), (150.0, 350.0));
        // east/north single-axis
        let (_, y, w, h) = drag_geometry(DragMode::Resize(Dir::E), 100.0, 100.0, 200.0, 100.0, -50.0, 999.0, 1366.0, 768.0);
        assert_eq!((y, w, h), (100.0, 200.0, 100.0));
        let (_, y, _, h) = drag_geometry(DragMode::Resize(Dir::N), 100.0, 100.0, 200.0, 150.0, 999.0, 30.0, 1366.0, 768.0);
        assert_eq!((y, h), (130.0, 120.0));
    }

    #[test]
    fn drag_resize_respects_min_size_and_work_area_bounds() {
        // shrinking below 200x100 stops at the minimum
        let (x, y, w, h) = drag_geometry(DragMode::Resize(Dir::Se), 48.0, 500.0, 300.0, 120.0, -999.0, -999.0, 1366.0, 768.0);
        assert_eq!((x, y, w, h), (48.0, 500.0, 200.0, 100.0));
        let (x, _, w, _) = drag_geometry(DragMode::Resize(Dir::Nw), 48.0, 500.0, 300.0, 120.0, 999.0, 0.0, 1366.0, 768.0);
        assert_eq!((x, w), (148.0, 200.0));
        // cannot leave the work area: west/north clamp at 0, east/south at W/H
        let (x, y, w, h) = drag_geometry(DragMode::Resize(Dir::Nw), 48.0, 24.0, 300.0, 120.0, -500.0, -500.0, 1366.0, 768.0);
        assert_eq!((x, y, w, h), (0.0, 0.0, 348.0, 144.0));
        let (_, _, w, h) = drag_geometry(DragMode::Resize(Dir::Se), 48.0, 500.0, 300.0, 120.0, 9999.0, 9999.0, 1366.0, 768.0);
        assert_eq!((w, h), (1318.0, 268.0));
        let (_, y, _, h) = drag_geometry(DragMode::Resize(Dir::S), 0.0, 500.0, 300.0, 120.0, 0.0, 9999.0, 1366.0, 768.0);
        assert_eq!((y, h), (500.0, 268.0));
    }

    #[test]
    fn steppers_step_round_and_clamp() {
        let mut rc = region(RegionConfig::default());
        rc.background_opacity = 0.76;
        assert_eq!(stepped(Field::BgOpacity, rc.background_opacity, 1), 0.81);
        assert_eq!(stepped(Field::BgOpacity, 0.99, 1), 1.0);
        assert_eq!(stepped(Field::BgOpacity, 0.01, -1), 0.0);
        rc.shadow_opacity = 0.86;
        assert_eq!(stepped(Field::ShOpacity, rc.shadow_opacity, 1), 0.91);
        assert_eq!(stepped(Field::ShBlur, 2.0, 1), 3.0);
        assert_eq!(stepped(Field::ShBlur, 16.0, 1), 16.0);
        assert_eq!(stepped(Field::ShBlur, 0.0, -1), 0.0);
        assert_eq!(stepped(Field::ShOffX, 1.5, 1), 2.0);
        assert_eq!(stepped(Field::ShOffX, -8.0, -1), -8.0);
        assert_eq!(stepped(Field::ShOffY, 2.0, -1), 1.5);
        assert_eq!(stepped(Field::ShOffY, 7.5, 1), 8.0);
        assert_eq!(field_value_text(Field::ShOpacity, &rc), "86%");
        assert_eq!(field_value_text(Field::ShBlur, &rc), "2 px");
        assert_eq!(field_value_text(Field::ShOffX, &rc), "1.5 px");
        assert_eq!(field_value_text(Field::ShOffY, &rc), "2.0 px");
        assert_eq!(field_value_text(Field::BgOpacity, &rc), "76%");
    }

    #[test]
    fn shadow_fields_are_disabled_while_shadow_is_off() {
        let mut rc = region(RegionConfig::default());
        assert!(rc.shadow_enabled);
        assert!(!field_disabled(&rc, Field::ShOpacity, 1));
        rc.shadow_enabled = false;
        assert!(field_disabled(&rc, Field::ShOpacity, 1));
        assert!(field_disabled(&rc, Field::ShBlur, -1));
        assert!(field_disabled(&rc, Field::ShOffX, 1));
        assert!(field_disabled(&rc, Field::ShOffY, 1));
        // background opacity is not affected by the shadow switch
        assert!(!field_disabled(&rc, Field::BgOpacity, -1));
        rc.shadow_enabled = true;
        rc.shadow_opacity = 0.0;
        assert!(field_disabled(&rc, Field::ShOpacity, -1));
        assert!(!field_disabled(&rc, Field::ShOpacity, 1));
        rc.shadow_opacity = 1.0;
        assert!(field_disabled(&rc, Field::ShOpacity, 1));
        rc.shadow_blur = 16.0;
        assert!(field_disabled(&rc, Field::ShBlur, 1));
        rc.shadow_offset_x = -8.0;
        assert!(field_disabled(&rc, Field::ShOffX, -1));
        rc.shadow_offset_y = 8.0;
        assert!(field_disabled(&rc, Field::ShOffY, 1));
    }

    #[test]
    fn font_stepper_is_integer_two_step_and_bounded() {
        let mut cfg = Config::default();
        let rc = cfg.region_mut(RegionKey::Talk);
        assert!(!font_disabled(rc, false) && !font_disabled(rc, true));
        rc.font_size = 16.0;
        assert!(font_disabled(rc, false));
        rc.font_size = 96.0;
        assert!(font_disabled(rc, true));
        rc.font_size = 32.0;
        // simulated dispatch math
        rc.font_size = (rc.font_size.round() + 2.0).clamp(16.0, 96.0);
        assert_eq!(rc.font_size, 34.0);
        rc.font_size = (rc.font_size.round() - 2.0).clamp(16.0, 96.0);
        assert_eq!(rc.font_size, 32.0);
        rc.font_size = 17.4;
        rc.font_size = (rc.font_size.round() + 2.0).clamp(16.0, 96.0);
        assert_eq!(rc.font_size, 19.0);
    }

    #[test]
    fn toolbar_layout_matches_ux_widths_and_attaches_above_or_inside() {
        // All four region names measure ~23px at 11.5px bold ("电台", "音乐",
        // "NPC", "警察"). Base toolbar 480 + linger group (9 + 48 + 4 + 108) = 649.
        let s = 1.0;
        let cw = 1920.0;
        let ch = 1080.0;
        let music = RegionConfig::music_default();
        let tg = toolbar_geom_for(s, cw, ch, &music, 23.0, false);
        assert!((tg.rect.w - 649.0).abs() < 0.01, "music toolbar width {}", tg.rect.w);
        assert!((tg.rect.h - 48.0).abs() < 0.01);
        assert!((tg.name.w - 55.0).abs() < 0.01);
        // y = 24 < 104 -> inside the card's top-left corner
        assert_eq!((tg.rect.x, tg.rect.y), (58.0, 34.0));
        assert!((tg.bg.w - 62.0).abs() < 0.01 && (tg.bg.h - 34.0).abs() < 0.01);
        assert!((tg.font.w - 112.0).abs() < 0.01);
        assert!((tg.font_minus.w - 31.0).abs() < 0.01);
        assert!((tg.font_plus.w - 31.0).abs() < 0.01);
        assert!((tg.shadow.w - 78.0).abs() < 0.01);
        assert!((tg.more.w - 56.0).abs() < 0.01);
        // linger group: label 48 wide, then a 108 wide stepper (28 | 52 | 28)
        assert!((tg.linger_label.w - 48.0).abs() < 0.01);
        assert!((tg.linger.rect.w - 108.0).abs() < 0.01);
        assert!((tg.linger.minus.w - 28.0).abs() < 0.01);
        assert!((tg.linger.value.w - 52.0).abs() < 0.01);
        assert!((tg.linger.plus.w - 28.0).abs() < 0.01);
        assert!(tg.linger_label.r() <= tg.linger.rect.x + 0.01);
        assert!(tg.linger.minus.r() <= tg.linger.value.x + 0.01);
        assert!(tg.linger.value.r() <= tg.linger.plus.x + 0.01);
        assert!(tg.linger_label.x > tg.more.r(), "linger group must not cover 更多");
        // all children stay inside the toolbar
        for c in [
            tg.name,
            tg.bg,
            tg.text,
            tg.font,
            tg.shadow,
            tg.more,
            tg.linger_label,
            tg.linger.rect,
            tg.linger.minus,
            tg.linger.value,
            tg.linger.plus,
        ] {
            assert!(c.x >= tg.rect.x && c.r() <= tg.rect.r() + 0.01 && c.y >= tg.rect.y && c.b() <= tg.rect.b() + 0.01);
        }
        assert!((tg.rect.r() - (tg.linger.plus.r() + 8.0)).abs() < 0.01, "8px right padding");

        let talk = RegionConfig::talk_default();
        let tg = toolbar_geom_for(s, cw, ch, &talk, 23.0, false);
        assert!((tg.rect.w - 649.0).abs() < 0.01, "talk toolbar width {}", tg.rect.w);
        // y = 500 >= 104 -> above the region: 500 - 58 = 442
        assert_eq!((tg.rect.x, tg.rect.y), (48.0, 442.0));

        let police = RegionConfig::police_default();
        let tg = toolbar_geom_for(s, cw, ch, &police, 23.0, false);
        assert_eq!((tg.rect.x, tg.rect.y), (888.0, 282.0));
        assert!((tg.rect.w - 649.0).abs() < 0.01);

        // 1366x768: NPC (48..697) and police (clamped to 709..1358) sit side by side
        let npc = toolbar_geom_for(s, 1366.0, 768.0, &RegionConfig::npc_default(), 23.0, false);
        let police = toolbar_geom_for(s, 1366.0, 768.0, &RegionConfig::police_default(), 23.0, false);
        assert!((npc.rect.r() - 697.0).abs() < 0.01);
        assert!((police.rect.x - 709.0).abs() < 0.01);
        assert!(npc.rect.r() <= police.rect.x, "npc/police toolbars must not overlap at 1366x768");

        // clamped to the right edge when the region sits near the right side
        let mut rc = RegionConfig::talk_default();
        rc.x = 1900.0;
        let tg = toolbar_geom_for(s, cw, ch, &rc, 23.0, false);
        assert!(tg.rect.r() <= cw - 8.0 + 0.01);
        assert_eq!(tg.rect.r(), 1912.0);
        assert!((tg.rect.x - (cw - 8.0 - 649.0)).abs() < 0.01);
        // clamped to the top edge for a region moved against the top (above branch)
        let mut rc = RegionConfig::talk_default();
        rc.y = 104.0;
        let tg = toolbar_geom_for(s, cw, ch, &rc, 23.0, false);
        assert_eq!(tg.rect.y, 104.0 - 58.0);
        let mut rc = RegionConfig::npc_default();
        rc.y = 1000.0;
        let tg = toolbar_geom_for(s, cw, ch, &rc, 23.0, false);
        assert!(tg.rect.b() <= ch - 8.0 + 0.01);
    }

    #[test]
    fn toolbar_scales_with_dpi() {
        let s = 1.5;
        let rc = RegionConfig::music_default();
        let tg = toolbar_geom_for(s, 2880.0, 1620.0, &rc, 23.0 * s, false);
        assert!((tg.rect.w - 649.0 * s).abs() < 0.01);
        assert!((tg.rect.x - 58.0 * s).abs() < 0.01);
        assert!((tg.rect.y - 34.0 * s).abs() < 0.01);
        assert!((tg.font_minus.w - 31.0 * s).abs() < 0.01);
        assert!((tg.linger.rect.w - 108.0 * s).abs() < 0.01);
        assert!((tg.linger.minus.w - 28.0 * s).abs() < 0.01);
    }

    #[test]
    fn music_lyrics_stepper_geometry_is_music_only_and_fits_common_widths() {
        let s = 1.0;
        let music = RegionConfig::music_default();
        let tg = toolbar_geom_for(s, 1920.0, 1080.0, &music, 23.0, true);
        // base 649 + separator 9 + label 72 + gap 4 + stepper 92 = 826
        assert!((tg.rect.w - 826.0).abs() < 0.01, "music+lyrics toolbar width {}", tg.rect.w);
        assert_eq!((tg.rect.x, tg.rect.y), (58.0, 34.0));
        assert!((tg.lyrics_label.w - 72.0).abs() < 0.01);
        assert!((tg.lyrics.rect.w - 92.0).abs() < 0.01);
        assert!((tg.lyrics.minus.w - 28.0).abs() < 0.01);
        assert!((tg.lyrics.value.w - 36.0).abs() < 0.01);
        assert!((tg.lyrics.plus.w - 28.0).abs() < 0.01);
        // the lyric group sits after linger, left-to-right, with no gap overlap
        assert!((tg.lyrics_label.x - (tg.linger.rect.r() + 9.0)).abs() < 0.01);
        assert!((tg.lyrics.rect.x - (tg.lyrics_label.r() + 4.0)).abs() < 0.01);
        assert!(tg.linger.rect.r() <= tg.lyrics_label.x + 0.01);
        assert!(tg.lyrics_label.r() <= tg.lyrics.rect.x + 0.01);
        assert!(tg.lyrics.minus.r() <= tg.lyrics.value.x + 0.01);
        assert!(tg.lyrics.value.r() <= tg.lyrics.plus.x + 0.01);
        for c in [tg.lyrics_label, tg.lyrics.rect, tg.lyrics.minus, tg.lyrics.value, tg.lyrics.plus] {
            assert!(
                c.x >= tg.rect.x
                    && c.r() <= tg.rect.r() + 0.01
                    && c.y >= tg.rect.y
                    && c.b() <= tg.rect.b() + 0.01
            );
        }
        assert!((tg.rect.r() - tg.lyrics.plus.r() - 8.0).abs() < 0.01, "8px right padding");
        // existing controls keep their positions: linger still follows 更多
        assert!((tg.linger_label.x - (tg.more.r() + 9.0)).abs() < 0.01);

        // Common window sizes: the widened music toolbar stays inside the
        // client area and never collides with another region's toolbar.
        for (cw, ch) in [
            (1024.0f32, 768.0f32),
            (1040.0, 690.0),
            (1280.0, 720.0),
            (1366.0, 768.0),
            (1920.0, 1080.0),
        ] {
            let mut draft = Config::default();
            clamp_all_geometry(&mut draft, cw, ch);
            let mut ed = test_editor(RegionKey::Music);
            ed.cw = cw;
            ed.ch = ch;
            ed.draft = draft;
            let tgm = toolbar_geom(&ed, RegionKey::Music);
            assert!((tgm.rect.w - 826.0).abs() < 0.01, "{cw}x{ch}: width {}", tgm.rect.w);
            assert!(
                tgm.rect.x >= 8.0 - 0.01 && tgm.rect.r() <= cw - 8.0 + 0.01,
                "music lyrics toolbar overflows at {cw}x{ch}: {:?}",
                tgm.rect
            );
            assert!(tgm.rect.y >= 8.0 - 0.01 && tgm.rect.b() <= ch - 8.0 + 0.01);
            assert!(tgm.lyrics.plus.r() <= tgm.rect.r() - 8.0 + 0.01);
            for k in [RegionKey::Talk, RegionKey::Npc, RegionKey::Police] {
                let other = toolbar_geom(&ed, k);
                assert!(
                    (other.rect.w - 649.0).abs() < 0.01,
                    "{k:?} toolbar must not grow for lyrics"
                );
                let (a, b) = (tgm.rect, other.rect);
                assert!(
                    a.r() <= b.x + 0.01
                        || b.r() <= a.x + 0.01
                        || a.b() <= b.y + 0.01
                        || b.b() <= a.y + 0.01,
                    "{cw}x{ch}: music lyrics toolbar overlaps {k:?} toolbar: {a:?} vs {b:?}"
                );
            }
            // With any other region selected the music toolbar keeps the base width.
            for sel in [RegionKey::Talk, RegionKey::Npc, RegionKey::Police] {
                let mut ed2 = test_editor(sel);
                ed2.cw = cw;
                ed2.ch = ch;
                ed2.draft = ed.draft.clone();
                assert!((toolbar_geom(&ed2, RegionKey::Music).rect.w - 649.0).abs() < 0.01);
            }
        }

        // DPI: 826 * s overall and 92 * s for the lyric stepper.
        let s = 1.5;
        let tgs = toolbar_geom_for(s, 2880.0, 1620.0, &music, 23.0 * s, true);
        assert!((tgs.rect.w - 826.0 * s).abs() < 0.01);
        assert!((tgs.rect.x - 58.0 * s).abs() < 0.01);
        assert!((tgs.lyrics_label.w - 72.0 * s).abs() < 0.01);
        assert!((tgs.lyrics.rect.w - 92.0 * s).abs() < 0.01);
        assert!((tgs.lyrics.minus.w - 28.0 * s).abs() < 0.01);
    }

    #[test]
    fn lyrics_hits_only_exist_for_the_selected_music_toolbar() {
        assert_eq!(RegionConfig::default().lyric_lines, DEFAULT_LYRIC_LINES);
        assert_eq!(DEFAULT_LYRIC_LINES, 3);
        assert_eq!((MIN_LYRIC_LINES, MAX_LYRIC_LINES), (1, 7));
        assert_eq!(lyric_text(3), "3 条");
        assert_eq!(lyric_text(1), "1 条");
        assert_eq!(lyric_stepped(1, -1), 1);
        assert_eq!(lyric_stepped(7, 1), 7);
        assert_eq!(lyric_stepped(3, 1), 4);
        assert_eq!(lyric_stepped(3, -1), 2);
        assert_eq!(lyric_stepped(0, -1), 1);
        assert_eq!(lyric_stepped(99, 1), 7);
        assert!(lyric_disabled(1, -1) && !lyric_disabled(1, 1));
        assert!(lyric_disabled(7, 1) && !lyric_disabled(7, -1));

        for sel in RegionKey::ALL {
            let hits = build_hits(&test_editor(sel));
            let lyric_ids: Vec<&str> =
                hits.iter().filter(|h| h.id.contains("lyrics")).map(|h| h.id.as_str()).collect();
            if sel == RegionKey::Music {
                assert_eq!(
                    lyric_ids,
                    vec!["toolbar.music.lyrics.value", "toolbar.music.lyrics.minus", "toolbar.music.lyrics.plus"]
                );
            } else {
                assert!(
                    lyric_ids.is_empty(),
                    "lyrics hits must not exist when {sel:?} is selected: {lyric_ids:?}"
                );
            }
        }

        let mut ed = test_editor(RegionKey::Music);
        let hits = build_hits(&ed);
        let minus = hit_by(&hits, "toolbar.music.lyrics.minus").clone();
        let plus = hit_by(&hits, "toolbar.music.lyrics.plus").clone();
        assert_eq!(minus.kind, "stepper");
        assert_eq!(minus.label.as_deref(), Some("减少显示歌词条数"));
        assert_eq!(minus.value.as_deref(), Some("3 条"));
        assert_eq!(minus.region, Some(RegionKey::Music));
        assert!(!minus.disabled);
        assert_eq!(plus.kind, "stepper");
        assert_eq!(plus.label.as_deref(), Some("增加显示歌词条数"));
        assert_eq!(plus.value.as_deref(), Some("3 条"));
        assert_eq!(plus.region, Some(RegionKey::Music));
        assert!(!plus.disabled);
        let tg = toolbar_geom(&ed, RegionKey::Music);
        assert_eq!(minus.rect, tg.lyrics.minus);
        assert_eq!(plus.rect, tg.lyrics.plus);
        assert!(minus.rect.r() <= plus.rect.x && plus.rect.r() <= tg.rect.r() - 8.0 + 0.01);
        assert!(minus.rect.w >= 24.0 && plus.rect.w >= 24.0 && minus.rect.h == 36.0);

        // decrement: 3 -> 2 -> 1, then clamped at 1 (disabled)
        for want in [2u32, 1, 1] {
            dispatch(&mut ed, &Act::Toolbar(RegionKey::Music, Ctl::LyricMinus));
            assert_eq!(ed.draft.regions.music.lyric_lines, want);
        }
        let hits = build_hits(&ed);
        assert!(hit_by(&hits, "toolbar.music.lyrics.minus").disabled);
        assert!(!hit_by(&hits, "toolbar.music.lyrics.plus").disabled);
        assert_eq!(hit_by(&hits, "toolbar.music.lyrics.minus").value.as_deref(), Some("1 条"));
        // increment: 1 -> 7, then clamped at 7 (disabled)
        for want in [2u32, 3, 4, 5, 6, 7, 7, 7] {
            dispatch(&mut ed, &Act::Toolbar(RegionKey::Music, Ctl::LyricPlus));
            assert_eq!(ed.draft.regions.music.lyric_lines, want);
        }
        let hits = build_hits(&ed);
        assert!(hit_by(&hits, "toolbar.music.lyrics.plus").disabled);
        assert!(!hit_by(&hits, "toolbar.music.lyrics.minus").disabled);
        assert_eq!(hit_by(&hits, "toolbar.music.lyrics.plus").value.as_deref(), Some("7 条"));
        assert_eq!(build_hits(&ed).iter().filter(|h| h.id.contains("lyrics")).count(), 3);

        // a stray lyric action on another region never touches music
        let before = ed.draft.regions.music.lyric_lines;
        dispatch(&mut ed, &Act::Toolbar(RegionKey::Talk, Ctl::LyricPlus));
        assert_eq!(ed.selected, RegionKey::Talk);
        assert_eq!(ed.draft.regions.music.lyric_lines, before);
        assert_eq!(build_hits(&ed).iter().filter(|h| h.id.contains("lyrics")).count(), 0);
        // selecting music again brings the stepper back with the same value
        dispatch(&mut ed, &Act::Toolbar(RegionKey::Music, Ctl::ShadowToggle));
        assert_eq!(build_hits(&ed).iter().filter(|h| h.id.contains("lyrics")).count(), 3);
        assert_eq!(
            hit_by(&build_hits(&ed), "toolbar.music.lyrics.plus").value.as_deref(),
            Some("7 条")
        );
    }

    #[test]
    fn lyrics_draft_value_survives_save_reset_and_cancel() {
        let mut ed = test_editor(RegionKey::Music);
        dispatch(&mut ed, &Act::Toolbar(RegionKey::Music, Ctl::LyricPlus));
        dispatch(&mut ed, &Act::Toolbar(RegionKey::Music, Ctl::LyricPlus));
        assert_eq!(ed.draft.regions.music.lyric_lines, 5);
        // lyric_lines is a music-only value: other regions keep the default 3
        assert_eq!(ed.draft.regions.talk.lyric_lines, DEFAULT_LYRIC_LINES);
        assert_eq!(ed.draft.regions.npc.lyric_lines, DEFAULT_LYRIC_LINES);
        assert_eq!(ed.draft.regions.police.lyric_lines, DEFAULT_LYRIC_LINES);
        let v = serde_json::to_value(&ed.draft).unwrap();
        assert_eq!(v["regions"]["music"]["lyric_lines"], 5);
        match dispatch(&mut ed, &Act::Bottom(BotCtl::Save)) {
            Some(EditorOutcome::Saved(cfg)) => {
                assert_eq!(cfg.regions.music.lyric_lines, 5);
                assert_eq!(cfg.regions.talk.lyric_lines, 3);
                assert_eq!(cfg.regions.npc.lyric_lines, 3);
                assert_eq!(cfg.regions.police.lyric_lines, 3);
            }
            other => panic!("expected Saved, got {other:?}"),
        }
        assert!(!ed.open);

        // 恢复默认 resets lyric_lines to the config default 3
        let mut ed = test_editor(RegionKey::Music);
        ed.draft.regions.music.lyric_lines = 7;
        assert!(hit_by(&build_hits(&ed), "toolbar.music.lyrics.plus").disabled);
        dispatch(&mut ed, &Act::Bottom(BotCtl::Restore));
        assert_eq!(ed.draft.regions.music.lyric_lines, 3);
        assert_eq!(ed.draft.regions.talk.lyric_lines, 3);
        let hits = build_hits(&ed);
        assert_eq!(hit_by(&hits, "toolbar.music.lyrics.plus").value.as_deref(), Some("3 条"));
        assert!(!hit_by(&hits, "toolbar.music.lyrics.plus").disabled);

        // 取消 after an edit never yields a Saved config
        dispatch(&mut ed, &Act::Toolbar(RegionKey::Music, Ctl::LyricMinus));
        assert_eq!(ed.draft.regions.music.lyric_lines, 2);
        assert!(matches!(
            dispatch(&mut ed, &Act::Bottom(BotCtl::Cancel)),
            Some(EditorOutcome::Cancelled)
        ));
        assert!(!ed.open);
    }

    #[test]
    fn music_preview_slots_and_boxes_follow_lyric_lines_1_3_5_7() {
        // Sample pool is big enough for the 7-line maximum: 3 above + 3 below
        // (+ the MAIN/SEC focus entry); 1 and 3 still use the original pair.
        assert_eq!(MUSIC_PREVIEW_ABOVE.len(), 3);
        assert_eq!(MUSIC_PREVIEW_BELOW.len(), 3);
        assert_eq!(MUSIC_PREVIEW_ABOVE[0], "把旧街的灯，留在身后");
        assert_eq!(MUSIC_PREVIEW_BELOW[0], "下一站，仍是未熄灭的夜");
        assert!(MAX_LYRIC_LINES as usize / 2 <= MUSIC_PREVIEW_ABOVE.len());
        assert!(MAX_LYRIC_LINES as usize / 2 <= MUSIC_PREVIEW_BELOW.len());

        // 1 / 3 / 5 / 7 entries: focus slot = N/2 → above = N/2 neighbours,
        // the focus block, then N-1-above below. All N slots are visible.
        let mut spans = Vec::new();
        for n in [1u32, 3, 5, 7] {
            let (above, below) = music_preview_slots(n);
            assert_eq!(above, n as usize / 2);
            assert_eq!(above + 1 + below, n as usize, "n={n} must show all N slots");
            assert_eq!(above + below, n as usize - 1, "one focus slot + N-1 dim neighbours");
            let h_nb = 22.0f32;
            let focus_h = 64.0f32;
            let gap = 8.0f32;
            let center = 120.0f32;
            let ab = vec![h_nb; above];
            let bl = vec![h_nb; below];
            let (main_top, at, bt) = music_preview_boxes(center, focus_h, &ab, &bl, gap);
            assert_eq!(at.len(), above);
            assert_eq!(bt.len(), below);
            assert_eq!(main_top + focus_h * 0.5, center, "focus block stays centred");
            // Actual heights + gap, walking upward from the focus block.
            let mut cursor = main_top;
            for i in (0..above).rev() {
                assert_eq!(at[i] + ab[i], cursor - gap);
                assert!(at[i] < cursor);
                cursor = at[i];
            }
            let stack_top = cursor;
            // ... and downward below the focus block.
            let mut cursor = main_top + focus_h;
            for i in 0..below {
                assert_eq!(bt[i], cursor + gap);
                assert!(bt[i] + bl[i] > cursor);
                cursor = bt[i] + bl[i];
            }
            let stack_bottom = cursor;
            // Exactly N visible entry boxes, in increasing y order, no overlap.
            let mut boxes = Vec::new();
            for i in 0..above {
                boxes.push((at[i], at[i] + ab[i]));
            }
            boxes.push((main_top, main_top + focus_h));
            for i in 0..below {
                boxes.push((bt[i], bt[i] + bl[i]));
            }
            assert_eq!(boxes.len(), n as usize);
            for w in boxes.windows(2) {
                assert!(w[0].1 + gap <= w[1].0 + 0.001, "boxes overlap for n={n}");
            }
            // All N rows fit in this symmetric 300-tall box.
            assert!(stack_top >= center - 150.0 && stack_bottom <= center + 150.0);
            spans.push(stack_bottom - stack_top);
        }
        // More visible slots ⇒ a taller column ⇒ visibly different layout.
        assert_eq!(spans, vec![64.0, 124.0, 184.0, 244.0]);
        // N=1 is exactly the centred focus block, no neighbours.
        let (top, at, bt) = music_preview_boxes(100.0, 64.0, &[], &[], 8.0);
        assert_eq!(top, 68.0);
        assert!(at.is_empty() && bt.is_empty());
        // Uneven, actual neighbour heights are honoured (not a fixed row step).
        let (mt, at, bt) = music_preview_boxes(200.0, 40.0, &[10.0, 25.0], &[15.0], 6.0);
        assert_eq!(mt, 180.0);
        assert_eq!(at[1], 180.0 - 6.0 - 25.0);
        assert_eq!(at[0], at[1] - 6.0 - 10.0);
        assert_eq!(bt[0], 220.0 + 6.0);
        // Defensive clamp: 0 → 1 slot; anything > 7 → 7 slots. Slicing the
        // pools with the returned counts can never panic for any input.
        assert_eq!(music_preview_slots(0), (0, 0));
        assert_eq!(music_preview_slots(99), (3, 3));
        for n in 0..=12u32 {
            let (a, b) = music_preview_slots(n);
            assert!((1..=7).contains(&(a + 1 + b)));
            assert!(a <= MUSIC_PREVIEW_ABOVE.len() && b <= MUSIC_PREVIEW_BELOW.len());
        }
    }

    #[test]
    fn bottom_bar_fits_at_1366_and_1024() {
        for (cw, ch) in [(1366.0, 768.0), (1024.0, 768.0), (1920.0, 1080.0)] {
            let b = bar_geom_for(1.0, cw, ch);
            assert!(b.rect.x >= 0.0 && b.rect.r() <= cw + 0.01);
            assert!(b.rect.y >= 0.0 && b.rect.b() <= ch + 0.01);
            assert!((b.rect.w - 1180.0f32.min(cw - 32.0)).abs() < 0.01);
            assert!((b.rect.h - 112.0).abs() < 0.01);
            assert!((b.rect.b() - (ch - 20.0)).abs() < 0.01);
            // restore < cancel < save, all inside the bar and non-overlapping
            assert!(b.restore.r() <= b.cancel.x + 0.01 && b.cancel.r() <= b.save.x + 0.01);
            assert!(b.restore.x >= b.rect.x + 0.01 && b.save.r() <= b.rect.r() - 23.0);
            // mode segments inside their slot, in order
            for i in 0..4 {
                let sg = b.mode_segs[i];
                assert!(sg.x >= b.mode_slot.x && sg.r() <= b.mode_slot.r());
                if i > 0 {
                    assert!(b.mode_segs[i - 1].r() <= sg.x);
                }
            }
            // right steppers inside the bar and non-overlapping with the left group
            assert!(b.opacity.rect.r() < b.delay.rect.x);
            assert!(b.delay.rect.r() <= b.rect.r() - 23.0);
            assert!(b.mode_slot.r() < b.opacity.rect.x, "left/right groups overlap at width {cw}");
            // no overlap of top-row buttons with the title block at 1024 too
            assert!(b.restore.x > b.rect.x + 200.0);
            assert!(b.opacity.minus.r() <= b.opacity.plus.x);
            assert!(b.opacity.rect.r() + 56.0 <= b.delay.rect.x);
            assert!(b.delay.minus.r() <= b.delay.plus.x);
        }
    }

    #[test]
    fn selected_region_is_last_in_paint_order_and_first_in_hit_order() {
        for sel in RegionKey::ALL {
            let po = paint_order(sel);
            assert_eq!(po.len(), 4);
            assert_eq!(po[3], sel);
            let ho = top_hit_order(sel);
            assert_eq!(ho.len(), 4);
            assert_eq!(ho[0], sel);
            for k in ho.iter().skip(1) {
                assert_ne!(*k, sel);
            }
            // the non-selected toolbars are visited top-most first (reverse ALL)
            let rest: Vec<RegionKey> = RegionKey::ALL.into_iter().rev().filter(|k| *k != sel).collect();
            assert_eq!(&ho[1..], rest.as_slice());
            let mut sorted = po;
            sorted.sort_by_key(|k| k.index());
            assert_eq!(sorted, RegionKey::ALL);
        }
    }

    #[test]
    fn handle_centres_and_hit_boxes_are_24px_at_the_regions_extents() {
        let reg = R::new(48.0, 500.0, 1270.0, 200.0);
        assert_eq!(handle_center(reg, Dir::Nw), (48.0, 500.0));
        assert_eq!(handle_center(reg, Dir::N), (683.0, 500.0));
        assert_eq!(handle_center(reg, Dir::Ne), (1318.0, 500.0));
        assert_eq!(handle_center(reg, Dir::E), (1318.0, 600.0));
        assert_eq!(handle_center(reg, Dir::Se), (1318.0, 700.0));
        assert_eq!(handle_center(reg, Dir::S), (683.0, 700.0));
        assert_eq!(handle_center(reg, Dir::Sw), (48.0, 700.0));
        assert_eq!(handle_center(reg, Dir::W), (48.0, 600.0));
        for d in Dir::ALL {
            let (dx, dy) = (d.dx(), d.dy());
            assert!(matches!(dx, -1..=1) && matches!(dy, -1..=1) && (dx != 0 || dy != 0));
        }
        assert_eq!(Dir::ALL.len(), 8);
        let (cx, cy) = handle_center(reg, Dir::E);
        let s: f32 = 1.25;
        let hit = R::new(cx * s - 12.0 * s, cy * s - 12.0 * s, 24.0 * s, 24.0 * s);
        assert!((hit.w - 30.0).abs() < 0.01 && (hit.x + hit.w * 0.5 - cx * s).abs() < 0.01);
    }

    #[test]
    fn shadow_samples_follow_switch_opacity_and_blur() {
        let mut rc = RegionConfig::default();
        let base = shadow_samples(&rc);
        assert!(base.len() >= 5, "centre + ring samples expected, got {}", base.len());
        rc.shadow_enabled = false;
        assert!(shadow_samples(&rc).is_empty());
        rc.shadow_enabled = true;
        rc.shadow_opacity = 0.0;
        assert!(shadow_samples(&rc).is_empty());
        rc.shadow_opacity = 0.86;
        rc.shadow_blur = 12.0;
        let wide = shadow_samples(&rc);
        assert!(wide.len() > base.len());
        let far = wide.iter().map(|s| (s.dx * s.dx + s.dy * s.dy).sqrt()).fold(0.0, f32::max);
        let near = base.iter().map(|s| (s.dx * s.dx + s.dy * s.dy).sqrt()).fold(0.0, f32::max);
        assert!(far > near);
        for s in &wide {
            assert!(s.alpha > 0.0 && s.alpha <= 0.86 + 1e-5);
        }
    }

    #[test]
    fn ro_handler_helpers_round_to_sensible_precision() {
        assert_eq!(round_to(0.76 + 0.05, 2), 0.81);
        assert_eq!(round_to(0.86 - 0.05, 2), 0.81);
        assert_eq!(round_to(1.5 + 0.5, 1), 2.0);
        assert_eq!(clamp_f(5.0, 10.0, 2.0), 2.0);
        assert_eq!(clamp_f(5.0, 2.0, 10.0), 5.0);
        assert_eq!(round_to(32.4, 0), 32.0);
    }

    #[test]
    fn popover_geometry_flips_above_near_the_bottom_bar() {
        // Build a synthetic popup position test using the same formulas as pop_geom.
        let s = 1.0f32;
        let cw = 1366.0;
        let ch = 768.0;
        let (pw, ph) = (264.0, 312.0);
        let bar_top = ch - 20.0 - 112.0;
        let below_limit = bar_top - 8.0;
        // talk toolbar at y=442 (above region y=500): below = 442+48+8 = 498; 498+312=810 > 628 -> flip above
        let toolbar = R::new(48.0, 442.0, 550.0, 48.0);
        let below = toolbar.b() + 8.0 * s;
        assert!(below + ph > below_limit);
        let above = toolbar.y - 8.0 * s - ph;
        assert!(above >= 8.0 * s);
        assert_eq!(above, 122.0);
        // a toolbar near the top has room below: 34+48+8=90, 90+312=402 <= 628
        let toolbar = R::new(58.0, 34.0, 480.0, 48.0);
        let below = toolbar.b() + 8.0 * s;
        assert!(below + ph <= below_limit);
        // horizontal clamp
        let x = clamp_f(1250.0, 8.0, cw - 8.0 - pw);
        assert_eq!(x, cw - 8.0 - pw);
    }

    fn test_editor(selected: RegionKey) -> Editor {
        let mut draft = Config::default();
        clamp_all_geometry(&mut draft, 1366.0, 768.0);
        Editor {
            hwnd: HWND::default(),
            draft,
            work: RECT { left: 0, top: 0, right: 1366, bottom: 768 },
            cw: 1366.0,
            ch: 768.0,
            scale: 1.0,
            selected,
            popover: None,
            drag: None,
            hover: None,
            input: None,
            folded: false,
            cursor: CursorKind::Arrow,
            name_w: [23.0; 4],
            render: None,
            open: true,
            categories_locked: false,
            _app: HWND::default(),
        }
    }

    #[test]
    fn editor_input_avoids_dragged_region_and_restores_panel() {
        let k = RegionKey::Npc;
        let mut ed = test_editor(k);
        let panel = bar_geom(&ed).rect;
        start_drag(&mut ed, k, DragMode::Move, 300., 400.);
        assert!(update_drag(&mut ed, 550., 760.));
        assert!(dragging(&ed));
        assert!(!build_hits(&ed).iter().any(|h| matches!(h.act, Act::Bottom(_))));
        assert!(end_drag(&mut ed));
        let card = region_rect(&ed, k);
        assert!(ed.folded && overlaps(panel, card));
        assert!(!overlaps(bar_geom(&ed).rect, card));
        assert_eq!(hit_test(&ed, card.cx(), card.cy()).unwrap().act, Act::Move(k));
        let tab = fold_rect(&ed, &bar_geom(&ed));
        on_mouse_down(&mut ed, tab.cx(), tab.cy());
        assert!(!ed.folded);
        assert!(editor_key(&mut ed, '\t') && ed.folded);
        let save = bar_geom(&ed).save;
        assert!(matches!(on_mouse_down(&mut ed, save.cx(), save.cy()), Some(EditorOutcome::Saved(_))));
    }

    #[test]
    fn editor_input_click_type_commit_and_cancel() {
        let mut ed = test_editor(RegionKey::Music);
        for (id, text) in [
            ("toolbar.music.font.value", "43"),
            ("toolbar.music.linger.value", "2.7"),
            ("toolbar.music.lyrics.value", "6"),
            ("editor.opacity.value", "83"),
            ("editor.delay.value", "175"),
        ] {
            let rect = hit_by(&build_hits(&ed), id).rect;
            on_mouse_down(&mut ed, rect.cx(), rect.cy());
            assert!(ed.input.is_some(), "{id}");
            for c in text.chars() { editor_key(&mut ed, c); }
            editor_key(&mut ed, '\r');
            assert!(ed.input.is_none());
        }
        assert_eq!(ed.draft.regions.music.font_size, 43.);
        assert_eq!(ed.draft.regions.music.linger_ms, 2700);
        assert_eq!(ed.draft.regions.music.lyric_lines, 6);
        assert_eq!(ed.draft.opacity, 0.83);
        assert_eq!(ed.draft.delay_ms, 175);
        begin_number(&mut ed, Number::Delay);
        for c in "2001\r".chars() { editor_key(&mut ed, c); }
        assert!(ed.input.is_some());
        assert!(editor_key(&mut ed, '\u{1b}'));
        assert_eq!(ed.draft.delay_ms, 175);
        begin_number(&mut ed, Number::Delay);
        for c in "121\u{8}5".chars() { editor_key(&mut ed, c); }
        let save = bar_geom(&ed).save;
        match on_mouse_down(&mut ed, save.cx(), save.cy()) {
            Some(EditorOutcome::Saved(cfg)) => assert_eq!(cfg.delay_ms, 125),
            _ => panic!("expected a saved draft"),
        }
    }

    #[test]
    fn editor_input_popover_values_and_disabled_shadow() {
        let k = RegionKey::Talk;
        let mut ed = test_editor(k);
        ed.draft.region_mut(k).shadow_enabled = true;
        for (kind, field, text, expected) in [
            (PopKind::Bg, Field::BgOpacity, "37", 0.37),
            (PopKind::Shadow, Field::ShOpacity, "79", 0.79),
            (PopKind::Shadow, Field::ShBlur, "11", 11.),
            (PopKind::Shadow, Field::ShOffX, "-3.7", -3.7),
            (PopKind::Shadow, Field::ShOffY, "2.4", 2.4),
        ] {
            ed.popover = None;
            toggle_pop(&mut ed, k, kind);
            let rect = hit_by(&build_hits(&ed), &format!("{}.value", field.id())).rect;
            on_mouse_down(&mut ed, rect.cx(), rect.cy());
            for c in text.chars() { editor_key(&mut ed, c); }
            editor_key(&mut ed, '\r');
            assert_eq!(field_value(ed.draft.region(k), field), expected);
        }
        let blur = hit_by(&build_hits(&ed), "shadowpop.blur.value").rect;
        on_mouse_down(&mut ed, blur.cx(), blur.cy());
        editor_key(&mut ed, '7');
        let save = bar_geom(&ed).save;
        match on_mouse_down(&mut ed, save.cx(), save.cy()) {
            Some(EditorOutcome::Saved(cfg)) => assert_eq!(field_value(cfg.region(k), Field::ShBlur), 7.),
            _ => panic!("expected save directly from popover"),
        }
        toggle_pop(&mut ed, k, PopKind::Shadow);
        ed.draft.region_mut(k).shadow_enabled = false;
        let hit = hit_by(&build_hits(&ed), "shadowpop.blur.value").clone();
        assert!(hit.disabled);
        on_mouse_down(&mut ed, hit.rect.cx(), hit.rect.cy());
        assert!(ed.input.is_none());
    }

    #[test]
    fn linger_stepper_steps_100ms_rounds_and_clamps() {
        assert_eq!(RegionConfig::default().linger_ms, 1000);
        assert_eq!(linger_text(1000), "1.0 s");
        assert_eq!(linger_stepped(1000, 1), 1100);
        assert_eq!(linger_stepped(1000, -1), 900);
        assert_eq!(linger_text(1100), "1.1 s");
        assert_eq!(linger_stepped(0, -1), 0);
        assert_eq!(linger_stepped(0, 1), 100);
        assert_eq!(linger_stepped(60_000, 1), 60_000);
        assert_eq!(linger_stepped(59_950, 1), 60_000);
        assert_eq!(linger_stepped(50, -1), 0);
        assert_eq!(linger_stepped(60_000, -1), 59_900);
        assert_eq!(linger_text(0), "0.0 s");
        assert_eq!(linger_text(60_000), "60.0 s");
        assert!(linger_disabled(0, -1) && !linger_disabled(0, 1));
        assert!(linger_disabled(60_000, 1) && !linger_disabled(60_000, -1));
        assert!(!linger_disabled(1000, -1) && !linger_disabled(1000, 1));
        // it is the per-region field, not the global appearance delay
        let mut cfg = Config::default();
        cfg.delay_ms = 250;
        assert_eq!(cfg.regions.police.linger_ms, 1000);
        assert_eq!(cfg.delay_ms, 250);
    }

    #[test]
    fn police_region_has_its_own_labels_palette_and_defaults() {
        assert_eq!(toolbar_name(RegionKey::Police), "警察");
        assert_eq!(semantic_label(RegionKey::Police), "警察");
        assert_eq!(toolbar_name(RegionKey::Talk), "电台");
        assert_eq!(semantic_label(RegionKey::Talk), "电台");
        assert_eq!(toolbar_name(RegionKey::Music), "音乐");
        assert_eq!(toolbar_name(RegionKey::Npc), "NPC");
        let mut seen: Vec<Rgb> = Vec::new();
        for k in RegionKey::ALL {
            let c = accent_rgb(k);
            assert!(
                !seen.iter().any(|o| (o.0 - c.0).abs() < 1e-6 && (o.1 - c.1).abs() < 1e-6 && (o.2 - c.2).abs() < 1e-6),
                "each region needs its own accent"
            );
            seen.push(c);
            assert!(name_text_rgb(k).0 >= accent_rgb(k).0 - 0.01);
        }
        // police accent is a warm red, distinct from talk's amber
        let (pr, _, pb) = accent_rgb(RegionKey::Police);
        let (tr, _, tb) = accent_rgb(RegionKey::Talk);
        assert!(pr - pb > 0.35 && tr - tb > 0.35);
        let p = RegionConfig::police_default();
        assert_eq!((p.x, p.y, p.width, p.height, p.font_size), (888.0, 340.0, 430.0, 145.0, 30.0));
        assert_eq!(p.color.to_ascii_uppercase(), "#FFE4D6");
        assert_eq!(p.linger_ms, 1000);
    }

    #[test]
    fn four_region_hits_cover_police_and_each_toolbar_linger_stepper() {
        for sel in RegionKey::ALL {
            let ed = test_editor(sel);
            let hits = build_hits(&ed);
            for k in RegionKey::ALL {
                assert!(
                    hits.iter().any(|h| h.id == format!("region.{}.move", k.key())),
                    "missing body hit for {}",
                    k.key()
                );
                for suffix in [
                    "bg",
                    "text",
                    "font.minus",
                    "font.plus",
                    "shadow.toggle",
                    "shadow.more",
                    "linger.minus",
                    "linger.plus",
                ] {
                    let id = format!("toolbar.{}.{}", k.key(), suffix);
                    assert!(hits.iter().any(|h| h.id == id), "missing {id}");
                }
                let minus = hits.iter().find(|h| h.id == format!("toolbar.{}.linger.minus", k.key())).unwrap();
                let plus = hits.iter().find(|h| h.id == format!("toolbar.{}.linger.plus", k.key())).unwrap();
                assert_eq!(plus.value.as_deref(), Some("1.0 s"));
                assert_eq!(minus.kind, "stepper");
                assert_eq!(minus.region, Some(k));
                assert!(!minus.disabled && !plus.disabled);
                assert!(minus.rect.r() <= plus.rect.x + 0.01 && minus.rect.w > 0.0);
            }
            // only the selected region exposes handles (8)
            let handles: Vec<&Hit> = hits.iter().filter(|h| h.kind == "resize").collect();
            assert_eq!(handles.len(), 8);
            assert!(handles.iter().all(|h| h.region == Some(sel)));
            assert!(hits.iter().any(|h| h.id == format!("region.{}.resize.nw", sel.key())));
            if sel != RegionKey::Police {
                assert!(!hits.iter().any(|h| h.id == "region.police.resize.nw"));
            }
            // global appearance-delay stepper is still there and separate from linger
            assert!(hits.iter().any(|h| h.id == "editor.delay.plus"));
            assert!(hits.iter().any(|h| h.id == "editor.delay.minus"));
            assert_eq!(ed.draft.delay_ms, 0);
            assert!(pop_geom(&ed).is_none());
            assert_eq!(paint_order(sel)[3], sel);
            assert_eq!(top_hit_order(sel)[0], sel);
        }
    }

    #[test]
    fn dispatch_linger_edits_selected_region_and_save_carries_four_regions() {
        let mut ed = test_editor(RegionKey::Talk);
        // clicking the police linger + selects Police and only edits police's draft
        let out = dispatch(&mut ed, &Act::Toolbar(RegionKey::Police, Ctl::LingerPlus));
        assert!(out.is_none());
        assert_eq!(ed.selected, RegionKey::Police);
        assert_eq!(ed.draft.regions.police.linger_ms, 1100);
        assert_eq!(ed.draft.regions.talk.linger_ms, 1000);
        dispatch(&mut ed, &Act::Toolbar(RegionKey::Police, Ctl::LingerMinus));
        dispatch(&mut ed, &Act::Toolbar(RegionKey::Police, Ctl::LingerMinus));
        assert_eq!(ed.draft.regions.police.linger_ms, 900);
        assert_eq!(ed.draft.regions.music.linger_ms, 1000);
        // clamping through the real dispatch path
        ed.draft.regions.police.linger_ms = 60_000;
        dispatch(&mut ed, &Act::Toolbar(RegionKey::Police, Ctl::LingerPlus));
        assert_eq!(ed.draft.regions.police.linger_ms, 60_000);
        ed.draft.regions.police.linger_ms = 40;
        dispatch(&mut ed, &Act::Toolbar(RegionKey::Police, Ctl::LingerMinus));
        assert_eq!(ed.draft.regions.police.linger_ms, 0);
        // per-region for every key, including talk/music/npc
        for (i, k) in RegionKey::ALL.into_iter().enumerate() {
            ed.draft.region_mut(k).linger_ms = 1000;
            for _ in 0..i {
                dispatch(&mut ed, &Act::Toolbar(k, Ctl::LingerPlus));
            }
            assert_eq!(ed.draft.region(k).linger_ms, 1000 + 100 * i as u32);
        }
        // global appearance delay is a different field and is untouched
        assert_eq!(ed.draft.delay_ms, 0);
        assert!(dispatch(&mut ed, &Act::Bottom(BotCtl::Delay(1))).is_none());
        assert_eq!(ed.draft.delay_ms, 50);
        assert_eq!(ed.draft.regions.police.linger_ms, 1300);
        // save: Saved(cfg) carries all four regions and their linger_ms values
        ed.draft.regions.police.x = 900.0;
        ed.draft.regions.police.linger_ms = 2500;
        ed.draft.regions.talk.linger_ms = 0;
        match dispatch(&mut ed, &Act::Bottom(BotCtl::Save)) {
            Some(EditorOutcome::Saved(cfg)) => {
                assert_eq!(RegionKey::ALL.len(), 4);
                assert_eq!(cfg.regions.talk.linger_ms, 0);
                assert_eq!(cfg.regions.music.linger_ms, 1100);
                assert_eq!(cfg.regions.npc.linger_ms, 1200);
                assert_eq!(cfg.regions.police.linger_ms, 2500);
                assert_eq!(
                    (cfg.regions.police.x, cfg.regions.police.y, cfg.regions.police.width, cfg.regions.police.height),
                    (900.0, 340.0, 430.0, 145.0)
                );
                assert_eq!(cfg.regions.police.font_size, 30.0);
                assert_eq!(cfg.delay_ms, 50);
            }
            other => panic!("expected Saved, got {other:?}"),
        }
        assert!(!ed.open);
    }

    #[test]
    fn restore_defaults_resets_all_four_regions_and_lingers() {
        let mut ed = test_editor(RegionKey::Npc);
        for k in RegionKey::ALL {
            ed.draft.region_mut(k).linger_ms = 5000;
            ed.draft.region_mut(k).x += 3.0;
        }
        ed.draft.delay_ms = 700;
        ed.selected = RegionKey::Police;
        assert!(dispatch(&mut ed, &Act::Bottom(BotCtl::Restore)).is_none());
        assert!(ed.open);
        let d = Config::default();
        for k in RegionKey::ALL {
            assert_eq!(ed.draft.region(k).linger_ms, 1000);
            assert_eq!(ed.draft.region(k).linger_ms, d.region(k).linger_ms);
            assert_eq!((ed.draft.region(k).x, ed.draft.region(k).y), (d.region(k).x, d.region(k).y));
            assert_eq!(
                (ed.draft.region(k).width, ed.draft.region(k).height),
                (d.region(k).width, d.region(k).height)
            );
        }
        assert_eq!(ed.draft.regions.police.x, 888.0);
        assert_eq!(ed.draft.delay_ms, d.delay_ms);
        // cancel after edits -> Cancelled (not Saved)
        dispatch(&mut ed, &Act::Toolbar(RegionKey::Police, Ctl::LingerPlus));
        assert_eq!(ed.draft.regions.police.linger_ms, 1100);
        assert!(matches!(dispatch(&mut ed, &Act::Bottom(BotCtl::Cancel)), Some(EditorOutcome::Cancelled)));
        assert!(!ed.open);
    }

    fn hit_by<'a>(hits: &'a [Hit], id: &str) -> &'a Hit {
        hits.iter().find(|h| h.id == id).unwrap_or_else(|| panic!("missing hit {id}"))
    }

    #[test]
    fn category_chips_fit_the_bottom_bar_at_1024_1040_1366_and_1920() {
        for (cw, ch) in [
            (1024.0f32, 768.0f32),
            (1040.0, 690.0),
            (1366.0, 768.0),
            (1920.0, 1080.0),
        ] {
            let b = bar_geom_for(1.0, cw, ch);
            assert!(b.rect.x >= 0.0 && b.rect.r() <= cw && b.rect.y >= 0.0 && b.rect.b() <= ch);
            // the group lives in row 1: right of the title block, left of 恢复默认
            assert!(b.categories_label.x >= b.rect.x + 250.0, "cw {cw}");
            assert!(b.categories_label.r() <= b.categories[0].x);
            let mut right = b.categories_label.r();
            for i in 0..4 {
                let c = b.categories[i];
                assert!(c.w >= 40.0 && c.h >= 26.0, "chip {i} too small at {cw}");
                assert!(
                    c.x > right && c.y >= b.rect.y + 12.0 && c.b() <= b.rect.y + 60.0,
                    "chip {i} is not in row 1 at {cw}: {c:?}"
                );
                assert!(
                    c.r() <= b.restore.x - 8.0,
                    "chip {i} collides with the buttons at {cw}: {} > {}",
                    c.r(),
                    b.restore.x
                );
                right = c.r();
            }
            for sg in b.mode_segs {
                assert!(b.categories_label.b() < sg.y, "category row overlaps the mode row at {cw}");
            }
            let mut ed = test_editor(RegionKey::Talk);
            ed.cw = cw;
            ed.ch = ch;
            let hits = build_hits(&ed);
            let cat: Vec<&Hit> = hits.iter().filter(|h| h.id.starts_with("editor.category.")).collect();
            assert_eq!(cat.len(), 4);
            for i in 0..4 {
                for j in i + 1..4 {
                    let a = cat[i].rect;
                    let o = cat[j].rect;
                    assert!(
                        a.r() <= o.x + 0.01 || o.r() <= a.x + 0.01 || a.b() <= o.y + 0.01 || o.b() <= a.y + 0.01,
                        "category hit {i} overlaps {j} at {cw}"
                    );
                }
            }
        }
    }

    #[test]
    fn recognition_presets_round_trip_and_respect_running_lock() {
        let mut ed = test_editor(RegionKey::Talk);
        for cw in [1024., 1366., 1920.] {
            ed.cw = cw;
            let bar = bar_geom(&ed);
            let buttons = preset_buttons(&ed, &bar);
            assert!(buttons[0].2.x > fold_rect(&ed, &bar).r());
            assert!(buttons[1].2.r() < bar.categories_label.x);
            assert!(buttons[0].2.w >= 64.);
        }
        ed.cw = 1366.;
        for preset in [RecognitionPreset::Music, RecognitionPreset::Game] {
            let (_, id, rect) = preset_buttons(&ed, &bar_geom(&ed)).into_iter()
                .find(|b| b.0 == preset).unwrap();
            on_mouse_down(&mut ed, rect.cx(), rect.cy());
            assert_eq!(hit_by(&build_hits(&ed), id).on, Some(true));
            let saved: Config = serde_json::from_value(serde_json::to_value(&ed.draft).unwrap()).unwrap();
            assert_eq!(saved.recognition_preset(), Some(preset));
            assert_eq!(saved.enabled_kinds.len(), if preset == RecognitionPreset::Music { 2 } else { 4 });
        }
        ed.categories_locked = true;
        dispatch(&mut ed, &Act::Bottom(BotCtl::Preset(RecognitionPreset::Music)));
        assert_eq!(ed.draft.recognition_preset(), Some(RecognitionPreset::Game));
        assert!(!build_hits(&ed).iter().any(|h| h.id.starts_with("editor.preset.")));
    }

    #[test]
    fn category_toggles_edit_enabled_kinds_canonically_and_keep_one_enabled() {
        let mut ed = test_editor(RegionKey::Talk);
        let hits = build_hits(&ed);
        for k in RegionKey::ALL {
            let h = hit_by(&hits, &format!("editor.category.{}", k.kind_key()));
            assert_eq!(h.kind, "toggle");
            assert_eq!(h.on, Some(true));
            assert!(!h.disabled);
            assert_eq!(h.label.as_deref(), Some(toolbar_name(k)));
            assert!(h.rect.w > 0.0 && h.rect.h > 0.0);
        }
        assert_eq!(ed.draft.enabled_kinds, vec!["radio", "music", "npc", "police"]);
        assert!(hits.iter().all(|h| h.id != "editor.categories.hint"));

        // turning Music and Npc off leaves radio + police, in canonical order
        assert!(dispatch(&mut ed, &Act::Bottom(BotCtl::Category(RegionKey::Music))).is_none());
        assert!(dispatch(&mut ed, &Act::Bottom(BotCtl::Category(RegionKey::Npc))).is_none());
        assert_eq!(ed.draft.enabled_kinds, vec!["radio", "police"]);
        assert_eq!(ed.selected, RegionKey::Talk, "category toggles do not change the selected region");
        let hits = build_hits(&ed);
        assert_eq!(hit_by(&hits, "editor.category.music").on, Some(false));
        assert_eq!(hit_by(&hits, "editor.category.npc").on, Some(false));
        assert_eq!(hit_by(&hits, "editor.category.radio").on, Some(true));
        assert!(!hit_by(&hits, "editor.category.music").disabled);

        // radio off -> only police remains; its chip becomes the protected last one
        dispatch(&mut ed, &Act::Bottom(BotCtl::Category(RegionKey::Talk)));
        assert_eq!(ed.draft.enabled_kinds, vec!["police"]);
        let hits = build_hits(&ed);
        assert!(hit_by(&hits, "editor.category.police").disabled);
        assert_eq!(hit_by(&hits, "editor.category.police").on, Some(true));
        assert!(!hit_by(&hits, "editor.category.radio").disabled);
        // removing the last category is a no-op through dispatch as well
        dispatch(&mut ed, &Act::Bottom(BotCtl::Category(RegionKey::Police)));
        assert_eq!(ed.draft.enabled_kinds, vec!["police"]);
        // adding Music restores canonical order (music before police)
        dispatch(&mut ed, &Act::Bottom(BotCtl::Category(RegionKey::Music)));
        assert_eq!(ed.draft.enabled_kinds, vec!["music", "police"]);
        assert!(!hit_by(&build_hits(&ed), "editor.category.police").disabled);

        // the pure helper mirrors the UI rule
        let mut only_police = Config::default();
        only_police.enabled_kinds = vec!["police".into()];
        assert_eq!(toggled_kinds(&only_police, RegionKey::Police), None);
        assert_eq!(
            toggled_kinds(&only_police, RegionKey::Npc),
            Some(vec!["npc".to_string(), "police".to_string()])
        );

        // the saved config carries the toggled categories
        match dispatch(&mut ed, &Act::Bottom(BotCtl::Save)) {
            Some(EditorOutcome::Saved(cfg)) => assert_eq!(cfg.enabled_kinds, vec!["music", "police"]),
            other => panic!("expected Saved, got {other:?}"),
        }
    }

    #[test]
    fn locked_categories_show_state_but_are_disabled_with_a_hint() {
        let mut ed = test_editor(RegionKey::Talk);
        ed.draft.enabled_kinds = vec!["radio".into(), "police".into()];
        ed.categories_locked = true;
        let hits = build_hits(&ed);
        for k in RegionKey::ALL {
            let h = hit_by(&hits, &format!("editor.category.{}", k.kind_key()));
            assert!(h.disabled, "{} must be disabled while recognition runs", k.kind_key());
            assert_eq!(h.kind, "toggle");
            assert_eq!(h.on, Some(k == RegionKey::Talk || k == RegionKey::Police));
        }
        let hint = hit_by(&hits, "editor.categories.hint");
        assert_eq!(hint.kind, "note");
        assert_eq!(hint.label.as_deref(), Some("停止识别后可切换模式和类别"));
        assert!(hint.disabled);
        assert!(hint.rect.w >= 150.0 && hint.rect.h > 0.0);
        // the bar sits above the region cards: the hint area is not clickable
        assert!(hit_test(&ed, hint.rect.cx(), hint.rect.cy()).is_none());
        let mut ed_hint_click = test_editor(RegionKey::Talk);
        ed_hint_click.categories_locked = true;
        assert!(on_mouse_down(&mut ed_hint_click, hint.rect.cx(), hint.rect.cy()).is_none());
        assert_eq!(ed_hint_click.selected, RegionKey::Talk);
        let before = ed.draft.enabled_kinds.clone();
        for k in RegionKey::ALL {
            assert!(dispatch(&mut ed, &Act::Bottom(BotCtl::Category(k))).is_none());
            assert_eq!(
                ed.draft.enabled_kinds, before,
                "locked toggle {k:?} must not change enabled_kinds"
            );
        }
        // the lock only covers categories: layout / style / linger edits still work
        dispatch(&mut ed, &Act::Toolbar(RegionKey::Police, Ctl::LingerPlus));
        assert_eq!(ed.draft.regions.police.linger_ms, 1100);
        dispatch(&mut ed, &Act::Toolbar(RegionKey::Talk, Ctl::FontPlus));
        assert_eq!(ed.draft.regions.talk.font_size, 34.0);
        dispatch(&mut ed, &Act::Bottom(BotCtl::Mode(CaptionMode::ZhOnly)));
        assert_eq!(ed.draft.mode, CaptionMode::ZhOnly);
        // Save carries the unchanged category set alongside the new edits
        match dispatch(&mut ed, &Act::Bottom(BotCtl::Save)) {
            Some(EditorOutcome::Saved(cfg)) => {
                assert_eq!(cfg.enabled_kinds, vec!["radio", "police"]);
                assert_eq!(cfg.regions.police.linger_ms, 1100);
                assert_eq!(cfg.regions.talk.font_size, 34.0);
                assert_eq!(cfg.mode, CaptionMode::ZhOnly);
            }
            other => panic!("expected Saved, got {other:?}"),
        }

        // unlocked: no hint, toggles enabled again, categories can be changed
        let mut ed = test_editor(RegionKey::Talk);
        let hits = build_hits(&ed);
        assert!(hits.iter().all(|h| h.id != "editor.categories.hint"));
        assert!(hits
            .iter()
            .filter(|h| h.id.starts_with("editor.category."))
            .all(|h| !h.disabled));
        dispatch(&mut ed, &Act::Bottom(BotCtl::Category(RegionKey::Talk)));
        assert_eq!(ed.draft.enabled_kinds, vec!["music", "npc", "police"]);
    }

    #[test]
    fn restore_defaults_keeps_locked_categories_and_resets_everything_else() {
        let mut ed = test_editor(RegionKey::Talk);
        ed.draft.enabled_kinds = vec!["music".into()];
        ed.draft.regions.police.x = 100.0;
        ed.draft.regions.police.linger_ms = 2500;
        ed.draft.opacity = 0.5;
        ed.draft.delay_ms = 500;
        ed.categories_locked = true;
        assert!(dispatch(&mut ed, &Act::Bottom(BotCtl::Restore)).is_none());
        assert!(ed.open);
        assert_eq!(ed.draft.enabled_kinds, vec!["music"], "locked categories survive 恢复默认");
        assert_eq!(ed.draft.regions.police.x, 888.0);
        assert_eq!(ed.draft.regions.police.linger_ms, 1000);
        assert_eq!(ed.draft.opacity, Config::default().opacity);
        assert_eq!(ed.draft.delay_ms, 0);
        // unlocked: restore brings the default category set back (all four)
        ed.categories_locked = false;
        ed.draft.enabled_kinds = vec!["music".into()];
        dispatch(&mut ed, &Act::Bottom(BotCtl::Restore));
        assert_eq!(ed.draft.enabled_kinds, vec!["radio", "music", "npc", "police"]);
    }
}
