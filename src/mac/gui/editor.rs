//! VeyraSub — transparent visual region editor (macOS port of `src/gui/editor.rs`).
//!
//! A full-work-area, per-pixel translucent floating window that previews the
//! four subtitle regions (radio/talk, music, NPC, police) with their real style
//! (background colour/opacity, text colour/size, soft text shadow), offers
//! floating per-region toolbars (background / text / shadow popovers, font-size
//! stepper, shadow toggle, per-region "延迟消失" linger stepper, music-only
//! "显示歌词条数" stepper), eight resize handles, drag-to-move and a bottom
//! global bar (caption mode, overall opacity, appearance delay, recognition
//! categories, restore defaults, cancel, save).
//!
//! Public API (agreed with the main window / test API):
//! `open`, `is_open`, `close`, `take_outcome`, `snapshot_json`, `focus`,
//! [`EditorOutcome`]. The editor never writes config files and never talks to
//! the backend: "保存并关闭" sanitises the working copy, hides the window and
//! publishes `EditorOutcome::Saved(cfg)`; the main window persists it and
//! calls [`close`]. "取消" / Esc / ⌘W publish `Cancelled`.
//!
//! Geometry: config region x/y/width/height are logical (96-DPI) pixels
//! relative to the work-area top-left; the editor scales them by the
//! `dpi_scale` handed to [`open`] and draws in physical client pixels.
//! `snapshot_json()` hits are physical client pixels.
//!
//! macOS specifics (see also the module docs in `editor/gfx.rs`):
//! * The window is a borderless `MacWindow` covering the work area in points
//!   (`WindowOptions::borderless` + `with_frame_origin`, `WindowLevel::Floating`
//!   as the WS_EX_TOPMOST analogue, no hotkey polling, 50 ms timer).
//! * `mac_window` creates opaque windows; the editor switches its NSWindow to
//!   non-opaque with a clear background so the 60 % dark scrim and the rounded
//!   cards composite per pixel like the Windows layered window (WS_EX_LAYERED).
//! * Editor logic lives in a process-wide `Mutex<Slot>` (like Windows) so the
//!   HTTP test API thread can read `snapshot_json()` / `is_open()` /
//!   `take_outcome()`; the AppKit window + `Target` live in a thread-local on
//!   the main thread. Cross-thread `close()` / `focus()` requests are carried
//!   out on the next main-thread timer tick.
//! * `draw.rs` has no `IDWriteTextLayout` equivalent: multi-line preview text is
//!   laid out here (`gfx::Canvas::layout_with`, greedy wrapping + per-line
//!   `draw::draw_text`), single-line labels use `draw::truncate`+`draw_text`.
//! * Cursors: `NSCursor` (pointing hand / open hand / up-down / left-right /
//!   crosshair for corners — AppKit has no diagonal resize cursor).
//! * Numeric fields use KeyDown and SelectAll.


use crate::config::{CaptionMode, Config, RegionConfig, RegionKey, MAX_LYRIC_LINES, MIN_LYRIC_LINES};
use objc2::MainThreadMarker;
use serde_json::{json, Map, Value};
use std::cell::RefCell;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};

use super::draw::{self, Target};
use super::mac_window::{self, MacWindow, MouseButton, ScreenRect, UiEvent, WindowLevel, WindowOptions};
use super::theme::Color;

mod gfx;

const WIN_TITLE: &str = "VeyraSub · 布局与样式";
/// Main-thread timer interval: only used to carry out `close()` / `focus()`
/// requests posted from other threads (the Windows editor has no timer).
const TIMER_MS: u32 = 50;
/// Base of the synthetic, monotonically increasing `editor_hwnd` ids reported
/// by `snapshot_json()` (Windows reports a real HWND there).
const HWND_BASE: i64 = 0x5645_4400;
static NEXT_ID: AtomicI64 = AtomicI64::new(0);

// ---- design tokens (sRGB 0..1 triples, identical to Windows) ---------------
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

/// Open the editor for `cfg` over `work_area` (screen points, Cocoa bottom-left
/// origin, e.g. `MacWindow::work_area()` / `main_work_area()`). The window is
/// `work_area` points big; `dpi_scale` is physical pixels per point (the window's
/// backing scale, `MacWindow::scale()`). `categories_locked` is true while
/// recognition is active: the four "识别类别" toggles then show the current
/// selection but are disabled. If an unsubmitted editor is already open this is
/// a no-op (`Ok(())`). Must be called on the main thread.
pub fn open(
    cfg: Config,
    work_area: ScreenRect,
    dpi_scale: f32,
    categories_locked: bool,
) -> Result<(), String> {
    let Some(mtm) = MainThreadMarker::new() else {
        return Err("编辑器：必须在主线程打开".to_string());
    };
    let ww = work_area.width;
    let wh = work_area.height;
    if !ww.is_finite() || !wh.is_finite() || ww < 64.0 || wh < 64.0 || ww > 32000.0 || wh > 32000.0 {
        return Err("编辑器：工作区尺寸无效".to_string());
    }
    let scale = if dpi_scale.is_finite() && (0.25..=4.0).contains(&dpi_scale) { dpi_scale } else { 1.0 };

    // Already open: ignore. A submitted-but-not-yet-closed editor is replaced.
    {
        let mut slot = lock_slot();
        if slot.editor.as_ref().is_some_and(|e| e.open) {
            return Ok(());
        }
        slot.editor = None;
        slot.outcome = None;
        slot.close_req = false;
        slot.focus_req = false;
    }
    // Destroy a previously submitted editor window that is still hidden.
    destroy_ui();

    let lw = ww.round() as u32;
    let lh = wh.round() as u32;
    let opts = WindowOptions::borderless(lw, lh, WIN_TITLE)
        .with_timer_ms(TIMER_MS)
        .with_poll_hotkeys(false)
        .with_frame_origin(work_area.x, work_area.y)
        .with_level(WindowLevel::Floating);
    let Some(win) = MacWindow::new(mtm, opts) else {
        return Err("创建编辑器窗口失败".to_string());
    };
    // Let the desktop show through the per-pixel translucent surface.
    make_window_translucent(mtm);

    let (px_w, px_h) = win.content_px();
    let cw = if px_w > 0 { px_w as f32 } else { (ww * scale as f64) as f32 };
    let ch = if px_h > 0 { px_h as f32 } else { (wh * scale as f64) as f32 };
    let target = Target::from_pixels(cw.round().max(1.0) as u32, ch.round().max(1.0) as u32, scale);

    let mut draft = cfg;
    draft.sanitize();
    clamp_all_geometry(&mut draft, cw / scale, ch / scale);

    let id = HWND_BASE.wrapping_add(NEXT_ID.fetch_add(1, Ordering::Relaxed));
    let editor = Editor {
        id,
        draft,
        cw,
        ch,
        scale,
        selected: RegionKey::Talk,
        popover: None,
        drag: None,
        hover: None,
        input: None,
        folded: false,
        cursor: CursorKind::Arrow,
        name_w: measure_name_widths(scale),
        open: true,
        categories_locked,
        rect_px: frame_rect_px(win.frame(), scale),
    };

    // First frame before the window is shown (no white flash).
    {
        let mut slot = lock_slot();
        slot.outcome = None;
        slot.editor = Some(editor);
        if let Some(ed) = slot.editor.as_ref() {
            gfx::draw_editor(&target, ed);
        }
    }
    win.present(&target);
    UI.with(|cell| {
        *cell.borrow_mut() = Some(UiState { id, win: win.clone(), target });
    });
    win.set_handler(move |w, ev| on_event(id, w, ev));
    win.show_and_activate();
    Ok(())
}

/// True while the editor window is open and has not submitted a result yet.
pub fn is_open() -> bool {
    let Some(m) = STATE.get() else { return false };
    match m.try_lock() {
        Ok(slot) => slot.editor.as_ref().is_some_and(|e| e.open),
        // A poisoned lock still holds valid state; read it rather than
        // reporting a phantom open editor.
        Err(std::sync::TryLockError::Poisoned(p)) => {
            p.into_inner().editor.as_ref().is_some_and(|e| e.open)
        }
        // Lock is momentarily held (e.g. the UI thread is mid-dispatch):
        // the editor exists and is open.
        Err(std::sync::TryLockError::WouldBlock) => true,
    }
}

/// Destroy the editor window and clear all state (including a pending outcome).
/// Safe from any thread; off the main thread the AppKit window is torn down on
/// the next main-thread timer tick (state is cleared immediately).
pub fn close() {
    let on_main = MainThreadMarker::new().is_some();
    {
        let mut slot = lock_slot();
        slot.editor = None;
        slot.outcome = None;
        slot.focus_req = false;
        slot.close_req = !on_main;
    }
    if on_main {
        destroy_ui();
    }
}

/// Take the pending result, if any (Saved carries the sanitised working copy).
pub fn take_outcome() -> Option<EditorOutcome> {
    lock_slot().outcome.take()
}

/// Bring the (already open) editor back to the foreground and give it focus.
/// Safe from any thread; off the main thread the request is handled on the next
/// timer tick.
pub fn focus() {
    if MainThreadMarker::new().is_none() {
        lock_slot().focus_req = true;
        return;
    }
    let open_id = {
        let slot = lock_slot();
        slot.editor.as_ref().filter(|e| e.open).map(|e| e.id)
    };
    let Some(id) = open_id else { return };
    let win = UI.with(|cell| cell.borrow().as_ref().filter(|u| u.id == id).map(|u| u.win.clone()));
    if let Some(win) = win {
        win.show_and_activate();
    }
}

/// JSON snapshot for the main window's test API (`/api/gui-state`), in physical
/// pixels like Windows. Returns `None` when no editor is open or after it has
/// submitted its outcome.
pub fn snapshot_json() -> Option<Value> {
    let slot = lock_slot();
    let ed = slot.editor.as_ref()?;
    if !ed.open {
        return None;
    }
    Some(snapshot(ed))
}

// ---- macOS window plumbing -------------------------------------------------

struct UiState {
    id: i64,
    win: MacWindow,
    target: Target,
}

thread_local! {
    /// Main-thread-only AppKit objects of the current editor window.
    static UI: RefCell<Option<UiState>> = const { RefCell::new(None) };
}

struct Editor {
    /// Synthetic window id (reported as `editor_hwnd`; no HWND on macOS).
    id: i64,
    draft: Config,
    /// Physical client size (px).
    cw: f32,
    ch: f32,
    /// Physical pixels per logical (96-DPI) pixel.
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
    open: bool,
    /// Recognition is running: the category toggles show their state but
    /// cannot be changed.
    categories_locked: bool,
    /// Window frame in physical "screen px" (top-left origin, y down, primary
    /// screen top-left = 0,0) for `window_rect` / `editor_rect`.
    rect_px: [i64; 4],
}

struct Slot {
    editor: Option<Editor>,
    outcome: Option<EditorOutcome>,
    /// Off-thread `close()` / teardown request for the main-thread timer.
    close_req: bool,
    /// Off-thread `focus()` request.
    focus_req: bool,
}

static STATE: OnceLock<Mutex<Slot>> = OnceLock::new();

fn slot() -> &'static Mutex<Slot> {
    STATE.get_or_init(|| {
        Mutex::new(Slot { editor: None, outcome: None, close_req: false, focus_req: false })
    })
}

fn lock_slot() -> MutexGuard<'static, Slot> {
    slot().lock().unwrap_or_else(|e| e.into_inner())
}

/// Switch our freshly created editor NSWindow to non-opaque with a clear
/// background so alpha in the presented bitmap composites over the desktop
/// (the base `MacWindow` creates opaque windows for the solid main window).
fn make_window_translucent(mtm: MainThreadMarker) {
    use objc2_app_kit::{NSApplication, NSColor};
    let app = NSApplication::sharedApplication(mtm);
    let windows = app.windows();
    for w in windows.iter() {
        if w.title().to_string() == WIN_TITLE {
            w.setOpaque(false);
            w.setBackgroundColor(Some(&NSColor::clearColor()));
            w.setHasShadow(false);
            w.setHidesOnDeactivate(false);
        }
    }
}

fn destroy_ui() {
    UI.with(|cell| {
        let ui = cell.borrow_mut().take();
        if let Some(ui) = ui {
            ui.win.clear_handler();
            ui.win.close();
        }
    });
}

/// Window frame (Cocoa points, bottom-left origin) → physical top-left-origin
/// screen pixels relative to the primary display's top-left.
fn frame_rect_px(frame: ScreenRect, scale: f32) -> [i64; 4] {
    let sb = mac_window::main_screen_bounds();
    let left = frame.x - sb.x;
    let top = (sb.y + sb.height) - (frame.y + frame.height);
    let s = scale as f64;
    let px = |v: f64| (v * s).round() as i64;
    [px(left), px(top), px(left + frame.width), px(top + frame.height)]
}

/// Repaint into the thread-local target and present it. Never called while the
/// state lock is held.
fn repaint(id: i64, win: &MacWindow) -> bool {
    UI.with(|cell| {
        let ui = cell.borrow();
        let Some(ui) = ui.as_ref() else { return false };
        if ui.id != id {
            return false;
        }
        {
            let slot = lock_slot();
            let Some(ed) = slot.editor.as_ref() else { return false };
            if !ed.open || ed.id != id {
                return false;
            }
            gfx::draw_editor(&ui.target, ed);
        }
        win.present(&ui.target)
    })
}

fn refresh_rect(id: i64, win: &MacWindow) {
    let f = win.frame();
    let mut slot = lock_slot();
    if let Some(ed) = slot.editor.as_mut() {
        if ed.id == id {
            ed.rect_px = frame_rect_px(f, ed.scale);
        }
    }
}

fn hide_submitted(id: i64, win: &MacWindow) {
    // The submitted window stays alive but hidden until close() / next open(),
    // like the Windows editor after ShowWindow(SW_HIDE).
    let same = UI.with(|cell| cell.borrow().as_ref().is_some_and(|u| u.id == id));
    if same {
        win.hide();
    }
}

/// The editor's own event handler (replaces the Windows window procedure).
fn on_event(id: i64, win: &MacWindow, ev: UiEvent) {
    match ev {
        UiEvent::Tick => on_tick(id),
        UiEvent::MouseDown { button: MouseButton::Left, x, y, .. } => {
            let (finished, cursor) = {
                let mut slot = lock_slot();
                let Some(ed) = slot.editor.as_mut() else { return };
                if !ed.open || ed.id != id {
                    return;
                }
                ed.rect_px = frame_rect_px(win.frame(), ed.scale);
                let out = on_mouse_down(ed, x, y);
                if let Some(o) = out {
                    let cur = ed.cursor;
                    slot.outcome = Some(o);
                    (true, cur)
                } else {
                    // Like Windows: after the click action, refresh cursor and
                    // hover from the (new) state under the pointer; disabled
                    // controls never count as hovered.
                    let hit = hit_test(ed, x, y);
                    ed.hover = hit.as_ref().filter(|h| !h.disabled).map(|h| h.id.clone());
                    let cur = set_cursor_for(ed, hit.as_ref());
                    (false, cur)
                }
            };
            apply_cursor(cursor);
            if finished {
                hide_submitted(id, win);
            } else {
                repaint(id, win);
            }
        }
        UiEvent::MouseMove { x, y } => {
            let (changed, cursor) = {
                let mut slot = lock_slot();
                let Some(ed) = slot.editor.as_mut() else { return };
                if !ed.open || ed.id != id {
                    return;
                }
                if ed.drag.is_some() {
                    // A plain move means no button is down: the gesture ended
                    // without a mouse-up inside the view (Windows: no MK_LBUTTON).
                    end_drag(ed);
                    let cur = set_cursor_for(ed, hit_test(ed, x, y).as_ref());
                    (true, cur)
                } else {
                    let hit = hit_test(ed, x, y);
                    let new_hover = hit.as_ref().filter(|h| !h.disabled).map(|h| h.id.clone());
                    let mut repaint = false;
                    if new_hover != ed.hover {
                        ed.hover = new_hover;
                        repaint = true;
                    }
                    let cur = set_cursor_for(ed, hit.as_ref());
                    (repaint, cur)
                }
            };
            apply_cursor(cursor);
            if changed {
                repaint(id, win);
            }
        }
        UiEvent::MouseDrag { button: MouseButton::Left, x, y, .. } => {
            let (changed, cursor) = {
                let mut slot = lock_slot();
                let Some(ed) = slot.editor.as_mut() else { return };
                if !ed.open || ed.id != id {
                    return;
                }
                if ed.drag.is_some() {
                    // Dragging: only move/resize the grabbed region (Windows
                    // WM_MOUSEMOVE with MK_LBUTTON leaves hover/cursor alone).
                    let moved = update_drag(ed, x, y);
                    (moved, ed.cursor)
                } else {
                    let hit = hit_test(ed, x, y);
                    let new_hover = hit.as_ref().filter(|h| !h.disabled).map(|h| h.id.clone());
                    let mut repaint = false;
                    if new_hover != ed.hover {
                        ed.hover = new_hover;
                        repaint = true;
                    }
                    let cur = set_cursor_for(ed, hit.as_ref());
                    (repaint, cur)
                }
            };
            apply_cursor(cursor);
            if changed {
                repaint(id, win);
            }
        }
        UiEvent::MouseUp { button: MouseButton::Left, x, y, .. } => {
            let (changed, cursor) = {
                let mut slot = lock_slot();
                let Some(ed) = slot.editor.as_mut() else { return };
                if !ed.open || ed.id != id {
                    return;
                }
                if end_drag(ed) {
                    let hit = hit_test(ed, x, y);
                    ed.hover = hit.as_ref().filter(|h| !h.disabled).map(|h| h.id.clone());
                    let cur = set_cursor_for(ed, hit.as_ref());
                    (true, cur)
                } else {
                    (false, ed.cursor)
                }
            };
            if changed {
                apply_cursor(cursor);
                repaint(id, win);
            }
        }
        UiEvent::MouseLeave => {
            let (changed, cursor, dragging) = {
                let mut slot = lock_slot();
                let Some(ed) = slot.editor.as_mut() else { return };
                if !ed.open || ed.id != id {
                    return;
                }
                if ed.drag.is_some() {
                    (false, ed.cursor, true)
                } else {
                    let had = ed.hover.take().is_some();
                    ed.cursor = CursorKind::Arrow;
                    (had, CursorKind::Arrow, false)
                }
            };
            if !dragging {
                apply_cursor(cursor);
            }
            if changed {
                repaint(id, win);
            }
        }
        UiEvent::KeyDown { key_code, chars, .. } => {
            let key = match key_code {
                53 => Some('\u{1b}'), 36 | 76 => Some('\r'), 48 => Some('\t'),
                51 | 117 => Some('\u{8}'), _ => chars.chars().next(),
            };
            if let Some(c) = key {
                let keep = {
                    let mut slot = lock_slot();
                    let Some(ed) = slot.editor.as_mut().filter(|ed| ed.open && ed.id == id) else { return };
                    editor_key(ed, c)
                };
                if keep { repaint(id, win); } else { finish_from_event(id, win, false); }
            }
        }
        UiEvent::SelectAll => {
            if let Some(ed) = lock_slot().editor.as_mut().filter(|ed| ed.open && ed.id == id) {
                editor_key(ed, '\u{1}');
            }
            repaint(id, win);
        }
        UiEvent::CloseRequested => {
            // ⌘W / close button: same as Windows WM_CLOSE → Cancelled.
            finish_from_event(id, win, false);
        }
        UiEvent::Closed => {
            // Closed underneath us (not via close()): drop the state.
            let mut slot = lock_slot();
            if slot.editor.as_ref().is_some_and(|e| e.id == id) {
                slot.editor = None;
                slot.outcome = None;
            }
        }
        UiEvent::Resize { scale: new_scale, .. } => on_resize(id, win, new_scale),
        // Not used by the editor: Copy/Cut/Paste,
        // Scroll (Windows ignores WM_MOUSEWHEEL), FocusChanged (WM_ACTIVATE is
        // not handled), Hotkey (poll_hotkeys = false), Tray (main window only).
        _ => {}
    }
}

fn finish_from_event(id: i64, win: &MacWindow, save: bool) {
    let done = {
        let mut slot = lock_slot();
        match slot.editor.as_mut() {
            Some(ed) if ed.open && ed.id == id => {
                let out = finish(ed, save);
                slot.outcome = Some(out);
                true
            }
            _ => false,
        }
    };
    if done {
        hide_submitted(id, win);
    }
}

fn on_tick(id: i64) {
    let (close, focus) = {
        let mut slot = lock_slot();
        let close = std::mem::take(&mut slot.close_req);
        let focus = std::mem::take(&mut slot.focus_req);
        (close, focus)
    };
    if close {
        let mut slot = lock_slot();
        slot.editor = None;
        slot.outcome = None;
        drop(slot);
        destroy_ui();
        return;
    }
    if focus {
        let open = lock_slot().editor.as_ref().is_some_and(|e| e.open && e.id == id);
        if open {
            let win = UI.with(|cell| {
                cell.borrow().as_ref().filter(|u| u.id == id).map(|u| u.win.clone())
            });
            if let Some(win) = win {
                win.show_and_activate();
            }
        }
    }
    // Keep the reported window rect fresh (window server can move the frame).
    let f = UI.with(|cell| cell.borrow().as_ref().filter(|u| u.id == id).map(|u| u.win.frame()));
    if let Some(f) = f {
        let mut slot = lock_slot();
        if let Some(ed) = slot.editor.as_mut() {
            if ed.id == id {
                ed.rect_px = frame_rect_px(f, ed.scale);
            }
        }
    }
}

fn on_resize(id: i64, win: &MacWindow, ev_scale: f32) {
    let changed = UI.with(|cell| {
        let mut cell = cell.borrow_mut();
        let Some(ui) = cell.as_mut() else { return false };
        if ui.id != id {
            return false;
        }
        ui.win.resize_target(&mut ui.target)
    });
    let (new_scale, px_w, px_h) = UI.with(|cell| {
        let cell = cell.borrow();
        match cell.as_ref().filter(|u| u.id == id) {
            Some(ui) => (ui.target.scale(), ui.target.width_px(), ui.target.height_px()),
            None => (ev_scale, 0, 0),
        }
    });
    {
        let mut slot = lock_slot();
        if let Some(ed) = slot.editor.as_mut() {
            if ed.id == id {
                let sc = if new_scale.is_finite() && new_scale > 0.0 { new_scale } else { ed.scale };
                if (sc - ed.scale).abs() > 0.001 {
                    ed.scale = sc;
                    ed.name_w = measure_name_widths(sc);
                }
                if px_w > 0 && px_h > 0 {
                    ed.cw = px_w as f32;
                    ed.ch = px_h as f32;
                }
                ed.rect_px = frame_rect_px(win.frame(), ed.scale);
            }
        }
    }
    if changed {
        repaint(id, win);
    }
}

// ---- state -----------------------------------------------------------------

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

fn col(rgb: Rgb, alpha: f32) -> Color {
    Color { r: rgb.0, g: rgb.1, b: rgb.2, a: alpha.clamp(0.0, 1.0) }
}

fn rgba(r: f32, g: f32, b: f32, a: f32) -> Color {
    Color { r, g, b, a: a.clamp(0.0, 1.0) }
}

fn hexc(hex: &str, alpha: f32) -> Color {
    let rgb = parse_hex(hex).unwrap_or((1.0, 1.0, 1.0));
    col(rgb, alpha)
}

fn accent_rgb(k: RegionKey) -> Rgb {
    match k {
        RegionKey::Talk => (1.0, 0.757, 0.353),   // #FFC15A
        RegionKey::Music => (1.0, 0.624, 0.431),  // #FF9F6E
        RegionKey::Npc => (0.616, 0.718, 1.0),    // #9DB7FF
        RegionKey::Police => (1.0, 0.549, 0.502), // #FF8C80 — warm red
    }
}

fn name_text_rgb(k: RegionKey) -> Rgb {
    match k {
        RegionKey::Talk => (1.0, 0.890, 0.690),   // #FFE3B0
        RegionKey::Music => (1.0, 0.843, 0.753),  // #FFD7C0
        RegionKey::Npc => (0.855, 0.890, 1.0),    // #DAE3FF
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
    toolbar_name(k)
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

include!("../../editor_controls.rs");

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

fn measure_name_widths(scale: f32) -> [f32; 4] {
    let size = (11.5 * scale).max(1.0);
    let mut out = [0.0f32; 4];
    for k in RegionKey::ALL {
        let name = toolbar_name(k);
        let w = draw::measure(name, draw::bold(size));
        out[k.index()] = if w.is_finite() && w > 0.0 {
            w
        } else {
            name.chars().count() as f32 * size * 0.9
        };
    }
    out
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

/// Apply an editor cursor. AppKit has no diagonal resize cursor, so the two
/// corner diagonals use the crosshair (closest neutral resize-handle pointer).
/// `resizeUpDownCursor` / `resizeLeftRightCursor` are soft-deprecated on
/// macOS 15 in favour of the frame-resize API; they still work for a custom
/// hit-tested redraw window, so keep them for the axis handles.
#[allow(deprecated)]
fn apply_cursor(kind: CursorKind) {
    use objc2_app_kit::NSCursor;
    let cursor = match kind {
        CursorKind::Arrow => NSCursor::arrowCursor(),
        CursorKind::Hand => NSCursor::pointingHandCursor(),
        CursorKind::SizeAll => NSCursor::openHandCursor(),
        CursorKind::SizeNS => NSCursor::resizeUpDownCursor(),
        CursorKind::SizeWE => NSCursor::resizeLeftRightCursor(),
        CursorKind::SizeNWSE | CursorKind::SizeNESW => NSCursor::crosshairCursor(),
    };
    cursor.set();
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
        Some(Act::Toolbar(..)) | Some(Act::Pop(..)) | Some(Act::Bottom(_)) => CursorKind::Arrow,
        // Windows: buttons keep the arrow cursor.
        None => CursorKind::Arrow,
    }
}

/// Stores the cursor for the hit in `ed.cursor`; the actual `NSCursor::set` is
/// called by the event handler *after* the state lock has been dropped.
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
    let [l, t, r, b] = ed.rect_px;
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
        "editor_hwnd": ed.id,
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

#[cfg(test)]
mod tests {
    // Pure geometry / hit-logic regression tests mirrored from the Windows
    // editor test module (run on macOS hosts with `cargo test`).
    use super::*;

    fn test_editor(scale: f32, cw: f32, ch: f32) -> Editor {
        let mut draft = Config::default();
        clamp_all_geometry(&mut draft, cw / scale, ch / scale);
        Editor {
            id: 1,
            draft,
            cw,
            ch,
            scale,
            selected: RegionKey::Talk,
            popover: None,
            drag: None,
            hover: None,
            input: None,
            folded: false,
            cursor: CursorKind::Arrow,
            name_w: measure_name_widths(scale),
            open: true,
            categories_locked: false,
            rect_px: [0, 0, cw as i64, ch as i64],
        }
    }

    #[test]
    fn clamp_geometry_keeps_regions_inside() {
        let mut cfg = Config::default();
        cfg.region_mut(RegionKey::Talk).x = 9999.0;
        cfg.region_mut(RegionKey::Talk).width = 5000.0;
        clamp_all_geometry(&mut cfg, 1280.0, 720.0);
        let rc = cfg.region(RegionKey::Talk);
        assert_eq!((rc.x, rc.width), (0.0, 1280.0));
        assert!(rc.y + rc.height <= 720.0);
    }

    #[test]
    fn drag_move_and_resize_clamp() {
        let (x, y, w, h) = drag_geometry(DragMode::Move, 48.0, 500.0, 1270.0, 200.0, 500.0, 500.0, 1280.0, 720.0);
        assert_eq!((x, y, w, h), (10.0, 520.0, 1270.0, 200.0));
        let (x, y, w, h) = drag_geometry(DragMode::Resize(Dir::Nw), 100.0, 100.0, 300.0, 200.0, -1000.0, -1000.0, 1280.0, 720.0);
        assert_eq!((x, y, w, h), (0.0, 0.0, 400.0, 300.0));
        let (x, _, _, _) = drag_geometry(DragMode::Resize(Dir::E), 100.0, 100.0, 300.0, 200.0, -500.0, 0.0, 1280.0, 720.0);
        assert_eq!(x, 100.0);
        let (_, _, w, h) = drag_geometry(DragMode::Resize(Dir::E), 100.0, 100.0, 300.0, 200.0, -500.0, 0.0, 1280.0, 720.0);
        assert_eq!((w, h), (200.0, 200.0));
    }

    #[test]
    fn stepper_ranges() {
        assert_eq!(linger_text(1000), "1.0 s");
        assert_eq!(linger_stepped(0, -1), 0);
        assert_eq!(linger_stepped(60000, 1), 60000);
        assert_eq!(lyric_text(3), "3 条");
        assert_eq!(lyric_stepped(1, -1), 1);
        assert_eq!(lyric_stepped(7, 1), 7);
        assert!((stepped(Field::BgOpacity, 0.76, 1) - 0.81).abs() < 1e-4);
        assert!((stepped(Field::BgOpacity, 0.02, -1) - 0.0).abs() < 1e-4);
        assert!((stepped(Field::ShOffX, 1.5, 1) - 2.0).abs() < 1e-4);
        assert!((stepped(Field::ShBlur, 2.0, 1) - 3.0).abs() < 1e-4);
        assert_eq!(field_value_text(Field::BgOpacity, &RegionConfig::default()), "76%");
        assert_eq!(field_value_text(Field::ShBlur, &RegionConfig::default()), "2 px");
        assert_eq!(field_value_text(Field::ShOffX, &RegionConfig::default()), "1.5 px");
    }

    #[test]
    fn toolbar_width_and_hits() {
        let ed = test_editor(1.0, 1280.0, 720.0);
        let tg = toolbar_geom(&ed, RegionKey::Talk);
        // 16 pad + (32 icon + name) + bg 62 + text 62 + font 112 + shadow 78
        // + more 56 + linger label 48 + linger 108, with the 9/6/4 gaps.
        let base_w = 16.0
            + 32.0
            + ed.name_w[0]
            + 9.0
            + 62.0
            + 6.0
            + 62.0
            + 9.0
            + 112.0
            + 9.0
            + 78.0
            + 6.0
            + 56.0
            + 9.0
            + LINGER_LABEL_W
            + 4.0
            + LINGER_W;
        assert!((tg.rect.w - base_w).abs() < 0.01);
        assert!(!ed.name_w[0].is_nan() && ed.name_w[0] > 0.0);
        // talk at y=500 >= 104: toolbar sits 58 logical px above the region.
        assert_eq!(tg.rect.y, 442.0);
        // music selected shows the lyrics stepper; other selections do not.
        let mut ed2 = test_editor(1.0, 1280.0, 720.0);
        ed2.selected = RegionKey::Music;
        let tgm = toolbar_geom(&ed2, RegionKey::Music);
        let lyrics_extra = 9.0 + LYRIC_LABEL_W + 4.0 + LYRIC_W;
        assert!((tgm.rect.w - (tg.rect.w + lyrics_extra)).abs() < 0.01);
        assert!(build_hits(&ed2).iter().any(|h| h.id == "toolbar.music.lyrics.plus"));
        assert!(!build_hits(&ed2).iter().any(|h| h.id == "toolbar.talk.lyrics.plus"));
    }

    #[test]
    fn hit_priority_popover_modal_and_bottom_bar() {
        let mut ed = test_editor(1.0, 1280.0, 720.0);
        let tg = toolbar_geom(&ed, RegionKey::Talk);
        let h = hit_test(&ed, tg.bg.cx(), tg.bg.cy()).unwrap();
        assert_eq!(h.id, "toolbar.talk.bg");
        assert!(dispatch(&mut ed, &h.act).is_none());
        assert!(ed.popover.is_some());
        // Clicks inside the popover outside controls hit nothing.
        let pg = pop_geom(&ed).unwrap();
        assert!(hit_test(&ed, pg.rect.x + 2.0, pg.rect.y + 2.0).is_none());
        // Clicking a swatch changes the background colour.
        let sw = hit_test(&ed, pg.swatches[2].cx(), pg.swatches[2].cy()).unwrap();
        assert_eq!(sw.id, "bgpop.swatch.2");
        assert!(dispatch(&mut ed, &sw.act).is_none());
        assert_eq!(ed.draft.region(RegionKey::Talk).background_color, "#1B2230");
        // Bottom bar: mode segment + opacity stepper. (Close the popover
        // first — it is modal and would swallow clicks outside it.)
        ed.popover = None;
        let b = bar_geom(&ed);
        let seg = hit_test(&ed, b.mode_segs[1].cx(), b.mode_segs[1].cy()).unwrap();
        assert_eq!(seg.id, "editor.mode.zh_only");
        assert!(dispatch(&mut ed, &seg.act).is_none());
        assert_eq!(ed.draft.mode, CaptionMode::ZhOnly);
        // Save finishes and returns the (sanitised) draft.
        let save = hit_test(&ed, b.save.cx(), b.save.cy()).unwrap();
        let out = dispatch(&mut ed, &save.act);
        assert!(matches!(out, Some(EditorOutcome::Saved(_))));
        assert!(!ed.open);
    }

    #[test]
    fn category_toggles_lock_and_keep_last() {
        let mut ed = test_editor(1.0, 1280.0, 720.0);
        let b = bar_geom(&ed);
        // Turning off all but one is allowed, the last cannot be switched off.
        for k in [RegionKey::Talk, RegionKey::Music, RegionKey::Npc] {
            let save = dispatch(&mut ed, &Act::Bottom(BotCtl::Category(k)));
            assert!(save.is_none());
        }
        assert!(!ed.draft.is_region_enabled(RegionKey::Npc));
        assert!(ed.draft.is_region_enabled(RegionKey::Police));
        assert!(category_toggle_disabled(&ed, RegionKey::Police));
        assert!(hit_test(&ed, b.categories[3].cx(), b.categories[3].cy()).is_none());
        // Locked: nothing toggles and a disabled hint hit is reported.
        ed.categories_locked = true;
        dispatch(&mut ed, &Act::Bottom(BotCtl::Category(RegionKey::Npc)));
        assert!(!ed.draft.is_region_enabled(RegionKey::Npc));
        let hits = build_hits(&ed);
        assert!(hits.iter().any(|h| h.id == "editor.categories.hint" && h.disabled));
        // Restore keeps the category selection while locked. The talk default
        // (x=48, w=1270) is clamped into 1280: x becomes 10.
        dispatch(&mut ed, &Act::Bottom(BotCtl::Restore));
        assert_eq!(ed.draft.region(RegionKey::Talk).x, 10.0);
        assert_eq!(ed.draft.region(RegionKey::Talk).width, 1270.0);
        // Only "police" was still enabled when Restore ran, so it is kept.
        assert_eq!(ed.draft.enabled_kinds, vec!["police".to_string()]);
        assert_eq!(ed.draft.mode, CaptionMode::Bilingual);
        // Unlocked, Restore also resets the categories to all four.
        ed.categories_locked = false;
        dispatch(&mut ed, &Act::Bottom(BotCtl::Restore));
        assert_eq!(ed.draft.enabled_kinds.len(), 4);
    }
}
