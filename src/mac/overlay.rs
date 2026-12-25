//! macOS 字幕叠加层：AppKit 透明置顶窗口 + CoreGraphics/CoreText 离屏绘制。
//!
//! 公开契约（`src/main.rs` / `src/caption.rs` 依赖）：
//! - `CaptionContent { label: &'static str, main: String, secondary: Option<String> }`
//! - `compose_caption(event: &CaptionEvent, mode: CaptionMode) -> Option<CaptionContent>`
//! - `Overlay::create(font_path: &Path) -> Result<Overlay>`
//! - `font_description(&self) -> String`、`work_area_logical(&self) -> (u32, u32)`
//! - `hide_all`、`sync_layout`、`hide_region`
//! - `render_caption` / `render_music`
//!
//! 结构（与 Windows 版 `src/overlay.rs` 对应）：
//! - `overlay_layout`：纯逻辑（文案合成、区域矩形、颜色/阴影采样、歌词槽位/自适应字号），
//!   与平台无关，行为与 Windows 版一致；
//! - `overlay_canvas`：`CGBitmapContext` 离屏画布 + CoreText 文本排版；
//! - `overlay_scene`：卡片/字幕/歌词的绘制场景（D2D 绘制的等价移植）；
//! - 本模块：每个区域一个 `NSWindow`（无边框、透明、置顶、不抢焦点、鼠标穿透），
//!   把离屏 `CGImage` 设到窗口内容视图的 `CALayer.contents` 上。
//!
//! 线程模型：核心进程没有 `NSApplication::run` 的事件循环，主线程每帧主动调用
//! `render_*`。所有 AppKit/CoreGraphics/CoreText 操作都在主线程完成；`create`
//! 初始化共享 `NSApplication`（Accessory：不出 Dock 图标）、`finishLaunching` 并
//! 创建 4 个隐藏窗口；每次呈现后显式 flush `CATransaction` 并空转一圈主 RunLoop。

use std::path::Path;

use objc2::msg_send;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::MainThreadMarker;
use objc2::MainThreadOnly;
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSBackingStoreType, NSColor, NSScreen,
    NSScreenSaverWindowLevel, NSView, NSWindow, NSWindowAnimationBehavior, NSWindowCollectionBehavior,
    NSWindowStyleMask,
};
use objc2_core_foundation::{kCFRunLoopDefaultMode, CFRetained, CGFloat, CGPoint, CGRect, CGSize, CFRunLoop};
use objc2_core_graphics::CGImage;

use crate::config::{Config, RegionConfig, RegionKey};
use crate::error::Result;
use crate::font::FontBook;
use crate::music::LyricFrame;
use crate::protocol::MusicState;

#[path = "overlay_layout.rs"]
mod overlay_layout;
#[path = "overlay_canvas.rs"]
mod overlay_canvas;
#[path = "overlay_scene.rs"]
mod overlay_scene;

pub use self::overlay_layout::{compose_caption, CaptionContent};

use self::overlay_canvas::Canvas;
use self::overlay_layout::{region_rect, Rect};
use self::overlay_scene as scene;

/// 主屏（`NSScreen.screens()[0]`，与 Windows `MonitorFromPoint(0,0,PRIMARY)` 对应）
/// 的工作区几何信息，单位是逻辑点。
#[derive(Clone, Copy, Debug)]
struct Geometry {
    /// 工作区宽度（points）。
    work_w: f32,
    /// 工作区高度（points）。
    work_h: f32,
    /// 工作区左下角在 AppKit 全局坐标（原点在主屏左下、y 向上）中的 x。
    origin_x: f64,
    /// 工作区上边界的 AppKit 全局 y。
    top_y: f64,
    /// 主屏的 Retina 像素倍率（backingScaleFactor：1.0 或 2.0）。
    backing: f32,
}

impl Geometry {
    /// 把「工作区顶左原点、y 向下」的逻辑矩形 `(x, y, w, h)` 转成 AppKit
    /// 屏幕坐标（左下原点、y 向上）下的窗口 frame。
    fn frame_for(&self, rect: (i32, i32, i32, i32)) -> CGRect {
        let (x, y, w, h) = rect;
        CGRect::new(
            CGPoint::new(self.origin_x + x as f64, self.top_y - y as f64 - h as f64),
            CGSize::new(w.max(1) as f64, h.max(1) as f64),
        )
    }
}

fn primary_geometry(mtm: MainThreadMarker) -> Option<Geometry> {
    let screens = NSScreen::screens(mtm);
    let screen = if screens.count() > 0 {
        screens.objectAtIndex(0)
    } else {
        NSScreen::mainScreen(mtm)?
    };
    let frame = screen.frame();
    let visible = screen.visibleFrame();
    let work_w = visible.size.width as f32;
    let work_h = visible.size.height as f32;
    if !(work_w.is_finite() && work_h.is_finite()) || work_w < 1.0 || work_h < 1.0 {
        return None;
    }
    let _ = frame;
    // NSScreen::backing_scale_factor 的绑定需要 objc2-app-kit 的
    // "objc2-core-foundation" feature（当前 Cargo.toml 未启用），直接发消息读取。
    let scale: CGFloat = unsafe { msg_send![&*screen, backingScaleFactor] };
    Some(Geometry {
        work_w,
        work_h,
        origin_x: visible.origin.x,
        top_y: visible.origin.y + visible.size.height,
        backing: if scale.is_finite() && scale > 0.0 { scale as f32 } else { 1.0 },
    })
}

/// 兜底几何信息（拿不到 NSScreen 时，理论上不会发生）。
fn fallback_geometry() -> Geometry {
    Geometry { work_w: 1440.0, work_h: 900.0, origin_x: 0.0, top_y: 900.0, backing: 1.0 }
}

/// 每个区域一个透明置顶窗口。`content_layer` 是我们自己创建并挂到内容视图
/// 根 layer 上的子层，避免 AppKit 在重绘/改尺寸时覆盖它的 `contents`。
struct RegionWindow {
    window: Retained<NSWindow>,
    content_layer: Retained<AnyObject>,
    shown: bool,
    last_rect: (i32, i32, i32, i32),
    /// 上次设置的窗口 frame（AppKit 全局坐标）；屏幕工作区/Retina 变化时即使
    /// 逻辑矩形不变也要移动窗口。
    last_frame: (f64, f64, f64, f64),
    laid_out: bool,
}

impl RegionWindow {
    fn hide(&mut self) {
        if self.shown {
            self.window.orderOut(None);
            self.shown = false;
        }
    }

    /// 按逻辑矩形与当前主屏几何设置窗口 frame；只有 frame 真正变化时才调 AppKit。
    fn sync_frame(&mut self, geometry: &Geometry, rect: (i32, i32, i32, i32)) {
        let frame = geometry.frame_for(rect);
        let key = (frame.origin.x, frame.origin.y, frame.size.width, frame.size.height);
        if !self.laid_out || self.last_rect != rect || self.last_frame != key {
            self.window.setFrame_display(frame, false);
            self.last_rect = rect;
            self.last_frame = key;
            self.laid_out = true;
        }
    }
}

fn make_window(mtm: MainThreadMarker, title: &str) -> Result<RegionWindow> {
    let initial = CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(320.0, 100.0));
    let window: Retained<NSWindow> = unsafe {
        NSWindow::initWithContentRect_styleMask_backing_defer(
            NSWindow::alloc(mtm),
            initial,
            NSWindowStyleMask::Borderless,
            NSBackingStoreType::Buffered,
            false,
        )
    };
    let title = objc2_foundation::NSString::from_str(title);
    window.setTitle(&title);
    window.setOpaque(false);
    window.setBackgroundColor(Some(&NSColor::clearColor()));
    window.setHasShadow(false);
    window.setIgnoresMouseEvents(true);
    window.setAcceptsMouseMovedEvents(false);
    window.setHidesOnDeactivate(false);
    window.setLevel(NSScreenSaverWindowLevel);
    window.setCollectionBehavior(
        NSWindowCollectionBehavior::CanJoinAllSpaces
            | NSWindowCollectionBehavior::Stationary
            | NSWindowCollectionBehavior::FullScreenAuxiliary
            | NSWindowCollectionBehavior::IgnoresCycle,
    );
    window.setAnimationBehavior(NSWindowAnimationBehavior::None);

    let view = NSView::initWithFrame(NSView::alloc(mtm), initial);
    view.setWantsLayer(true);
    window.setContentView(Some(&view));

    // 自建的 CALayer 作为内容层：窗口尺寸 = 区域逻辑点尺寸，contents = 每帧生成的
    // RGBA8 位图（像素尺寸 = 逻辑尺寸 × backingScaleFactor）。
    let content_layer: Retained<AnyObject> = unsafe { msg_send![objc2::class!(CALayer), new] };
    unsafe {
        let _: () = msg_send![&*content_layer, setOpaque: false];
        let _: () = msg_send![&*content_layer, setFrame: initial];
        let root: Option<Retained<AnyObject>> = msg_send![&*view, layer];
        if let Some(root) = root {
            let _: () = msg_send![&*root, addSublayer: &*content_layer];
        }
    }

    Ok(RegionWindow {
        window,
        // view 只由窗口持有；这里不保存 view，present 时经 contentView 取回 layer 根。
        content_layer,
        shown: false,
        last_rect: (0, 0, 0, 0),
        last_frame: (0.0, 0.0, 0.0, 0.0),
        laid_out: false,
    })
}

/// 让 CoreAnimation 提交当前事务，并空转一圈主 RunLoop（不阻塞）。
/// 核心进程不调用 `NSApplication::run`，没有通常的帧末提交时机，所以每次
/// `orderOut`/`orderFrontRegardless`/更新 layer 后都调用它。
fn flush_core_animation() {
    let class = objc2::class!(CATransaction);
    let _: () = unsafe { msg_send![class, flush] };
    CFRunLoop::run_in_mode(unsafe { kCFRunLoopDefaultMode }, 0.0, false);
}

pub struct Overlay {
    fonts: FontBook,
    geometry: Geometry,
    windows: Vec<RegionWindow>,
}

impl Overlay {
    /// 初始化共享 NSApplication 与 4 个透明置顶窗口；不激活应用、不显示窗口。
    pub fn create(font_path: &Path) -> Result<Self> {
        let mtm = MainThreadMarker::new()
            .ok_or_else(|| crate::anyhow!("macOS 叠加层必须在主线程创建"))?;
        let app = NSApplication::sharedApplication(mtm);
        // Accessory：后台程序，没有 Dock 图标、不进入 Cmd-Tab 切换。
        if app.activationPolicy() != NSApplicationActivationPolicy::Accessory {
            let ok = app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
            if !ok {
                // 尚未完成 launch 时可能失败；本进程从不调用 run/activate，保持
                // 当前策略也不影响无边框窗口的 orderFrontRegardless。
                crate::log_line("叠加层: setActivationPolicy(Accessory) 返回 false，继续以静默窗口方式运行");
            }
        }
        // 让 AppKit 完成与 WindowServer 的连接与内部初始化。核心进程之后不调用
        // NSApplication::run，只由主线程每帧直接调用 render_*。
        if !app.isRunning() {
            app.finishLaunching();
        }

        let fonts = FontBook::load(font_path);
        let geometry = primary_geometry(mtm).unwrap_or_else(fallback_geometry);
        crate::log_line(&format!(
            "叠加层: 字体 {}；主屏工作区 {}x{} pt",
            fonts.description(),
            geometry.work_w.round(),
            geometry.work_h.round()
        ));

        let mut windows = Vec::with_capacity(RegionKey::ALL.len());
        for key in RegionKey::ALL {
            windows.push(make_window(mtm, &format!("VeyraSub Overlay ({})", key.key()))?);
        }

        Ok(Self { fonts, geometry, windows })
    }

    /// 状态栏/设置页显示：`Noto Sans SC（内置字体）` 或 `PingFang SC（系统回退）`。
    pub fn font_description(&self) -> String {
        self.fonts.description()
    }

    /// 主屏工作区逻辑尺寸（points），与 Windows 的 96-DPI 逻辑像素口径一致；
    /// 区域配置的 x/y/w/h 也是相对工作区左上角的逻辑像素。
    pub fn work_area_logical(&self) -> (u32, u32) {
        (
            self.geometry.work_w.round().max(0.0) as u32,
            self.geometry.work_h.round().max(0.0) as u32,
        )
    }

    pub fn hide_all(&mut self) {
        let mut changed = false;
        for win in &mut self.windows {
            if win.shown {
                win.hide();
                changed = true;
            }
        }
        if changed {
            flush_core_animation();
        }
    }

    /// 工作区内的逻辑矩形 `(x, y, w, h)`：左上角相对工作区，y 向下。
    fn layout_rect(&self, region: &RegionConfig) -> (i32, i32, i32, i32) {
        let work = Rect {
            left: 0,
            top: 0,
            right: self.geometry.work_w.round().max(1.0) as i32,
            bottom: self.geometry.work_h.round().max(1.0) as i32,
        };
        // macOS 的逻辑单位就是 point：dpi_scale 恒为 1.0。
        region_rect(region, &work, 1.0)
    }

    /// 配置变化时重新计算 4 个区域的窗口位置与尺寸（不显示窗口、不改内容）。
    pub fn sync_layout(&mut self, cfg: &Config) {
        if let Some(mtm) = MainThreadMarker::new() {
            if let Some(geometry) = primary_geometry(mtm) {
                self.geometry = geometry;
            }
        }
        for key in RegionKey::ALL {
            let rect = self.layout_rect(cfg.region(key));
            let win = &mut self.windows[key.index()];
            win.sync_frame(&self.geometry, rect);
        }
    }

    /// 隐藏一个区域的窗口（不释放资源）。
    pub fn hide_region(&mut self, key: RegionKey) {
        let win = &mut self.windows[key.index()];
        if win.shown {
            win.hide();
            flush_core_animation();
        }
    }

    /// 把 `image` 设到区域窗口的内容层，并按需移动窗口、显示窗口。
    fn present(&mut self, index: usize, rect: (i32, i32, i32, i32), image: &CFRetained<CGImage>) {
        let geometry = self.geometry;
        let win = &mut self.windows[index];
        win.sync_frame(&geometry, rect);
        let bounds = CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(rect.2.max(1) as f64, rect.3.max(1) as f64));
        let scale = geometry.backing;
        let contents = CFRetained::as_ptr(image).as_ptr() as *mut AnyObject;
        unsafe {
            // 若创建时内容视图还没有根 layer（正常情况下不会），补挂一次。
            let superlayer: Option<Retained<AnyObject>> = msg_send![&*win.content_layer, superlayer];
            if superlayer.is_none() {
                if let Some(view) = win.window.contentView() {
                    let root: Option<Retained<AnyObject>> = msg_send![&*view, layer];
                    if let Some(root) = root {
                        let _: () = msg_send![&*root, addSublayer: &*win.content_layer];
                    }
                }
            }
            let _: () = msg_send![&*win.content_layer, setFrame: bounds];
            let _: () = msg_send![&*win.content_layer, setContents: contents];
            let _: () = msg_send![&*win.content_layer, setContentsScale: scale];
        }
        if !win.shown {
            // orderFrontRegardless：不激活应用、不抢焦点，直接显示。
            win.window.orderFrontRegardless();
            win.shown = true;
        }
        flush_core_animation();
    }

    /// 绘制一个字幕卡片（Talk / Npc / Police）。`alpha` 是整窗淡入淡出系数。
    pub fn render_caption(
        &mut self,
        region: RegionKey,
        content: &CaptionContent,
        cfg: &Config,
        alpha: f32,
    ) -> Result<()> {
        if !(alpha > 0.0) {
            self.hide_region(region);
            return Ok(());
        }
        let index = region.index();
        let rc = cfg.region(region).clone();
        let rect = self.layout_rect(&rc);
        let (w, h) = (rect.2.max(1) as f32, rect.3.max(1) as f32);
        let backing = self.geometry.backing;
        let canvas = Canvas::new(w, h, backing, alpha)
            .ok_or_else(|| crate::anyhow!("macOS 叠加层: 无法创建 {w}x{h} 位图画布"))?;
        scene::draw_caption(&canvas, &self.fonts, content, &rc)
            .ok_or_else(|| crate::anyhow!("macOS 叠加层: CoreText 无法排版字幕"))?;
        let image = canvas
            .make_image()
            .ok_or_else(|| crate::anyhow!("macOS 叠加层: 无法从画布生成 CGImage"))?;
        self.present(index, rect, &image);
        Ok(())
    }

    /// 绘制音乐卡片（标签、标题、歌词滚动列 / 占位文案）。
    pub fn render_music(
        &mut self,
        music: &MusicState,
        frame: &LyricFrame<'_>,
        cfg: &Config,
        alpha: f32,
    ) -> Result<()> {
        if !(alpha > 0.0) {
            self.hide_region(RegionKey::Music);
            return Ok(());
        }
        let index = RegionKey::Music.index();
        let rc = cfg.region(RegionKey::Music).clone();
        let rect = self.layout_rect(&rc);
        let (w, h) = (rect.2.max(1) as f32, rect.3.max(1) as f32);
        let backing = self.geometry.backing;
        let canvas = Canvas::new(w, h, backing, alpha)
            .ok_or_else(|| crate::anyhow!("macOS 叠加层: 无法创建 {w}x{h} 位图画布"))?;
        scene::draw_music(&canvas, &self.fonts, music, frame, cfg.mode, &rc)
            .ok_or_else(|| crate::anyhow!("macOS 叠加层: CoreText 无法排版歌词"))?;
        let image = canvas
            .make_image()
            .ok_or_else(|| crate::anyhow!("macOS 叠加层: 无法从画布生成 CGImage"))?;
        self.present(index, rect, &image);
        Ok(())
    }
}
