//! 叠加层的纯逻辑：与 Windows 版 `src/overlay.rs` 行为保持一致。
//!
//! 这里只放不依赖任何平台 API 的部分：字幕/歌词文案合成、区域矩形、
//! 卡片/阴影颜色与采样、歌词槽位布局与自适应字号。AppKit/CoreGraphics 层
//! 只消费这些结果，方便在非 macOS 环境下审阅和测试。

use crate::config::{
    CaptionMode, RegionConfig, DEFAULT_BACKGROUND_COLOR, DEFAULT_BACKGROUND_OPACITY,
    DEFAULT_SHADOW_BLUR, DEFAULT_SHADOW_COLOR, DEFAULT_SHADOW_OFFSET_X, DEFAULT_SHADOW_OFFSET_Y,
    DEFAULT_SHADOW_OPACITY,
};
use crate::protocol::{CaptionEvent, MusicCue, MusicState};

/// 一张字幕卡片的文案（或一组歌词主/次行）。
#[derive(Clone, Debug, PartialEq)]
pub struct CaptionContent {
    pub label: &'static str,
    pub main: String,
    pub secondary: Option<String>,
}

/// 应用用户的显示模式（与 Windows 版 `overlay::compose_caption` 完全一致）。
pub fn compose_caption(event: &CaptionEvent, mode: CaptionMode) -> Option<CaptionContent> {
    let translated = event.is_translated();
    let label = event.label();
    match mode {
        CaptionMode::ZhOnly => {
            if translated {
                Some(CaptionContent { label, main: event.translation.clone(), secondary: None })
            } else {
                None
            }
        }
        CaptionMode::SourceOnly => Some(CaptionContent { label, main: event.source.clone(), secondary: None }),
        CaptionMode::ZhPriority => {
            if translated {
                Some(CaptionContent { label, main: event.translation.clone(), secondary: None })
            } else {
                Some(CaptionContent { label, main: event.source.clone(), secondary: None })
            }
        }
        CaptionMode::Bilingual => {
            if translated {
                let secondary = if event.translation.trim() == event.source.trim() {
                    None
                } else {
                    Some(event.source.clone())
                };
                Some(CaptionContent { label, main: event.translation.clone(), secondary })
            } else {
                Some(CaptionContent { label, main: event.source.clone(), secondary: None })
            }
        }
    }
}

/// Main line plus optional secondary line of one lyric cue after applying the
/// current display mode. `None` means the cue cannot be shown in this mode
/// (e.g. `zh_only` for a cue without a real translation).
#[derive(Clone, Debug, PartialEq)]
pub struct LyricLines {
    pub main: String,
    pub secondary: Option<String>,
}

pub fn compose_lyric(cue: &MusicCue, mode: CaptionMode) -> Option<LyricLines> {
    let translated = cue.is_translated();
    let original = cue.original.clone();
    let translation = cue.translation.clone();
    let (main, secondary) = match mode {
        CaptionMode::ZhOnly => {
            if translated {
                (translation, None)
            } else {
                return None;
            }
        }
        CaptionMode::SourceOnly => (original, None),
        CaptionMode::ZhPriority => {
            if translated {
                (translation, None)
            } else {
                (original, None)
            }
        }
        CaptionMode::Bilingual => {
            if translated {
                let secondary = if translation.trim() == original.trim() {
                    None
                } else {
                    Some(original)
                };
                (translation, secondary)
            } else {
                (original, None)
            }
        }
    };
    Some(LyricLines { main, secondary })
}

/// Placeholder shown by the music region when no lyric line survives the
/// current display mode. `None` means at least one cue can be rendered.
pub fn music_placeholder(music: &MusicState, mode: CaptionMode) -> Option<&'static str> {
    if music.cues.iter().any(|cue| compose_lyric(cue, mode).is_some()) {
        return None;
    }
    if music.instrumental || music.cues.is_empty() {
        Some("纯音乐")
    } else {
        Some("暂无歌词")
    }
}

/// Logical screen rectangle (top-left origin, y down), used by `region_rect`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

/// Compute the window rectangle for a logical region inside the primary
/// screen work area. The region is scaled by `scale` (`dpi / 96`; macOS uses
/// logical points so this is always 1.0), clamped to the work area and nudged
/// inside so it is always fully visible.
pub fn region_rect(region: &RegionConfig, work: &Rect, scale: f32) -> (i32, i32, i32, i32) {
    let work_w = (work.right - work.left).max(1) as f32;
    let work_h = (work.bottom - work.top).max(1) as f32;
    let scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    let w = (region.width * scale).round().clamp(1.0, work_w);
    let h = (region.height * scale).round().clamp(1.0, work_h);
    let x = (region.x * scale).round().clamp(0.0, (work_w - w).max(0.0));
    let y = (region.y * scale).round().clamp(0.0, (work_h - h).max(0.0));
    (work.left + x as i32, work.top + y as i32, w as i32, h as i32)
}

/// RGBA colour in the 0..=1 range, consumed by the CoreGraphics canvas.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rgba {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

impl Rgba {
    pub const fn new(r: f32, g: f32, b: f32, a: f32) -> Self {
        Self { r, g, b, a }
    }
}

pub fn parse_hex_color(hex: &str) -> Option<(f32, f32, f32)> {
    let s = hex.trim().strip_prefix('#')?;
    if s.len() != 6 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let r = u8::from_str_radix(&s[0..2], 16).ok()?;
    let g = u8::from_str_radix(&s[2..4], 16).ok()?;
    let b = u8::from_str_radix(&s[4..6], 16).ok()?;
    Some((r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0))
}

pub fn region_rgb(region: &RegionConfig) -> (f32, f32, f32) {
    parse_hex_color(&region.color).unwrap_or((1.0, 1.0, 1.0))
}

pub fn color(rgb: (f32, f32, f32), alpha: f32) -> Rgba {
    Rgba { r: rgb.0, g: rgb.1, b: rgb.2, a: alpha.clamp(0.0, 1.0) }
}

fn clamp_unit(value: f32, default: f32) -> f32 {
    if value.is_finite() { value.clamp(0.0, 1.0) } else { default }
}

fn clamp_range(value: f32, default: f32, min: f32, max: f32) -> f32 {
    if value.is_finite() { value.clamp(min, max) } else { default }
}

/// Card fill derived from the region style: RGB from `background_color`
/// (invalid colour → contract default `#0B0E17`) and alpha from
/// `background_opacity` (out of range → clamped, non-finite → 0.76).
pub fn card_background_color(rc: &RegionConfig) -> Rgba {
    let fallback = parse_hex_color(DEFAULT_BACKGROUND_COLOR).unwrap_or((0.0, 0.0, 0.0));
    let rgb = parse_hex_color(&rc.background_color).unwrap_or(fallback);
    color(rgb, clamp_unit(rc.background_opacity, DEFAULT_BACKGROUND_OPACITY))
}

/// RGB of the text shadow: parsed from `shadow_color`, an invalid colour
/// falls back to the contract default (black).
pub fn shadow_rgb(rc: &RegionConfig) -> (f32, f32, f32) {
    parse_hex_color(&rc.shadow_color)
        .or_else(|| parse_hex_color(DEFAULT_SHADOW_COLOR))
        .unwrap_or((0.0, 0.0, 0.0))
}

/// One shadow draw of a text layout, relative to the text origin in logical
/// pixels. `alpha` is the absolute brush alpha for this sample and already
/// includes `shadow_opacity`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ShadowSample {
    pub dx: f32,
    pub dy: f32,
    pub alpha: f32,
}

/// Soft-shadow samples for a region (see Windows `shadow_samples`).
///
/// * shadow disabled or zero opacity → no samples (nothing is drawn)
/// * otherwise → one centre sample at (`shadow_offset_x`, `shadow_offset_y`)
///   plus a ring of surrounding samples with radius `shadow_blur`
/// * a larger `shadow_blur` widens the ring, adds samples and lowers the
///   per-sample alpha, so the shadow spreads further and looks softer
/// * alpha is coverage-preserving: coincident/overlapping samples of a fully
///   covered glyph add up to exactly `shadow_opacity`, never more
pub fn shadow_samples(rc: &RegionConfig) -> Vec<ShadowSample> {
    let opacity = clamp_unit(rc.shadow_opacity, DEFAULT_SHADOW_OPACITY);
    if !rc.shadow_enabled || opacity <= 0.0 {
        return Vec::new();
    }
    let blur = clamp_range(rc.shadow_blur, DEFAULT_SHADOW_BLUR, 0.0, 16.0);
    let ox = clamp_range(rc.shadow_offset_x, DEFAULT_SHADOW_OFFSET_X, -8.0, 8.0);
    let oy = clamp_range(rc.shadow_offset_y, DEFAULT_SHADOW_OFFSET_Y, -8.0, 8.0);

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
    // `1 - (1 - alpha)^n == opacity` per weight share: coincident samples
    // combine to `shadow_opacity`, so opacity stays the total darkness no
    // matter how many ring samples the blur adds.
    let alpha_for = |weight: f32| 1.0 - (1.0 - opacity).powf(weight / total_weight);

    let mut samples = Vec::with_capacity(ring_count + 1);
    samples.push(ShadowSample { dx: ox, dy: oy, alpha: alpha_for(CENTRE_WEIGHT) });
    let step = std::f32::consts::TAU / ring_count as f32;
    for i in 0..ring_count {
        let angle = step * i as f32;
        samples.push(ShadowSample {
            dx: ox + blur * angle.cos(),
            dy: oy + blur * angle.sin(),
            alpha: alpha_for(RING_WEIGHT),
        });
    }
    samples
}

pub const NEIGHBOR_SCALE: f32 = 0.72;
const NEIGHBOR_ALPHA: f32 = 0.42;
const FOCUS_ALPHA: f32 = 0.98;
pub const FOCUS_SECONDARY_ALPHA: f32 = 0.80;

/// Vertical box of one lyric entry in logical points. Horizontal placement is
/// always the text column, so only the animated vertical bounds are needed.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LyricBox {
    pub top: f32,
    pub bottom: f32,
}

impl LyricBox {
    pub fn height(self) -> f32 {
        self.bottom - self.top
    }

    pub fn center_y(self) -> f32 {
        (self.top + self.bottom) / 2.0
    }

    pub fn lerp(self, other: Self, t: f32) -> Self {
        let t = t.clamp(0.0, 1.0);
        Self {
            top: self.top + (other.top - self.top) * t,
            bottom: self.bottom + (other.bottom - self.bottom) * t,
        }
    }
}

/// Continuous role interpolation for the rolling lyrics column. Emphasis is
/// 0 for a small/dim neighbour and 1 for the full-size/bright current entry.
pub fn lyric_role_scale(emphasis: f32) -> f32 {
    NEIGHBOR_SCALE + (1.0 - NEIGHBOR_SCALE) * emphasis.clamp(0.0, 1.0)
}

pub fn lyric_main_alpha(emphasis: f32) -> f32 {
    NEIGHBOR_ALPHA + (FOCUS_ALPHA - NEIGHBOR_ALPHA) * emphasis.clamp(0.0, 1.0)
}

pub fn lyric_emphasis(slot: usize, focus: usize, progress: f32, rolling: bool) -> f32 {
    let current = if slot == focus { 1.0 } else { 0.0 };
    if !rolling {
        return current;
    }
    let next = if slot > 0 && slot - 1 == focus { 1.0 } else { 0.0 };
    current + (next - current) * progress.clamp(0.0, 1.0)
}

/// Lay out the resting vertical boxes for `heights` (one entry per buffer
/// slot). The focus slot is anchored at `center_y`. Missing edge slots take no
/// space. The last slot is the hidden +1 buffer entry: it is pushed below the
/// lyrics viewport so it is never visible at rest. `extra_above` lays out the
/// exiting top entry one slot above the column while a roll is in progress.
pub fn lyric_slot_layout(
    heights: &[Option<f32>],
    focus: usize,
    center_y: f32,
    gap: f32,
    lyrics_bottom: f32,
    extra_above: Option<f32>,
) -> (Vec<Option<LyricBox>>, Option<LyricBox>) {
    let mut out = vec![None; heights.len()];
    let focus_h = heights.get(focus).copied().flatten().unwrap_or(0.0);
    let focus_box = LyricBox { top: center_y - focus_h / 2.0, bottom: center_y + focus_h / 2.0 };
    if heights.get(focus).copied().flatten().is_some() {
        out[focus] = Some(focus_box);
    }
    let mut cursor_top = focus_box.top;
    for j in (0..focus.min(heights.len())).rev() {
        if let Some(h) = heights[j] {
            let bottom = cursor_top - gap;
            let top = bottom - h;
            out[j] = Some(LyricBox { top, bottom });
            cursor_top = top;
        }
    }
    let mut cursor_bottom = focus_box.bottom;
    for j in (focus + 1)..heights.len() {
        if let Some(h) = heights[j] {
            let top = cursor_bottom + gap;
            let bottom = top + h;
            out[j] = Some(LyricBox { top, bottom });
            cursor_bottom = bottom;
        }
    }
    if let Some(Some(hidden)) = out.last_mut() {
        if hidden.top < lyrics_bottom {
            let h = hidden.height();
            hidden.top = lyrics_bottom + 1.0;
            hidden.bottom = hidden.top + h;
        }
    }
    let extra = extra_above.map(|h| {
        let bottom = cursor_top - gap;
        LyricBox { top: bottom - h, bottom }
    });
    (out, extra)
}

/// Lower bound for shrinking the lyric column typography to fit the music
/// region (mirrors the editor preview's 34% floor).
pub const MIN_LYRIC_FIT_SCALE: f32 = 0.34;

/// Fraction of the base typography that the visible lyric entries need in
/// order to fit above and below the centred focus slot. `source` and `dest`
/// are the role heights (focus = full block with translation, neighbours =
/// scaled main line) for the resting column and for the position after a roll
/// commits; both use the same factor so a scroll never changes font size
/// between its source and destination layouts. The hidden +1 slot must not be
/// included in either slice.
pub fn lyric_fit_ratio(
    source: &[Option<f32>],
    dest: &[Option<f32>],
    focus: usize,
    gap: f32,
    top: f32,
    center_y: f32,
    bottom: f32,
) -> f32 {
    let avail_top = (center_y - top).max(0.0);
    let avail_bottom = (bottom - center_y).max(0.0);
    let mut ratio = 1.0f32;
    for heights in [source, dest] {
        let focus_h = heights.get(focus).copied().flatten().unwrap_or(0.0);
        let mut above = 0.0f32;
        let mut below = 0.0f32;
        let mut above_count = 0u32;
        let mut below_count = 0u32;
        for (slot, height) in heights.iter().enumerate() {
            let Some(height) = height else { continue };
            if slot < focus {
                above += *height;
                above_count += 1;
            } else if slot > focus {
                below += *height;
                below_count += 1;
            }
        }
        let half_focus = focus_h * 0.5;
        let need_top = half_focus + above + gap * above_count as f32;
        let need_bottom = half_focus + below + gap * below_count as f32;
        if need_top > avail_top && need_top > 0.0 {
            ratio = ratio.min(avail_top / need_top);
        }
        if need_bottom > avail_bottom && need_bottom > 0.0 {
            ratio = ratio.min(avail_bottom / need_bottom);
        }
    }
    ratio.clamp(0.0, 1.0)
}

/// Next uniform typography multiplier after a fit pass. The first fit is
/// applied to the unscaled 1.0 typography, later passes multiply the current
/// factor (layout heights are measured at the candidate size, so wrapping
/// changes are picked up by the caller's rebuild loop).
fn lyric_next_fit_scale(current: f32, ratio: f32) -> f32 {
    (current * ratio.clamp(0.0, 1.0)).clamp(MIN_LYRIC_FIT_SCALE, 1.0)
}

/// Pick the uniform typography factor for the music column from the buffer's
/// slots (N visible + the hidden +1 slot). The fit uses nominal single-line
/// role heights — the focused entry's main line plus its translation line
/// when compose_lyric yields one, and one scaled main line per neighbour —
/// so horizontal wrapping never changes the font size. Empty edge slots take
/// no space. The factor also reserves room for the post-roll destination
/// (source slot `s` moving to `s - 1`), so a scroll never starts or ends with
/// a different font size.
#[allow(clippy::too_many_arguments)]
pub fn lyric_adaptive_scale(
    slots: &[Option<MusicCue>],
    mode: CaptionMode,
    focus: usize,
    main_line_h: f32,
    sec_line_h: f32,
    pair_gap: f32,
    role_gap: f32,
    top: f32,
    center_y: f32,
    bottom: f32,
) -> f32 {
    let visible = slots.len().saturating_sub(1);
    let mut source = vec![None; visible];
    let mut dest = vec![None; visible];
    let focus_height = |has_secondary: bool| {
        main_line_h + if has_secondary { pair_gap + sec_line_h } else { 0.0 }
    };
    let neighbor_height = main_line_h * NEIGHBOR_SCALE;
    let has_secondary = |slot: usize| -> Option<bool> {
        let cue = slots.get(slot)?.as_ref()?;
        let lines = compose_lyric(cue, mode)?;
        Some(lines.secondary.is_some())
    };
    for slot in 0..visible {
        if let Some(secondary) = has_secondary(slot) {
            source[slot] = Some(if slot == focus {
                focus_height(secondary)
            } else {
                neighbor_height
            });
        }
    }
    for source_slot in 1..slots.len() {
        let dest_slot = source_slot - 1;
        if dest_slot >= visible {
            break;
        }
        if let Some(secondary) = has_secondary(source_slot) {
            dest[dest_slot] = Some(if dest_slot == focus {
                focus_height(secondary)
            } else {
                neighbor_height
            });
        }
    }
    let ratio = lyric_fit_ratio(&source, &dest, focus, role_gap, top, center_y, bottom);
    if ratio >= 1.0 {
        1.0
    } else {
        // A hair of slack keeps nominal fit from clipping on sub-pixel metrics
        // when the column lands exactly on a viewport edge.
        lyric_next_fit_scale(1.0, ratio * 0.995)
    }
}
