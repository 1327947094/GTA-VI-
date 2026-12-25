//! AppKit 窗口 / 事件 / 定时器底座（macOS 版 GUI 的“窗口消息循环”）。
//!
//! 设计目标：让 `main_window.rs` / `editor.rs` 的移植只关心“绘制 + 状态机”，
//! 不用碰 `define_class!` 和 objc 细节。
//!
//! * [`MacWindow`] —— 可克隆的窗口句柄（内部 `Rc<WindowInner>`）。创建后：
//!   `win.set_handler(|win, ev| { … });` 收事件；`win.present(&target)` 显示；
//!   `win.post_event(ev)` 入队并（若当前不在派发中）立即同步派发给 handler。
//! * [`UiEvent`] —— 鼠标/键盘/滚轮/窗口变化/定时器/热键/托盘动作。
//! * 所有坐标：**物理像素、原点左上**（= 视图点坐标 × `win.scale()`），与
//!   `draw` 函数和 Windows 版的 `wparam/lparam` 像素口径一致。
//! * 定时器：默认 80ms（Windows 主窗 `SetTimer(hwnd, TIMER_ID, 80, None)` 的同款节奏），
//!   每次触发先发 [`UiEvent::Tick`]，再轮询 `mac_sys::hotkeys::take_pressed()` 发
//!   [`UiEvent::Hotkey`]（id：1=退出 Q、2=显示/隐藏字幕 H、3=打开设置页 O）。
//! * 线程：AppKit 只能在主线程。`start()`/`MacWindow::new`/事件回调全部在主线程运行。

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::{Rc, Weak};

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObjectProtocol};
use objc2::{define_class, msg_send, sel, AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSApplicationActivationOptions, NSApplicationDelegate,
    NSAutoresizingMaskOptions, NSBackingStoreType, NSColor, NSCursor, NSEvent, NSEventModifierFlags,
    NSGraphicsContext, NSMenu, NSMenuItem, NSPasteboard, NSPasteboardTypeString, NSRunningApplication, NSScreen,
    NSTrackingArea, NSTrackingAreaOptions, NSView, NSWindow, NSWindowDelegate, NSWindowStyleMask,
};
use objc2_core_foundation::{CFRetained, CGRect, CGPoint, CGSize};
use objc2_core_graphics::{CGContext, CGImage, CGInterpolationQuality};
use objc2_foundation::{NSNotification, NSTimer, NSArray, NSObject, NSRunLoop, NSRunLoopCommonModes, NSString};

use super::draw::Target;
use super::theme;
use super::tray::TrayAction;

// ---------------------------------------------------------------------------
// 事件模型
// ---------------------------------------------------------------------------

/// 鼠标键（对应 Windows 的 `MK_LBUTTON` / `MK_RBUTTON` / `MK_MBUTTON`）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Right,
    Middle,
}

/// 修饰键状态。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Mods {
    pub shift: bool,
    /// macOS 的 Control 键（⌃）。
    pub ctrl: bool,
    /// macOS 的 Option 键（⌥，Windows 的 Alt）。
    pub alt: bool,
    /// macOS 的 Command 键（⌘，Windows 的 Ctrl）。
    pub cmd: bool,
}

/// 窗口回调收到的事件（相当于 Windows 版 `wndproc` 里的各个 `WM_*`）。
#[derive(Clone, Debug)]
pub enum UiEvent {
    /// 定时器触发（默认每 80ms；见 [`WindowOptions::timer_ms`]）。对应 `WM_TIMER`。
    Tick,
    /// 鼠标移动（物理像素，左上原点）。对应 `WM_MOUSEMOVE`（未按键）。
    MouseMove {
        x: f32,
        y: f32,
    },
    /// 鼠标离开窗口客户区。对应 `WM_MOUSELEAVE`（`TrackMouseEvent(TME_LEAVE)`）。
    MouseLeave,
    /// 鼠标按下。`click_count` 同 `NSEvent.clickCount`（1=单击，2=双击）。
    MouseDown {
        button: MouseButton,
        x: f32,
        y: f32,
        click_count: i32,
        mods: Mods,
    },
    /// 鼠标抬起（可能发生在窗口外，坐标可能越界）。
    MouseUp {
        button: MouseButton,
        x: f32,
        y: f32,
        click_count: i32,
        mods: Mods,
    },
    /// 按住鼠标拖动（任意键）。对应 `WM_MOUSEMOVE`（带 `MK_*BUTTON`）。
    MouseDrag {
        button: MouseButton,
        x: f32,
        y: f32,
        mods: Mods,
    },
    /// 滚轮/触控板纵向滚动。`dy` 是 **步数**（正 = 向上滚，一次一格 = 1.0；
    /// 触控板/高精度滚轮按累积像素折算成 ±1 的整数步）。对应 `WM_MOUSEWHEEL`。
    Scroll {
        x: f32,
        y: f32,
        dy: f32,
        mods: Mods,
    },
    /// 键按下。`key_code` 是 macOS 虚拟键码（`NSEvent.keyCode`，如 Esc=53、Return=36/76、
    /// Tab=48、Delete(前向)=117、Backspace=51、方向键 123/124/125/126、Home=115、End=119、
    /// PageUp=116、PageDown=121），`chars` 是已解码的字符（可能为空串或控制字符）。
    /// 带 ⌘ 的 C/V/X/A 不会出现在这里，而是走下面的 Copy/Cut/Paste/SelectAll。
    KeyDown {
        key_code: u16,
        chars: String,
        mods: Mods,
        repeat: bool,
    },
    /// ⌘C —— 对应 Windows 的自绘编辑框 Ctrl+C（菜单 Edit→复制 也走这里）。
    Copy,
    /// ⌘X。
    Cut,
    /// ⌘V —— 参数是此刻剪贴板里的纯文本（`NSPasteboard::stringForType(String)`）。
    Paste(String),
    /// ⌘A。
    SelectAll,
    /// 窗口内容区尺寸/缩放变化（`width`/`height` 为逻辑点，`scale` 为 backing scale）。
    /// 收到后调用 [`MacWindow::resize_target`] 重建位图并重绘。对应 `WM_SIZE` / `WM_DPICHANGED`。
    Resize {
        width: f32,
        height: f32,
        scale: f32,
    },
    /// 窗口成为/失去 key 窗口（键盘焦点）。对应 `WM_ACTIVATE` / `WM_SETFOCUS` / `WM_KILLFOCUS`。
    FocusChanged(bool),
    /// 用户点了窗口关闭按钮 / 按了 ⌘W（`windowShouldClose:` 已被拦截，窗口不会自动关闭）。
    /// 主窗口应按 Windows `WM_CLOSE` 的语义处理：隐藏到托盘，而不是退出程序。
    CloseRequested,
    /// 窗口已被真正关闭（[`MacWindow::close`] 之后）；之后窗口句柄不可再用。
    Closed,
    /// 全局热键（`mac_sys::hotkeys`）：1 = 退出（⌃⌥Q）、2 = 显示/隐藏字幕（⌃⌥H）、
    /// 3 = 打开设置页（⌃⌥O）。**注意与 Windows `HOTKEY_SETTINGS=1/HOTKEY_TOGGLE=2/
    /// HOTKEY_QUIT=3` 的编号不同**，移植时用 [`hotkey`] 模块里的常量重新映射。
    Hotkey(u32),
    /// 托盘菜单动作（见 [`crate::gui::tray`]）。
    Tray(TrayAction),
}

/// 热键 id（`mac_sys::hotkeys` 的约定，来自 `src/main.rs`：1=Q, 2=H, 3=O）。
pub mod hotkey {
    pub const QUIT: u32 = 1;
    pub const TOGGLE_CAPTIONS: u32 = 2;
    pub const OPEN_SETTINGS: u32 = 3;
}

// ---------------------------------------------------------------------------
// 屏幕几何辅助
// ---------------------------------------------------------------------------

/// 屏幕矩形（单位：点，Cocoa 屏幕坐标：原点主屏左下角，y 向上）。
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ScreenRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl ScreenRect {
    fn from_nsrect(r: CGRect) -> ScreenRect {
        ScreenRect { x: r.origin.x, y: r.origin.y, width: r.size.width, height: r.size.height }
    }
}

/// 主屏的可见工作区（`NSScreen.visibleFrame`：扣掉菜单栏和 Dock，点坐标）。
pub fn main_work_area() -> ScreenRect {
    match MainThreadMarker::new().and_then(|mtm| NSScreen::mainScreen(mtm)) {
        Some(screen) => ScreenRect::from_nsrect(screen.visibleFrame()),
        None => ScreenRect::default(),
    }
}

/// 主屏的完整 frame（点坐标）。
pub fn main_screen_bounds() -> ScreenRect {
    match MainThreadMarker::new().and_then(|mtm| NSScreen::mainScreen(mtm)) {
        Some(screen) => ScreenRect::from_nsrect(screen.frame()),
        None => ScreenRect::default(),
    }
}

/// 主屏的 backingScaleFactor（Retina 通常为 2.0；没有屏幕时为 1.0）。
pub fn main_screen_scale() -> f32 {
    MainThreadMarker::new()
        .and_then(|mtm| NSScreen::mainScreen(mtm))
        .map(|s| s.backingScaleFactor() as f32)
        .filter(|s| s.is_finite() && *s > 0.0)
        .unwrap_or(1.0)
}

/// 切换鼠标指针：`true` → 手型（PointingHand），`false` → 箭头。
/// 在 `UiEvent::MouseMove` 处理器里按 hover 目标调用（Windows 里 `SetCursor` 的替代）。
pub fn set_hand_cursor(hand: bool) {
    if hand {
        NSCursor::pointingHandCursor().set();
    } else {
        NSCursor::arrowCursor().set();
    }
}

// ---------------------------------------------------------------------------
// 剪贴板
// ---------------------------------------------------------------------------

/// 读剪贴板纯文本（`NSPasteboard::generalPasteboard().stringForType(String)`）。
pub fn clipboard_text() -> Option<String> {
    let pb = NSPasteboard::generalPasteboard();
    // SAFETY: NSPasteboardTypeString 是 AppKit 的全局常量（extern static）。
    pb.stringForType(unsafe { NSPasteboardTypeString }).map(|s| s.to_string())
}

/// 写剪贴板纯文本。
pub fn set_clipboard_text(text: &str) {
    let pb = NSPasteboard::generalPasteboard();
    pb.clearContents();
    // SAFETY: 同上。
    pb.setString_forType(&NSString::from_str(text), unsafe { NSPasteboardTypeString });
}

// ---------------------------------------------------------------------------
// 窗口选项
// ---------------------------------------------------------------------------

/// 窗口样式。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowStyle {
    /// 无边框（主窗口/编辑器，自绘标题栏；窗口拖动用 [`MacWindow::begin_window_drag`]）。
    Borderless,
    /// 标准带标题栏窗口（红黄绿按钮 + 系统标题栏拖动）。
    Titled,
}

/// 窗口层级。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowLevel {
    Normal,
    Floating,
}

/// 创建窗口的参数。
#[derive(Clone, Debug)]
pub struct WindowOptions {
    /// 初始内容区逻辑尺寸（点）。主窗口用 `theme::LOGICAL_W as u32, theme::LOGICAL_H as u32`。
    pub logical_w: u32,
    pub logical_h: u32,
    /// 窗口标题（仅 `Titled` 样式与 Mission Control/窗口菜单里可见）。
    pub title: String,
    pub style: WindowStyle,
    /// 仅对 `Titled` 生效：允许用户拖拽调整窗口大小。
    pub resizable: bool,
    /// 无 `frame_origin` 时是否居中到主屏。
    pub center: bool,
    /// 直接指定窗口左下角（屏幕坐标，点，Cocoa 左下原点）。给出时忽略 `center`。
    pub frame_origin: Option<(f64, f64)>,
    pub level: WindowLevel,
    /// 定时器间隔（毫秒）。`0` = 不创建定时器（不会收到 `UiEvent::Tick`）。
    /// 主窗口用 80（Windows `SetTimer(..., 80)`）；编辑器可用 16~33。
    pub timer_ms: u32,
    /// 定时器里是否轮询全局热键并派发 `UiEvent::Hotkey`。主窗口 true；其他窗口建议 false。
    pub poll_hotkeys: bool,
}

impl Default for WindowOptions {
    fn default() -> Self {
        WindowOptions {
            logical_w: theme::LOGICAL_W as u32,
            logical_h: theme::LOGICAL_H as u32,
            title: "VeyraSub".to_string(),
            style: WindowStyle::Borderless,
            resizable: false,
            center: true,
            frame_origin: None,
            level: WindowLevel::Normal,
            timer_ms: 80,
            poll_hotkeys: true,
        }
    }
}

impl WindowOptions {
    /// 无边框窗口（自绘标题栏），不可调整大小，80ms tick，轮询热键。
    pub fn borderless(logical_w: u32, logical_h: u32, title: &str) -> WindowOptions {
        WindowOptions { logical_w, logical_h, title: title.to_string(), ..WindowOptions::default() }
    }

    /// 标准标题栏窗口，可调整大小，**不**轮询热键，33ms tick。
    pub fn titled(logical_w: u32, logical_h: u32, title: &str) -> WindowOptions {
        WindowOptions {
            logical_w,
            logical_h,
            title: title.to_string(),
            style: WindowStyle::Titled,
            resizable: true,
            timer_ms: 33,
            poll_hotkeys: false,
            ..WindowOptions::default()
        }
    }

    pub fn with_timer_ms(mut self, ms: u32) -> WindowOptions {
        self.timer_ms = ms;
        self
    }
    pub fn with_poll_hotkeys(mut self, poll: bool) -> WindowOptions {
        self.poll_hotkeys = poll;
        self
    }
    pub fn with_frame_origin(mut self, x: f64, y: f64) -> WindowOptions {
        self.frame_origin = Some((x, y));
        self.center = false;
        self
    }
    pub fn with_center(mut self, center: bool) -> WindowOptions {
        if center {
            self.center = true;
            self.frame_origin = None;
        } else {
            self.center = false;
        }
        self
    }
    pub fn with_level(mut self, level: WindowLevel) -> WindowOptions {
        self.level = level;
        self
    }
    pub fn with_resizable(mut self, resizable: bool) -> WindowOptions {
        self.resizable = resizable;
        self
    }
}

// ---------------------------------------------------------------------------
// 内部：窗口状态
// ---------------------------------------------------------------------------

struct WindowInner {
    mtm: MainThreadMarker,
    window: RefCell<Option<Retained<VeyraWindow>>>,
    view: RefCell<Option<Retained<CanvasView>>>,
    delegate: RefCell<Option<Retained<WindowDelegate>>>,
    timer: RefCell<Option<Retained<NSTimer>>>,
    timer_target: RefCell<Option<Retained<TimerTarget>>>,
    handler: RefCell<Option<Box<dyn FnMut(&MacWindow, UiEvent)>>>,
    queue: RefCell<VecDeque<UiEvent>>,
    depth: Cell<u32>,
    closed: Cell<bool>,
    poll_hotkeys: bool,
    /// 触控板/高精度滚轮的累积滚动量（像素），折算成 ±1 步。
    scroll_accum: Cell<f32>,
    /// 最近一次 mouseDown 的 NSEvent，供 `begin_window_drag` 使用。
    last_mouse_down: RefCell<Option<Retained<NSEvent>>>,
}

impl WindowInner {
    fn scale(&self) -> f32 {
        let s = self.window.borrow().as_ref().map(|w| w.backingScaleFactor() as f32).unwrap_or(1.0);
        if s.is_finite() && s > 0.0 { s } else { 1.0 }
    }

    fn content_points(&self) -> (f64, f64) {
        match self.view.borrow().as_ref() {
            Some(v) => {
                let b = v.bounds();
                (b.size.width, b.size.height)
            }
            None => (0.0, 0.0),
        }
    }

    fn content_px(&self) -> (u32, u32) {
        let (w, h) = self.content_points();
        let s = self.scale() as f64;
        (((w * s).round().max(1.0)) as u32, ((h * s).round().max(1.0)) as u32)
    }

    fn make_handle(this: &Rc<WindowInner>) -> MacWindow {
        MacWindow { inner: Rc::clone(this) }
    }

    /// 入队并（若当前不在派发中）同步派发给 handler。`Rc<WindowInner>` 便于在
    /// View/Timer/Delegate 的 objc 回调里构造 `MacWindow` 句柄。
    fn post(this: &Rc<WindowInner>, event: UiEvent) {
        let handle = Self::make_handle(this);
        handle.post_event(event);
    }

    fn post_strong(window: &Weak<WindowInner>, event: UiEvent) {
        if let Some(inner) = window.upgrade() {
            WindowInner::post(&inner, event);
        }
    }

    fn post_resize(this: &Rc<WindowInner>) {
        let (w, h) = this.content_points();
        let scale = this.scale();
        WindowInner::post(this, UiEvent::Resize { width: w as f32, height: h as f32, scale });
    }
}

// ---------------------------------------------------------------------------
// CanvasView：承载 Target 位图 + 事件源
// ---------------------------------------------------------------------------

struct ViewIvars {
    inner: RefCell<Option<Weak<WindowInner>>>,
    image: RefCell<Option<CFRetained<CGImage>>>,
    tracking: RefCell<Option<Retained<NSTrackingArea>>>,
}

fn clone_cf<T: objc2_core_foundation::Type>(value: &CFRetained<T>) -> CFRetained<T> {
    // CFRetained<T: Type> 实现了 Clone（内部 CFRetain 一次）；这里只做类型收窄转发。
    value.clone()
}

fn view_inner(view: &CanvasView) -> Option<Rc<WindowInner>> {
    view.ivars().inner.borrow().as_ref().and_then(|w| w.upgrade())
}

fn mods_from(flags: NSEventModifierFlags) -> Mods {
    Mods {
        shift: flags.contains(NSEventModifierFlags::Shift),
        ctrl: flags.contains(NSEventModifierFlags::Control),
        alt: flags.contains(NSEventModifierFlags::Option),
        cmd: flags.contains(NSEventModifierFlags::Command),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MousePhase {
    Down,
    Up,
    Drag,
}

define_class!(
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[ivars = ViewIvars]
    struct CanvasView;

    impl CanvasView {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            // 视图坐标 y 向下、原点左上（与 Windows 客户区坐标一致）。
            // 因此 drawRect: 里要局部翻转一次再 CGContextDrawImage（见 draw_rect）。
            true
        }

        #[unsafe(method(acceptsFirstResponder))]
        fn accepts_first_responder(&self) -> bool {
            true
        }

        #[unsafe(method(acceptsFirstMouse:))]
        fn accepts_first_mouse(&self, _event: Option<&NSEvent>) -> bool {
            true
        }

        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _dirty_rect: CGRect) {
            let image = self.ivars().image.borrow().clone();
            let Some(image) = image else { return };
            let Some(gctx) = NSGraphicsContext::currentContext() else { return };
            let cg = gctx.CGContext();
            let ctx: &CGContext = &cg;
            let bounds = self.bounds();
            let rect = CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(bounds.size.width, bounds.size.height));
            CGContext::save_g_state(Some(ctx));
            // 视图是 flipped（y 向下），而 CGContextDrawImage 在 y 向上坐标系里才是正立的：
            // 局部翻回 y 向上（translate(0, H) + scale(1, -1)），再按视图的点尺寸绘制。
            // 位图是 逻辑尺寸 × backingScale 的物理像素，AppKit 的 CTM 已含 scale，正好 1:1。
            CGContext::translate_ctm(Some(ctx), 0.0, bounds.size.height);
            CGContext::scale_ctm(Some(ctx), 1.0, -1.0);
            CGContext::set_interpolation_quality(Some(ctx), CGInterpolationQuality::Default);
            CGContext::draw_image(Some(ctx), rect, Some(&image));
            CGContext::restore_g_state(Some(ctx));
        }

        #[unsafe(method(updateTrackingAreas))]
        fn update_tracking_areas(&self) {
            let ivars = self.ivars();
            if let Some(old) = ivars.tracking.borrow_mut().take() {
                self.removeTrackingArea(&old);
            }
            let options = NSTrackingAreaOptions::MouseMoved
                | NSTrackingAreaOptions::MouseEnteredAndExited
                | NSTrackingAreaOptions::ActiveInKeyWindow
                | NSTrackingAreaOptions::InVisibleRect;
            let area = unsafe {
                NSTrackingArea::initWithRect_options_owner_userInfo(
                    NSTrackingArea::alloc(),
                    self.bounds(),
                    options,
                    Some(self.as_any()),
                    None,
                )
            };
            self.addTrackingArea(&area);
            *ivars.tracking.borrow_mut() = Some(area);
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            self.on_mouse(event, MouseButton::Left, MousePhase::Down);
        }

        #[unsafe(method(mouseUp:))]
        fn mouse_up(&self, event: &NSEvent) {
            self.on_mouse(event, MouseButton::Left, MousePhase::Up);
        }

        #[unsafe(method(mouseDragged:))]
        fn mouse_dragged(&self, event: &NSEvent) {
            self.on_mouse(event, MouseButton::Left, MousePhase::Drag);
        }

        #[unsafe(method(rightMouseDown:))]
        fn right_mouse_down(&self, event: &NSEvent) {
            self.on_mouse(event, MouseButton::Right, MousePhase::Down);
        }

        #[unsafe(method(rightMouseUp:))]
        fn right_mouse_up(&self, event: &NSEvent) {
            self.on_mouse(event, MouseButton::Right, MousePhase::Up);
        }

        #[unsafe(method(rightMouseDragged:))]
        fn right_mouse_dragged(&self, event: &NSEvent) {
            self.on_mouse(event, MouseButton::Right, MousePhase::Drag);
        }

        #[unsafe(method(otherMouseDown:))]
        fn other_mouse_down(&self, event: &NSEvent) {
            self.on_mouse(event, MouseButton::Middle, MousePhase::Down);
        }

        #[unsafe(method(otherMouseUp:))]
        fn other_mouse_up(&self, event: &NSEvent) {
            self.on_mouse(event, MouseButton::Middle, MousePhase::Up);
        }

        #[unsafe(method(otherMouseDragged:))]
        fn other_mouse_dragged(&self, event: &NSEvent) {
            self.on_mouse(event, MouseButton::Middle, MousePhase::Drag);
        }

        #[unsafe(method(mouseMoved:))]
        fn mouse_moved(&self, event: &NSEvent) {
            let Some(inner) = view_inner(self) else { return };
            let (x, y) = self.point_px(event);
            WindowInner::post(&inner, UiEvent::MouseMove { x, y });
        }

        #[unsafe(method(mouseEntered:))]
        fn mouse_entered(&self, event: &NSEvent) {
            let Some(inner) = view_inner(self) else { return };
            let (x, y) = self.point_px(event);
            WindowInner::post(&inner, UiEvent::MouseMove { x, y });
        }

        #[unsafe(method(mouseExited:))]
        fn mouse_exited(&self, _event: &NSEvent) {
            let Some(inner) = view_inner(self) else { return };
            WindowInner::post(&inner, UiEvent::MouseLeave);
        }

        #[unsafe(method(scrollWheel:))]
        fn scroll_wheel(&self, event: &NSEvent) {
            self.on_scroll(event);
        }

        #[unsafe(method(keyDown:))]
        fn key_down(&self, event: &NSEvent) {
            let Some(inner) = view_inner(self) else { return };
            let chars = event.characters().map(|s| s.to_string()).unwrap_or_default();
            let mods = mods_from(event.modifierFlags());
            WindowInner::post(
                &inner,
                UiEvent::KeyDown { key_code: event.keyCode(), chars, mods, repeat: event.isARepeat() },
            );
        }

        // Edit 菜单（⌘X/⌘C/⌘V/⌘A）目标为 nil，靠 responder chain 找到 first responder
        // （就是本视图）；实现了这些 selector，菜单项才会自动启用。
        #[unsafe(method(copy:))]
        fn copy_action(&self, _sender: Option<&AnyObject>) {
            if let Some(inner) = view_inner(self) {
                WindowInner::post(&inner, UiEvent::Copy);
            }
        }

        #[unsafe(method(cut:))]
        fn cut_action(&self, _sender: Option<&AnyObject>) {
            if let Some(inner) = view_inner(self) {
                WindowInner::post(&inner, UiEvent::Cut);
            }
        }

        #[unsafe(method(paste:))]
        fn paste_action(&self, _sender: Option<&AnyObject>) {
            if let Some(inner) = view_inner(self) {
                let text = clipboard_text().unwrap_or_default();
                WindowInner::post(&inner, UiEvent::Paste(text));
            }
        }

        #[unsafe(method(selectAll:))]
        fn select_all_action(&self, _sender: Option<&AnyObject>) {
            if let Some(inner) = view_inner(self) {
                WindowInner::post(&inner, UiEvent::SelectAll);
            }
        }
    }

    unsafe impl NSObjectProtocol for CanvasView {}
);

impl CanvasView {
    fn as_any(&self) -> &AnyObject {
        // CanvasView 是 NSObject 子类；AnyObject 与其布局兼容。
        unsafe { &*(self as *const CanvasView as *const AnyObject) }
    }

    fn current_scale(&self) -> f32 {
        let s = self.window().map(|w| w.backingScaleFactor() as f32).unwrap_or(1.0);
        if s.is_finite() && s > 0.0 { s } else { 1.0 }
    }

    /// 事件位置 → 视图坐标（点，左上原点）→ 物理像素（左上原点，四舍五入到整像素）。
    fn point_px(&self, event: &NSEvent) -> (f32, f32) {
        let p = event.locationInWindow();
        let local = self.convertPoint_fromView(p, None);
        let s = self.current_scale();
        ((local.x as f32 * s).round(), (local.y as f32 * s).round())
    }

    fn on_mouse(&self, event: &NSEvent, button: MouseButton, phase: MousePhase) {
        let Some(inner) = view_inner(self) else { return };
        if phase == MousePhase::Down {
            if let Some(w) = self.window() {
                let _ = w.makeFirstResponder(Some(self));
            }
            if button == MouseButton::Left {
                // SAFETY: event 是本次回调的合法 NSEvent；Retained::retain 会对其 retain 一次。
                let retained = unsafe { Retained::retain(event as *const NSEvent as *mut NSEvent) };
                *inner.last_mouse_down.borrow_mut() = retained;
            }
        }
        let (x, y) = self.point_px(event);
        let mods = mods_from(event.modifierFlags());
        let click_count = event.clickCount() as i32;
        let ev = match phase {
            MousePhase::Down => UiEvent::MouseDown { button, x, y, click_count, mods },
            MousePhase::Up => UiEvent::MouseUp { button, x, y, click_count, mods },
            MousePhase::Drag => UiEvent::MouseDrag { button, x, y, mods },
        };
        WindowInner::post(&inner, ev);
    }

    /// 滚轮映射：Windows 的 `WM_MOUSEWHEEL` 每格 delta=±120，handler 只判断符号（±1 步）。
    /// 这里把 NSEvent 的 `scrollingDeltaY` 折算成同样的“步数”：
    ///   * 普通滚轮（非精确）：`scrollingDeltaY` 本身就是行数（通常 ±1），四舍五入成步数；
    ///   * 触控板/高精度滚轮（`hasPreciseScrollingDeltas`）：按像素累积，每满 18px = 1 步。
    /// 正值 = 向上滚动（与 Windows 正 delta 一致）。
    fn on_scroll(&self, event: &NSEvent) {
        let Some(inner) = view_inner(self) else { return };
        let (x, y) = self.point_px(event);
        let raw_y = event.scrollingDeltaY() as f32;
        let steps: f32 = if event.hasPreciseScrollingDeltas() {
            let mut acc = inner.scroll_accum.get() + raw_y;
            let mut n = 0.0f32;
            while acc >= SCROLL_STEP_PX {
                acc -= SCROLL_STEP_PX;
                n += 1.0;
            }
            while acc <= -SCROLL_STEP_PX {
                acc += SCROLL_STEP_PX;
                n -= 1.0;
            }
            inner.scroll_accum.set(acc);
            n
        } else {
            let s = raw_y.round();
            if s == 0.0 && raw_y != 0.0 { raw_y.signum() } else { s }
        };
        if steps == 0.0 {
            return;
        }
        let mods = mods_from(event.modifierFlags());
        WindowInner::post(&inner, UiEvent::Scroll { x, y, dy: steps, mods });
    }
}

/// 触控板滚动：每累积多少像素折算为 1 步（≈ 一格滚轮）。
const SCROLL_STEP_PX: f32 = 18.0;

// ---------------------------------------------------------------------------
// NSWindow 子类 / delegate / timer target
// ---------------------------------------------------------------------------

define_class!(
    #[unsafe(super(NSWindow))]
    #[thread_kind = MainThreadOnly]
    #[ivars = ()]
    struct VeyraWindow;

    impl VeyraWindow {
        // 无边框窗口默认不能成为 key/main window；覆写后 canBecomeKeyWindow=YES，可接收键盘事件。
        #[unsafe(method(canBecomeKeyWindow))]
        fn can_become_key_window(&self) -> bool {
            true
        }

        #[unsafe(method(canBecomeMainWindow))]
        fn can_become_main_window(&self) -> bool {
            true
        }
    }

    unsafe impl NSObjectProtocol for VeyraWindow {}
);

struct DelegateIvars {
    inner: RefCell<Option<Weak<WindowInner>>>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = DelegateIvars]
    struct WindowDelegate;

    impl WindowDelegate {
        /// 用户点了红色关闭按钮 / 按了 ⌘W：不自动关闭，而是把决定交给应用（主窗口隐藏到托盘）。
        #[unsafe(method(windowShouldClose:))]
        fn window_should_close(&self, _sender: &NSWindow) -> bool {
            if let Some(inner) = delegate_inner(self) {
                WindowInner::post(&inner, UiEvent::CloseRequested);
            }
            false
        }

        #[unsafe(method(windowWillClose:))]
        fn window_will_close(&self, _notification: &NSNotification) {
            if let Some(inner) = delegate_inner(self) {
                WindowInner::post(&inner, UiEvent::Closed);
            }
        }

        #[unsafe(method(windowDidResize:))]
        fn window_did_resize(&self, _notification: &NSNotification) {
            if let Some(inner) = delegate_inner(self) {
                WindowInner::post_resize(&inner);
            }
        }

        #[unsafe(method(windowDidChangeBackingProperties:))]
        fn window_did_change_backing_properties(&self, _notification: &NSNotification) {
            if let Some(inner) = delegate_inner(self) {
                WindowInner::post_resize(&inner);
            }
        }

        #[unsafe(method(windowDidBecomeKey:))]
        fn window_did_become_key(&self, _notification: &NSNotification) {
            if let Some(inner) = delegate_inner(self) {
                WindowInner::post(&inner, UiEvent::FocusChanged(true));
            }
        }

        #[unsafe(method(windowDidResignKey:))]
        fn window_did_resign_key(&self, _notification: &NSNotification) {
            if let Some(inner) = delegate_inner(self) {
                WindowInner::post(&inner, UiEvent::FocusChanged(false));
            }
        }
    }

    unsafe impl NSObjectProtocol for WindowDelegate {}
    unsafe impl NSWindowDelegate for WindowDelegate {}
);

fn delegate_inner(delegate: &WindowDelegate) -> Option<Rc<WindowInner>> {
    delegate.ivars().inner.borrow().as_ref().and_then(|w| w.upgrade())
}

struct TimerIvars {
    inner: RefCell<Option<Weak<WindowInner>>>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = TimerIvars]
    struct TimerTarget;

    impl TimerTarget {
        #[unsafe(method(onTick:))]
        fn on_tick(&self, _timer: Option<&NSTimer>) {
            let Some(inner) = self.ivars().inner.borrow().as_ref().and_then(|w| w.upgrade()) else { return };
            if inner.closed.get() {
                return;
            }
            // 1) 帧/轮询 tick（= WM_TIMER）
            WindowInner::post(&inner, UiEvent::Tick);
            // 2) 全局热键（Carbon 事件由 AppKit 主 RunLoop 分发到 on_hotkey_event，写入位图，
            //    这里非阻塞取出）。id 约定：1=退出 Q，2=切换字幕 H，3=打开设置页 O。
            if inner.poll_hotkeys {
                while let Some(id) = crate::mac_sys::hotkeys::take_pressed() {
                    WindowInner::post(&inner, UiEvent::Hotkey(id));
                }
            }
        }
    }

    unsafe impl NSObjectProtocol for TimerTarget {}
);

// ---------------------------------------------------------------------------
// MacWindow 句柄
// ---------------------------------------------------------------------------

/// 窗口句柄（`Rc` 包装，克隆廉价）。所有方法都必须在主线程调用。
#[derive(Clone)]
pub struct MacWindow {
    inner: Rc<WindowInner>,
}

impl MacWindow {
    /// 创建并显示所需的一切？——只创建窗口、视图、delegate 与定时器；窗口保持隐藏直到
    /// [`MacWindow::show`] / [`MacWindow::show_and_activate`]（或先 `present` 再 `show`）。
    ///
    /// 必须在主线程调用（`mtm` 本身保证了这一点）。不会自动调用 `NSApp.run()`。
    pub fn new(mtm: MainThreadMarker, options: WindowOptions) -> Option<MacWindow> {
        let w_pts = options.logical_w.max(1) as f64;
        let h_pts = options.logical_h.max(1) as f64;

        // 1) WindowInner（先建，窗口/视图稍后回填；View/Timer/Delegate 只持有 Weak）
        let inner = Rc::new(WindowInner {
            mtm,
            window: RefCell::new(None),
            view: RefCell::new(None),
            delegate: RefCell::new(None),
            timer: RefCell::new(None),
            timer_target: RefCell::new(None),
            handler: RefCell::new(None),
            queue: RefCell::new(VecDeque::new()),
            depth: Cell::new(0),
            closed: Cell::new(false),
            poll_hotkeys: options.poll_hotkeys,
            scroll_accum: Cell::new(0.0),
            last_mouse_down: RefCell::new(None),
        });

        // 2) NSWindow 子类
        let mut mask = NSWindowStyleMask::empty();
        match options.style {
            WindowStyle::Borderless => {
                // Borderless == 0；不加入 Titled/Resizable 等位。
                mask |= NSWindowStyleMask::Borderless;
            }
            WindowStyle::Titled => {
                mask |= NSWindowStyleMask::Titled | NSWindowStyleMask::Closable | NSWindowStyleMask::Miniaturizable;
                if options.resizable {
                    mask |= NSWindowStyleMask::Resizable;
                }
            }
        }
        let content_rect = CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(w_pts, h_pts));
        let window: Retained<VeyraWindow> = unsafe {
            let this = VeyraWindow::alloc(mtm).set_ivars(());
            msg_send![
                super(this),
                initWithContentRect: content_rect,
                styleMask: mask,
                backing: NSBackingStoreType::Buffered,
                defer: false
            ]
        };
        unsafe {
            window.setReleasedWhenClosed(false);
        }
        window.setTitle(&NSString::from_str(&options.title));
        if options.style == WindowStyle::Borderless {
            window.setBackgroundColor(Some(&NSColor::clearColor()));
        }
        window.setOpaque(true);
        window.setHasShadow(true);
        window.setAcceptsMouseMovedEvents(true);
        match options.level {
            WindowLevel::Normal => window.setLevel(objc2_app_kit::NSNormalWindowLevel),
            WindowLevel::Floating => window.setLevel(objc2_app_kit::NSFloatingWindowLevel),
        }

        // 3) CanvasView（承载位图与事件）
        let view: Retained<CanvasView> = unsafe {
            let this = CanvasView::alloc(mtm).set_ivars(ViewIvars {
                inner: RefCell::new(Some(Rc::downgrade(&inner))),
                image: RefCell::new(None),
                tracking: RefCell::new(None),
            });
            msg_send![super(this), initWithFrame: content_rect]
        };
        view.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewHeightSizable);
        window.setContentView(Some(&view));
        window.makeFirstResponder(Some(&view));

        // 4) NSWindowDelegate（弱引用 inner）
        let delegate: Retained<WindowDelegate> = unsafe {
            let this = WindowDelegate::alloc(mtm).set_ivars(DelegateIvars { inner: RefCell::new(Some(Rc::downgrade(&inner))) });
            msg_send![super(this), init]
        };
        window.setDelegate(Some(objc2::runtime::ProtocolObject::from_ref(&*delegate)));

        // 5) 初始位置/尺寸
        if let Some((x, y)) = options.frame_origin {
            window.setFrame_display(CGRect::new(CGPoint::new(x, y), CGSize::new(w_pts, h_pts)), false);
        } else if options.center {
            window.center();
        }

        *inner.window.borrow_mut() = Some(window.clone());
        *inner.view.borrow_mut() = Some(view.clone());
        *inner.delegate.borrow_mut() = Some(delegate);

        // 6) 定时器（加到主 RunLoop 的 common modes，拖动/菜单跟踪期间也能触发）
        if options.timer_ms > 0 {
            let interval = options.timer_ms as f64 / 1000.0;
            let target: Retained<TimerTarget> = unsafe {
                let this = TimerTarget::alloc(mtm).set_ivars(TimerIvars { inner: RefCell::new(Some(Rc::downgrade(&inner))) });
                msg_send![super(this), init]
            };
            let timer = unsafe {
                NSTimer::timerWithTimeInterval_target_selector_userInfo_repeats(
                    interval,
                    &target,
                    sel!(onTick:),
                    None,
                    true,
                )
            };
            timer.setTolerance(interval * 0.2);
            unsafe {
                NSRunLoop::mainRunLoop().addTimer_forMode(&timer, NSRunLoopCommonModes);
            }
            *inner.timer_target.borrow_mut() = Some(target);
            *inner.timer.borrow_mut() = Some(timer);
        }

        Some(MacWindow { inner })
    }

    /// 绑定事件处理器（相当于 Windows 的 `wndproc`）。`handler(win, event)` 在派发时被调用。
    /// 可以随时重新绑定；在 handler 内部重新绑定也安全（当前事件结束后生效）。
    pub fn set_handler<F>(&self, handler: F)
    where
        F: FnMut(&MacWindow, UiEvent) + 'static,
    {
        *self.inner.handler.borrow_mut() = Some(Box::new(handler));
    }

    /// 移除事件处理器（之后的排队事件会被丢弃）。
    pub fn clear_handler(&self) {
        self.inner.handler.borrow_mut().take();
    }

    /// 投递一个事件：入队；若当前不在 handler 调用中则立即同步 drain（FIFO）。
    /// 可在 handler 内部、任何主线程回调（定时器/托盘动作/热键）里安全调用。
    pub fn post_event(&self, event: UiEvent) {
        self.inner.queue.borrow_mut().push_back(event);
        if self.inner.depth.get() == 0 {
            self.drain_events();
        }
    }

    /// 手动把队列里的事件全部派发（通常不需要：`post_event` 会自动 drain）。
    pub fn drain_events(&self) {
        struct DepthGuard<'a>(&'a Cell<u32>);
        impl Drop for DepthGuard<'_> {
            fn drop(&mut self) {
                self.0.set(self.0.get().saturating_sub(1));
            }
        }
        let inner = &self.inner;
        inner.depth.set(inner.depth.get() + 1);
        let _guard = DepthGuard(&inner.depth);
        loop {
            let ev = inner.queue.borrow_mut().pop_front();
            let Some(ev) = ev else { break };
            let handler = inner.handler.borrow_mut().take();
            if let Some(mut h) = handler {
                h(self, ev);
                // handler 内部可能 set_handler 覆盖过；只有槽位为空时才放回旧 handler。
                if inner.handler.borrow().is_none() {
                    *inner.handler.borrow_mut() = Some(h);
                }
            }
        }
    }

    /// 显示窗口并把本应用带到前台（`makeKeyAndOrderFront` + `NSApp.activateIgnoringOtherApps`）。
    /// 若窗口被隐藏（`hide`）或有另一个窗口是 key，重新显示并聚焦本窗口。
    pub fn show_and_activate(&self) {
        if self.inner.closed.get() {
            return;
        }
        let window = self.inner.window.borrow().clone();
        let Some(window) = window else { return };
        window.makeKeyAndOrderFront(None);
        if let Some(view) = self.inner.view.borrow().clone() {
            let _ = window.makeFirstResponder(Some(&view));
        }
        let app = NSApplication::sharedApplication(self.inner.mtm);
        // macOS 14+：activate 取代已废弃的 activateIgnoringOtherApps:。
        app.activate();
    }

    /// 仅显示窗口（不主动激活应用）。等价于 `orderFront`。
    pub fn show(&self) {
        if self.inner.closed.get() {
            return;
        }
        if let Some(window) = self.inner.window.borrow().clone() {
            window.makeKeyAndOrderFront(None);
        }
    }

    /// 隐藏窗口（`orderOut:`）。主窗口“隐藏到托盘”用它；程序继续运行、定时器继续走。
    pub fn hide(&self) {
        if let Some(window) = self.inner.window.borrow().clone() {
            window.orderOut(None);
        }
    }

    /// 真正关闭并销毁窗口：停止定时器、清空 handler/队列、`window.close()`，然后向 handler
    /// 派发一次 [`UiEvent::Closed`]（如果 handler 仍在）。之后本句柄不可再用（`show`/`present` 无效）。
    /// **不会**退出应用（退出请用 `NSApplication::terminate` 或 `std::process::exit`）。
    pub fn close(&self) {
        if self.inner.closed.get() {
            return;
        }
        if let Some(timer) = self.inner.timer.borrow_mut().take() {
            timer.invalidate();
        }
        if let Some(window) = self.inner.window.borrow().clone() {
            window.setDelegate(None);
            window.close();
        }
        self.inner.closed.set(true);
        self.post_event(UiEvent::Closed);
        self.inner.timer_target.borrow_mut().take();
        self.inner.delegate.borrow_mut().take();
        self.inner.handler.borrow_mut().take();
        self.inner.queue.borrow_mut().clear();
        self.inner.view.borrow_mut().take();
        self.inner.window.borrow_mut().take();
    }

    /// 窗口是否已关闭（[`MacWindow::close`] 调用后为 true）。
    pub fn is_closed(&self) -> bool {
        self.inner.closed.get()
    }

    /// 是否可见（`NSWindow.isVisible`）。
    pub fn is_visible(&self) -> bool {
        self.inner.window.borrow().as_ref().is_some_and(|w| w.isVisible())
    }

    /// 当前是否 key window（键盘焦点）。
    pub fn is_key(&self) -> bool {
        self.inner.window.borrow().as_ref().is_some_and(|w| w.isKeyWindow())
    }

    /// 当前 backing scale（物理像素 / 逻辑点）。Retina 2.0；普通屏 1.0。
    pub fn scale(&self) -> f32 {
        self.inner.scale()
    }

    /// 内容区逻辑尺寸（点）。
    pub fn content_size(&self) -> (f32, f32) {
        let (w, h) = self.inner.content_points();
        (w as f32, h as f32)
    }

    /// 内容区物理像素尺寸：`width_px, height_px`（= 逻辑点 × scale，四舍五入）。
    pub fn content_px(&self) -> (u32, u32) {
        self.inner.content_px()
    }

    /// 按当前窗口内容尺寸/缩放重建位图（收到 [`UiEvent::Resize`] 时调用）：
    /// `target.resize_pixels(w_px, h_px, scale)`。返回是否重建了位图。
    pub fn resize_target(&self, target: &mut Target) -> bool {
        let (w, h) = self.content_px();
        target.resize_pixels(w, h, self.scale())
    }

    /// 把 `target` 的当前位图快照贴到窗口上并请求重绘（`setNeedsDisplay` → 下一轮 runloop `drawRect:`）。
    pub fn present(&self, target: &Target) -> bool {
        if self.inner.closed.get() {
            return false;
        }
        match target.snapshot() {
            Some(image) => self.present_image(&image),
            None => false,
        }
    }

    /// 直接贴一张 `CGImage`（物理像素尺寸 = 视图点尺寸 × backingScale 时最清晰）。
    pub fn present_image(&self, image: &CFRetained<CGImage>) -> bool {
        if self.inner.closed.get() {
            return false;
        }
        let view = self.inner.view.borrow().clone();
        let Some(view) = view else { return false };
        *view.ivars().image.borrow_mut() = Some(clone_cf(image));
        view.setNeedsDisplay(true);
        true
    }

    /// 用 `mouseDown` 事件拖动无边框窗口（Windows 的 `ReleaseCapture` + `WM_NCLBUTTONDOWN HTCAPTION`）。
    /// 只能在 handler 处理 `UiEvent::MouseDown`（左键）期间或其之后调用；它使用最近一次
    /// mouseDown 的 NSEvent，进入系统拖动跟踪直到鼠标抬起。
    pub fn begin_window_drag(&self) {
        let event = self.inner.last_mouse_down.borrow().clone();
        let Some(event) = event else { return };
        let window = self.inner.window.borrow().clone();
        let Some(window) = window else { return };
        window.performWindowDragWithEvent(&event);
    }

    /// 把鼠标指针切到手型/箭头（同 [`set_hand_cursor`]）。
    pub fn set_hand_cursor(&self, hand: bool) {
        set_hand_cursor(hand);
    }

    /// 设置窗口 frame（屏幕坐标，点，左下原点）。
    pub fn set_frame(&self, x: f64, y: f64, width: f64, height: f64) {
        if let Some(window) = self.inner.window.borrow().clone() {
            window.setFrame_display(CGRect::new(CGPoint::new(x, y), CGSize::new(width, height)), true);
        }
    }

    /// 当前窗口 frame（屏幕坐标，点，Cocoa 左下原点）。
    pub fn frame(&self) -> ScreenRect {
        match self.inner.window.borrow().as_ref() {
            Some(w) => ScreenRect::from_nsrect(w.frame()),
            None => ScreenRect::default(),
        }
    }

    /// 本窗口所在屏幕的可见工作区（点）；没有屏幕时回退主屏。
    pub fn work_area(&self) -> ScreenRect {
        let screen = self.inner.window.borrow().as_ref().and_then(|w| w.screen());
        match screen {
            Some(s) => ScreenRect::from_nsrect(s.visibleFrame()),
            None => main_work_area(),
        }
    }

    pub fn set_title(&self, title: &str) {
        if let Some(window) = self.inner.window.borrow().clone() {
            window.setTitle(&NSString::from_str(title));
        }
    }

    /// 最小化到 Dock（`miniaturize:`）。主窗口“隐藏到托盘”用 [`MacWindow::hide`] 而不是它。
    pub fn miniaturize(&self) {
        if let Some(window) = self.inner.window.borrow().clone() {
            window.miniaturize(None);
        }
    }

    /// 从 Dock 恢复最小化的窗口。
    pub fn deminiaturize(&self) {
        if let Some(window) = self.inner.window.borrow().clone() {
            window.deminiaturize(None);
        }
    }

    /// 设置窗口层级（浮动调试窗等）。
    pub fn set_level(&self, level: WindowLevel) {
        if let Some(window) = self.inner.window.borrow().clone() {
            match level {
                WindowLevel::Normal => window.setLevel(objc2_app_kit::NSNormalWindowLevel),
                WindowLevel::Floating => window.setLevel(objc2_app_kit::NSFloatingWindowLevel),
            }
        }
    }

    /// 让窗口成为 key window（不改变可见性）。
    pub fn make_key(&self) {
        if let Some(window) = self.inner.window.borrow().clone() {
            window.makeKeyWindow();
        }
    }

}

// ---------------------------------------------------------------------------
// 应用级：NSApplication 初始化、主菜单、RunLoop
// ---------------------------------------------------------------------------

thread_local! {
    static TERMINATE_HANDLER: RefCell<Option<Box<dyn FnMut()>>> = const { RefCell::new(None) };
    static APP_DELEGATE: RefCell<Option<Retained<AppDelegate>>> = const { RefCell::new(None) };
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = ()]
    struct AppDelegate;

    impl AppDelegate {
        /// Cmd+Q / Dock“退出” / `NSApp.terminate` 都会先走到这里：执行退出清理回调。
        #[unsafe(method(applicationWillTerminate:))]
        fn application_will_terminate(&self, _notification: &NSNotification) {
            let handler = TERMINATE_HANDLER.with(|c| c.borrow_mut().take());
            if let Some(mut h) = handler {
                h();
            }
        }

        /// 关掉最后一个窗口不退出应用（主窗只是隐藏到托盘；编辑器关闭时应用仍在运行）。
        #[unsafe(method(applicationShouldTerminateAfterLastWindowClosed:))]
        fn should_terminate_after_last_window_closed(&self, _sender: &NSApplication) -> bool {
            false
        }
    }

    unsafe impl NSObjectProtocol for AppDelegate {}
    unsafe impl NSApplicationDelegate for AppDelegate {}
);

/// 注册“应用即将退出”的清理回调（`applicationWillTerminate:`）。
///
/// Cmd+Q（主菜单“退出 VeyraSub”）、Dock 图标退出、[`terminate_app`] 都不会让
/// `run_event_loop()` 之后的代码必然执行完，所以 **停 core 子进程、注销热键、移除托盘
/// 状态项等清理必须在这里做**（并保证幂等）。回调只触发一次（触发后即被取走）。
/// 若随后 `run()` 仍返回，`app.rs` 里 `run()` 之后的清理逻辑应能重复调用而不出错。
pub fn set_terminate_handler<F>(handler: F)
where
    F: FnMut() + 'static,
{
    TERMINATE_HANDLER.with(|c| *c.borrow_mut() = Some(Box::new(handler)));
}

/// 初始化 `NSApplication`：Regular 激活策略、安装主菜单（App 菜单 + 编辑菜单 + 窗口菜单）、
/// `finishLaunching()`。返回的 `NSApplication` 需要随后调用 [`run_event_loop`]。
///
/// 典型启动顺序（见 `app.rs` / `main_window.rs` 桩）：
/// ```ignore
/// let mtm = MainThreadMarker::new().expect("GUI 必须在主线程启动");
/// let app = mac_window::init_app(mtm);
/// let win = MacWindow::new(mtm, WindowOptions::borderless(1040, 690, "VeyraSub")).unwrap();
/// win.set_handler(...);
/// win.present(&target);
/// win.show_and_activate();
/// mac_window::run_event_loop(&app);   // 阻塞直到 terminate
/// ```
pub fn init_app(mtm: MainThreadMarker) -> Retained<NSApplication> {
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Regular);
    app.setMainMenu(Some(&main_menu(mtm)));
    // NSApplication.delegate 是弱引用：Retained 存在 thread-local 里保活到进程结束。
    let delegate: Retained<AppDelegate> = unsafe {
        let this = AppDelegate::alloc(mtm).set_ivars(());
        msg_send![super(this), init]
    };
    app.setDelegate(Some(objc2::runtime::ProtocolObject::from_ref(&*delegate)));
    APP_DELEGATE.with(|c| *c.borrow_mut() = Some(delegate));
    app.finishLaunching();
    app
}

/// 进入 AppKit 主事件循环（`-[NSApplication run]`，阻塞直到 `terminate` / `stop`）。
pub fn run_event_loop(app: &NSApplication) {
    app.run();
}

/// 请求应用退出（`-[NSApplication terminate:]`）：退出前 `NSApplicationWillTerminateNotification`
/// 会发出，`run()` 返回后调用方做清理（停 core 子进程、注销热键等）。
pub fn terminate_app(mtm: MainThreadMarker) {
    NSApplication::sharedApplication(mtm).terminate(None);
}

/// 把本应用带到前台（`NSRunningApplication.currentApplication().activateWithOptions(...)`）。
pub fn activate_app() {
    if let Some(mtm) = MainThreadMarker::new() {
        NSApplication::sharedApplication(mtm).activate();
    }
}

/// 查找指定 bundle identifier 的其它运行中实例并激活（best-effort；开发态没有 bundle id 时返回 false）。
pub fn activate_running_instances(bundle_id: &str) -> bool {
    let id = NSString::from_str(bundle_id);
    let apps: Retained<NSArray<NSRunningApplication>> = NSRunningApplication::runningApplicationsWithBundleIdentifier(&id);
    let me = std::process::id();
    let mut activated = false;
    for i in 0..apps.count() {
        let app = apps.objectAtIndex(i);
        if app.processIdentifier() as u32 == me {
            continue;
        }
        activated |= app.activateWithOptions(NSApplicationActivationOptions::ActivateAllWindows);
    }
    activated
}

fn menu_item(mtm: MainThreadMarker, title: &str, action: Option<objc2::runtime::Sel>, key: &str) -> Retained<NSMenuItem> {
    unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            &NSString::from_str(title),
            action,
            &NSString::from_str(key),
        )
    }
}

/// 主菜单：VeyraSub（⌘Q 退出、⌘H 隐藏应用）、编辑（⌘X/C/V/A，目标 nil 走 responder chain
/// → CanvasView 的 cut:/copy:/paste:/selectAll: → UiEvent）、窗口（⌘W 关闭=CloseRequested、
/// ⌘M 最小化）。没有这些菜单项，⌘C/⌘V/⌘Q 不会触发。
fn main_menu(mtm: MainThreadMarker) -> Retained<NSMenu> {
    let main = NSMenu::initWithTitle(NSMenu::alloc(mtm), &NSString::from_str("VeyraSub"));

    // --- App 菜单（必须是主菜单第一项）
    let app_item = NSMenuItem::new(mtm);
    let app_menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &NSString::from_str("VeyraSub"));
    app_menu.addItem(&menu_item(mtm, "关于 VeyraSub", Some(sel!(orderFrontStandardAboutPanel:)), ""));
    app_menu.addItem(&NSMenuItem::separatorItem(mtm));
    app_menu.addItem(&menu_item(mtm, "隐藏 VeyraSub", Some(sel!(hide:)), "h"));
    app_menu.addItem(&menu_item(mtm, "隐藏其他", Some(sel!(hideOtherApplications:)), "h"));
    app_menu.addItem(&menu_item(mtm, "显示全部", Some(sel!(unhideAllApplications:)), ""));
    app_menu.addItem(&NSMenuItem::separatorItem(mtm));
    app_menu.addItem(&menu_item(mtm, "退出 VeyraSub", Some(sel!(terminate:)), "q"));
    app_item.setSubmenu(Some(&app_menu));
    main.addItem(&app_item);

    // --- 编辑菜单（目标全部 nil → 第一响应者即 CanvasView）
    let edit_item = NSMenuItem::new(mtm);
    let edit_menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &NSString::from_str("编辑"));
    edit_menu.addItem(&menu_item(mtm, "撤销", Some(sel!(undo:)), "z"));
    edit_menu.addItem(&menu_item(mtm, "重做", Some(sel!(redo:)), "z"));
    edit_menu.addItem(&NSMenuItem::separatorItem(mtm));
    edit_menu.addItem(&menu_item(mtm, "剪切", Some(sel!(cut:)), "x"));
    edit_menu.addItem(&menu_item(mtm, "复制", Some(sel!(copy:)), "c"));
    edit_menu.addItem(&menu_item(mtm, "粘贴", Some(sel!(paste:)), "v"));
    edit_menu.addItem(&menu_item(mtm, "全选", Some(sel!(selectAll:)), "a"));
    edit_item.setSubmenu(Some(&edit_menu));
    main.addItem(&edit_item);

    // --- 窗口菜单（⌘W 关闭 → windowShouldClose: → UiEvent::CloseRequested；⌘M 最小化）
    let window_item = NSMenuItem::new(mtm);
    let window_menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &NSString::from_str("窗口"));
    window_menu.addItem(&menu_item(mtm, "最小化", Some(sel!(performMiniaturize:)), "m"));
    window_menu.addItem(&menu_item(mtm, "缩放", Some(sel!(performZoom:)), ""));
    window_menu.addItem(&NSMenuItem::separatorItem(mtm));
    window_menu.addItem(&menu_item(mtm, "关闭窗口", Some(sel!(performClose:)), "w"));
    window_item.setSubmenu(Some(&window_menu));
    main.addItem(&window_item);

    let app = NSApplication::sharedApplication(mtm);
    app.setWindowsMenu(Some(&window_menu));

    main
}
