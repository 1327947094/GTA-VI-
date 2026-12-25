//! Editor painting for the macOS port (CoreGraphics via [`super::super::draw`]).
//!
//! The layout maths, hit boxes and drawing order mirror Windows
//! `src/gui/editor.rs` one-to-one; only the device layer changed:
//! `Canvas` over `draw.rs` instead of a Direct2D render target, and a small
//! CoreText-backed multi-line layout (`Txt`/`Canvas::layout_with`) instead of
//! `IDWriteTextLayout`. Everything is in physical pixels (config logical
//! pixels × `scale`), drawn straight into the editor window's bitmap `Target`.

use super::*;
use crate::config::{RegionConfig, RegionKey};
use super::super::draw::{self, Align, Font, Target};
use super::super::theme::Color;

// ---- canvas ----------------------------------------------------------------

fn font_for(size: f32, bold: bool) -> Font {
    let sz = if size.is_finite() { size.max(1.0) } else { 1.0 };
    if bold {
        draw::bold(sz)
    } else {
        draw::reg(sz)
    }
}

/// One laid-out text block (preview captions). Mirrors `IDWriteTextLayout` for
/// the uniform line spacing the editor asks for: line box = `size * 1.34`,
/// top-aligned paragraphs, character-granular ellipsis trimming when the
/// wrapped text does not fit the max height / width.
pub(super) struct Txt {
    lines: Vec<String>,
    font: Font,
    align: Align,
    line_h: f32,
    max_w: f32,
    /// Metrics width: widest line (physical px).
    pub(super) w: f32,
    /// Metrics height: lines × line box (clamped to the max height).
    pub(super) h: f32,
}

fn is_cjk(c: char) -> bool {
    matches!(c as u32,
        0x2E80..=0x9FFF | 0xAC00..=0xD7AF | 0xF900..=0xFAFF | 0xFE30..=0xFE4F
        | 0xFF00..=0xFFEF | 0x20000..=0x3FFFF)
}

/// Greedy line breaking: CJK breaks between characters, Latin words at spaces,
/// over-long tokens fall back to per-character breaking (DWrite wraps words
/// first and only breaks inside a word when it cannot fit a line at all).
fn wrap_paragraph(para: &str, font: Font, max_w: f32, out: &mut Vec<String>) {
    if para.is_empty() {
        out.push(String::new());
        return;
    }
    let mut tokens: Vec<String> = Vec::new();
    let mut cur = String::new();
    for ch in para.chars() {
        if is_cjk(ch) {
            if !cur.is_empty() {
                tokens.push(std::mem::take(&mut cur));
            }
            tokens.push(ch.to_string());
        } else if ch == ' ' || ch == '\t' {
            if !cur.is_empty() {
                tokens.push(std::mem::take(&mut cur));
            }
            tokens.push(" ".to_string());
        } else {
            cur.push(ch);
        }
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }

    let mut lines: Vec<String> = Vec::new();
    let mut line = String::new();
    let mut line_w = 0.0f32;

    // Append `tok` to the current line, breaking per character if the line
    // would overflow (the first character always stays on the current line).
    fn push_token(line: &mut String, tok: &str, font: Font, max_w: f32, lines: &mut Vec<String>) {
        for ch in tok.chars() {
            let mut next = line.clone();
            next.push(ch);
            let nw = draw::measure(&next, font);
            if nw > max_w && !line.is_empty() {
                lines.push(std::mem::take(line));
                line.push(ch);
            } else {
                *line = next;
            }
        }
    }

    for tok in &tokens {
        let t = tok.as_str();
        let is_space = t == " ";
        let tw = draw::measure(t, font);
        if line.is_empty() {
            if is_space {
                continue;
            }
            if tw <= max_w {
                line.push_str(t);
                line_w = tw;
            } else {
                push_token(&mut line, t, font, max_w, &mut lines);
                line_w = draw::measure(&line, font);
            }
        } else if line_w + tw <= max_w {
            line.push_str(t);
            line_w += tw;
        } else if is_space {
            // A trailing space never starts a new line.
        } else {
            while line.ends_with(' ') {
                line.pop();
            }
            lines.push(std::mem::take(&mut line));
            if tw <= max_w {
                line.push_str(t);
                line_w = tw;
            } else {
                push_token(&mut line, t, font, max_w, &mut lines);
                line_w = draw::measure(&line, font);
            }
        }
    }
    lines.push(line);
    out.extend(lines);
}

/// Wrapped (or single-line) text lines for `max_w`.
fn break_lines(text: &str, font: Font, max_w: f32, wrap: bool) -> Vec<String> {
    let mut out = Vec::new();
    if wrap {
        for para in text.split('\n') {
            wrap_paragraph(para, font, max_w, &mut out);
        }
    } else {
        for para in text.split('\n') {
            let w = draw::measure(para, font);
            if w > max_w + 0.01 {
                out.push(draw::truncate(para, font, max_w));
            } else {
                out.push(para.to_string());
            }
        }
    }
    if out.is_empty() {
        out.push(String::new());
    }
    out
}

pub(super) struct Canvas<'a> {
    pub(super) rt: &'a Target,
    pub(super) s: f32,
    pub(super) w: f32,
    pub(super) h: f32,
}

impl<'a> Canvas<'a> {
    pub(super) fn new(rt: &'a Target, s: f32, w: f32, h: f32) -> Self {
        Self { rt, s, w, h }
    }

    pub(super) fn fill_rect(&self, r: R, c: Color) {
        if r.w <= 0.0 || r.h <= 0.0 || !(r.w * r.h).is_finite() {
            return;
        }
        draw::fill_rect(self.rt, r.x, r.y, r.w, r.h, c);
    }

    pub(super) fn fill_rr(&self, r: R, radius: f32, c: Color) {
        if r.w <= 0.0 || r.h <= 0.0 || !(r.w * r.h).is_finite() {
            return;
        }
        let rad = radius.max(0.0).min(r.w * 0.5).min(r.h * 0.5);
        draw::fill_rr(self.rt, r.x, r.y, r.w, r.h, rad, c);
    }

    pub(super) fn stroke_rr(&self, r: R, radius: f32, c: Color, width: f32) {
        if r.w <= 0.0 || r.h <= 0.0 || width <= 0.0 || !(r.w * r.h).is_finite() {
            return;
        }
        let rad = radius.max(0.0).min(r.w * 0.5).min(r.h * 0.5);
        draw::stroke_rr(self.rt, r.x, r.y, r.w, r.h, rad, c, width);
    }

    pub(super) fn fill_circle(&self, cx: f32, cy: f32, radius: f32, c: Color) {
        if radius <= 0.0 || !radius.is_finite() {
            return;
        }
        draw::fill_circle(self.rt, cx, cy, radius, c);
    }

    pub(super) fn stroke_circle(&self, cx: f32, cy: f32, radius: f32, width: f32, c: Color) {
        if radius <= 0.0 || width <= 0.0 || !radius.is_finite() {
            return;
        }
        draw::stroke_circle(self.rt, cx, cy, radius, c, width);
    }

    pub(super) fn line(&self, x1: f32, y1: f32, x2: f32, y2: f32, c: Color, width: f32) {
        if width <= 0.0 {
            return;
        }
        draw::line(self.rt, x1, y1, x2, y2, c, width);
    }

    pub(super) fn polyline(&self, pts: &[(f32, f32)], c: Color, width: f32) {
        for w in pts.windows(2) {
            self.line(w[0].0, w[0].1, w[1].0, w[1].1, c, width);
        }
    }

    /// Soft shadow approximated by nested translucent rounded rectangles.
    pub(super) fn soft_shadow(&self, r: R, radius: f32, dy: f32, blur: f32, rgb: Rgb, alpha: f32) {
        let layers = 7;
        for i in (0..layers).rev() {
            let t = (i as f32 + 1.0) / layers as f32;
            let grow = blur * t * 0.5;
            let a = alpha * 0.22 * (1.0 - 0.55 * t);
            let rr = R::new(r.x - grow, r.y - grow + dy, r.w + grow * 2.0, r.h + grow * 2.0);
            self.fill_rr(rr, radius + grow, col(rgb, a));
        }
    }

    pub(super) fn fill_grad_rr(&self, r: R, radius: f32, top: Color, bottom: Color) {
        if r.w <= 0.0 || r.h <= 0.0 || !(r.w * r.h).is_finite() {
            return;
        }
        let rad = radius.max(0.0).min(r.w * 0.5).min(r.h * 0.5);
        draw::fill_linear_rr(self.rt, r.x, r.y, r.w, r.h, rad, top, bottom);
    }

    /// Lay out `text` in a `max_w × max_h` box. `center` selects centred
    /// paragraphs (previews) vs leading; `wrap` selects word wrapping.
    pub(super) fn layout_with(
        &self,
        text: &str,
        size: f32,
        bold: bool,
        max_w: f32,
        max_h: f32,
        center: bool,
        wrap: bool,
    ) -> Result<Txt, String> {
        let size = if size.is_finite() { size.max(1.0) } else { 1.0 };
        let max_w = if max_w.is_finite() { max_w.max(1.0) } else { 1.0 };
        let max_h = if max_h.is_finite() { max_h.max(1.0) } else { 1.0 };
        let font = font_for(size, bold);
        let align = if center { Align::Center } else { Align::Left };
        let line_h = (size * 1.34).max(1.0);
        let mut lines = break_lines(text, font, max_w, wrap);
        let natural_h = lines.len() as f32 * line_h;
        let w = |ls: &[String]| ls.iter().map(|l| draw::measure(l, font)).fold(0.0f32, f32::max);

        if natural_h <= max_h + 0.01 {
            let w = w(&lines);
            return Ok(Txt { lines, font, align, line_h, max_w, w, h: natural_h });
        }

        // Height-trimmed: keep the lines that fit, append the ellipsis sign to
        // the last visible one (DWrite trimming, character granularity).
        let total = lines.len();
        let keep = ((max_h / line_h).floor() as usize).max(1).min(total);
        let mut vis: Vec<String> = lines.drain(..keep).collect();
        // `lines` still holds the unkept tail when keep < total.
        let had_more = !lines.is_empty() || keep < total || natural_h > max_h + 0.01;
        if let Some(last) = vis.last_mut() {
            if had_more {
                last.push('…');
                *last = draw::truncate(last, font, max_w);
            }
        }
        let wpx = w(&vis);
        Ok(Txt { lines: vis, font, align, line_h, max_w, w: wpx, h: (keep as f32 * line_h).min(max_h) })
    }

    /// Single-line text vertically centred in `rect` (paragraph aligned).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn text_in(
        &self,
        text: &str,
        rect: R,
        size: f32,
        bold: bool,
        color: Color,
        align: Align,
    ) -> Result<(), String> {
        if text.is_empty() || rect.w <= 0.0 || rect.h <= 0.0 || !rect.w.is_finite() || !rect.h.is_finite() {
            return Ok(());
        }
        let font = font_for(size, bold);
        let t = draw::truncate(text, font, rect.w);
        draw::draw_text(self.rt, &t, rect.x, rect.y, rect.w, rect.h, font, color, align, true);
        Ok(())
    }

    pub(super) fn measure(&self, text: &str, size: f32, bold: bool) -> f32 {
        let sz = if size.is_finite() { size.max(1.0) } else { 1.0 };
        let w = draw::measure(text, font_for(sz, bold));
        if w.is_finite() && w > 0.0 {
            w
        } else {
            text.chars().count() as f32 * sz * 0.9
        }
    }
}

/// Draw one already-coloured text block line by line at `(x, y)` (top edge).
fn draw_txt_block(cv: &Canvas, txt: &Txt, x: f32, y: f32, color: Color) {
    let n = txt.lines.len();
    if n == 0 || color.a <= 0.0 {
        return;
    }
    let natural_h = n as f32 * txt.line_h;
    for (i, line) in txt.lines.iter().enumerate() {
        if line.is_empty() {
            continue;
        }
        let ly = y + i as f32 * txt.line_h;
        // Regular lines get a little extra clip room so descenders are never
        // cut by the uniform 1.34em line box; an ellipsized last line is
        // clipped to the remaining layout height like DWrite trimming.
        let (ly, h) = if txt.h + 0.01 < natural_h && i + 1 == n {
            let remain = (txt.h - i as f32 * txt.line_h).max(1.0);
            (ly, remain)
        } else {
            (ly, txt.line_h + txt.font.size * 0.30)
        };
        draw::draw_text(cv.rt, line, x, ly, txt.max_w, h, txt.font, color, txt.align, false);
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

#[allow(clippy::too_many_arguments)]
fn draw_preview_text(
    cv: &Canvas,
    txt: &Txt,
    x: f32,
    y: f32,
    rgb: Rgb,
    text_alpha: f32,
    rc: &RegionConfig,
    opa: f32,
    samples: &[ShSample],
) {
    if !samples.is_empty() {
        let srgb = parse_hex(&rc.shadow_color).unwrap_or((0.0, 0.0, 0.0));
        for sm in samples {
            draw_txt_block(cv, txt, x + sm.dx * cv.s, y + sm.dy * cv.s, col(srgb, sm.alpha * opa));
        }
    }
    draw_txt_block(cv, txt, x, y, col(rgb, text_alpha * opa));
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
        Align::Left,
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
        draw_preview_text(cv, &ml, r.x + pad_x, top, rgb, 0.98, rc, opa, &samples);
        draw_preview_text(cv, &sl, r.x + pad_x, top + ml.h + gap, rgb, 0.80, rc, opa, &samples);
    } else {
        // Extremely small card: clip the main line to the available height.
        let fs = (fs0 * f).max(5.0);
        let ml2 = cv.layout_with(main, fs, true, text_w, avail.max(1.0), true, true)?;
        draw_preview_text(cv, &ml2, r.x + pad_x, top, rgb, 0.98, rc, opa, &samples);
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
            Align::Left,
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
            draw_preview_text(cv, &ml2, r.x + pad_x, top, rgb, 0.98, rc, opa, &samples);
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
            draw_preview_text(cv, l, r.x + pad_x, y, rgb, 0.42, rc, opa, &samples);
        }
    }
    for (i, l) in below.iter().enumerate() {
        let y = below_tops[i];
        if y >= top - eps && y + l.h <= bottom + eps {
            draw_preview_text(cv, l, r.x + pad_x, y, rgb, 0.42, rc, opa, &samples);
        }
    }
    draw_preview_text(cv, &ml, r.x + pad_x, main_top, rgb, 0.98, rc, opa, &samples);
    draw_preview_text(
        cv,
        &sl,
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

fn draw_hint(cv: &Canvas) {
    let s = cv.s;
    let hint = "拖动卡片移动 · 拖动圆形手柄缩放";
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
    let _ = cv.text_in(hint, r, fs, false, col(TEXT2, 1.0), Align::Center);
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
        Align::Left,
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
        Align::Left,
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
    let _ = cv.text_in("A", sw, 9.5 * s, true, col(ink, 1.0), Align::Center);
    let _ = cv.text_in(
        "文字",
        R::new(tg.text.x + 29.0 * s, tg.text.y, 30.0 * s, tg.text.h),
        12.0 * s,
        false,
        if act { col(AMBER_TEXT, 1.0) } else { col(TEXT1, 0.90) },
        Align::Left,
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
        Align::Center,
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
        Align::Left,
    );
    let _ = cv.text_in(
        if on { "开" } else { "关" },
        R::new(tg.shadow.x + 52.0 * s, tg.shadow.y, (tg.shadow.w - 61.0 * s).max(1.0), tg.shadow.h),
        11.0 * s,
        true,
        if on { col(AMBER_HOVER, 1.0) } else { rgba(0.459, 0.510, 0.596, 1.0) },
        Align::Right,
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
        Align::Left,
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
        Align::Center,
    );
    let _ = cv.text_in(
        "延迟消失",
        tg.linger_label,
        11.5 * s,
        false,
        col(BAR_LABEL, 1.0),
        Align::Left,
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
            Align::Center,
        );
        let _ = cv.text_in(
            "显示歌词条数",
            tg.lyrics_label,
            11.5 * s,
            false,
            col(BAR_LABEL, 1.0),
            Align::Left,
        );
    }
    Ok(())
}

// ---- bottom global bar -----------------------------------------------------

fn draw_plus_minus(cv: &Canvas, cx: f32, cy: f32, plus: bool, color: Color, unit: f32) {
    let h = 4.5 * unit;
    cv.line(cx - h, cy, cx + h, cy, color, 1.6 * unit);
    if plus {
        cv.line(cx, cy - h, cx, cy + h, color, 1.6 * unit);
    }
}

fn draw_reset_icon(cv: &Canvas, cx: f32, cy: f32, size: f32, color: Color) {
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

fn draw_check(cv: &Canvas, cx: f32, cy: f32, size: f32, color: Color) {
    let s = size / 14.0;
    cv.polyline(
        &[(cx - 6.5 * s, cy + 0.4 * s), (cx - 2.0 * s, cy + 4.8 * s), (cx + 6.5 * s, cy - 4.6 * s)],
        color,
        1.9 * s,
    );
}

fn draw_bar_step(cv: &Canvas, ed: &Editor, sg: &StepGeom, value: &str, is_opacity: bool) {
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
        Align::Center,
    );
}

fn draw_bottom_bar(cv: &Canvas, ed: &Editor) -> Result<(), String> {
    let s = cv.s;
    let bg = bar_geom(ed);
    let r = bg.rect;
    let hv = ed.hover.as_deref();

    cv.soft_shadow(r, 24.0 * s, 18.0 * s, 38.0 * s, (0.0, 0.0, 0.0), 0.55);
    cv.fill_grad_rr(r, 24.0 * s, hexc("#111925", 0.975), hexc("#0C121D", 0.975));
    cv.stroke_rr(r, 24.0 * s, rgba(1.0, 1.0, 1.0, 0.105), 1.0 * s);

    // title + subtitle
    let title = "布局与样式";
    let tfs = 16.0 * s;
    let tw = cv.measure(title, tfs, true);
    let title_x = r.x + 24.0 * s;
    let _ = cv.text_in(title, R::new(title_x, r.y + 20.0 * s, tw + 14.0 * s, 24.0 * s), tfs, true, col(TEXT1, 1.0), Align::Left);
    let sub_x = title_x + tw + 12.0 * s;
    let sub_w = (bg.categories_label.x - 8.0 * s - sub_x).max(10.0 * s);
    if ed.categories_locked {
        // The subtitle slot becomes the lock notice while recognition runs.
        let _ = cv.text_in(
            CAT_HINT,
            R::new(sub_x, r.y + 22.0 * s, sub_w, 20.0 * s),
            11.0 * s,
            false,
            col((1.0, 0.78, 0.55), 0.95),
            Align::Left,
        );
    } else {
        let _ = cv.text_in("即时预览 · 保存后生效", R::new(sub_x, r.y + 22.0 * s, sub_w, 20.0 * s), 11.5 * s, false, col(TEXT3, 1.0), Align::Left);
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
        Align::Left,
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
            Align::Left,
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
    let _ = cv.text_in(label, R::new(sx + 19.0 * s, bg.restore.y, lw + 6.0 * s, bg.restore.h), rfs, false, col(c, 1.0), Align::Left);

    // 取消
    let hot = hv == Some("editor.cancel");
    cv.fill_rr(bg.cancel, 11.0 * s, rgba(1.0, 1.0, 1.0, if hot { 0.075 } else { 0.04 }));
    cv.stroke_rr(bg.cancel, 11.0 * s, rgba(1.0, 1.0, 1.0, if hot { 0.16 } else { 0.085 }), 1.0 * s);
    let _ = cv.text_in("取消", bg.cancel, 13.0 * s, false, rgba(0.847, 0.878, 0.933, 1.0), Align::Center);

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
    let _ = cv.text_in(label, R::new(sx + 20.0 * s, bg.save.y, lw + 6.0 * s, bg.save.h), sfs, true, col(DARK_INK, 1.0), Align::Left);

    // subtitle: 字幕模式 + segmented slot
    let _ = cv.text_in("字幕模式", R::new(r.x + 24.0 * s, bg.mode_slot.y, 64.0 * s, 34.0 * s), 12.0 * s, false, col(BAR_LABEL, 1.0), Align::Left);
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
        let _ = cv.text_in(mode_label(m), sr, 12.0 * s, bold, col(tc, 1.0), Align::Center);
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
        Align::Left,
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
        Align::Left,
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
    let _ = cv.text_in(title, R::new(r.x + 16.0 * s, r.y + 13.0 * s, 170.0 * s, 24.0 * s), 13.0 * s, true, col(TEXT1, 1.0), Align::Left);
    let hexs = hex.to_uppercase();
    let _ = cv.text_in(&hexs, R::new(r.x + 150.0 * s, r.y + 13.0 * s, (r.w - 150.0 * s - 16.0 * s).max(1.0), 24.0 * s), 11.0 * s, false, hexc("#8E9BAF", 1.0), Align::Right);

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
        let _ = cv.text_in("启用", R::new(track.x - 8.0 * s - 42.0 * s, r.y + 16.0 * s, 42.0 * s, 22.0 * s), 11.5 * s, false, col(TEXT2, 1.0), Align::Right);
        let dim = if rc.shadow_enabled { 1.0 } else { 0.36 };
        let _ = cv.text_in("阴影颜色", R::new(r.x + 16.0 * s, r.y + 44.0 * s, 120.0 * s, 20.0 * s), 12.0 * s, false, col(TEXT2, dim), Align::Left);
        cv.line(r.x + 16.0 * s, r.y + 144.0 * s, r.r() - 16.0 * s, r.y + 144.0 * s, rgba(1.0, 1.0, 1.0, 0.075 * dim), 1.0 * s);
    }

    // stepper rows (bgpop opacity / shadowpop 4 rows)
    let dim = if pg.kind == PopKind::Shadow && !rc.shadow_enabled { 0.36 } else { 1.0 };
    for (field, row) in &pg.rows {
        let cy = row.minus.cy();
        let _ = cv.text_in(field.label(), R::new(r.x + 16.0 * s, cy - 10.0 * s, 104.0 * s, 20.0 * s), 12.0 * s, false, col(TEXT2, dim), Align::Left);
        let val = field_value_text(*field, rc);
        let _ = cv.text_in(&val, R::new(row.minus.r(), row.minus.y, row.plus.x - row.minus.r(), row.minus.h), 12.5 * s, true, col((0.945, 0.961, 0.984), dim), Align::Center);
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

pub(super) fn draw_editor(rt: &Target, ed: &Editor) {
    let w = rt.width_px() as f32;
    let h = rt.height_px() as f32;
    let s = ed.scale;
    let cv = Canvas::new(rt, s, w, h);
    draw::clear(rt, Color { r: 0.0, g: 0.0, b: 0.0, a: 0.0 });
    // 1. full-screen scrim: the desktop/game stays visible underneath.
    cv.fill_rect(R::new(0.0, 0.0, cv.w, cv.h), rgba(4.0 / 255.0, 7.0 / 255.0, 12.0 / 255.0, 0.60));
    // 2. preview cards (selected last, on top)
    for k in paint_order(ed.selected) {
        let _ = draw_region(&cv, ed, k);
    }
    // 3. selection ring + 8 handles, then the hint capsule
    draw_selection(&cv, ed);
    draw_hint(&cv);
    // 4. toolbars (selected last, on top)
    for k in paint_order(ed.selected) {
        let _ = draw_toolbar(&cv, ed, k);
    }
    // 5. bottom global bar
    let _ = draw_bottom_bar(&cv, ed);
    // 6. popover, top-most
    if let Some(pg) = pop_geom(ed) {
        let _ = draw_popover(&cv, ed, &pg);
    }
}
