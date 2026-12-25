//! Three independent layered subtitle windows (talk / music / npc) drawn with
//! Direct2D + DirectWrite. Windows are click-through, topmost, no-activate and
//! absent from the taskbar. Each region has its own logical rectangle, font
//! size and text colour; the music region renders a scrolling lyrics view.

use crate::anyhow;
use crate::config::{
    CaptionMode, Config, RegionConfig, RegionKey, DEFAULT_BACKGROUND_COLOR, DEFAULT_BACKGROUND_OPACITY,
    DEFAULT_SHADOW_BLUR, DEFAULT_SHADOW_COLOR, DEFAULT_SHADOW_OFFSET_X, DEFAULT_SHADOW_OFFSET_Y,
    DEFAULT_SHADOW_OPACITY,
};
use crate::error::{Context, Result};
use crate::font::load_font_collection;
use crate::music::{focus_slot, LyricFrame};
use crate::protocol::{CaptionEvent, MusicCue, MusicState};
use std::ffi::c_void;
use std::mem::size_of;
use std::path::Path;
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::{
    COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM,
};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT, D2D_RECT_F,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, D2D1_DRAW_TEXT_OPTIONS_NONE, D2D1_FACTORY_TYPE_SINGLE_THREADED,
    D2D1_FEATURE_LEVEL_DEFAULT, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_RENDER_TARGET_PROPERTIES,
    D2D1_RENDER_TARGET_TYPE_DEFAULT, D2D1_RENDER_TARGET_USAGE_NONE, D2D1_ROUNDED_RECT,
    D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE, ID2D1DCRenderTarget, ID2D1Factory, ID2D1SolidColorBrush,
};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL,
    DWRITE_FONT_WEIGHT, DWRITE_FONT_WEIGHT_BOLD, DWRITE_FONT_WEIGHT_NORMAL,
    DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_LINE_SPACING_METHOD_UNIFORM,
    DWRITE_PARAGRAPH_ALIGNMENT_NEAR, DWRITE_TEXT_ALIGNMENT, DWRITE_TEXT_ALIGNMENT_CENTER,
    DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TEXT_METRICS, DWRITE_TRIMMING,
    DWRITE_TRIMMING_GRANULARITY_CHARACTER,
    DWRITE_WORD_WRAPPING_WRAP, DWriteCreateFactory, IDWriteFactory, IDWriteFontCollection,
    IDWriteTextFormat, IDWriteTextLayout,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION,
    CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC,
    GetMonitorInfoW, HGDIOBJ, MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromPoint,
    ReleaseDC, SelectObject,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForSystem;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, CS_HREDRAW, CS_VREDRAW, DefWindowProcW, HTTRANSPARENT,
    HWND_TOPMOST, IDC_ARROW, LoadCursorW, MA_NOACTIVATE, PostQuitMessage, RegisterClassExW,
    SWP_NOACTIVATE, SWP_NOOWNERZORDER, SWP_SHOWWINDOW, SW_HIDE, SetWindowPos,
    ShowWindow, ULW_ALPHA, UpdateLayeredWindow, WM_DESTROY, WM_ERASEBKGND, WM_MOUSEACTIVATE,
    WM_NCHITTEST, WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};
use windows_numerics::{Matrix3x2, Vector2};

const CLASS_NAME: &str = "VeyraSubOverlayClass";

/// Text of one talk / npc / fallback caption card (or one music cue line pair).
#[derive(Clone, Debug, PartialEq)]
pub struct CaptionContent {
    pub label: &'static str,
    pub main: String,
    pub secondary: Option<String>,
}

/// Apply the user's display mode to one recognised cue.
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

/// Compute the physical-pixel window rectangle for a logical region inside
/// the primary monitor work area. The region is scaled by `dpi / 96`, clamped
/// to the work area and nudged inside so it is always fully visible.
pub fn region_rect_px(region: &RegionConfig, work: &RECT, scale: f32) -> (i32, i32, i32, i32) {
    let work_w = (work.right - work.left).max(1) as f32;
    let work_h = (work.bottom - work.top).max(1) as f32;
    let scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    let w = (region.width * scale).round().clamp(1.0, work_w);
    let h = (region.height * scale).round().clamp(1.0, work_h);
    let x = (region.x * scale).round().clamp(0.0, (work_w - w).max(0.0));
    let y = (region.y * scale).round().clamp(0.0, (work_h - h).max(0.0));
    (work.left + x as i32, work.top + y as i32, w as i32, h as i32)
}

fn parse_hex_color(hex: &str) -> Option<(f32, f32, f32)> {
    let s = hex.trim().strip_prefix('#')?;
    if s.len() != 6 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let r = u8::from_str_radix(&s[0..2], 16).ok()?;
    let g = u8::from_str_radix(&s[2..4], 16).ok()?;
    let b = u8::from_str_radix(&s[4..6], 16).ok()?;
    Some((r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0))
}

fn region_rgb(region: &RegionConfig) -> (f32, f32, f32) {
    parse_hex_color(&region.color).unwrap_or((1.0, 1.0, 1.0))
}

fn color(rgb: (f32, f32, f32), alpha: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F { r: rgb.0, g: rgb.1, b: rgb.2, a: alpha.clamp(0.0, 1.0) }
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
pub fn card_background_color(rc: &RegionConfig) -> D2D1_COLOR_F {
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
/// (96-DPI) pixels. `alpha` is the absolute brush alpha for this sample and
/// already includes `shadow_opacity`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ShadowSample {
    pub dx: f32,
    pub dy: f32,
    pub alpha: f32,
}

/// Soft-shadow samples for a region.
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

    // More ring samples for a wider radius keep the falloff smooth instead of
    // showing separate ghost copies. blur == 0 still yields the centre plus
    // four coincident samples, so an enabled shadow always has >= 5 samples.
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

/// Soft shadow for one card draw: pre-built brush + samples shared by every
/// text layout of that card (caption label/main/secondary, music lyric lines,
/// neighbours, placeholder and title).
struct TextShadow {
    rgb: (f32, f32, f32),
    samples: Vec<ShadowSample>,
    scale: f32,
    brush: Option<ID2D1SolidColorBrush>,
}

impl TextShadow {
    fn for_region(rt: &ID2D1DCRenderTarget, rc: &RegionConfig, scale: f32) -> Result<Self> {
        let rgb = shadow_rgb(rc);
        let samples = shadow_samples(rc);
        let brush = if samples.is_empty() {
            None
        } else {
            Some(unsafe {
                rt.CreateSolidColorBrush(&D2D1_COLOR_F { r: rgb.0, g: rgb.1, b: rgb.2, a: 1.0 }, None)?
            })
        };
        Ok(Self { rgb, samples, scale, brush })
    }

    /// Draw the shadow samples first, then the text itself at `(x, y)`.
    fn draw(
        &self,
        rt: &ID2D1DCRenderTarget,
        layout: &IDWriteTextLayout,
        x: f32,
        y: f32,
        text_brush: &ID2D1SolidColorBrush,
    ) {
        self.draw_with_opacity(rt, layout, x, y, text_brush, 1.0);
    }

    /// Draw text and shadow with an extra opacity factor. Used while an old
    /// lyric leaves the top of a roll so its shadow fades with it.
    fn draw_with_opacity(
        &self,
        rt: &ID2D1DCRenderTarget,
        layout: &IDWriteTextLayout,
        x: f32,
        y: f32,
        text_brush: &ID2D1SolidColorBrush,
        opacity: f32,
    ) {
        let opacity = opacity.clamp(0.0, 1.0);
        if opacity <= 0.0 {
            return;
        }
        unsafe {
            if let Some(brush) = &self.brush {
                for sample in &self.samples {
                    brush.SetColor(&D2D1_COLOR_F {
                        r: self.rgb.0,
                        g: self.rgb.1,
                        b: self.rgb.2,
                        a: (sample.alpha * opacity).clamp(0.0, 1.0),
                    });
                    rt.DrawTextLayout(
                        Vector2::new(x + sample.dx * self.scale, y + sample.dy * self.scale),
                        layout,
                        brush,
                        D2D1_DRAW_TEXT_OPTIONS_NONE,
                    );
                }
            }
            if opacity > 0.001 {
                rt.DrawTextLayout(Vector2::new(x, y), layout, text_brush, D2D1_DRAW_TEXT_OPTIONS_NONE);
            }
        }
    }

}

struct RegionWindow {
    hwnd: HWND,
    shown: bool,
    last_rect: (i32, i32, i32, i32),
}

struct BuiltLayout {
    layout: IDWriteTextLayout,
    width: f32,
    height: f32,
}

const NEIGHBOR_SCALE: f32 = 0.72;
const NEIGHBOR_ALPHA: f32 = 0.42;
const FOCUS_ALPHA: f32 = 0.98;
const FOCUS_SECONDARY_ALPHA: f32 = 0.80;

/// Vertical box of one lyric entry in physical pixels. Horizontal placement is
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

    fn lerp(self, other: Self, t: f32) -> Self {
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

/// A fully laid-out lyric entry, always built at highlighted typography so
/// changing size during the roll is a transform and never a reflow.
struct LyricBlock {
    main: BuiltLayout,
    secondary: Option<BuiltLayout>,
    gap: f32,
}

impl LyricBlock {
    fn neighbor_height(&self) -> f32 {
        self.main.height * NEIGHBOR_SCALE
    }

    fn focus_height(&self) -> f32 {
        self.main.height
            + self.secondary.as_ref().map_or(0.0, |sec| self.gap + sec.height)
    }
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
    let mut has_secondary = |slot: usize| -> Option<bool> {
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
        // A hair of slack keeps nominal fit from clipping on sub-pixel DWrite
        // metrics when the column lands exactly on a viewport edge.
        lyric_next_fit_scale(1.0, ratio * 0.995)
    }
}

pub struct Overlay {
    d2d: ID2D1Factory,
    dwrite: IDWriteFactory,
    font_collection: Option<IDWriteFontCollection>,
    font_family: String,
    font_is_bundled: bool,
    dpi_scale: f32,
    work_area: RECT,
    windows: Vec<RegionWindow>,
}

impl Overlay {
    pub fn create(font_path: &Path) -> Result<Self> {
        unsafe {
            let instance = GetModuleHandleW(None).context("GetModuleHandleW")?;
            let hinstance = HINSTANCE(instance.0);
            let class_w = wide(CLASS_NAME);
            let wc = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                style: CS_HREDRAW | CS_VREDRAW,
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
                    return Err(anyhow!("RegisterClassExW: {err}"));
                }
            }

            let ex_style =
                WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
            let mut windows = Vec::with_capacity(RegionKey::ALL.len());
            for key in RegionKey::ALL {
                let title = HSTRING::from(key.window_title());
                let hwnd = CreateWindowExW(
                    ex_style,
                    PCWSTR(class_w.as_ptr()),
                    &title,
                    WS_POPUP,
                    0,
                    0,
                    320,
                    100,
                    None,
                    None,
                    Some(hinstance),
                    None,
                )
                .with_context(|| format!("CreateWindowExW 创建字幕窗口失败（{}）", key.key()))?;
                windows.push(RegionWindow { hwnd, shown: false, last_rect: (0, 0, 0, 0) });
            }

            let d2d: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)
                .context("创建 Direct2D 工厂失败")?;
            let dwrite: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)
                .context("创建 DirectWrite 工厂失败")?;

            let mut font_collection = None;
            let mut font_family = "Microsoft YaHei UI".to_string();
            let mut font_is_bundled = false;
            if font_path.is_file() {
                match load_font_collection(&dwrite, &font_path.to_path_buf()) {
                    Ok(collection) => {
                        let mut index = 0u32;
                        let mut exists = windows::core::BOOL(0);
                        let family_w = wide("Noto Sans SC");
                        if collection.FindFamilyName(PCWSTR(family_w.as_ptr()), &mut index, &mut exists).is_ok()
                            && exists.as_bool()
                        {
                            font_family = "Noto Sans SC".to_string();
                            font_collection = Some(collection);
                            font_is_bundled = true;
                        }
                    }
                    Err(err) => {
                        crate::log_line(&format!("bundled font collection failed, using system font: {err}"));
                    }
                }
            }

            let dpi = GetDpiForSystem();
            let work_area = primary_work_area();
            Ok(Self {
                d2d,
                dwrite,
                font_collection,
                font_family,
                font_is_bundled,
                dpi_scale: dpi as f32 / 96.0,
                work_area,
                windows,
            })
        }
    }

    pub fn font_description(&self) -> String {
        format!("{}（{}）", self.font_family, if self.font_is_bundled { "内置字体" } else { "系统回退" })
    }

    /// Logical (96-DPI) size of the primary monitor work area, exposed to the
    /// settings page as `work_area`.
    pub fn work_area_logical(&self) -> (u32, u32) {
        let scale = if self.dpi_scale > 0.0 { self.dpi_scale } else { 1.0 };
        let w = ((self.work_area.right - self.work_area.left) as f32 / scale).round();
        let h = ((self.work_area.bottom - self.work_area.top) as f32 / scale).round();
        (w.max(1.0) as u32, h.max(1.0) as u32)
    }

    #[cfg(test)]
    #[allow(dead_code)]
    pub fn dpi_scale(&self) -> f32 {
        self.dpi_scale
    }

    pub fn hide_all(&mut self) {
        for key in RegionKey::ALL {
            self.hide_region(key);
        }
    }

    /// Position all three windows at their configured region even while they
    /// are hidden, so `EnumWindows` + `GetWindowRect` sees the real geometry
    /// from startup (and after every config change). Never shows a hidden
    /// window: `SetWindowPos` is called without `SWP_SHOWWINDOW`.
    pub fn sync_layout(&mut self, cfg: &Config) {
        for key in RegionKey::ALL {
            let index = key.index();
            let rect = region_rect_px(cfg.region(key), &self.work_area, self.dpi_scale);
            let win = &mut self.windows[index];
            if win.last_rect == rect {
                continue;
            }
            let result = unsafe {
                SetWindowPos(
                    win.hwnd,
                    Some(HWND_TOPMOST),
                    rect.0,
                    rect.1,
                    rect.2,
                    rect.3,
                    SWP_NOACTIVATE | SWP_NOOWNERZORDER,
                )
            };
            match result {
                Ok(()) => win.last_rect = rect,
                Err(err) => crate::log_line(&format!("定位隐藏字幕窗口失败（{}）：{err}", key.key())),
            }
        }
    }

    pub fn hide_region(&mut self, key: RegionKey) {
        let win = &mut self.windows[key.index()];
        if win.shown {
            unsafe {
                let _ = ShowWindow(win.hwnd, SW_HIDE);
            }
            win.shown = false;
        }
    }

    /// Render a caption card (talk / npc / music-fallback) into one region.
    pub fn render_caption(&mut self, region: RegionKey, content: &CaptionContent, cfg: &Config, alpha: f32) -> Result<()> {
        if alpha <= 0.0 {
            self.hide_region(region);
            return Ok(());
        }
        let rc = cfg.region(region).clone();
        let rect = region_rect_px(&rc, &self.work_area, self.dpi_scale);
        let index = region.index();
        self.prepare_window(index, rect)?;
        let win = &self.windows[index];
        self.paint_surface(win, alpha, |rt, w, h| self.draw_caption(rt, w, h, content, &rc))
    }

    /// Render the rolling lyrics view into the music region. The queue and
    /// roll progress come from `MusicController::lyric_frame`; `cfg` supplies
    /// the visible line count (`regions.music.lyric_lines`).
    pub fn render_music(&mut self, music: &MusicState, frame: &LyricFrame<'_>, cfg: &Config, alpha: f32) -> Result<()> {
        if alpha <= 0.0 {
            self.hide_region(RegionKey::Music);
            return Ok(());
        }
        let rc = cfg.region(RegionKey::Music).clone();
        let rect = region_rect_px(&rc, &self.work_area, self.dpi_scale);
        let index = RegionKey::Music.index();
        self.prepare_window(index, rect)?;
        let win = &self.windows[index];
        self.paint_surface(win, alpha, |rt, w, h| self.draw_music(rt, w, h, music, frame, cfg.mode, &rc))
    }

    fn prepare_window(&mut self, index: usize, rect: (i32, i32, i32, i32)) -> Result<()> {
        let win = &mut self.windows[index];
        let changed = win.last_rect != rect;
        if !win.shown || changed {
            unsafe {
                SetWindowPos(
                    win.hwnd,
                    Some(HWND_TOPMOST),
                    rect.0,
                    rect.1,
                    rect.2,
                    rect.3,
                    SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_SHOWWINDOW,
                )?;
            }
            win.last_rect = rect;
            win.shown = true;
        }
        Ok(())
    }

    fn make_format(
        &self,
        size: f32,
        weight: DWRITE_FONT_WEIGHT,
        alignment: DWRITE_TEXT_ALIGNMENT,
    ) -> Result<IDWriteTextFormat> {
        unsafe {
            let family = wide(&self.font_family);
            let fmt = self.dwrite.CreateTextFormat(
                PCWSTR(family.as_ptr()),
                self.font_collection.as_ref(),
                weight,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                size,
                w!("zh-CN"),
            )?;
            fmt.SetTextAlignment(alignment)?;
            fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_NEAR)?;
            fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_WRAP)?;
            Ok(fmt)
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn build_layout(
        &self,
        text: &str,
        size: f32,
        weight: DWRITE_FONT_WEIGHT,
        max_width: f32,
        max_height: f32,
        centered: bool,
    ) -> Result<BuiltLayout> {
        unsafe {
            let fmt = self.make_format(
                size,
                weight,
                if centered { DWRITE_TEXT_ALIGNMENT_CENTER } else { DWRITE_TEXT_ALIGNMENT_LEADING },
            )?;
            let line_height = (size * 1.34).max(1.0);
            fmt.SetLineSpacing(DWRITE_LINE_SPACING_METHOD_UNIFORM, line_height, size * 1.04)?;
            let units = wide(text);
            let layout = self.dwrite.CreateTextLayout(&units, &fmt, max_width, max_height)?;
            let ellipsis = self.dwrite.CreateEllipsisTrimmingSign(&fmt)?;
            let trimming = DWRITE_TRIMMING {
                granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                delimiter: 0,
                delimiterCount: 0,
            };
            layout.SetTrimming(&trimming, &ellipsis)?;
            let mut metrics = DWRITE_TEXT_METRICS::default();
            layout.GetMetrics(&mut metrics)?;
            Ok(BuiltLayout { layout, width: metrics.width, height: metrics.height.min(max_height) })
        }
    }

    /// Common Direct2D surface plumbing: create a 32-bit premultiplied DIB,
    /// bind a DC render target, let the caller draw, then present the bitmap
    /// through UpdateLayeredWindow with the global fade alpha.
    fn paint_surface<F>(&self, win: &RegionWindow, alpha: f32, draw: F) -> Result<()>
    where
        F: FnOnce(&ID2D1DCRenderTarget, f32, f32) -> Result<()>,
    {
        let (dst_x, dst_y, width, height) = win.last_rect;
        let w = width.max(1);
        let h = height.max(1);
        let hwnd = win.hwnd;
        unsafe {
            let memdc = CreateCompatibleDC(None);
            if memdc.is_invalid() {
                return Err(anyhow!("CreateCompatibleDC 失败"));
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
                    return Err(anyhow!("CreateDIBSection 失败：{e}"));
                }
            };
            let old = SelectObject(memdc, HGDIOBJ(hbmp.0));
            let drawn: Result<()> = (|| {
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
                let rt: ID2D1DCRenderTarget = self.d2d.CreateDCRenderTarget(&props)?;
                let bind_rect = RECT { left: 0, top: 0, right: w, bottom: h };
                rt.BindDC(memdc, &bind_rect)?;
                let _ = rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
                rt.BeginDraw();
                let transparent = D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.0 };
                let _ = rt.Clear(Some(&transparent));
                draw(&rt, w as f32, h as f32)?;
                rt.EndDraw(None, None).map_err(|e| anyhow!("Direct2D EndDraw 失败：{e}"))?;
                Ok(())
            })();
            let result = match drawn {
                Err(err) => Err(err),
                Ok(()) => {
                    let screen_dc = GetDC(None);
                    let dst = POINT { x: dst_x, y: dst_y };
                    let size = SIZE { cx: w, cy: h };
                    let src = POINT { x: 0, y: 0 };
                    let blend = BLENDFUNCTION {
                        BlendOp: AC_SRC_OVER as u8,
                        BlendFlags: 0,
                        SourceConstantAlpha: (alpha.clamp(0.0, 1.0) * 255.0).round() as u8,
                        AlphaFormat: AC_SRC_ALPHA as u8,
                    };
                    let update = UpdateLayeredWindow(
                        hwnd,
                        Some(screen_dc),
                        Some(&dst),
                        Some(&size),
                        Some(memdc),
                        Some(&src),
                        COLORREF(0),
                        Some(&blend),
                        ULW_ALPHA,
                    );
                    let _ = ReleaseDC(None, screen_dc);
                    match update {
                        Ok(()) => Ok(()),
                        Err(e) => Err(anyhow!("UpdateLayeredWindow 失败：{e}")),
                    }
                }
            };
            let _ = SelectObject(memdc, old);
            let _ = DeleteObject(HGDIOBJ(hbmp.0));
            let _ = DeleteDC(memdc);
            result
        }
    }

    fn draw_card_background(
        &self,
        rt: &ID2D1DCRenderTarget,
        w: f32,
        h: f32,
        scale: f32,
        rc: &RegionConfig,
    ) -> Result<()> {
        unsafe {
        let radius = (18.0 * scale).min(w / 2.0).min(h / 2.0);
        let card = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F { left: 0.0, top: 0.0, right: w, bottom: h },
            radiusX: radius,
            radiusY: radius,
        };
        // Region style: background_color + background_opacity (was a fixed
        // near-black 0.76 before 0.3.0). The faint white border is unchanged.
        let bg = rt.CreateSolidColorBrush(&card_background_color(rc), None)?;
        rt.FillRoundedRectangle(&card, &bg);
        let border = rt.CreateSolidColorBrush(&D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 0.10 }, None)?;
        rt.DrawRoundedRectangle(&card, &border, 1.0 * scale, None);
        Ok(())
        }
    }

    fn draw_caption(
        &self,
        rt: &ID2D1DCRenderTarget,
        w: f32,
        h: f32,
        content: &CaptionContent,
        rc: &RegionConfig,
    ) -> Result<()> {
        unsafe {
        let scale = self.dpi_scale;
        let rgb = region_rgb(rc);
        self.draw_card_background(rt, w, h, scale, rc)?;
        let shadow = TextShadow::for_region(rt, rc, scale)?;

        let pad_x = (30.0 * scale).min(w * 0.10).max(4.0);
        let pad_y = (17.0 * scale).min(h * 0.09).max(3.0);
        let text_w = (w - 2.0 * pad_x).max(40.0);
        let label_size = (13.0 * scale).max(9.0);
        let label_line = label_size * 1.45;
        let gap_label = 7.0 * scale;
        let gap_text = 9.0 * scale;
        let pill_h = label_line + 2.0 * scale;
        let pill_w = {
            let label_layout = self.build_layout(content.label, label_size, DWRITE_FONT_WEIGHT_SEMI_BOLD, text_w, label_line + 2.0, false)?;
            let width = label_layout.width + 18.0 * scale;
            // Accent label pill, tinted with the region colour.
            let pill = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: pad_x,
                    top: pad_y,
                    right: pad_x + width,
                    bottom: pad_y + pill_h,
                },
                radiusX: pill_h / 2.0,
                radiusY: pill_h / 2.0,
            };
            let pill_brush = rt.CreateSolidColorBrush(&color(rgb, 0.17), None)?;
            rt.FillRoundedRectangle(&pill, &pill_brush);
            let accent_brush = rt.CreateSolidColorBrush(&color(rgb, 1.0), None)?;
            shadow.draw(rt, &label_layout.layout, pad_x + 9.0 * scale, pad_y + 1.0 * scale, &accent_brush);
            width
        };
        let _ = pill_w;

        // Build main/secondary layouts and shrink until they fit the region.
        // Strategy mirrors the old single-window card: secondary lines 2 -> 1
        // -> drop, main lines 3 -> 2 -> 1, then a bounded font shrink.
        let mut main_lines = 3u32;
        let mut sec_lines = 2u32;
        let mut allow_sec = content.secondary.is_some();
        let mut fit = 1.0f32;
        let mut main_size;
        let mut sec_size;
        let mut main_layout;
        let mut secondary_layout;
        loop {
            main_size = (rc.font_size * scale * fit).max(8.0);
            sec_size = (main_size * 0.72).max(8.0 * scale);
            let main_line_h = main_size * 1.34;
            let sec_line_h = sec_size * 1.34;
            main_layout = self.build_layout(
                &content.main,
                main_size,
                DWRITE_FONT_WEIGHT_BOLD,
                text_w,
                main_line_h * main_lines as f32 + 2.0,
                true,
            )?;
            secondary_layout = if allow_sec {
                match &content.secondary {
                    Some(text) => Some(self.build_layout(
                        text,
                        sec_size,
                        DWRITE_FONT_WEIGHT_NORMAL,
                        text_w,
                        sec_line_h * sec_lines as f32 + 2.0,
                        true,
                    )?),
                    None => None,
                }
            } else {
                None
            };
            let main_h = main_layout.height;
            let sec_h = secondary_layout.as_ref().map(|s| s.height);
            let needed = pad_y * 2.0
                + pill_h
                + gap_label
                + main_h
                + sec_h.map_or(0.0, |sh| gap_text + sh);
            if needed <= h || fit <= 0.56 {
                break;
            }
            if secondary_layout.is_some() && sec_lines > 1 {
                sec_lines -= 1;
                continue;
            }
            if secondary_layout.is_some() {
                allow_sec = false;
                continue;
            }
            if main_lines > 1 {
                main_lines -= 1;
                continue;
            }
            fit = (fit - 0.08).max(0.55);
            main_lines = 1;
            sec_lines = 1;
            allow_sec = content.secondary.is_some();
        }

        let main_h = main_layout.height;
        let main_brush = rt.CreateSolidColorBrush(&color(rgb, 0.98), None)?;
        let sec_brush = rt.CreateSolidColorBrush(&color(rgb, 0.80), None)?;
        let text_y = pad_y + pill_h + gap_label;
        shadow.draw(rt, &main_layout.layout, pad_x, text_y, &main_brush);
        if let Some(sec) = &secondary_layout {
            let sec_y = text_y + main_h + gap_text;
            shadow.draw(rt, &sec.layout, pad_x, sec_y, &sec_brush);
        }
        Ok(())
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn build_lyric_blocks(
        &self,
        slots: &[Option<MusicCue>],
        mode: CaptionMode,
        main_fs: f32,
        sec_fs: f32,
        text_w: f32,
        main_max: f32,
        sec_max: f32,
        gap: f32,
    ) -> Result<Vec<Option<LyricBlock>>> {
        let mut blocks = Vec::with_capacity(slots.len());
        // One block per buffer slot, including `None` padding: draw_music
        // indexes blocks by the original slot number and lyric_slot_layout
        // reserves the last slot as the hidden lookahead. Dropping empty
        // slots here would shift the focus row and let the hidden-slot rule
        // push the current cue out of the viewport.
        for slot in slots {
            let Some(cue) = slot else {
                blocks.push(None);
                continue;
            };
            let Some(lines) = compose_lyric(cue, mode) else {
                blocks.push(None);
                continue;
            };
            // Main and translation share one full-size layout for the whole
            // roll. Neighbour emphasis only scales this layout with a render
            // transform, so line breaks never change mid-animation.
            let main = self.build_layout(
                &lines.main,
                main_fs,
                DWRITE_FONT_WEIGHT_BOLD,
                text_w,
                main_max,
                true,
            )?;
            let secondary = match lines.secondary.as_deref() {
                Some(text) => Some(self.build_layout(
                    text,
                    sec_fs,
                    DWRITE_FONT_WEIGHT_NORMAL,
                    text_w,
                    sec_max,
                    true,
                )?),
                None => None,
            };
            blocks.push(Some(LyricBlock { main, secondary, gap }));
        }
        Ok(blocks)
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_lyric_block(
        &self,
        rt: &ID2D1DCRenderTarget,
        shadow: &TextShadow,
        rgb: (f32, f32, f32),
        pad_x: f32,
        text_w: f32,
        block: &LyricBlock,
        rect: LyricBox,
        emphasis: f32,
        exit_fade: f32,
    ) -> Result<()> {
        let e = emphasis.clamp(0.0, 1.0);
        let fade = exit_fade.clamp(0.0, 1.0);
        if fade <= 0.0 {
            return Ok(());
        }
        let s = lyric_role_scale(e);
        let main_h = block.main.height * s;
        let sec_state = block
            .secondary
            .as_ref()
            .filter(|_| e > 0.001)
            .map(|sec| {
                let sec_scale = s * e;
                (sec, sec_scale, sec.height * sec_scale, block.gap * e)
            });
        let content_h = main_h + sec_state.as_ref().map_or(0.0, |(_, _, sec_h, gap)| sec_h + gap);
        let content_top = rect.center_y() - content_h / 2.0;
        let col_cx = pad_x + text_w / 2.0;
        unsafe {
            let main_brush = rt.CreateSolidColorBrush(&color(rgb, lyric_main_alpha(e) * fade), None)?;
            let main_tx = col_cx - s * col_cx;
            rt.SetTransform(&Matrix3x2 {
                M11: s,
                M12: 0.0,
                M21: 0.0,
                M22: s,
                M31: main_tx,
                M32: content_top,
            });
            shadow.draw_with_opacity(rt, &block.main.layout, pad_x, 0.0, &main_brush, fade);
            if let Some((sec, sec_scale, _, gap)) = sec_state {
                let sec_alpha = FOCUS_SECONDARY_ALPHA * e * fade;
                if sec_alpha > 0.001 {
                    let sec_brush = rt.CreateSolidColorBrush(&color(rgb, sec_alpha), None)?;
                    let sec_tx = col_cx - sec_scale * col_cx;
                    rt.SetTransform(&Matrix3x2 {
                        M11: sec_scale,
                        M12: 0.0,
                        M21: 0.0,
                        M22: sec_scale,
                        M31: sec_tx,
                        M32: content_top + main_h + gap,
                    });
                    shadow.draw_with_opacity(rt, &sec.layout, pad_x, 0.0, &sec_brush, fade);
                }
            }
            // Never leak a row transform into later cards or clips.
            rt.SetTransform(&Matrix3x2 {
                M11: 1.0,
                M12: 0.0,
                M21: 0.0,
                M22: 1.0,
                M31: 0.0,
                M32: 0.0,
            });
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_music(
        &self,
        rt: &ID2D1DCRenderTarget,
        w: f32,
        h: f32,
        music: &MusicState,
        frame: &LyricFrame<'_>,
        mode: CaptionMode,
        rc: &RegionConfig,
    ) -> Result<()> {
        unsafe {
        let scale = self.dpi_scale;
        let rgb = region_rgb(rc);
        self.draw_card_background(rt, w, h, scale, rc)?;
        let shadow = TextShadow::for_region(rt, rc, scale)?;

        let pad_x = (30.0 * scale).min(w * 0.08).max(6.0);
        let pad_y = (17.0 * scale).min(h * 0.08).max(4.0);
        let text_w = (w - 2.0 * pad_x).max(40.0);
        let label_size = (13.0 * scale).max(9.0);
        let label_line = label_size * 1.45;
        let label_layout = self.build_layout("音乐", label_size, DWRITE_FONT_WEIGHT_SEMI_BOLD, text_w, label_line + 2.0, false)?;
        let pill_h = label_line + 2.0 * scale;
        let pill_w = label_layout.width + 18.0 * scale;
        let pill = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F { left: pad_x, top: pad_y, right: pad_x + pill_w, bottom: pad_y + pill_h },
            radiusX: pill_h / 2.0,
            radiusY: pill_h / 2.0,
        };
        let pill_brush = rt.CreateSolidColorBrush(&color(rgb, 0.17), None)?;
        rt.FillRoundedRectangle(&pill, &pill_brush);
        let accent_brush = rt.CreateSolidColorBrush(&color(rgb, 1.0), None)?;
        shadow.draw(rt, &label_layout.layout, pad_x + 9.0 * scale, pad_y + 1.0 * scale, &accent_brush);

        // Minor title · artist line beside the pill.
        let title = match (music.title.trim(), music.artist.trim()) {
            ("", "") => String::new(),
            (title, "") => title.to_string(),
            ("", artist) => artist.to_string(),
            (title, artist) => format!("{title} · {artist}"),
        };
        if !title.is_empty() {
            let title_x = pad_x + pill_w + 10.0 * scale;
            let title_w = (w - pad_x - title_x).max(10.0);
            let title_layout = self.build_layout(&title, label_size, DWRITE_FONT_WEIGHT_NORMAL, title_w, label_line + 2.0, false)?;
            let title_brush = rt.CreateSolidColorBrush(&color(rgb, 0.62), None)?;
            shadow.draw(rt, &title_layout.layout, title_x, pad_y + 1.0 * scale, &title_brush);
        }

        let main_fs = rc.font_size * scale;
        let sec_fs = main_fs * 0.66;
        let main_line_h = main_fs * 1.34;
        let sec_line_h = sec_fs * 1.34;
        let lyrics_top = pad_y + pill_h + 8.0 * scale;
        let lyrics_bottom = h - pad_y;
        let lyrics_center = (lyrics_top + lyrics_bottom) / 2.0;
        let lyric_h = (lyrics_bottom - lyrics_top).max(1.0);

        if let Some(message) = music_placeholder(music, mode) {
            let size = (main_fs * 0.82).max(12.0);
            let layout = self.build_layout(message, size, DWRITE_FONT_WEIGHT_NORMAL, text_w, size * 1.34 * 1.3, true)?;
            let brush = rt.CreateSolidColorBrush(&color(rgb, 0.52), None)?;
            let y = lyrics_center - layout.height / 2.0;
            shadow.draw(rt, &layout.layout, pad_x, y, &brush);
            return Ok(());
        }

        // Visible entries = configured N; controller buffer includes one extra
        // hidden slot, so total slots are N + 1.
        let visible_lines = frame.slots.len().saturating_sub(1).max(1);
        let focus = focus_slot(visible_lines);
        let base_pair_gap = 4.0 * scale;
        let any_secondary = frame.slots.iter().flatten().any(|cue| {
            compose_lyric(cue, mode).is_some_and(|lines| lines.secondary.is_some())
        });
        let (main_max, sec_max) = if any_secondary {
            (
                (lyric_h * 0.68).max(main_line_h),
                (lyric_h * 0.32 - base_pair_gap).max(sec_line_h),
            )
        } else {
            (lyric_h.max(main_line_h), sec_line_h)
        };
        // A column that cannot fit N visible entries in the lyrics viewport
        // shrinks its typography uniformly (down to the preview's 34% floor)
        // instead of clipping the outer neighbours. The factor is computed
        // from nominal role line heights (focused main + its translation when
        // present, one line per neighbour), never from wrapped layout
        // heights, so long lines that wrap keep the same font size. Both the
        // resting source layout and the post-roll destination use this same
        // factor, so starting/ending a scroll never changes font size.
        let typography_scale = lyric_adaptive_scale(
            frame.slots,
            mode,
            focus,
            main_line_h,
            sec_line_h,
            base_pair_gap,
            8.0 * scale,
            lyrics_top,
            lyrics_center,
            lyrics_bottom,
        );
        let blocks = self.build_lyric_blocks(
            frame.slots,
            mode,
            main_fs * typography_scale,
            sec_fs * typography_scale,
            text_w,
            main_max,
            sec_max,
            base_pair_gap * typography_scale,
        )?;

        // Resting layout: all source slots. The hidden last slot is pushed
        // below the viewport by `lyric_slot_layout`.
        let role_gap = 8.0 * scale * typography_scale;
        let mut source_heights = vec![None; blocks.len()];
        for (slot, block) in blocks.iter().enumerate() {
            if let Some(block) = block {
                source_heights[slot] = Some(if slot == focus {
                    block.focus_height()
                } else {
                    block.neighbor_height()
                });
            }
        }
        let (source_boxes, _) = lyric_slot_layout(
            &source_heights,
            focus,
            lyrics_center,
            role_gap,
            lyrics_bottom,
            None,
        );

        // During a roll, source row s moves to destination slot s-1. The old
        // top row exits one extra slot above. The appended bottom cue is only
        // installed by the controller after the animation completes.
        let (dest_boxes, exit_box) = if frame.rolling {
            let mut dest_heights = vec![None; blocks.len()];
            for s in 1..blocks.len() {
                if let Some(block) = blocks[s].as_ref() {
                    let dest_slot = s - 1;
                    dest_heights[dest_slot] = Some(if dest_slot == focus {
                        block.focus_height()
                    } else {
                        block.neighbor_height()
                    });
                }
            }
            let exit_h = blocks.get(0).and_then(|b| b.as_ref()).map(LyricBlock::neighbor_height);
            let (boxes, extra) = lyric_slot_layout(
                &dest_heights,
                focus,
                lyrics_center,
                role_gap,
                lyrics_bottom,
                exit_h,
            );
            (boxes, extra)
        } else {
            (Vec::new(), None)
        };

        let progress = frame.progress.clamp(0.0, 1.0);
        let viewport = D2D_RECT_F { left: 0.0, top: lyrics_top, right: w, bottom: lyrics_bottom };
        rt.PushAxisAlignedClip(&viewport, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
        for (slot, block) in blocks.iter().enumerate() {
            let Some(block) = block else { continue };
            let (rect, emphasis, exit_fade) = if frame.rolling {
                let Some(src) = source_boxes.get(slot).copied().flatten() else { continue };
                let dst = if slot == 0 {
                    exit_box
                } else {
                    dest_boxes.get(slot - 1).copied().flatten()
                };
                let Some(dst) = dst else { continue };
                (
                    src.lerp(dst, progress),
                    lyric_emphasis(slot, focus, progress, true),
                    if slot == 0 { 1.0 - progress } else { 1.0 },
                )
            } else {
                let Some(rect) = source_boxes.get(slot).copied().flatten() else { continue };
                (rect, lyric_emphasis(slot, focus, 0.0, false), 1.0)
            };
            if rect.top >= lyrics_bottom || rect.bottom <= lyrics_top {
                continue;
            }
            self.draw_lyric_block(
                rt,
                &shadow,
                rgb,
                pad_x,
                text_w,
                block,
                rect,
                emphasis,
                exit_fade,
            )?;
        }
        rt.PopAxisAlignedClip();
        Ok(())
        }
    }
}

fn primary_work_area() -> RECT {
    unsafe {
        let monitor = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
        let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        if GetMonitorInfoW(monitor, &mut info).as_bool() {
            info.rcWork
        } else {
            RECT { left: 0, top: 0, right: 1920, bottom: 1080 }
        }
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
            WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
            WM_ERASEBKGND => LRESULT(1),
            WM_DESTROY => {
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::MusicCue;

    fn cue(index: i64, original: &str, translation: &str) -> MusicCue {
        MusicCue {
            index,
            start_seconds: 0.0,
            end_seconds: 1.0,
            original: original.into(),
            translation: translation.into(),
        }
    }

    fn snapshot(instrumental: bool, cues: Vec<MusicCue>) -> MusicState {
        MusicState {
            title: "Song".into(),
            artist: "Artist".into(),
            instrumental,
            audio_id: "id".into(),
            current_index: -1,
            cues,
            position_seconds: 0.0,
            playout_us: 0,
            valid_until_us: 0,
        }
    }

    #[test]
    fn lyrics_follow_caption_mode_semantics() {
        let translated = cue(0, "original line", "中文歌词");
        let plain = cue(1, "no translation", "");
        assert_eq!(
            compose_lyric(&translated, CaptionMode::Bilingual),
            Some(LyricLines { main: "中文歌词".into(), secondary: Some("original line".into()) })
        );
        assert_eq!(
            compose_lyric(&plain, CaptionMode::Bilingual),
            Some(LyricLines { main: "no translation".into(), secondary: None })
        );
        assert_eq!(
            compose_lyric(&translated, CaptionMode::SourceOnly),
            Some(LyricLines { main: "original line".into(), secondary: None })
        );
        assert_eq!(
            compose_lyric(&translated, CaptionMode::ZhPriority),
            Some(LyricLines { main: "中文歌词".into(), secondary: None })
        );
        assert_eq!(
            compose_lyric(&plain, CaptionMode::ZhPriority),
            Some(LyricLines { main: "no translation".into(), secondary: None })
        );
        assert_eq!(compose_lyric(&plain, CaptionMode::ZhOnly), None);
        assert_eq!(
            compose_lyric(&translated, CaptionMode::ZhOnly),
            Some(LyricLines { main: "中文歌词".into(), secondary: None })
        );
        // Same text in both languages: no duplicate secondary line.
        let same = cue(2, "same", "same");
        assert_eq!(
            compose_lyric(&same, CaptionMode::Bilingual),
            Some(LyricLines { main: "same".into(), secondary: None })
        );
    }

    #[test]
    fn music_placeholder_covers_instrumental_empty_and_untranslated() {
        let mode = CaptionMode::ZhOnly;
        let untranslated = snapshot(false, vec![cue(0, "hello", "")]);
        assert_eq!(music_placeholder(&untranslated, mode), Some("暂无歌词"));
        assert_eq!(music_placeholder(&untranslated, CaptionMode::Bilingual), None);
        let instrumental = snapshot(true, vec![]);
        assert_eq!(music_placeholder(&instrumental, mode), Some("纯音乐"));
        let empty = snapshot(false, vec![]);
        assert_eq!(music_placeholder(&empty, CaptionMode::SourceOnly), Some("纯音乐"));
        let translated = snapshot(false, vec![cue(0, "hello", "你好")]);
        assert_eq!(music_placeholder(&translated, mode), None);
    }

    #[test]
    fn region_rect_matches_logical_layout_at_100_percent_dpi() {
        let work = RECT { left: 0, top: 0, right: 1920, bottom: 1040 };
        let rc = RegionConfig { x: 48.0, y: 500.0, width: 1270.0, height: 200.0, font_size: 32.0, color: "#FFFFFF".into(), ..RegionConfig::talk_default() };
        assert_eq!(region_rect_px(&rc, &work, 1.0), (48, 500, 1270, 200));
        // 1270 * 1.5 = 1905 is wider than the 1920 work area once x is scaled
        // to 72, so the rect slides left to 15; 750 + 300 exceeds the 1040
        // bottom edge, so it slides up to 740. The size itself is untouched.
        assert_eq!(region_rect_px(&rc, &work, 1.5), (15, 740, 1905, 300));
        // A different work-area origin is respected.
        let shifted = RECT { left: 100, top: 40, right: 2020, bottom: 1080 };
        assert_eq!(region_rect_px(&rc, &shifted, 1.0), (148, 540, 1270, 200));
    }

    #[test]
    fn region_rect_clamps_to_work_area_and_keeps_visible() {
        let work = RECT { left: 0, top: 0, right: 1920, bottom: 1040 };
        // x/y beyond the work area collapse to the right/bottom edge.
        let far = RegionConfig { x: 7000.0, y: 4000.0, width: 1270.0, height: 300.0, font_size: 32.0, color: "#FFFFFF".into(), ..RegionConfig::talk_default() };
        let (x, y, w, h) = region_rect_px(&far, &work, 1.0);
        assert_eq!((x, y, w, h), (1920 - 1270, 1040 - 300, 1270, 300));
        assert!(x + w <= 1920 && y + h <= 1040);
        // An oversized region is clamped to the work area (no overflow).
        let huge = RegionConfig { x: 100.0, y: 100.0, width: 3840.0, height: 2160.0, font_size: 32.0, color: "#FFFFFF".into(), ..RegionConfig::talk_default() };
        assert_eq!(region_rect_px(&huge, &work, 1.0), (0, 0, 1920, 1040));
        // Negative coordinates (unsanitised input) also collapse to 0.
        let negative = RegionConfig { x: -50.0, y: -10.0, width: 400.0, height: 150.0, font_size: 32.0, color: "#FFFFFF".into(), ..RegionConfig::talk_default() };
        assert_eq!(region_rect_px(&negative, &work, 1.0), (0, 0, 400, 150));
        // A tiny/odd DPI scale never panics or produces zero-sized windows.
        let r = region_rect_px(&negative, &work, 0.0);
        assert_eq!(r, (0, 0, 400, 150));
        let r = region_rect_px(&negative, &work, 2.0);
        assert_eq!(r, (0, 0, 800, 300));
    }

    #[test]
    fn hex_colors_are_parsed_with_fallback() {
        assert_eq!(parse_hex_color("#FFE4A3"), Some((1.0, 228.0 / 255.0, 163.0 / 255.0)));
        assert_eq!(parse_hex_color("ff0000"), None);
        assert_eq!(parse_hex_color("#12345"), None);
        assert_eq!(parse_hex_color("#GGGGGG"), None);
        let mut rc = RegionConfig::talk_default();
        rc.color = "#ff0000".into();
        assert_eq!(region_rgb(&rc), (1.0, 0.0, 0.0));
        rc.color = "bogus".into();
        assert_eq!(region_rgb(&rc), (1.0, 1.0, 1.0));
    }

    fn approx(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-4
    }

    fn dist_from_offset(s: &ShadowSample, rc: &RegionConfig) -> f32 {
        (s.dx - rc.shadow_offset_x).hypot(s.dy - rc.shadow_offset_y)
    }

    #[test]
    fn default_region_shadow_has_centre_plus_surrounding_samples() {
        let rc = RegionConfig::talk_default();
        let samples = shadow_samples(&rc);
        assert!(samples.len() >= 5, "at least 5 shadow samples, got {}", samples.len());
        // The first sample is the centre at the configured offset.
        assert!(approx(samples[0].dx, 1.5) && approx(samples[0].dy, 2.0));
        assert!(samples.iter().all(|s| s.alpha.is_finite() && s.alpha > 0.0 && s.alpha <= 1.0));
        // Ring samples surround the offset: they reach left/right/up/down.
        assert!(samples[1..].iter().any(|s| s.dx < samples[0].dx - 0.5));
        assert!(samples[1..].iter().any(|s| s.dx > samples[0].dx + 0.5));
        assert!(samples[1..].iter().any(|s| s.dy < samples[0].dy - 0.5));
        assert!(samples[1..].iter().any(|s| s.dy > samples[0].dy + 0.5));
        // ... and stay inside the blur radius around the offset.
        for s in &samples {
            let d = dist_from_offset(s, &rc);
            assert!(d <= rc.shadow_blur + 1e-3, "sample {s:?} is outside the {}px blur radius", rc.shadow_blur);
        }
        assert!(samples[1..].iter().all(|s| dist_from_offset(s, &rc) > 0.5));
    }

    #[test]
    fn shadow_switch_and_zero_opacity_disable_all_samples() {
        let mut rc = RegionConfig::talk_default();
        rc.shadow_enabled = false;
        assert!(shadow_samples(&rc).is_empty());
        rc.shadow_enabled = true;
        rc.shadow_opacity = 0.0;
        assert!(shadow_samples(&rc).is_empty());
        rc.shadow_opacity = 0.5;
        assert!(!shadow_samples(&rc).is_empty());
    }

    #[test]
    fn larger_blur_spreads_further_and_softens_each_sample() {
        let mut narrow = RegionConfig::talk_default();
        narrow.shadow_blur = 1.0;
        let mut wide = narrow.clone();
        wide.shadow_blur = 16.0;
        let a = shadow_samples(&narrow);
        let b = shadow_samples(&wide);
        assert!(a.len() >= 5 && b.len() >= 5);
        let max_radius = |s: &[ShadowSample]| s.iter().map(|x| dist_from_offset(x, &narrow)).fold(0.0f32, f32::max);
        assert!(max_radius(&b) > max_radius(&a) * 4.0, "blur 16 should spread much wider than blur 1");
        assert!(b[0].alpha < a[0].alpha, "larger blur must soften the centre sample");
        assert!(b[1..].iter().all(|s| s.alpha < a[1].alpha), "ring samples must get softer with blur");
        // More blur also adds ring samples so the wider halo stays smooth.
        assert!(b.len() > a.len());
    }

    #[test]
    fn zero_blur_keeps_five_samples_and_preserves_total_opacity() {
        let mut rc = RegionConfig::talk_default();
        rc.shadow_blur = 0.0;
        rc.shadow_opacity = 0.86;
        let samples = shadow_samples(&rc);
        assert_eq!(samples.len(), 5);
        // All five coincide at the configured offset for a crisp shadow.
        assert!(samples.iter().all(|s| approx(s.dx, 1.5) && approx(s.dy, 2.0)));
        // Combined coverage of coincident samples equals the configured opacity.
        let covered = 1.0 - samples.iter().map(|s| 1.0 - s.alpha).product::<f32>();
        assert!((covered - 0.86).abs() < 1e-4, "combined alpha {covered} != 0.86");
    }

    #[test]
    fn shadow_samples_never_exceed_opacity_for_any_blur() {
        for blur in [0.0f32, 0.5, 2.0, 4.0, 8.0, 12.0, 16.0] {
            for opacity in [0.05f32, 0.5, 0.86, 1.0] {
                let mut rc = RegionConfig::talk_default();
                rc.shadow_blur = blur;
                rc.shadow_opacity = opacity;
                let samples = shadow_samples(&rc);
                assert!(samples.len() >= 5);
                let combined = 1.0 - samples.iter().map(|s| 1.0 - s.alpha).product::<f32>();
                assert!(combined <= opacity + 1e-4, "blur {blur} opacity {opacity}: combined {combined}");
                assert!((combined - opacity).abs() < 1e-3, "blur {blur} opacity {opacity}: combined {combined}");
                assert!(samples.iter().all(|s| s.alpha.is_finite() && s.alpha > 0.0 && s.alpha <= 1.0));
            }
        }
        // opacity 1.0 is fully opaque.
        let mut solid = RegionConfig::talk_default();
        solid.shadow_opacity = 1.0;
        assert!(shadow_samples(&solid).iter().all(|s| (s.alpha - 1.0).abs() < 1e-6));
    }

    #[test]
    fn shadow_and_card_helpers_are_robust_to_bad_and_out_of_range_values() {
        let mut rc = RegionConfig::talk_default();
        rc.shadow_opacity = f32::NAN;
        rc.shadow_blur = f32::NAN;
        rc.shadow_offset_x = f32::INFINITY;
        rc.shadow_offset_y = f32::NEG_INFINITY;
        let samples = shadow_samples(&rc);
        assert!(samples.len() >= 5);
        assert!(samples.iter().all(|s| s.dx.is_finite() && s.dy.is_finite() && s.alpha.is_finite()));
        // Non-finite values fall back to the defaults: offset 1.5 / 2.0 and blur 2.0.
        assert!(approx(samples[0].dx, 1.5) && approx(samples[0].dy, 2.0));
        assert!(samples.iter().all(|s| (s.dx - 1.5).hypot(s.dy - 2.0) <= 2.0 + 1e-3));

        rc.shadow_opacity = 7.0;
        rc.shadow_blur = 99.0;
        rc.shadow_offset_x = -99.0;
        rc.shadow_offset_y = 99.0;
        let clamped = shadow_samples(&rc);
        // blur clamps to 16, offsets to -8..8 → the halo stays within [-24, 24].
        assert!(clamped.iter().all(|s| s.dx >= -24.0 - 1e-3 && s.dx <= 24.0 + 1e-3));
        assert!(clamped.iter().all(|s| s.dy >= -24.0 - 1e-3 && s.dy <= 24.0 + 1e-3));
        assert!(clamped.iter().any(|s| s.dx < -20.0), "offset -8 + blur 16 should reach far left");
        assert!(clamped.iter().any(|s| s.dy > 20.0), "offset 8 + blur 16 should reach far down");
        assert!(clamped.iter().all(|s| s.alpha.is_finite() && s.alpha > 0.0 && s.alpha <= 1.0));
    }

    #[test]
    fn card_background_follows_region_background_color_and_opacity() {
        let rc = RegionConfig::talk_default();
        let bg = card_background_color(&rc);
        assert!((bg.r - 11.0 / 255.0).abs() < 1e-6);
        assert!((bg.g - 14.0 / 255.0).abs() < 1e-6);
        assert!((bg.b - 23.0 / 255.0).abs() < 1e-6);
        assert_eq!(bg.a, 0.76);

        let mut custom = rc.clone();
        custom.background_color = "#ff8000".into();
        custom.background_opacity = 0.25;
        assert_eq!(
            card_background_color(&custom),
            D2D1_COLOR_F { r: 1.0, g: 128.0 / 255.0, b: 0.0, a: 0.25 }
        );

        custom.background_color = "not-a-colour".into();
        custom.background_opacity = 5.0;
        let bg = card_background_color(&custom);
        assert!((bg.r - 11.0 / 255.0).abs() < 1e-6);
        assert!((bg.a - 1.0).abs() < 1e-6);
        custom.background_opacity = f32::NAN;
        assert_eq!(card_background_color(&custom).a, 0.76);
        custom.background_opacity = -1.0;
        assert_eq!(card_background_color(&custom).a, 0.0);
    }

    #[test]
    fn shadow_colour_and_opacity_are_taken_from_the_region() {
        let mut rc = RegionConfig::talk_default();
        assert_eq!(shadow_rgb(&rc), (0.0, 0.0, 0.0));
        rc.shadow_color = "#FF8000".into();
        assert_eq!(shadow_rgb(&rc), (1.0, 128.0 / 255.0, 0.0));
        rc.shadow_color = "nope".into();
        assert_eq!(shadow_rgb(&rc), (0.0, 0.0, 0.0));

        // Total shadow coverage follows the configured opacity.
        let coverage = |opacity: f32| {
            let mut r = RegionConfig::talk_default();
            r.shadow_opacity = opacity;
            let s = shadow_samples(&r);
            1.0 - s.iter().map(|x| 1.0 - x.alpha).product::<f32>()
        };
        assert!((coverage(0.86) - 0.86).abs() < 1e-3);
        assert!(coverage(0.3) < coverage(0.86));
        assert!((coverage(0.3) - 0.3).abs() < 1e-3);
    }

    #[test]
    fn rolling_slot_layout_keeps_extra_hidden_below_viewport_and_focus_centered() {
        // Default geometry: 1270x300 at 100% DPI, current pair 84.08 high,
        // neighbours 34.74, viewport centre/bottom 164.4/283.
        let center = 164.4;
        let bottom = 283.0;
        let gap = 8.0;
        let heights = vec![Some(34.74), Some(84.08), Some(34.74), Some(34.74)];
        let (boxes, _) = lyric_slot_layout(&heights, 1, center, gap, bottom, None);
        let focus = boxes[1].unwrap();
        assert!((focus.center_y() - center).abs() < 1e-3);
        assert!(((focus.top) - (boxes[0].unwrap().bottom + gap)).abs() < 1e-3);
        assert!(((boxes[2].unwrap().top) - (focus.bottom + gap)).abs() < 1e-3);
        let hidden = boxes[3].unwrap();
        assert!(hidden.top > bottom, "hidden +1 must be entirely below the lyrics viewport: {hidden:?}");
        assert!(hidden.bottom > bottom);
        assert!(hidden.height() > 0.0);

        // With only one visible line the hidden entry is still pushed out of
        // the region instead of becoming visible beneath the current line.
        let (one, _) = lyric_slot_layout(&[Some(80.0), Some(34.74)], 0, 150.0, gap, 222.0, None);
        assert!((one[0].unwrap().center_y() - 150.0).abs() < 1e-3);
        assert!(one[1].unwrap().top > 222.0);
    }

    #[test]
    fn sparse_edge_slots_do_not_shift_the_focus_or_hide_visible_neighbours() {
        // Buffer [None, current, next, None] with focus 1: empty padding at
        // both edges must keep the focus on the current row and the next cue
        // visible below it; the last (hidden) slot is still empty.
        let center = 164.4;
        let bottom = 283.0;
        let gap = 8.0;
        let heights = vec![None, Some(84.08), Some(34.74), None];
        let (boxes, _) = lyric_slot_layout(&heights, 1, center, gap, bottom, None);
        let focus = boxes[1].expect("focus row keeps its layout box");
        assert!((focus.center_y() - center).abs() < 1e-3);
        let next = boxes[2].expect("visible neighbour below the focus");
        assert!((next.top - (focus.bottom + gap)).abs() < 1e-3);
        assert!(next.top < bottom, "next row must stay inside the lyrics viewport: {next:?}");
        assert!(boxes[0].is_none() && boxes[3].is_none());
    }

    #[test]
    fn rolling_emphasis_scale_and_alpha_are_continuous_and_monotonic() {
        for progress in [0.0f32, 0.25, 0.5, 0.75, 1.0] {
            let outgoing = lyric_emphasis(1, 1, progress, true);
            let incoming = lyric_emphasis(2, 1, progress, true);
            let other = lyric_emphasis(3, 1, progress, true);
            assert!((outgoing + incoming - 1.0).abs() < 1e-6);
            assert_eq!(other, 0.0);
            assert!(lyric_role_scale(outgoing) >= NEIGHBOR_SCALE - 1e-6);
            assert!(lyric_role_scale(incoming) <= 1.0 + 1e-6);
            assert!(lyric_main_alpha(outgoing) >= NEIGHBOR_ALPHA - 1e-6);
            assert!(lyric_main_alpha(incoming) <= FOCUS_ALPHA + 1e-6);
        }
        assert_eq!(lyric_emphasis(1, 1, 0.0, false), 1.0);
        assert_eq!(lyric_emphasis(2, 1, 0.0, false), 0.0);
        assert_eq!(lyric_role_scale(0.0), NEIGHBOR_SCALE);
        assert_eq!(lyric_role_scale(1.0), 1.0);
        assert_eq!(lyric_main_alpha(0.0), NEIGHBOR_ALPHA);
        assert_eq!(lyric_main_alpha(1.0), FOCUS_ALPHA);
    }

    #[test]
    fn rolling_geometry_moves_every_row_up_and_incoming_hidden_row_enters_from_below() {
        let center = 164.4;
        let bottom = 283.0;
        let gap = 8.0;
        let focus = 1usize;
        let source_heights = vec![Some(34.74), Some(84.08), Some(34.74), Some(34.74)];
        let (source, _) = lyric_slot_layout(&source_heights, focus, center, gap, bottom, None);
        // The destination column is the source shifted one slot up. Destination
        // row 0 is the old current as a small neighbour, row 1 is the incoming
        // current, row 2 is the old hidden row as the bottom neighbour.
        let dest_heights = vec![Some(34.74), Some(84.08), Some(34.74), None];
        let (dest, _) = lyric_slot_layout(&dest_heights, focus, center, gap, bottom, None);
        let exit = {
            let (_, extra) = lyric_slot_layout(&dest_heights, focus, center, gap, bottom, Some(34.74));
            extra.expect("exiting top slot must have a destination above the column")
        };

        // P starts visible and exits above; C shrinks/up; N grows/up into the
        // focus; X starts fully below the viewport and enters the bottom slot.
        for slot in 0..=3usize {
            let src = source[slot].unwrap();
            let dst = if slot == 0 { exit } else { dest[slot - 1].unwrap() };
            assert!(dst.center_y() < src.center_y(), "slot {slot} must move upward: {src:?} -> {dst:?}");
            let mid = src.lerp(dst, 0.5);
            assert!(mid.center_y() < src.center_y() && mid.center_y() > dst.center_y());
        }
        let incoming = source[3].unwrap();
        assert!(incoming.top > bottom, "incoming row starts outside the region");
        let incoming_dest = dest[2].unwrap();
        assert!(incoming_dest.top < bottom && incoming_dest.bottom <= bottom + 1.0);
        assert!((dest[1].unwrap().center_y() - center).abs() < 1e-3);
        assert!((exit.bottom + gap - dest[0].unwrap().top).abs() < 1e-3);

        // At any interpolation progress adjacent source rows do not swap or
        // cross: each upper row stays above its lower neighbour.
        for p in [0.0f32, 0.25, 0.5, 0.75, 1.0] {
            let mut previous_bottom = f32::NEG_INFINITY;
            for slot in 0..=3usize {
                let src = source[slot].unwrap();
                let dst = if slot == 0 { exit } else { dest[slot - 1].unwrap() };
                let rect = src.lerp(dst, p);
                assert!(rect.height() > 0.0);
                assert!(rect.top > previous_bottom, "rows overlap at p={p}, slot={slot}");
                previous_bottom = rect.bottom;
            }
        }
    }

    #[test]
    fn default_size_n7_snapshot_shrinks_all_seven_visible_entries_into_viewport() {
        // Default music region: 1270x300 at 100% DPI (lyrics viewport
        // 45.8..283, centre 164.4), font 36: current bilingual pair 84.08
        // high, each one-line neighbour 34.74, 8px role gap.
        let top = 45.8f32;
        let center = 164.4f32;
        let bottom = 283.0f32;
        let gap = 8.0f32;
        let focus = 3usize;
        let neighbor = 34.74f32;
        let focus_h = 84.08f32;
        let source = vec![
            Some(neighbor),
            Some(neighbor),
            Some(neighbor),
            Some(focus_h),
            Some(neighbor),
            Some(neighbor),
            Some(neighbor),
        ];
        let dest = source.clone();
        let ratio = lyric_fit_ratio(&source, &dest, focus, gap, top, center, bottom);
        assert!(ratio < 1.0, "N=7 cannot keep 1.0 typography in 300px: {ratio}");
        let scale = lyric_next_fit_scale(1.0, ratio);
        assert!(scale >= MIN_LYRIC_FIT_SCALE && scale < 1.0, "adaptive scale {scale}");

        let scaled: Vec<Option<f32>> =
            source.iter().map(|height| height.map(|h| h * scale)).collect();
        let scaled_gap = gap * scale;
        // Full N+1 buffer: the last slot is the hidden lookahead.
        let mut full = scaled.clone();
        full.push(Some(neighbor * scale));
        let (boxes, _) = lyric_slot_layout(&full, focus, center, scaled_gap, bottom, None);
        let focus_box = boxes[focus].expect("focus entry");
        assert!((focus_box.center_y() - center).abs() < 1e-2);
        for (slot, entry) in boxes.iter().take(7).enumerate() {
            let entry = entry.unwrap_or_else(|| panic!("visible N=7 slot {slot} must stay present"));
            assert!(
                entry.top >= top - 1e-2,
                "slot {slot} clipped above viewport: {entry:?}"
            );
            assert!(
                entry.bottom <= bottom + 1e-2,
                "slot {slot} clipped below viewport: {entry:?}"
            );
            if slot > 0 {
                let previous = boxes[slot - 1].unwrap();
                assert!(entry.top > previous.bottom, "slot {slot} overlaps the entry above");
            }
        }

        // The N+1-th buffer slot stays the hidden lookahead below the viewport.
        let hidden = boxes[7].expect("hidden lookahead box");
        assert!(hidden.top > bottom, "hidden lookahead leaked into viewport: {hidden:?}");
    }

    #[test]
    fn default_size_n1_and_n3_keep_original_typography() {
        let top = 45.8f32;
        let center = 164.4f32;
        let bottom = 283.0f32;
        let gap = 8.0f32;
        let neighbor = 34.74f32;
        let focus_h = 84.08f32;

        // N=3: two neighbours and the focused pair fit at 100% typography.
        let focus3 = 1usize;
        let n3 = vec![Some(neighbor), Some(focus_h), Some(neighbor)];
        let n3_dest = vec![Some(neighbor), Some(focus_h), Some(neighbor)];
        let ratio3 = lyric_fit_ratio(&n3, &n3_dest, focus3, gap, top, center, bottom);
        assert_eq!(ratio3, 1.0);
        assert_eq!(lyric_next_fit_scale(1.0, ratio3), 1.0);
        let mut full3: Vec<Option<f32>> = n3.iter().map(|h| h.map(|v| v * ratio3)).collect();
        full3.push(None);
        let (boxes3, _) = lyric_slot_layout(&full3, focus3, center, gap * ratio3, bottom, None);
        assert!((boxes3[1].unwrap().height() - focus_h).abs() < 1e-3);
        assert!(boxes3[0].unwrap().top >= top && boxes3[2].unwrap().bottom <= bottom);

        // N=1: only the focused pair is visible; it stays at 100%.
        let focus1 = 0usize;
        let n1 = vec![Some(focus_h)];
        let n1_dest = vec![Some(focus_h)];
        let ratio1 = lyric_fit_ratio(&n1, &n1_dest, focus1, gap, top, center, bottom);
        assert_eq!(ratio1, 1.0);
        assert_eq!(lyric_next_fit_scale(1.0, ratio1), 1.0);
        let full1 = vec![Some(focus_h), None];
        let (boxes1, _) = lyric_slot_layout(&full1, focus1, center, gap, bottom, None);
        assert!((boxes1[0].unwrap().height() - focus_h).abs() < 1e-3);
    }

    #[test]
    fn default_size_n5_shrinks_to_fit_both_edges_and_destination_drives_fit() {
        let top = 45.8f32;
        let center = 164.4f32;
        let bottom = 283.0f32;
        let gap = 8.0f32;
        let focus = 2usize;
        let neighbor = 34.74f32;
        let focus_h = 84.08f32;
        let n5 = vec![
            Some(neighbor),
            Some(neighbor),
            Some(focus_h),
            Some(neighbor),
            Some(neighbor),
        ];
        let ratio5 = lyric_fit_ratio(&n5, &n5, focus, gap, top, center, bottom);
        assert!(ratio5 > 0.90 && ratio5 < 0.96, "N=5 expected a small shrink, got {ratio5}");
        let scale5 = lyric_next_fit_scale(1.0, ratio5);
        let scaled5: Vec<Option<f32>> =
            n5.iter().map(|height| height.map(|h| h * scale5)).collect();
        let mut full5 = scaled5;
        full5.push(None);
        let (boxes5, _) = lyric_slot_layout(&full5, focus, center, gap * scale5, bottom, None);
        for (slot, entry) in boxes5.iter().take(5).enumerate() {
            let entry = entry.unwrap();
            assert!(
                entry.top >= top - 1e-2 && entry.bottom <= bottom + 1e-2,
                "N=5 slot {slot} cropped: {entry:?}"
            );
        }

        // A resting snapshot that fits on its own still shrinks when its
        // post-roll destination would overflow, so the roll never ducks.
        let short_source = vec![None, Some(focus_h), Some(neighbor), None, None];
        let dest = vec![
            Some(neighbor),
            Some(neighbor),
            Some(focus_h),
            Some(neighbor),
            Some(neighbor),
        ];
        assert_eq!(lyric_fit_ratio(&short_source, &short_source, focus, gap, top, center, bottom), 1.0);
        let combined = lyric_fit_ratio(&short_source, &dest, focus, gap, top, center, bottom);
        assert!(
            (combined - ratio5).abs() < 1e-4,
            "destination layout must drive the shared factor: {combined} vs {ratio5}"
        );

        // Very short cards stop shrinking at the 34% floor.
        let tiny = lyric_fit_ratio(&[Some(focus_h)], &[Some(focus_h)], 0, gap, 150.0, 155.0, 160.0);
        assert!(tiny < MIN_LYRIC_FIT_SCALE);
        assert_eq!(lyric_next_fit_scale(1.0, tiny), MIN_LYRIC_FIT_SCALE);
    }

    #[test]
    fn adaptive_typography_n7_default_fits_all_seven_visible_entries() {
        // 1270x300 at 100% DPI: lyrics viewport 45.8..283, centre 164.4,
        // font 36 -> main line 48.24, secondary line 31.8384, pair gap 4,
        // role gap 8, neighbour main line 48.24 * 0.72 = 34.7328.
        let (top, center, bottom) = (45.8f32, 164.4f32, 283.0f32);
        let main_line_h = 36.0f32 * 1.34;
        let sec_line_h = 36.0f32 * 0.66 * 1.34;
        let pair_gap = 4.0f32;
        let gap = 8.0f32;
        let focus = 3usize;
        // N=7 buffer with one hidden lookahead voice: 8 slots.
        let slots: Vec<Option<MusicCue>> = (0..8)
            .map(|i| Some(cue(i, &format!("Original line {i}"), &format!("译文第 {i} 行"))))
            .collect();
        let scale = lyric_adaptive_scale(
            &slots,
            CaptionMode::Bilingual,
            focus,
            main_line_h,
            sec_line_h,
            pair_gap,
            gap,
            top,
            center,
            bottom,
        );
        assert!(
            scale >= MIN_LYRIC_FIT_SCALE && scale > 0.65 && scale < 0.72,
            "N=7 default should shrink only moderately, got {scale}"
        );

        let neighbor = main_line_h * NEIGHBOR_SCALE * scale;
        let focus_h = (main_line_h + pair_gap + sec_line_h) * scale;
        let heights: Vec<Option<f32>> = (0..8)
            .map(|slot| Some(if slot == focus { focus_h } else { neighbor }))
            .collect();
        // The hidden last slot is still a filled voice.
        assert!(heights[7].is_some());
        let (boxes, _) = lyric_slot_layout(&heights, focus, center, gap * scale, bottom, None);
        assert!((boxes[focus].unwrap().center_y() - center).abs() < 1e-2);
        for (slot, entry) in boxes.iter().take(7).enumerate() {
            let entry = entry.unwrap_or_else(|| panic!("visible slot {slot} missing"));
            assert!(entry.top >= top - 1e-2, "slot {slot} clipped above: {entry:?}");
            assert!(entry.bottom <= bottom + 1e-2, "slot {slot} clipped below: {entry:?}");
            if slot > 0 {
                assert!(entry.top > boxes[slot - 1].unwrap().bottom, "slot {slot} overlaps");
            }
        }
        let hidden = boxes[7].expect("hidden lookahead box");
        assert!(hidden.top > bottom, "lookahead leaked into viewport: {hidden:?}");
    }

    #[test]
    fn adaptive_typography_shrinks_n5_and_keeps_n1_n3_at_full_size() {
        let (top, center, bottom) = (45.8f32, 164.4f32, 283.0f32);
        let main_line_h = 36.0f32 * 1.34;
        let sec_line_h = 36.0f32 * 0.66 * 1.34;
        let (pair_gap, gap) = (4.0f32, 8.0f32);

        // N=5: five visible slots + hidden lookahead.
        let n5: Vec<Option<MusicCue>> = (0..6)
            .map(|i| Some(cue(i, &format!("Line {i}"), "译文一行")))
            .collect();
        let scale5 = lyric_adaptive_scale(
            &n5,
            CaptionMode::Bilingual,
            2,
            main_line_h,
            sec_line_h,
            pair_gap,
            gap,
            top,
            center,
            bottom,
        );
        assert!(scale5 >= MIN_LYRIC_FIT_SCALE && scale5 > 0.90 && scale5 < 0.96, "N=5 scale {scale5}");
        let neighbor = main_line_h * NEIGHBOR_SCALE * scale5;
        let focus_h = (main_line_h + pair_gap + sec_line_h) * scale5;
        let heights5: Vec<Option<f32>> = (0..6)
            .map(|slot| Some(if slot == 2 { focus_h } else { neighbor }))
            .collect();
        let (boxes5, _) = lyric_slot_layout(&heights5, 2, center, gap * scale5, bottom, None);
        for (slot, entry) in boxes5.iter().take(5).enumerate() {
            let entry = entry.unwrap();
            assert!(entry.top >= top - 1e-2 && entry.bottom <= bottom + 1e-2, "slot {slot}: {entry:?}");
        }

        // N=3: visible slots 0..=2 plus hidden lookahead.
        let n3: Vec<Option<MusicCue>> = (0..4)
            .map(|i| Some(cue(i, &format!("Line {i}"), "译文一行")))
            .collect();
        let scale3 = lyric_adaptive_scale(
            &n3,
            CaptionMode::Bilingual,
            1,
            main_line_h,
            sec_line_h,
            pair_gap,
            gap,
            top,
            center,
            bottom,
        );
        assert_eq!(scale3, 1.0, "N=3 default has room for full typography");

        // N=1: target 0, source slots [focus, hidden lookahead].
        let n1: Vec<Option<MusicCue>> =
            (0..2).map(|i| Some(cue(i, "Line", "译文一行"))).collect();
        let scale1 = lyric_adaptive_scale(
            &n1,
            CaptionMode::Bilingual,
            0,
            main_line_h,
            sec_line_h,
            pair_gap,
            gap,
            top,
            center,
            bottom,
        );
        assert_eq!(scale1, 1.0, "N=1 default has room for full typography");
    }

    #[test]
    fn adaptive_typography_ignores_wrapping_but_uses_translation_presence() {
        let (top, center, bottom) = (45.8f32, 164.4f32, 283.0f32);
        let main_line_h = 36.0f32 * 1.34;
        let sec_line_h = 36.0f32 * 0.66 * 1.34;
        let (pair_gap, gap) = (4.0f32, 8.0f32);

        // Same role pattern, very different string lengths: wrapping must not
        // influence the scale (it is derived from nominal role line heights).
        let short: Vec<Option<MusicCue>> = (0..4)
            .map(|i| Some(cue(i, "短", "短译")))
            .collect();
        let long: Vec<Option<MusicCue>> = (0..4)
            .map(|i| {
                Some(cue(
                    i,
                    "An extremely long original lyric line that will certainly wrap several times inside the card",
                    "一段非常长的中文译文，用来确认折行与文本长度不会改变自适应字号的选择",
                ))
            })
            .collect();
        let scale_short = lyric_adaptive_scale(
            &short,
            CaptionMode::Bilingual,
            1,
            main_line_h,
            sec_line_h,
            pair_gap,
            gap,
            top,
            center,
            bottom,
        );
        let scale_long = lyric_adaptive_scale(
            &long,
            CaptionMode::Bilingual,
            1,
            main_line_h,
            sec_line_h,
            pair_gap,
            gap,
            top,
            center,
            bottom,
        );
        assert_eq!(scale_short, 1.0);
        assert_eq!(scale_short, scale_long, "wrapped text must not change font size");

        // SourceOnly never yields a secondary line, so the focused row is
        // shorter and N=7 fits better than with Bilingual's translation row.
        let n7: Vec<Option<MusicCue>> = (0..8)
            .map(|i| Some(cue(i, "Line", "译文一行")))
            .collect();
        let bilingual = lyric_adaptive_scale(
            &n7,
            CaptionMode::Bilingual,
            3,
            main_line_h,
            sec_line_h,
            pair_gap,
            gap,
            top,
            center,
            bottom,
        );
        let source_only = lyric_adaptive_scale(
            &n7,
            CaptionMode::SourceOnly,
            3,
            main_line_h,
            sec_line_h,
            pair_gap,
            gap,
            top,
            center,
            bottom,
        );
        assert!(bilingual < source_only && source_only < 1.0, "{bilingual} vs {source_only}");

        // Untranslated rows under ZhOnly compose to None: they occupy no
        // height at all, so the remaining focus keeps full typography.
        let untranslated: Vec<Option<MusicCue>> = (0..8)
            .map(|i| Some(cue(i, &format!("Original {i}"), "")))
            .collect();
        assert_eq!(
            lyric_adaptive_scale(
                &untranslated,
                CaptionMode::ZhOnly,
                3,
                main_line_h,
                sec_line_h,
                pair_gap,
                gap,
                top,
                center,
                bottom,
            ),
            1.0
        );
    }

    #[test]
    fn adaptive_typography_reserves_destination_layout_for_a_roll() {
        let (top, center, bottom) = (45.8f32, 164.4f32, 283.0f32);
        let main_line_h = 36.0f32 * 1.34;
        let sec_line_h = 36.0f32 * 0.66 * 1.34;
        let (pair_gap, gap) = (4.0f32, 8.0f32);
        // N=5 (focus 2), slots: [None, neighbor, focus, neighbor, None, neighbor].
        // Resting source = None,N,F,N,None fits at 100% (one row on each
        // side); after a roll the destination is N,N,F,None,N and its two
        // rows above the focus would overflow.
        let slots = vec![
            None,
            Some(cue(9, "prev", "上一句译文")),
            Some(cue(10, "focus", "焦点译文")),
            Some(cue(11, "next", "下一句译文")),
            None,
            Some(cue(12, "later", "再下一句译文")),
        ];
        let scale = lyric_adaptive_scale(
            &slots,
            CaptionMode::Bilingual,
            2,
            main_line_h,
            sec_line_h,
            pair_gap,
            gap,
            top,
            center,
            bottom,
        );
        assert!(scale < 1.0, "destination fit must shrink the shared factor: {scale}");
        let neighbor = main_line_h * NEIGHBOR_SCALE * scale;
        let focus_h = (main_line_h + pair_gap + sec_line_h) * scale;
        // Source visible heights (slot index -> height).
        let source = [None, Some(neighbor), Some(focus_h), Some(neighbor), None];
        // Destination after roll: old slot 1 -> 0, 2 -> 1, 3 -> 2 (focus),
        // 4 -> 3, 5 -> 4. Old 2 is now the neighbour in slot 1, old 3 is the
        // focused row, old 5 is the bottom neighbour.
        let dest = [Some(neighbor), Some(neighbor), Some(focus_h), None, Some(neighbor)];
        let mut source_fit: Vec<Option<f32>> = source.to_vec();
        source_fit.push(None);
        let (source_boxes, _) = lyric_slot_layout(&source_fit, 2, center, gap, bottom, None);
        let mut dest_fit = dest.to_vec();
        dest_fit.push(None);
        let (dest_boxes, _) = lyric_slot_layout(&dest_fit, 2, center, gap * scale, bottom, None);
        // At full size the source would fit (sanity for the fixture).
        let source_full = vec![
            None,
            Some(main_line_h * NEIGHBOR_SCALE),
            Some(main_line_h + pair_gap + sec_line_h),
            Some(main_line_h * NEIGHBOR_SCALE),
            None,
            None,
        ];
        let (full_boxes, _) = lyric_slot_layout(&source_full, 2, center, gap, bottom, None);
        assert!(full_boxes
            .iter()
            .flatten()
            .all(|box_| box_.top >= top && box_.bottom <= bottom + 1e-2));
        for slot in 0..5usize {
            match dest_boxes[slot] {
                Some(entry) => {
                    assert!(entry.top >= top - 1e-2 && entry.bottom <= bottom + 1e-2, "dest slot {slot}: {entry:?}");
                }
                None => assert!(dest[slot].is_none(), "dest slot {slot} should be present"),
            }
        }
        // Source rows at the same scaled factor also stay inside the viewport.
        for (slot, height) in source.iter().enumerate() {
            match (height, source_boxes[slot]) {
                (Some(_), Some(entry)) => {
                    assert!(
                        entry.top >= top - 1e-2 && entry.bottom <= bottom + 1e-2,
                        "source slot {slot}: {entry:?}"
                    );
                }
                (Some(_), None) => panic!("source slot {slot} missing"),
                (None, _) => {}
            }
        }
    }
}
