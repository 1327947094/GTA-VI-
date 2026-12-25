//! Small immediate-mode drawing helpers for the main window.
//!
//! All geometry is in physical pixels: the HWND render target is created with
//! 96 DPI and every incoming coordinate is already multiplied by the window's
//! DPI scale. Brushes are short-lived and created on demand — the window
//! repaints only on state or hover changes, so this stays cheap and keeps the
//! code free of resource lifetime bookkeeping.

use windows::core::w;
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_COLOR_F, D2D1_GRADIENT_STOP, D2D_RECT_F,
};
use windows::Win32::Graphics::Direct2D::{
    ID2D1HwndRenderTarget, ID2D1StrokeStyle, D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_ELLIPSE,
    D2D1_EXTEND_MODE_CLAMP, D2D1_GAMMA_2_2,
    D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES, D2D1_RADIAL_GRADIENT_BRUSH_PROPERTIES,
    D2D1_ROUNDED_RECT, D2D1_CAP_STYLE_FLAT, D2D1_CAP_STYLE_ROUND, D2D1_DASH_STYLE_SOLID,
    D2D1_LINE_JOIN_ROUND,
};
use windows::Win32::Graphics::DirectWrite::{
    IDWriteFactory, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT,
    DWRITE_FONT_WEIGHT_BOLD, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD,
    DWRITE_MEASURING_MODE_NATURAL, DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
    DWRITE_PARAGRAPH_ALIGNMENT_NEAR, DWRITE_TEXT_ALIGNMENT, DWRITE_TEXT_ALIGNMENT_LEADING,
    DWRITE_TEXT_METRICS, DWRITE_WORD_WRAPPING_NO_WRAP, DWRITE_WORD_WRAPPING_WRAP,
};
use windows_numerics::Vector2;

pub const ALIGN_LEFT: DWRITE_TEXT_ALIGNMENT = DWRITE_TEXT_ALIGNMENT_LEADING;
pub const ALIGN_CENTER: DWRITE_TEXT_ALIGNMENT = windows::Win32::Graphics::DirectWrite::DWRITE_TEXT_ALIGNMENT_CENTER;
pub const ALIGN_RIGHT: DWRITE_TEXT_ALIGNMENT = windows::Win32::Graphics::DirectWrite::DWRITE_TEXT_ALIGNMENT_TRAILING;

/// A DirectWrite font request: size in physical pixels + weight.
#[derive(Clone, Copy, Debug)]
pub struct Font {
    pub size: f32,
    pub weight: DWRITE_FONT_WEIGHT,
}

pub const fn reg(size: f32) -> Font {
    Font { size, weight: DWRITE_FONT_WEIGHT_NORMAL }
}
pub const fn bold(size: f32) -> Font {
    Font { size, weight: DWRITE_FONT_WEIGHT_BOLD }
}
/// 600 weight as specified by the UX table. Microsoft YaHei UI falls back to
/// its Bold face through DirectWrite's weight matching when 600 is absent.
pub const fn semi(size: f32) -> Font {
    Font { size, weight: DWRITE_FONT_WEIGHT_SEMI_BOLD }
}
#[allow(dead_code)]
pub const fn weight(size: f32, weight: DWRITE_FONT_WEIGHT) -> Font {
    Font { size, weight }
}

pub fn rrect(x: f32, y: f32, w: f32, h: f32, radius: f32) -> D2D1_ROUNDED_RECT {
    D2D1_ROUNDED_RECT {
        rect: D2D_RECT_F { left: x, top: y, right: x + w, bottom: y + h },
        radiusX: radius,
        radiusY: radius,
    }
}

pub fn rectf(x: f32, y: f32, w: f32, h: f32) -> D2D_RECT_F {
    D2D_RECT_F { left: x, top: y, right: x + w, bottom: y + h }
}

fn solid(rt: &ID2D1HwndRenderTarget, color: D2D1_COLOR_F) -> Option<windows::Win32::Graphics::Direct2D::ID2D1SolidColorBrush> {
    unsafe { rt.CreateSolidColorBrush(&color, None).ok() }
}

/// Create the round-cap/round-join stroke style used for every icon stroke.
pub fn make_round_stroke(d2d: &windows::Win32::Graphics::Direct2D::ID2D1Factory) -> Option<ID2D1StrokeStyle> {
    let props = windows::Win32::Graphics::Direct2D::D2D1_STROKE_STYLE_PROPERTIES {
        startCap: D2D1_CAP_STYLE_ROUND,
        endCap: D2D1_CAP_STYLE_ROUND,
        dashCap: D2D1_CAP_STYLE_FLAT,
        lineJoin: D2D1_LINE_JOIN_ROUND,
        miterLimit: 10.0,
        dashStyle: D2D1_DASH_STYLE_SOLID,
        dashOffset: 0.0,
    };
    unsafe { d2d.CreateStrokeStyle(&props, None).ok() }
}

pub fn clear(rt: &ID2D1HwndRenderTarget, color: D2D1_COLOR_F) {
    unsafe {
        let _ = rt.Clear(Some(&color));
    }
}

pub fn fill_rect(rt: &ID2D1HwndRenderTarget, x: f32, y: f32, w: f32, h: f32, color: D2D1_COLOR_F) {
    if w <= 0.0 || h <= 0.0 {
        return;
    }
    if let Some(b) = solid(rt, color) {
        let r = rectf(x, y, w, h);
        unsafe {
            rt.FillRectangle(&r, &b);
        }
    }
}

pub fn fill_rr(rt: &ID2D1HwndRenderTarget, x: f32, y: f32, w: f32, h: f32, radius: f32, color: D2D1_COLOR_F) {
    if w <= 0.0 || h <= 0.0 {
        return;
    }
    if let Some(b) = solid(rt, color) {
        let r = rrect(x, y, w, h, radius);
        unsafe {
            rt.FillRoundedRectangle(&r, &b);
        }
    }
}

pub fn stroke_rr(rt: &ID2D1HwndRenderTarget, x: f32, y: f32, w: f32, h: f32, radius: f32, color: D2D1_COLOR_F, width: f32) {
    if w <= 0.0 || h <= 0.0 {
        return;
    }
    if let Some(b) = solid(rt, color) {
        let r = rrect(x, y, w, h, radius);
        unsafe {
            rt.DrawRoundedRectangle(&r, &b, width, None);
        }
    }
}

pub fn fill_ellipse(rt: &ID2D1HwndRenderTarget, cx: f32, cy: f32, rx: f32, ry: f32, color: D2D1_COLOR_F) {
    if rx <= 0.0 || ry <= 0.0 {
        return;
    }
    if let Some(b) = solid(rt, color) {
        let e = D2D1_ELLIPSE { point: Vector2::new(cx, cy), radiusX: rx, radiusY: ry };
        unsafe {
            rt.FillEllipse(&e, &b);
        }
    }
}

pub fn fill_circle(rt: &ID2D1HwndRenderTarget, cx: f32, cy: f32, r: f32, color: D2D1_COLOR_F) {
    fill_ellipse(rt, cx, cy, r, r, color);
}

pub fn stroke_circle(rt: &ID2D1HwndRenderTarget, cx: f32, cy: f32, r: f32, color: D2D1_COLOR_F, width: f32, stroke: &ID2D1StrokeStyle) {
    if let Some(b) = solid(rt, color) {
        let e = D2D1_ELLIPSE { point: Vector2::new(cx, cy), radiusX: r, radiusY: r };
        unsafe {
            rt.DrawEllipse(&e, &b, width, Some(stroke));
        }
    }
}

/// Filled triangle built from a path geometry (play icon, alert badge).
pub fn fill_triangle(rt: &ID2D1HwndRenderTarget, d2d: &windows::Win32::Graphics::Direct2D::ID2D1Factory, a: (f32, f32), b: (f32, f32), c: (f32, f32), color: D2D1_COLOR_F) {
    use windows::Win32::Graphics::Direct2D::Common::{
        D2D1_FIGURE_BEGIN_FILLED, D2D1_FIGURE_END_CLOSED, D2D1_FILL_MODE_WINDING,
    };
    let Ok(geom) = (unsafe { d2d.CreatePathGeometry() }) else { return };
    let Ok(sink) = (unsafe { geom.Open() }) else { return };
    unsafe {
        sink.SetFillMode(D2D1_FILL_MODE_WINDING);
        sink.BeginFigure(Vector2::new(a.0, a.1), D2D1_FIGURE_BEGIN_FILLED);
        sink.AddLine(Vector2::new(b.0, b.1));
        sink.AddLine(Vector2::new(c.0, c.1));
        sink.EndFigure(D2D1_FIGURE_END_CLOSED);
        let _ = sink.Close();
    }
    if let Some(b) = solid(rt, color) {
        unsafe {
            let _ = rt.FillGeometry(&geom, &b, None);
        }
    }
}

pub fn line(rt: &ID2D1HwndRenderTarget, x1: f32, y1: f32, x2: f32, y2: f32, color: D2D1_COLOR_F, width: f32, stroke: &ID2D1StrokeStyle) {
    if let Some(b) = solid(rt, color) {
        unsafe {
            rt.DrawLine(Vector2::new(x1, y1), Vector2::new(x2, y2), &b, width, Some(stroke));
        }
    }
}

/// Draw a connected polyline; each segment carries round caps so corners are
/// softened without needing a geometry sink.
pub fn polyline(rt: &ID2D1HwndRenderTarget, pts: &[(f32, f32)], color: D2D1_COLOR_F, width: f32, stroke: &ID2D1StrokeStyle) {
    if pts.len() < 2 {
        return;
    }
    if let Some(b) = solid(rt, color) {
        for pair in pts.windows(2) {
            unsafe {
                rt.DrawLine(Vector2::new(pair[0].0, pair[0].1), Vector2::new(pair[1].0, pair[1].1), &b, width, Some(stroke));
            }
        }
    }
}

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

pub fn round_cap_line(rt: &ID2D1HwndRenderTarget, x1: f32, y1: f32, x2: f32, y2: f32, color: D2D1_COLOR_F, width: f32, stroke: &ID2D1StrokeStyle) {
    line(rt, x1, y1, x2, y2, color, width, stroke);
}

pub fn fill_linear_rect(rt: &ID2D1HwndRenderTarget, x: f32, y: f32, w: f32, h: f32, start: (f32, f32), end: (f32, f32), stops: &[(f32, D2D1_COLOR_F)]) {
    let gs: Vec<D2D1_GRADIENT_STOP> = stops.iter().map(|(p, c)| D2D1_GRADIENT_STOP { position: *p, color: *c }).collect();
    let coll = unsafe { rt.CreateGradientStopCollection(&gs, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP) };
    let Ok(coll) = coll else { return };
    let props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES { startPoint: Vector2::new(start.0, start.1), endPoint: Vector2::new(end.0, end.1) };
    let Ok(brush) = (unsafe { rt.CreateLinearGradientBrush(&props, None, &coll) }) else { return };
    let r = rectf(x, y, w, h);
    unsafe {
        rt.FillRectangle(&r, &brush);
    }
}

pub fn fill_linear_rr(rt: &ID2D1HwndRenderTarget, x: f32, y: f32, w: f32, h: f32, radius: f32, top: D2D1_COLOR_F, bottom: D2D1_COLOR_F) {
    let gs = [D2D1_GRADIENT_STOP { position: 0.0, color: top }, D2D1_GRADIENT_STOP { position: 1.0, color: bottom }];
    let Ok(coll) = (unsafe { rt.CreateGradientStopCollection(&gs, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP) }) else { return };
    let props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES { startPoint: Vector2::new(x + w / 2.0, y), endPoint: Vector2::new(x + w / 2.0, y + h) };
    let Ok(brush) = (unsafe { rt.CreateLinearGradientBrush(&props, None, &coll) }) else { return };
    let r = rrect(x, y, w, h, radius);
    unsafe {
        rt.FillRoundedRectangle(&r, &brush);
    }
}

/// Radial glow with an elliptical falloff (used for the two ambient lights).
pub fn radial_glow(rt: &ID2D1HwndRenderTarget, cx: f32, cy: f32, rx: f32, ry: f32, center: D2D1_COLOR_F, edge: D2D1_COLOR_F) {
    let gs = [D2D1_GRADIENT_STOP { position: 0.0, color: center }, D2D1_GRADIENT_STOP { position: 1.0, color: edge }];
    let Ok(coll) = (unsafe { rt.CreateGradientStopCollection(&gs, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP) }) else { return };
    let props = D2D1_RADIAL_GRADIENT_BRUSH_PROPERTIES { center: Vector2::new(cx, cy), gradientOriginOffset: Vector2::new(0.0, 0.0), radiusX: rx, radiusY: ry };
    let Ok(brush) = (unsafe { rt.CreateRadialGradientBrush(&props, None, &coll) }) else { return };
    let e = D2D1_ELLIPSE { point: Vector2::new(cx, cy), radiusX: rx, radiusY: ry };
    unsafe {
        rt.FillEllipse(&e, &brush);
    }
}

fn text_format(dwrite: &IDWriteFactory, font: Font, align: DWRITE_TEXT_ALIGNMENT, vcenter: bool, wrap: bool) -> Option<windows::Win32::Graphics::DirectWrite::IDWriteTextFormat> {
    let fmt = unsafe {
        dwrite.CreateTextFormat(
            w!("Microsoft YaHei UI"),
            None,
            font.weight,
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            font.size,
            w!("zh-CN"),
        )
    }
    .ok()?;
    unsafe {
        let _ = fmt.SetTextAlignment(align);
        let _ = fmt.SetParagraphAlignment(if vcenter { DWRITE_PARAGRAPH_ALIGNMENT_CENTER } else { DWRITE_PARAGRAPH_ALIGNMENT_NEAR });
        let _ = fmt.SetWordWrapping(if wrap { DWRITE_WORD_WRAPPING_WRAP } else { DWRITE_WORD_WRAPPING_NO_WRAP });
    }
    Some(fmt)
}

/// Draw one (non-wrapped) text run inside `x,y,w,h`. Horizontal alignment is
/// explicit; `vcenter` maps to paragraph alignment CENTER vs NEAR.
#[allow(clippy::too_many_arguments)]
pub fn draw_text(rt: &ID2D1HwndRenderTarget, dwrite: &IDWriteFactory, text: &str, x: f32, y: f32, w: f32, h: f32, font: Font, color: D2D1_COLOR_F, align: DWRITE_TEXT_ALIGNMENT, vcenter: bool) {
    if text.is_empty() || w <= 0.0 || h <= 0.0 {
        return;
    }
    let Some(fmt) = text_format(dwrite, font, align, vcenter, false) else { return };
    let Some(b) = solid(rt, color) else { return };
    let wide: Vec<u16> = text.encode_utf16().collect();
    let rect = rectf(x, y, w, h);
    unsafe {
        let _ = rt.DrawText(&wide, &fmt, &rect, &b, D2D1_DRAW_TEXT_OPTIONS_CLIP, DWRITE_MEASURING_MODE_NATURAL);
    }
}

/// Wrapped text block (used for small empty-state messages in the dropdown).
#[allow(clippy::too_many_arguments)]
pub fn draw_text_wrap(rt: &ID2D1HwndRenderTarget, dwrite: &IDWriteFactory, text: &str, x: f32, y: f32, w: f32, h: f32, font: Font, color: D2D1_COLOR_F, align: DWRITE_TEXT_ALIGNMENT, vcenter: bool) {
    if text.is_empty() || w <= 0.0 || h <= 0.0 {
        return;
    }
    let Some(fmt) = text_format(dwrite, font, align, vcenter, true) else { return };
    let Some(b) = solid(rt, color) else { return };
    let wide: Vec<u16> = text.encode_utf16().collect();
    let rect = rectf(x, y, w, h);
    unsafe {
        let _ = rt.DrawText(&wide, &fmt, &rect, &b, D2D1_DRAW_TEXT_OPTIONS_CLIP, DWRITE_MEASURING_MODE_NATURAL);
    }
}

/// Measure a single-line run in physical pixels.
pub fn measure(dwrite: &IDWriteFactory, text: &str, font: Font) -> f32 {
    if text.is_empty() {
        return 0.0;
    }
    let Some(fmt) = text_format(dwrite, font, DWRITE_TEXT_ALIGNMENT_LEADING, false, false) else { return 0.0 };
    let wide: Vec<u16> = text.encode_utf16().collect();
    let Ok(layout) = (unsafe { dwrite.CreateTextLayout(&wide, &fmt, 4096.0, font.size * 3.0 + 8.0) }) else { return 0.0 };
    let mut metrics = DWRITE_TEXT_METRICS::default();
    if unsafe { layout.GetMetrics(&mut metrics) }.is_err() {
        return 0.0;
    }
    metrics.widthIncludingTrailingWhitespace
}

/// Truncate a single-line string with a trailing `…` so it fits `max_w`.
pub fn truncate(dwrite: &IDWriteFactory, text: &str, font: Font, max_w: f32) -> String {
    if max_w <= 0.0 {
        return String::new();
    }
    if measure(dwrite, text, font) <= max_w {
        return text.to_string();
    }
    let ell = "…";
    let ell_w = measure(dwrite, ell, font);
    if ell_w > max_w {
        return String::new();
    }
    let mut acc = String::new();
    for ch in text.chars() {
        let mut next = acc.clone();
        next.push(ch);
        if measure(dwrite, &next, font) + ell_w > max_w {
            break;
        }
        acc = next;
    }
    acc.push('…');
    acc
}

/// Format a counter with thousands separators: 1284 → "1,284".
#[allow(dead_code)]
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
    use super::thousands;

    #[test]
    fn thousands_separator() {
        assert_eq!(thousands(0), "0");
        assert_eq!(thousands(7), "7");
        assert_eq!(thousands(1284), "1,284");
        assert_eq!(thousands(1234567), "1,234,567");
    }
}
