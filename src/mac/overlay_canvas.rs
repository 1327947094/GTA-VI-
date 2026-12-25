//! CoreGraphics 离屏位图画布 + CoreText 文本行布局。
//!
//! 画布使用 sRGB、RGBA8 预乘（`PremultipliedLast | ByteOrder32Big`）位图，
//! 创建后把 CTM 翻转为「左上角原点、y 向下」，并以逻辑点作为用户坐标。
//! 叠加层窗口尺寸本来就是逻辑点（pt），`backing` 只决定位图像素密度，
//! 因此上层绘制代码可以完全沿用 Windows 版顶左坐标布局，`dpi_scale = 1.0`。
//!
//! 文本排版对应 Windows 的 `build_layout`（DirectWrite `IDWriteTextLayout`）：
//! 同一字体族/字号/字重、行高 `size * 1.34`、基线 `size * 1.04`、按列宽自动换行、
//! 超高时最后一行以省略号截断。返回的 `height` 与 DirectWrite 的
//! `metrics.height` 口径一致：行数 × 行高。

use std::ffi::c_void;
use std::ptr;

use objc2_core_foundation::{
    kCFTypeDictionaryKeyCallBacks, kCFTypeDictionaryValueCallBacks, CFAttributedString, CFDictionary,
    CFRetained, CFRange, CFString, CGAffineTransform, CGFloat, CGPoint, CGRect, CGSize,
};
use objc2_core_graphics::{
    CGBitmapContextCreate, CGBitmapContextCreateImage, CGColorSpace, CGContext, CGImage, CGImageAlphaInfo,
    CGImageByteOrderInfo, CGPath, kCGColorSpaceSRGB,
};
use objc2_core_text::{kCTFontAttributeName, CTFont, CTLine, CTLineTruncationType, CTTypesetter};

use super::overlay_layout::Rgba;
use crate::font::{FontBook, Weight};

fn rect(x: f32, y: f32, w: f32, h: f32) -> CGRect {
    CGRect::new(CGPoint::new(x as CGFloat, y as CGFloat), CGSize::new(w as CGFloat, h as CGFloat))
}

/// 一张离屏位图。所有方法都必须在创建它的线程（主线程）调用。
pub struct Canvas {
    ctx: CFRetained<CGContext>,
    width: f32,
    height: f32,
    /// 整扇窗口的淡入淡出系数（对应 Windows `UpdateLayeredWindow` 的
    /// `SourceConstantAlpha`）：所有颜色在写入画布时都乘以它。
    alpha: f32,
}

impl Canvas {
    /// 创建 `width × height`（逻辑点）的画布；`backing` 是 Retina 像素倍率。
    pub fn new(width: f32, height: f32, backing: f32, alpha: f32) -> Option<Self> {
        let width = if width.is_finite() { width.max(1.0) } else { 1.0 };
        let height = if height.is_finite() { height.max(1.0) } else { 1.0 };
        let backing: f64 = if backing.is_finite() && backing > 0.0 { backing.clamp(1.0, 4.0) as f64 } else { 2.0 };
        let pixel_w = ((width as f64 * backing).round() as usize).max(1);
        let pixel_h = ((height as f64 * backing).round() as usize).max(1);
        let space = CGColorSpace::with_name(Some(unsafe { kCGColorSpaceSRGB }))?;
        let bitmap_info = CGImageAlphaInfo::PremultipliedLast.0 | CGImageByteOrderInfo::Order32Big.0;
        let ctx = unsafe {
            CGBitmapContextCreate(
                ptr::null_mut(),
                pixel_w,
                pixel_h,
                8,
                pixel_w * 4,
                Some(&space),
                bitmap_info,
            )
        }?;
        // 位图上下文：原点左下、y 向上。平移 + 翻转 y 后，用户坐标原点在
        // 左上角，x 向右、y 向下，并以逻辑点为单位（1 单位 = 1 pt）。
        let sx = pixel_w as CGFloat / width as CGFloat;
        let sy = pixel_h as CGFloat / height as CGFloat;
        CGContext::translate_ctm(Some(&ctx), 0.0, pixel_h as CGFloat);
        CGContext::scale_ctm(Some(&ctx), sx, -sy);
        CGContext::set_should_antialias(Some(&ctx), true);
        CGContext::set_allows_antialiasing(Some(&ctx), true);
        CGContext::set_should_subpixel_position_fonts(Some(&ctx), true);
        Some(Self { ctx, width, height, alpha: alpha.clamp(0.0, 1.0) })
    }

    pub fn width(&self) -> f32 {
        self.width
    }

    pub fn height(&self) -> f32 {
        self.height
    }

    /// 把当前位图快照成不可变 `CGImage`（拷贝像素数据，画布随后可释放）。
    pub fn make_image(&self) -> Option<CFRetained<CGImage>> {
        CGBitmapContextCreateImage(Some(&self.ctx))
    }

    fn effective(&self, c: Rgba) -> (f32, f32, f32, f32) {
        let r = if c.r.is_finite() { c.r.clamp(0.0, 1.0) } else { 0.0 };
        let g = if c.g.is_finite() { c.g.clamp(0.0, 1.0) } else { 0.0 };
        let b = if c.b.is_finite() { c.b.clamp(0.0, 1.0) } else { 0.0 };
        let a = (if c.a.is_finite() { c.a.clamp(0.0, 1.0) } else { 0.0 }) * self.alpha;
        (r, g, b, a)
    }

    // ---- 状态 -------------------------------------------------------------

    pub fn save(&self) {
        CGContext::save_g_state(Some(&self.ctx));
    }

    pub fn restore(&self) {
        CGContext::restore_g_state(Some(&self.ctx));
    }

    pub fn translate(&self, tx: f32, ty: f32) {
        CGContext::translate_ctm(Some(&self.ctx), tx as CGFloat, ty as CGFloat);
    }

    pub fn scale(&self, s: f32) {
        CGContext::scale_ctm(Some(&self.ctx), s as CGFloat, s as CGFloat);
    }

    /// 把后续绘制限制在矩形内（调用方负责 save/restore）。
    pub fn clip_rect(&self, x: f32, y: f32, w: f32, h: f32) {
        CGContext::clip_to_rect(Some(&self.ctx), rect(x, y, w.max(0.0), h.max(0.0)));
    }

    // ---- 形状 -------------------------------------------------------------

    fn rounded_path(x: f32, y: f32, w: f32, h: f32, radius: f32) -> Option<CFRetained<CGPath>> {
        if !(w.is_finite() && h.is_finite() && x.is_finite() && y.is_finite()) || w <= 0.0 || h <= 0.0 {
            return None;
        }
        let radius = if radius.is_finite() { radius.max(0.0).min(w / 2.0).min(h / 2.0) } else { 0.0 };
        Some(unsafe { CGPath::with_rounded_rect(rect(x, y, w, h), radius as CGFloat, radius as CGFloat, ptr::null()) })
    }

    /// 填充圆角矩形（`radius` 会被限制在 [`0`, `min(w, h) / 2`]）。
    pub fn fill_rounded_rect(&self, x: f32, y: f32, w: f32, h: f32, radius: f32, c: Rgba) {
        let (r, g, b, a) = self.effective(c);
        if a <= 0.0 {
            return;
        }
        let Some(path) = Self::rounded_path(x, y, w, h, radius) else { return };
        CGContext::save_g_state(Some(&self.ctx));
        CGContext::set_rgb_fill_color(Some(&self.ctx), r as CGFloat, g as CGFloat, b as CGFloat, a as CGFloat);
        CGContext::begin_path(Some(&self.ctx));
        CGContext::add_path(Some(&self.ctx), Some(&path));
        CGContext::fill_path(Some(&self.ctx));
        CGContext::restore_g_state(Some(&self.ctx));
    }

    /// 描边圆角矩形。
    pub fn stroke_rounded_rect(&self, x: f32, y: f32, w: f32, h: f32, radius: f32, line_width: f32, c: Rgba) {
        let (r, g, b, a) = self.effective(c);
        if a <= 0.0 || !(line_width.is_finite()) || line_width <= 0.0 {
            return;
        }
        let Some(path) = Self::rounded_path(x, y, w, h, radius) else { return };
        CGContext::save_g_state(Some(&self.ctx));
        CGContext::set_line_width(Some(&self.ctx), line_width as CGFloat);
        CGContext::set_rgb_stroke_color(Some(&self.ctx), r as CGFloat, g as CGFloat, b as CGFloat, a as CGFloat);
        CGContext::begin_path(Some(&self.ctx));
        CGContext::add_path(Some(&self.ctx), Some(&path));
        CGContext::stroke_path(Some(&self.ctx));
        CGContext::restore_g_state(Some(&self.ctx));
    }

    // ---- 文本 -------------------------------------------------------------

    /// 绘制一个文本布局块：`(x, y)` 是布局框左上角（顶左坐标），
    /// `rgb` 为文字颜色，`alpha` 为文字自身的不透明度（未乘整窗淡入系数）。
    pub fn draw_layout(&self, layout: &TextLayout, x: f32, y: f32, rgb: (f32, f32, f32), alpha: f32) {
        let alpha = (if alpha.is_finite() { alpha.clamp(0.0, 1.0) } else { 0.0 }) * self.alpha;
        if alpha <= 0.0 || layout.lines.is_empty() {
            return;
        }
        let (r, g, b) = (
            if rgb.0.is_finite() { rgb.0.clamp(0.0, 1.0) } else { 0.0 } as CGFloat,
            if rgb.1.is_finite() { rgb.1.clamp(0.0, 1.0) } else { 0.0 } as CGFloat,
            if rgb.2.is_finite() { rgb.2.clamp(0.0, 1.0) } else { 0.0 } as CGFloat,
        );
        CGContext::save_g_state(Some(&self.ctx));
        CGContext::set_rgb_fill_color(Some(&self.ctx), r, g, b, alpha as CGFloat);
        // 画布 CTM 的 y 已翻转；文字矩阵再翻一次，字形才是正立的。
        CGContext::set_text_matrix(
            Some(&self.ctx),
            CGAffineTransform { a: 1.0, b: 0.0, c: 0.0, d: -1.0, tx: 0.0, ty: 0.0 },
        );
        for (index, line) in layout.lines.iter().enumerate() {
            let baseline_y = (y + index as f32 * layout.line_height + layout.baseline) as CGFloat;
            CGContext::set_text_position(Some(&self.ctx), (x + line.x) as CGFloat, baseline_y);
            unsafe { line.line.draw(&self.ctx) };
        }
        CGContext::restore_g_state(Some(&self.ctx));
    }
}

/// 文本布局中的一行，已按对齐方式算好列内横向偏移。
pub struct TextLine {
    line: CFRetained<CTLine>,
    /// 该行排版宽度（逻辑点）。
    width: f32,
    /// 相对文本列左边的横向偏移（居中排版时 `(列宽 - 行宽) / 2`）。
    x: f32,
}

/// 一个已排好的多行文本块。
pub struct TextLayout {
    lines: Vec<TextLine>,
    /// 最宽一行的宽度（对应 DirectWrite `metrics.width`，标签/标题胶囊用它）。
    width: f32,
    /// 行数 × 行高（对应 `metrics.height`）。
    height: f32,
    line_height: f32,
    baseline: f32,
}

fn cf_dictionary(keys: &[&CFString], values: &[*const c_void]) -> Option<CFRetained<CFDictionary>> {
    let mut key_ptrs: Vec<*const c_void> = keys.iter().map(|k| *k as *const CFString as *const c_void).collect();
    let mut value_ptrs: Vec<*const c_void> = values.to_vec();
    let count = keys.len() as isize;
    unsafe {
        CFDictionary::new(
            None,
            key_ptrs.as_mut_ptr(),
            value_ptrs.as_mut_ptr(),
            count,
            &kCFTypeDictionaryKeyCallBacks,
            &kCFTypeDictionaryValueCallBacks,
        )
    }
}

fn attributed(text: &str, font: &CFRetained<CTFont>) -> Option<CFRetained<CFAttributedString>> {
    let cf_text = CFString::from_str(text);
    let font_ptr = CFRetained::as_ptr(font).as_ptr() as *const c_void;
    let attrs = cf_dictionary(&[unsafe { kCTFontAttributeName }], &[font_ptr])?;
    unsafe { CFAttributedString::new(None, Some(&cf_text), Some(&attrs)) }
}

fn line_width(line: &CTLine) -> f32 {
    let width = unsafe { line.typographic_bounds(ptr::null_mut(), ptr::null_mut(), ptr::null_mut()) };
    if width.is_finite() { width.max(0.0) as f32 } else { 0.0 }
}

impl TextLayout {
    /// 排版一段文本，对应 Windows 版的 `Overlay::build_layout`。
    ///
    /// - `size`：逻辑字号（pt）；`weight`：字重；
    /// - `column_width`：文本列宽，超出的部分自动换行；
    /// - `max_height`：可用高度，行数上限 = `floor(max_height / 行高)`（至少 1 行），
    ///   装不下的剩余文字在末行以 `…` 截断；
    /// - `centered`：true 时每行在文本列内居中，false 时左对齐（前导对齐）。
    ///
    /// 空文本返回 0 行、宽 0、高 0 的布局；不会返回 `None`（除非 CoreText 创建
    /// 属性字符串失败）。
    pub fn build(
        fonts: &FontBook,
        text: &str,
        size: f32,
        weight: Weight,
        column_width: f32,
        max_height: f32,
        centered: bool,
    ) -> Option<Self> {
        let size = if size.is_finite() { size.max(1.0) } else { 12.0 };
        let column_width = if column_width.is_finite() { column_width.max(1.0) } else { 1.0 };
        let line_height = size * 1.34;
        let baseline = size * 1.04;
        let total = text.encode_utf16().count();
        if total == 0 {
            return Some(Self { lines: Vec::new(), width: 0.0, height: 0.0, line_height, baseline });
        }
        let max_height = if max_height.is_finite() { max_height.max(line_height) } else { line_height };
        let max_lines = (((max_height + 0.01) / line_height).floor() as usize).max(1);

        let font = fonts.font(size, weight);
        let attr_text = attributed(text, &font)?;
        let ellipsis_attr = attributed("\u{2026}", &font)?;
        let ellipsis_line = unsafe { CTLine::with_attributed_string(&ellipsis_attr) };
        let typesetter = unsafe { CTTypesetter::with_attributed_string(&attr_text) };

        let total = total as isize;
        let mut lines: Vec<TextLine> = Vec::new();
        let mut start: isize = 0;
        while start < total {
            let remaining = total - start;
            let mut len = unsafe { typesetter.suggest_line_break(start, column_width as f64) };
            if len <= 0 {
                // 单个字形/单词就比列宽还宽（极窄区域）：至少前进一个 UTF-16 单元，
                // 并避免把一个代理对拆开。
                let mut step: isize = 1;
                if remaining > 1 {
                    let is_high = text
                        .encode_utf16()
                        .nth(start as usize)
                        .is_some_and(|unit| (0xD800..0xDC00).contains(&unit));
                    if is_high {
                        step = 2;
                    }
                }
                len = step.min(remaining);
            }
            if len > remaining {
                len = remaining;
            }
            let range = CFRange { location: start, length: len };
            let raw = unsafe { typesetter.line(range) };
            let last_allowed = lines.len() + 1 >= max_lines;
            let has_more = start + len < total;
            let line = if last_allowed && has_more {
                match unsafe {
                    raw.truncated_line(column_width as f64, CTLineTruncationType::End, Some(&ellipsis_line))
                } {
                    Some(truncated) => truncated,
                    None => raw,
                }
            } else {
                raw
            };
            let width = line_width(&line);
            lines.push(TextLine { line, width, x: 0.0 });
            start += len;
            if last_allowed && has_more {
                break;
            }
        }

        let width = lines.iter().map(|l| l.width).fold(0.0f32, f32::max);
        if centered {
            for line in &mut lines {
                line.x = (column_width - line.width) * 0.5;
            }
        }
        let height = lines.len() as f32 * line_height;
        Some(Self { lines, width, height, line_height, baseline })
    }

    /// 最宽一行的宽度。
    pub fn width(&self) -> f32 {
        self.width
    }

    /// 行数 × 行高。
    pub fn height(&self) -> f32 {
        self.height
    }
}
