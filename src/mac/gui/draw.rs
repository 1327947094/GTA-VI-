//! 立即模式 2D 绘制（CoreGraphics 位图 + CoreText），对应 Windows `src/gui/draw.rs`。
//!
//! # 坐标约定（与 Windows 完全一致）
//!
//! * 所有函数接收 **物理像素** 坐标，原点在 **左上角**，y 向下。
//!   调用方先做 `逻辑值 * scale`（Windows 里的 `s`/`scale`），再把结果传进来。
//! * 字号 [`Font::size`] 也是物理像素（Windows 的 `10.5 * s` 写法原样保留）。
//! * [`Target`] 内部的 `CGContext` 是 CoreGraphics 原生的 **y 向上** 坐标系；
//!   每个绘制函数内部自己做 `y_cg = height_px - y` 的换算（见 [`Target::cg_rect`]、
//!   [`Target::cg_y`]）。调用方 **不要** 自己翻转 CTM，也不要直接把左上原点坐标传给
//!   `target.cg_context()`。
//! * 文本：CTM 不翻转，文本矩阵保持 identity，基线位置用 `cg_y(baseline)`；因此字形
//!   在位图中是正立的（详见 `draw_text` / `draw_text_wrap`）。
//!
//! # 与 Windows 的签名差异
//!
//! * 删除了 `dwrite: &IDWriteFactory` 与 `d2d: &ID2D1Factory`、`stroke: &ID2D1StrokeStyle`
//!   参数（Windows 里这些只是每帧不变的渲染对象）。`rt` 参数类型是 `&Target`。
//! * `line` / `polyline` / `round_cap_line` / `stroke_circle` 固定使用 **圆头圆角**（Windows
//!   所有调用点都传的是圆头 stroke style）；`stroke_rr` 固定 butt cap（Windows 传 None）。
//! * `fill_triangle` 不再需要 `d2d` 工厂参数。
//! * 对齐常量是 [`Align`] 枚举（`ALIGN_LEFT` / `ALIGN_CENTER` / `ALIGN_RIGHT`）。
//! * `Font::weight` 是 `u16`（400/500/600/700，见 [`reg`] / [`semi`] / [`bold`] / [`weight`]）。

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::c_void;
use std::mem::size_of;
use std::ptr;
use std::ptr::NonNull;

use objc2_core_foundation::{
    CFAttributedString, CFMutableDictionary, CFRetained, CFString, CFType,
    CGAffineTransform, CGPoint, CGRect, CGSize,
};
use objc2_core_graphics::{
    CGBitmapContextCreate, CGBitmapContextCreateImage, CGColor, CGColorSpace,
    CGContext, CGGradient, CGGradientDrawingOptions,
    CGImage, CGImageAlphaInfo, CGInterpolationQuality, CGLineCap, CGLineJoin, CGPath,
};
use objc2_core_text::{
    CTFont, CTFontUIFontType, CTFramesetter, CTLine, CTLineBreakMode, CTParagraphStyle,
    CTParagraphStyleSetting, CTParagraphStyleSpecifier, CTTextAlignment, kCTFontAttributeName,
    kCTForegroundColorAttributeName, kCTParagraphStyleAttributeName,
};

use super::theme::Color;

/// 单位矩阵（`objc2-core-foundation` 只提供了 `Default`（全零）与字段，没有 `IDENTITY` 常量）。
const CG_IDENTITY: CGAffineTransform = CGAffineTransform { a: 1.0, b: 0.0, c: 0.0, d: 1.0, tx: 0.0, ty: 0.0 };

// ---------------------------------------------------------------------------
// 对齐与字体
// ---------------------------------------------------------------------------

/// 水平对齐（对应 Windows 的 `DWRITE_TEXT_ALIGNMENT`）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Align {
    Left,
    Center,
    Right,
}

pub const ALIGN_LEFT: Align = Align::Left;
pub const ALIGN_CENTER: Align = Align::Center;
pub const ALIGN_RIGHT: Align = Align::Right;

/// 常规字重（400）。
pub const WEIGHT_REGULAR: u16 = 400;
/// 中等字重（500，PingFang SC Medium）。
pub const WEIGHT_MEDIUM: u16 = 500;
/// 半粗字重（600，PingFang SC Semibold）。
pub const WEIGHT_SEMIBOLD: u16 = 600;
/// 粗体字重（700；PingFang SC 没有独立 Bold 字面，使用 Semibold）。
pub const WEIGHT_BOLD: u16 = 700;

/// 一次字体请求：`size` 为 **物理像素**，`weight` 为 400/500/600/700。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Font {
    pub size: f32,
    pub weight: u16,
}

pub const fn reg(size: f32) -> Font {
    Font { size, weight: WEIGHT_REGULAR }
}
pub const fn bold(size: f32) -> Font {
    Font { size, weight: WEIGHT_BOLD }
}
/// 600 字重（PingFang SC Semibold）。
pub const fn semi(size: f32) -> Font {
    Font { size, weight: WEIGHT_SEMIBOLD }
}
/// 任意字重：`draw::weight(size, 500)`。
pub const fn weight(size: f32, weight: u16) -> Font {
    Font { size, weight }
}

// ---------------------------------------------------------------------------
// Target
// ---------------------------------------------------------------------------

/// CPU 位图渲染目标（RGBA8 预乘，sRGB / DeviceRGB）。
///
/// 创建后通过 [`crate::gui::mac_window::MacWindow::present`] 把 `snapshot()` 得到的
/// `CGImage` 贴到窗口上。`Target` 本身只持有 CG 对象，不实现 `Send`/`Sync`；
/// 在 GUI 线程里用 `Rc<RefCell<…>>` 或 thread-local 保存即可。
pub struct Target {
    width_px: u32,
    height_px: u32,
    scale: f32,
    ctx: CFRetained<CGContext>,
    space: CFRetained<CGColorSpace>,
}

impl Target {
    /// 创建 `logical_w × logical_h`（逻辑 px）× `scale` 的位图。
    /// 物理尺寸 = `round(logical * scale)`，最小 1×1。
    pub fn new(logical_w: u32, logical_h: u32, scale: f32) -> Target {
        let scale = sanitize_scale(scale);
        let w = logical_to_px(logical_w, scale);
        let h = logical_to_px(logical_h, scale);
        Self::from_pixels(w, h, scale)
    }

    /// 按物理像素直接创建（调试/特殊用途）。
    pub fn from_pixels(width_px: u32, height_px: u32, scale: f32) -> Target {
        let width_px = width_px.max(1);
        let height_px = height_px.max(1);
        let scale = sanitize_scale(scale);
        let space = CGColorSpace::new_device_rgb().expect("CGColorSpaceCreateDeviceRGB 返回空");
        let ctx = unsafe {
            CGBitmapContextCreate(
                ptr::null_mut(),
                width_px as usize,
                height_px as usize,
                8,
                0,
                Some(&space),
                CGImageAlphaInfo::PremultipliedLast.0,
            )
        }
        .expect("创建 CGBitmapContext 失败（内存不足？）");
        // 原生 CoreGraphics 坐标（y 向上，原点左下）；绘制函数内部按 height_px 换算。
        Target { width_px, height_px, scale, ctx, space }
    }

    /// 重建为新的逻辑尺寸/缩放（例如窗口 resize 或换屏）。失败时返回 false 并保留旧位图。
    pub fn resize(&mut self, logical_w: u32, logical_h: u32, scale: f32) -> bool {
        let scale = sanitize_scale(scale);
        let w = logical_to_px(logical_w, scale);
        let h = logical_to_px(logical_h, scale);
        if w == self.width_px && h == self.height_px && (scale - self.scale).abs() < 1e-6 {
            self.scale = scale;
            return true;
        }
        let Some(space) = CGColorSpace::new_device_rgb() else { return false };
        let created = unsafe {
            CGBitmapContextCreate(
                ptr::null_mut(),
                w as usize,
                h as usize,
                8,
                0,
                Some(&space),
                CGImageAlphaInfo::PremultipliedLast.0,
            )
        };
        match created {
            Some(ctx) => {
                self.ctx = ctx;
                self.space = space;
                self.width_px = w;
                self.height_px = h;
                self.scale = scale;
                true
            }
            None => false,
        }
    }

    /// 按物理像素直接重建位图（[`crate::gui::mac_window::MacWindow::resize_target`] 用它）。
    /// 失败时返回 false 并保留旧位图。
    pub fn resize_pixels(&mut self, width_px: u32, height_px: u32, scale: f32) -> bool {
        let scale = sanitize_scale(scale);
        let w = width_px.max(1);
        let h = height_px.max(1);
        if w == self.width_px && h == self.height_px && (scale - self.scale).abs() < 1e-6 {
            self.scale = scale;
            return true;
        }
        let Some(space) = CGColorSpace::new_device_rgb() else { return false };
        let created = unsafe {
            CGBitmapContextCreate(
                ptr::null_mut(),
                w as usize,
                h as usize,
                8,
                0,
                Some(&space),
                CGImageAlphaInfo::PremultipliedLast.0,
            )
        };
        match created {
            Some(ctx) => {
                self.ctx = ctx;
                self.space = space;
                self.width_px = w;
                self.height_px = h;
                self.scale = scale;
                true
            }
            None => false,
        }
    }

    /// 物理像素宽（位图宽）。
    pub fn width_px(&self) -> u32 {
        self.width_px
    }
    /// 物理像素高（位图高）。
    pub fn height_px(&self) -> u32 {
        self.height_px
    }
    /// 物理像素 / 逻辑像素 的倍率（macOS 上通常等于窗口 `backingScaleFactor`）。
    pub fn scale(&self) -> f32 {
        self.scale
    }
    /// 逻辑尺寸（点/逻辑 px）：`width_px / scale`、`height_px / scale`。
    pub fn logical_size(&self) -> (f32, f32) {
        (self.width_px as f32 / self.scale, self.height_px as f32 / self.scale)
    }

    /// 底层 CGContext（原生 **y 向上**、原点左下！左上原点坐标请自行换算：
    /// `cg_y = height_px - y`）。一般不需要直接使用。
    pub fn cg_context(&self) -> &CGContext {
        &self.ctx
    }

    /// 同 [`Target::cg_context`] 的短别名（内部绘制函数使用）。
    #[inline]
    pub fn ctx(&self) -> &CGContext {
        &self.ctx
    }

    /// 当前位图的快照（CGBitmapContextCreateImage 是写时复制，开销很小）。
    /// 交给 `MacWindow::present_image` / `set_image` 显示，或存为 `NSImage` 的来源。
    pub fn snapshot(&self) -> Option<CFRetained<CGImage>> {
        CGBitmapContextCreateImage(Some(&self.ctx))
    }

    /// 左上原点物理坐标 → CoreGraphics 的 `CGRect`（y 向上）。
    #[inline]
    pub fn cg_rect(&self, x: f32, y: f32, w: f32, h: f32) -> CGRect {
        CGRect::new(
            CGPoint::new(x as f64, self.height_px as f64 - y as f64 - h as f64),
            CGSize::new(w as f64, h as f64),
        )
    }

    /// 左上原点 y → CoreGraphics 的 y。
    #[inline]
    pub fn cg_y(&self, y: f32) -> f64 {
        self.height_px as f64 - y as f64
    }
}

fn sanitize_scale(scale: f32) -> f32 {
    if scale.is_finite() && scale > 0.0 { scale.clamp(0.1, 8.0) } else { 1.0 }
}

fn logical_to_px(logical: u32, scale: f32) -> u32 {
    ((logical.max(1) as f32) * scale).round().max(1.0) as u32
}

// ---------------------------------------------------------------------------
// 内部小工具
// ---------------------------------------------------------------------------

#[inline]
fn set_fill(ctx: &CGContext, color: Color) {
    CGContext::set_rgb_fill_color(Some(ctx), color.r as f64, color.g as f64, color.b as f64, color.a as f64);
}

#[inline]
fn set_stroke(ctx: &CGContext, color: Color) {
    CGContext::set_rgb_stroke_color(Some(ctx), color.r as f64, color.g as f64, color.b as f64, color.a as f64);
}

/// 取线程本地缓存里的 CTFont（按 size bits + weight 缓存；缓存只在 GUI 主线程用）。
fn ct_font(font: Font) -> CFRetained<CTFont> {
    thread_local! {
        static FONT_CACHE: RefCell<HashMap<(u32, u16), CFRetained<CTFont>>> = RefCell::new(HashMap::new());
    }
    let size = if font.size.is_finite() && font.size > 0.0 { font.size } else { 12.0 };
    let key = (size.to_bits(), font.weight);
    if let Some(hit) = FONT_CACHE.with(|c| c.borrow().get(&key).cloned()) {
        return hit;
    }
    let built = build_ct_font(size as f64, font.weight);
    FONT_CACHE.with(|c| c.borrow_mut().insert(key, built.clone()));
    built
}

fn ps_name(font: &CTFont) -> String {
    unsafe { font.post_script_name() }.to_string()
}

/// 按字重挑选 PingFang SC 字面；不可用时回退到系统 UI 字体 / Helvetica。
fn build_ct_font(size_px: f64, weight: u16) -> CFRetained<CTFont> {
    // macOS 自带 PingFang SC 的 PostScript 名：Regular(400) / Medium(500) / Semibold(600)。
    // （没有独立 Bold 字面；700 及以上用 Semibold，与 Windows 上 YaHei UI 600→Bold 的回退同理。）
    let face = if weight >= 550 {
        "PingFangSC-Semibold"
    } else if weight >= 450 {
        "PingFangSC-Medium"
    } else {
        "PingFangSC-Regular"
    };
    for candidate in [Some(face), Some("PingFang SC"), Some("PingFang TC"), Some("Heiti SC"), Some("Helvetica")] {
        let Some(name) = candidate else { continue };
        let name_cf = CFString::from_static_str(name);
        let font = unsafe { CTFont::with_name(&name_cf, size_px, ptr::null()) };
        let ps = ps_name(&font);
        let usable = !ps.is_empty() && !ps.contains("LastResort") && !ps.contains("lastResort");
        if usable {
            if name.starts_with("PingFang") || name.starts_with("Heiti") || ps.contains("PingFang") || ps.contains("STHeiti") || ps.contains("Heiti") {
                return font;
            }
            // Helvetica 只在前面都失败时作为最后手段。
            if name == "Helvetica" {
                return font;
            }
        }
    }
    // 系统 UI 字体兜底。
    let ui_type = if weight >= 600 { CTFontUIFontType::EmphasizedSystem } else { CTFontUIFontType::System };
    if let Some(font) = unsafe { CTFont::new_ui_font_for_language(ui_type, size_px, None) } {
        return font;
    }
    let helv = CFString::from_static_str("Helvetica");
    unsafe { CTFont::with_name(&helv, size_px, ptr::null()) }
}

/// 构造带字体/颜色（/可选段落样式）属性的 CFAttributedString。
fn attributed(text: &str, font: Font, color: Color, paragraph: Option<&CTParagraphStyle>) -> Option<CFRetained<CFAttributedString>> {
    let ct = ct_font(font);
    let cf_text = CFString::from_str(text);
    let attrs: CFRetained<CFMutableDictionary<CFString, CFType>> =
        CFMutableDictionary::with_capacity(if paragraph.is_some() { 3 } else { 2 });
    let cg_color = CGColor::new_srgb(color.r as f64, color.g as f64, color.b as f64, color.a as f64);
    // SAFETY: 属性键/值都是 CoreText 的合法全局常量与存活对象；字典会 copy/retain 键值。
    unsafe {
        attrs.set(kCTFontAttributeName, &ct);
        attrs.set(kCTForegroundColorAttributeName, &cg_color);
        if let Some(p) = paragraph {
            attrs.set(kCTParagraphStyleAttributeName, p);
        }
    }
    unsafe { CFAttributedString::new(None, Some(&cf_text), Some(attrs.as_opaque())) }
}

// ---------------------------------------------------------------------------
// 基础图元
// ---------------------------------------------------------------------------

/// 用 `color` 覆盖整张位图（对应 D2D `Clear`：alpha < 1 时先清成透明再填色）。
pub fn clear(rt: &Target, color: Color) {
    let c = rt.ctx();
    let full = rt.cg_rect(0.0, 0.0, rt.width_px as f32, rt.height_px as f32);
    if color.a < 0.999 {
        CGContext::clear_rect(Some(c), full);
    }
    if color.a > 0.0 {
        set_fill(c, color);
        CGContext::fill_rect(Some(c), full);
    }
}

pub fn fill_rect(rt: &Target, x: f32, y: f32, w: f32, h: f32, color: Color) {
    if w <= 0.0 || h <= 0.0 || color.a <= 0.0 {
        return;
    }
    let c = rt.ctx();
    set_fill(c, color);
    CGContext::fill_rect(Some(c), rt.cg_rect(x, y, w, h));
}

pub fn fill_rr(rt: &Target, x: f32, y: f32, w: f32, h: f32, radius: f32, color: Color) {
    if w <= 0.0 || h <= 0.0 || color.a <= 0.0 {
        return;
    }
    let r = radius.max(0.0).min(w * 0.5).min(h * 0.5);
    if r <= 0.01 {
        fill_rect(rt, x, y, w, h, color);
        return;
    }
    let c = rt.ctx();
    let path = unsafe { CGPath::with_rounded_rect(rt.cg_rect(x, y, w, h), r as f64, r as f64, ptr::null()) };
    set_fill(c, color);
    CGContext::begin_path(Some(c));
    CGContext::add_path(Some(c), Some(&path));
    CGContext::fill_path(Some(c));
}

/// 圆角矩形描边：线宽 `width`（物理像素），以给定矩形边界为中心线（同 D2D）。
pub fn stroke_rr(rt: &Target, x: f32, y: f32, w: f32, h: f32, radius: f32, color: Color, width: f32) {
    if w <= 0.0 || h <= 0.0 || width <= 0.0 || color.a <= 0.0 {
        return;
    }
    let r = radius.max(0.0).min(w * 0.5).min(h * 0.5);
    let c = rt.ctx();
    set_stroke(c, color);
    CGContext::save_g_state(Some(c));
    CGContext::set_line_width(Some(c), width as f64);
    CGContext::set_line_cap(Some(c), CGLineCap::Butt);
    CGContext::set_line_join(Some(c), CGLineJoin::Miter);
    CGContext::begin_path(Some(c));
    let rect = rt.cg_rect(x, y, w, h);
    if r > 0.01 {
        let path = unsafe { CGPath::with_rounded_rect(rect, r as f64, r as f64, ptr::null()) };
        CGContext::add_path(Some(c), Some(&path));
    } else {
        CGContext::add_rect(Some(c), rect);
    }
    CGContext::stroke_path(Some(c));
    CGContext::restore_g_state(Some(c));
}

pub fn fill_ellipse(rt: &Target, cx: f32, cy: f32, rx: f32, ry: f32, color: Color) {
    if rx <= 0.0 || ry <= 0.0 || color.a <= 0.0 {
        return;
    }
    let c = rt.ctx();
    set_fill(c, color);
    CGContext::begin_path(Some(c));
    CGContext::add_ellipse_in_rect(Some(c), rt.cg_rect(cx - rx, cy - ry, rx * 2.0, ry * 2.0));
    CGContext::fill_path(Some(c));
}

pub fn fill_circle(rt: &Target, cx: f32, cy: f32, r: f32, color: Color) {
    fill_ellipse(rt, cx, cy, r, r, color);
}

/// 圆形描边（圆头，线宽 `width`）。
pub fn stroke_circle(rt: &Target, cx: f32, cy: f32, r: f32, color: Color, width: f32) {
    if r <= 0.0 || width <= 0.0 || color.a <= 0.0 {
        return;
    }
    let c = rt.ctx();
    set_stroke(c, color);
    CGContext::save_g_state(Some(c));
    CGContext::set_line_width(Some(c), width as f64);
    CGContext::set_line_cap(Some(c), CGLineCap::Round);
    CGContext::set_line_join(Some(c), CGLineJoin::Round);
    CGContext::begin_path(Some(c));
    CGContext::add_ellipse_in_rect(Some(c), rt.cg_rect(cx - r, cy - r, r * 2.0, r * 2.0));
    CGContext::stroke_path(Some(c));
    CGContext::restore_g_state(Some(c));
}

/// 实心三角形（播放图标、警示徽标）。
pub fn fill_triangle(rt: &Target, a: (f32, f32), b: (f32, f32), c: (f32, f32), color: Color) {
    if color.a <= 0.0 {
        return;
    }
    let ctx = rt.ctx();
    set_fill(ctx, color);
    CGContext::begin_path(Some(ctx));
    CGContext::move_to_point(Some(ctx), a.0 as f64, rt.cg_y(a.1));
    CGContext::add_line_to_point(Some(ctx), b.0 as f64, rt.cg_y(b.1));
    CGContext::add_line_to_point(Some(ctx), c.0 as f64, rt.cg_y(c.1));
    CGContext::close_path(Some(ctx));
    CGContext::fill_path(Some(ctx));
}

/// 直线段（圆头圆角，同 Windows 传入的 round stroke style）。
pub fn line(rt: &Target, x1: f32, y1: f32, x2: f32, y2: f32, color: Color, width: f32) {
    if width <= 0.0 || color.a <= 0.0 {
        return;
    }
    let c = rt.ctx();
    set_stroke(c, color);
    CGContext::save_g_state(Some(c));
    CGContext::set_line_width(Some(c), width as f64);
    CGContext::set_line_cap(Some(c), CGLineCap::Round);
    CGContext::set_line_join(Some(c), CGLineJoin::Round);
    CGContext::begin_path(Some(c));
    CGContext::move_to_point(Some(c), x1 as f64, rt.cg_y(y1));
    CGContext::add_line_to_point(Some(c), x2 as f64, rt.cg_y(y2));
    CGContext::stroke_path(Some(c));
    CGContext::restore_g_state(Some(c));
}

/// 相连折线（圆头圆角；转角由 CG 的 round join 处理，视觉上与逐段圆头线段一致）。
pub fn polyline(rt: &Target, pts: &[(f32, f32)], color: Color, width: f32) {
    if pts.len() < 2 || width <= 0.0 || color.a <= 0.0 {
        return;
    }
    let c = rt.ctx();
    set_stroke(c, color);
    CGContext::save_g_state(Some(c));
    CGContext::set_line_width(Some(c), width as f64);
    CGContext::set_line_cap(Some(c), CGLineCap::Round);
    CGContext::set_line_join(Some(c), CGLineJoin::Round);
    CGContext::begin_path(Some(c));
    CGContext::move_to_point(Some(c), pts[0].0 as f64, rt.cg_y(pts[0].1));
    for p in &pts[1..] {
        CGContext::add_line_to_point(Some(c), p.0 as f64, rt.cg_y(p.1));
    }
    CGContext::stroke_path(Some(c));
    CGContext::restore_g_state(Some(c));
}

/// 生成椭圆弧上的采样点（角度为度数、y 向下，与 Windows 完全一致；纯数学，不依赖 Target）。
pub fn arc_points(cx: f32, cy: f32, rx: f32, ry: f32, start_deg: f32, sweep_deg: f32, segments: usize) -> Vec<(f32, f32)> {
    let n = segments.max(2);
    let mut pts = Vec::with_capacity(n + 1);
    let start = start_deg.to_radians();
    let sweep = sweep_deg.to_radians();
    for i in 0..=n {
        let t = start + sweep * (i as f32 / n as f32);
        pts.push((cx + rx * t.cos(), cy + ry * t.sin()));
    }
    pts
}

/// 圆帽直线（等价于 [`line`]）。
pub fn round_cap_line(rt: &Target, x1: f32, y1: f32, x2: f32, y2: f32, color: Color, width: f32) {
    line(rt, x1, y1, x2, y2, color, width);
}

// ---------------------------------------------------------------------------
// 渐变
// ---------------------------------------------------------------------------

#[inline]
fn gradient_options() -> CGGradientDrawingOptions {
    CGGradientDrawingOptions::DrawsBeforeStartLocation | CGGradientDrawingOptions::DrawsAfterEndLocation
}

/// 以给定颜色停靠点创建 CGGradient（直通 RGBA 分量）。
fn make_gradient(space: &CGColorSpace, stops: &[(f32, Color)]) -> Option<CFRetained<CGGradient>> {
    if stops.is_empty() {
        return None;
    }
    let mut comps: Vec<f64> = Vec::with_capacity(stops.len() * 4);
    let mut locs: Vec<f64> = Vec::with_capacity(stops.len());
    for (pos, c) in stops {
        comps.extend_from_slice(&[c.r as f64, c.g as f64, c.b as f64, c.a as f64]);
        locs.push((*pos as f64).clamp(0.0, 1.0));
    }
    unsafe { CGGradient::with_color_components(Some(space), comps.as_ptr(), locs.as_ptr(), stops.len()) }
}

/// 用任意方向线性渐变填充矩形（同 D2D：坐标系单位为物理像素、y 向下，超出部分 clamp）。
pub fn fill_linear_rect(rt: &Target, x: f32, y: f32, w: f32, h: f32, start: (f32, f32), end: (f32, f32), stops: &[(f32, Color)]) {
    if w <= 0.0 || h <= 0.0 || stops.is_empty() {
        return;
    }
    if stops.len() == 1 {
        fill_rect(rt, x, y, w, h, stops[0].1);
        return;
    }
    let Some(grad) = make_gradient(&rt.space, stops) else { return };
    let c = rt.ctx();
    CGContext::save_g_state(Some(c));
    CGContext::clip_to_rect(Some(c), rt.cg_rect(x, y, w, h));
    CGContext::draw_linear_gradient(
        Some(c),
        Some(&grad),
        CGPoint::new(start.0 as f64, rt.cg_y(start.1)),
        CGPoint::new(end.0 as f64, rt.cg_y(end.1)),
        gradient_options(),
    );
    CGContext::restore_g_state(Some(c));
}

/// 圆角矩形内的 上→下 两色线性渐变（对应 Windows `fill_linear_rr`）。
pub fn fill_linear_rr(rt: &Target, x: f32, y: f32, w: f32, h: f32, radius: f32, top: Color, bottom: Color) {
    if w <= 0.0 || h <= 0.0 {
        return;
    }
    let r = radius.max(0.0).min(w * 0.5).min(h * 0.5);
    let stops = [(0.0f32, top), (1.0f32, bottom)];
    let Some(grad) = make_gradient(&rt.space, &stops) else { return };
    let c = rt.ctx();
    let rect = rt.cg_rect(x, y, w, h);
    CGContext::save_g_state(Some(c));
    CGContext::begin_path(Some(c));
    if r > 0.01 {
        let path = unsafe { CGPath::with_rounded_rect(rect, r as f64, r as f64, ptr::null()) };
        CGContext::add_path(Some(c), Some(&path));
    } else {
        CGContext::add_rect(Some(c), rect);
    }
    CGContext::clip(Some(c));
    CGContext::draw_linear_gradient(
        Some(c),
        Some(&grad),
        CGPoint::new((x + w * 0.5) as f64, rt.cg_y(y)),
        CGPoint::new((x + w * 0.5) as f64, rt.cg_y(y + h)),
        gradient_options(),
    );
    CGContext::restore_g_state(Some(c));
}

/// 椭圆径向光晕（`center` 在中心，`edge` 在椭圆边缘；用于两处环境光）。
pub fn radial_glow(rt: &Target, cx: f32, cy: f32, rx: f32, ry: f32, center: Color, edge: Color) {
    if rx <= 0.0 || ry <= 0.0 {
        return;
    }
    let stops = [(0.0f32, center), (1.0f32, edge)];
    let Some(grad) = make_gradient(&rt.space, &stops) else { return };
    let c = rt.ctx();
    CGContext::save_g_state(Some(c));
    // 裁剪到椭圆，再把坐标系平移/缩放成半径 rx 的圆，画径向渐变。
    CGContext::begin_path(Some(c));
    CGContext::add_ellipse_in_rect(Some(c), rt.cg_rect(cx - rx, cy - ry, rx * 2.0, ry * 2.0));
    CGContext::clip(Some(c));
    CGContext::translate_ctm(Some(c), cx as f64, rt.cg_y(cy));
    CGContext::scale_ctm(Some(c), 1.0, (ry / rx) as f64);
    CGContext::draw_radial_gradient(
        Some(c),
        Some(&grad),
        CGPoint::ZERO,
        0.0,
        CGPoint::ZERO,
        rx as f64,
        gradient_options(),
    );
    CGContext::restore_g_state(Some(c));
}

// ---------------------------------------------------------------------------
// 图片
// ---------------------------------------------------------------------------

/// 把 `CGImage` 画到 `x,y,w,h`（物理像素、左上原点），等比拉伸到整个矩形。
/// 图标加载见 [`crate::gui::icon`]（`icon::app_image_px(..)` / `icon::cg_image(..)`）。
pub fn draw_image(rt: &Target, image: &CGImage, x: f32, y: f32, w: f32, h: f32) {
    draw_image_region(rt, image, x, y, w, h, 0.0, 0.0, CGImage::width(Some(image)) as f32, CGImage::height(Some(image)) as f32);
}

/// 只画 `CGImage` 的一块源区域（源像素坐标、原点左上）到目标矩形。
#[allow(clippy::too_many_arguments)]
pub fn draw_image_region(rt: &Target, image: &CGImage, x: f32, y: f32, w: f32, h: f32, sx: f32, sy: f32, sw: f32, sh: f32) {
    if w <= 0.0 || h <= 0.0 || sw <= 0.0 || sh <= 0.0 {
        return;
    }
    let full_w = CGImage::width(Some(image)) as f64;
    let full_h = CGImage::height(Some(image)) as f64;
    let (sx, sy, sw, sh) = (sx as f64, sy as f64, (sw as f64).min(full_w), (sh as f64).min(full_h));
    if sx < 0.0 || sy < 0.0 || sx + sw > full_w || sy + sh > full_h {
        // 越界时直接画整张图，避免创建非法子图。
        draw_image(rt, image, x, y, w, h);
        return;
    }
    let c = rt.ctx();
    CGContext::save_g_state(Some(c));
    CGContext::set_interpolation_quality(Some(c), CGInterpolationQuality::High);
    if let Some(sub) = CGImage::with_image_in_rect(Some(image), CGRect::new(CGPoint::new(sx, sy), CGSize::new(sw, sh))) {
        CGContext::draw_image(Some(c), rt.cg_rect(x, y, w, h), Some(&sub));
    }
    CGContext::restore_g_state(Some(c));
}

// ---------------------------------------------------------------------------
// 文本
// ---------------------------------------------------------------------------

/// 单行文本（不换行，超出 `x,y,w,h` 的部分被裁剪；`vcenter` 时在盒内垂直居中）。
///
/// 对应 Windows `draw::draw_text(rt, dwrite, text, x, y, w, h, font, color, align, vcenter)`：
/// 去掉 `dwrite` 参数即可。
#[allow(clippy::too_many_arguments)]
pub fn draw_text(rt: &Target, text: &str, x: f32, y: f32, w: f32, h: f32, font: Font, color: Color, align: Align, vcenter: bool) {
    if text.is_empty() || w <= 0.0 || h <= 0.0 || color.a <= 0.0 || !font.size.is_finite() || font.size <= 0.0 {
        return;
    }
    let Some(attr) = attributed(text, font, color, None) else { return };
    let line = unsafe { CTLine::with_attributed_string(&attr) };
    let mut asc: f64 = 0.0;
    let mut desc: f64 = 0.0;
    let mut lead: f64 = 0.0;
    let line_w = unsafe { line.typographic_bounds(&mut asc, &mut desc, &mut lead) } as f32;
    let (asc, desc, lead) = (asc as f32, desc as f32, lead as f32);
    let origin_x = match align {
        Align::Left => x,
        Align::Center => x + (w - line_w) * 0.5,
        Align::Right => x + w - line_w,
    };
    // DirectWrite 的 PARAGRAPH_ALIGNMENT_CENTER 把行盒（ascent+descent+leading）在盒内居中；
    // NEAR 时行盒顶边贴着 y。baseline 再用 CG 的 y-up 坐标表示。
    let line_h = asc + desc + lead.max(0.0);
    let baseline_top = if vcenter { y + (h - line_h) * 0.5 + asc } else { y + asc };
    let c = rt.ctx();
    unsafe {
        CGContext::save_g_state(Some(c));
        CGContext::clip_to_rect(Some(c), rt.cg_rect(x, y, w, h));
        // CoreGraphics 原生 y-up 坐标系：identity 文本矩阵下，字形在基线上方向上生长。
        CGContext::set_text_matrix(Some(c), CG_IDENTITY);
        CGContext::set_text_position(Some(c), origin_x as f64, rt.cg_y(baseline_top));
        line.draw(c);
        CGContext::restore_g_state(Some(c));
    }
}

/// 自动换行的多行文本块（对应 Windows `draw_text_wrap`）。
///
/// 使用 CoreText 的 `CTFramesetter` + 段落样式：`ByWordWrapping`（中英文按 Unicode
/// 断行规则；超长 "单词" 自动按字符断开），`\n` 分段；对齐方式由 `align` 决定；
/// 超出 `h` 的行被裁剪；`vcenter` 时整块文本在盒内垂直居中。
#[allow(clippy::too_many_arguments, deprecated)]
pub fn draw_text_wrap(rt: &Target, text: &str, x: f32, y: f32, w: f32, h: f32, font: Font, color: Color, align: Align, vcenter: bool) {
    if text.is_empty() || w <= 0.0 || h <= 0.0 || color.a <= 0.0 || !font.size.is_finite() || font.size <= 0.0 {
        return;
    }
    let align_val: CTTextAlignment = match align {
        Align::Left => CTTextAlignment::Left,
        Align::Center => CTTextAlignment::Center,
        Align::Right => CTTextAlignment::Right,
    };
    let break_val: CTLineBreakMode = CTLineBreakMode::ByWordWrapping;
    let settings = [
        CTParagraphStyleSetting {
            spec: CTParagraphStyleSpecifier::Alignment,
            valueSize: size_of::<CTTextAlignment>(),
            value: NonNull::from(&align_val).cast::<c_void>(),
        },
        CTParagraphStyleSetting {
            spec: CTParagraphStyleSpecifier::LineBreakMode,
            valueSize: size_of::<CTLineBreakMode>(),
            value: NonNull::from(&break_val).cast::<c_void>(),
        },
    ];
    let para = unsafe { CTParagraphStyle::new(settings.as_ptr(), settings.len()) };
    let Some(attr) = attributed(text, font, color, Some(&para)) else { return };
    let framesetter = unsafe { CTFramesetter::with_attributed_string(&attr) };
    let total = objc2_core_foundation::CFRange { location: 0, length: 0 };
    let suggest = unsafe {
        framesetter.suggest_frame_size_with_constraints(total, None, CGSize::new(w as f64, h as f64), ptr::null_mut())
    };
    let text_h = suggest.height as f32;
    let top = if vcenter && text_h.is_finite() && text_h < h { y + (h - text_h) * 0.5 } else { y };
    let draw_h = (y + h - top).max(0.0);
    if draw_h <= 0.0 {
        return;
    }
    let path = unsafe { CGPath::with_rect(rt.cg_rect(x, top, w, draw_h), ptr::null()) };
    let frame = unsafe { framesetter.frame(total, &path, None) };
    let c = rt.ctx();
    unsafe {
        CGContext::save_g_state(Some(c));
        CGContext::set_text_matrix(Some(c), CG_IDENTITY);
        frame.draw(c);
        CGContext::restore_g_state(Some(c));
    }
}

/// 测量单行字符串的宽度（物理像素，含行尾空白；与 `draw_text` 同一字体/字号口径）。
pub fn measure(text: &str, font: Font) -> f32 {
    if text.is_empty() || !font.size.is_finite() || font.size <= 0.0 {
        return 0.0;
    }
    let Some(attr) = attributed(text, font, super::theme::BLACK, None) else { return 0.0 };
    let line = unsafe { CTLine::with_attributed_string(&attr) };
    let width = unsafe { line.typographic_bounds(ptr::null_mut(), ptr::null_mut(), ptr::null_mut()) };
    width as f32
}

/// 单行截断：放不下时逐字符截断并加 `…`（与 Windows `draw::truncate` 相同算法）。
pub fn truncate(text: &str, font: Font, max_w: f32) -> String {
    if max_w <= 0.0 {
        return String::new();
    }
    if measure(text, font) <= max_w {
        return text.to_string();
    }
    let ell = "…";
    let ell_w = measure(ell, font);
    if ell_w > max_w {
        return String::new();
    }
    let mut acc = String::new();
    for ch in text.chars() {
        let mut next = acc.clone();
        next.push(ch);
        if measure(&next, font) + ell_w > max_w {
            break;
        }
        acc = next;
    }
    acc.push('…');
    acc
}

/// Format a counter with thousands separators: 1284 → "1,284".
pub fn thousands(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    let len = s.len();
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (len - i) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{thousands, arc_points};

    #[test]
    fn thousands_separator() {
        assert_eq!(thousands(0), "0");
        assert_eq!(thousands(7), "7");
        assert_eq!(thousands(1284), "1,284");
        assert_eq!(thousands(1234567), "1,234,567");
    }

    #[test]
    fn arc_points_cover_sweep() {
        let pts = arc_points(0.0, 0.0, 1.0, 1.0, 0.0, 90.0, 2);
        assert_eq!(pts.len(), 3);
        assert!((pts[0].0 - 1.0).abs() < 1e-5);
        assert!(pts[2].0.abs() < 1e-5 && (pts[2].1 - 1.0).abs() < 1e-5);
    }
}
