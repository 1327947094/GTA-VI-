//! 叠加层绘制场景：与 Windows 版 `src/overlay.rs` 的 D2D 绘制一一对应，
//! 只是把 `ID2D1DCRenderTarget` / `IDWriteTextLayout` 换成 [`Canvas`] / [`TextLayout`]。
//!
//! `dpi_scale` 在 macOS 恒为 1.0（逻辑点），所以原实现里所有 `* scale` 的
//! 尺寸因子都直接省略；Retina 像素倍率由 [`Canvas`] 的 CTM 负责。

use crate::config::{CaptionMode, RegionConfig};
use crate::music::{focus_slot, LyricFrame};
use crate::protocol::{MusicCue, MusicState};

use crate::font::{FontBook, Weight};
use super::overlay_canvas::{Canvas, TextLayout};
use super::overlay_layout::{
    card_background_color, color, compose_lyric, lyric_adaptive_scale, lyric_emphasis, lyric_main_alpha,
    lyric_role_scale, lyric_slot_layout, music_placeholder, region_rgb, shadow_rgb, shadow_samples, LyricBox,
    Rgba, ShadowSample, FOCUS_SECONDARY_ALPHA,
};
use super::CaptionContent;

/// 一张卡片的文字阴影：颜色 + 采样点（与 Windows `TextShadow` 一致）。
struct ShadowSpec {
    rgb: (f32, f32, f32),
    samples: Vec<ShadowSample>,
}

impl ShadowSpec {
    fn for_region(rc: &RegionConfig) -> Self {
        Self { rgb: shadow_rgb(rc), samples: shadow_samples(rc) }
    }

    /// 先画阴影采样，再在 `(x, y)` 画文字本身。
    fn draw(&self, canvas: &Canvas, layout: &TextLayout, x: f32, y: f32, rgb: (f32, f32, f32), text_alpha: f32) {
        self.draw_with_opacity(canvas, layout, x, y, rgb, text_alpha, 1.0);
    }

    /// 带额外不透明度系数绘制文字与阴影。滚动时离开顶部的旧歌词用它让阴影
    /// 随文字一起淡出：阴影采样 alpha 为 `sample.alpha * opacity`，文字颜色
    /// 仍是调用方给的 `text_alpha`（与 Windows 版逐参数一致）。
    fn draw_with_opacity(
        &self,
        canvas: &Canvas,
        layout: &TextLayout,
        x: f32,
        y: f32,
        rgb: (f32, f32, f32),
        text_alpha: f32,
        opacity: f32,
    ) {
        let opacity = if opacity.is_finite() { opacity.clamp(0.0, 1.0) } else { 0.0 };
        if opacity <= 0.0 {
            return;
        }
        for sample in &self.samples {
            let alpha = (sample.alpha * opacity).clamp(0.0, 1.0);
            if alpha <= 0.0005 {
                continue;
            }
            canvas.draw_layout(layout, x + sample.dx, y + sample.dy, self.rgb, alpha);
        }
        if opacity > 0.001 {
            canvas.draw_layout(layout, x, y, rgb, text_alpha);
        }
    }
}

/// 圆角卡片底 + 1pt 半透明白描边（Windows `draw_card_background`）。
fn draw_card_background(canvas: &Canvas, w: f32, h: f32, rc: &RegionConfig) {
    let radius = 18.0f32.min(w / 2.0).min(h / 2.0);
    canvas.fill_rounded_rect(0.0, 0.0, w, h, radius, card_background_color(rc));
    canvas.stroke_rounded_rect(0.0, 0.0, w, h, radius, 1.0, Rgba::new(1.0, 1.0, 1.0, 0.10));
}

/// 字幕卡片（Talk / Npc / Police）。失败（CoreText 无法创建布局）返回 `None`。
pub fn draw_caption(
    canvas: &Canvas,
    fonts: &FontBook,
    content: &CaptionContent,
    rc: &RegionConfig,
) -> Option<()> {
    let w = canvas.width();
    let h = canvas.height();
    let rgb = region_rgb(rc);
    draw_card_background(canvas, w, h, rc);
    let shadow = ShadowSpec::for_region(rc);

    let pad_x = 30.0f32.min(w * 0.10).max(4.0);
    let pad_y = 17.0f32.min(h * 0.09).max(3.0);
    let text_w = (w - 2.0 * pad_x).max(40.0);
    let label_size = 13.0f32.max(9.0);
    let label_line = label_size * 1.45;
    let gap_label = 7.0f32;
    let gap_text = 9.0f32;
    let pill_h = label_line + 2.0;
    let label_layout =
        TextLayout::build(fonts, content.label, label_size, Weight::SemiBold, text_w, label_line + 2.0, false)?;
    let pill_w = label_layout.width() + 18.0;
    // 以区域颜色着色的标签胶囊。
    canvas.fill_rounded_rect(pad_x, pad_y, pill_w, pill_h, pill_h / 2.0, color(rgb, 0.17));
    shadow.draw(canvas, &label_layout, pad_x + 9.0, pad_y + 1.0, rgb, 1.0);

    // 构建主/次字幕布局并收缩到区域高度内：次行 2 → 1 → 去掉，主行 3 → 2 → 1，
    // 再按 0.08 步长有限缩小字号（下限 0.55），与原 Windows 版策略一致。
    let mut main_lines = 3u32;
    let mut sec_lines = 2u32;
    let mut allow_sec = content.secondary.is_some();
    let mut fit = 1.0f32;
    let mut main_layout;
    let mut secondary_layout;
    loop {
        let main_size = (rc.font_size * fit).max(8.0);
        let sec_size = (main_size * 0.72).max(8.0);
        let main_line_h = main_size * 1.34;
        let sec_line_h = sec_size * 1.34;
        main_layout = TextLayout::build(
            fonts,
            &content.main,
            main_size,
            Weight::Bold,
            text_w,
            main_line_h * main_lines as f32 + 2.0,
            true,
        )?;
        secondary_layout = if allow_sec {
            match &content.secondary {
                Some(text) => Some(TextLayout::build(
                    fonts,
                    text,
                    sec_size,
                    Weight::Normal,
                    text_w,
                    sec_line_h * sec_lines as f32 + 2.0,
                    true,
                )?),
                None => None,
            }
        } else {
            None
        };
        let main_h = main_layout.height();
        let sec_h = secondary_layout.as_ref().map(TextLayout::height);
        let needed = pad_y * 2.0 + pill_h + gap_label + main_h + sec_h.map_or(0.0, |sh| gap_text + sh);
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

    let main_h = main_layout.height();
    let text_y = pad_y + pill_h + gap_label;
    shadow.draw(canvas, &main_layout, pad_x, text_y, rgb, 0.98);
    if let Some(sec) = &secondary_layout {
        let sec_y = text_y + main_h + gap_text;
        shadow.draw(canvas, sec, pad_x, sec_y, rgb, 0.80);
    }
    Some(())
}

/// 音乐歌词区的一个槽位：主行（当前语言）+ 可选译文行，以及两行间距。
struct LyricBlock {
    main: TextLayout,
    secondary: Option<TextLayout>,
    gap: f32,
}

impl LyricBlock {
    /// 非焦点槽位在主行全尺寸基础上的角色高度。
    fn neighbor_height(&self) -> f32 {
        self.main.height() * lyric_role_scale(0.0)
    }

    /// 焦点槽位完整块高度（主行 + 译文行 + 行间 gap）。
    fn focus_height(&self) -> f32 {
        self.main.height()
            + self.secondary.as_ref().map_or(0.0, |sec| self.gap + sec.height())
    }
}

#[allow(clippy::too_many_arguments)]
fn build_lyric_blocks(
    fonts: &FontBook,
    slots: &[Option<MusicCue>],
    mode: CaptionMode,
    main_fs: f32,
    sec_fs: f32,
    text_w: f32,
    main_max: f32,
    sec_max: f32,
    gap: f32,
) -> Option<Vec<Option<LyricBlock>>> {
    let mut blocks = Vec::with_capacity(slots.len());
    // 每个缓冲槽位（包括 None 占位与隐藏的 +1 预读槽）都保留一个块位置：
    // draw_music 按原始槽位下标索引 blocks，lyric_slot_layout 把最后一个槽位
    // 当作隐藏预读槽。这里丢掉空槽位会错位焦点行。
    for slot in slots {
        let Some(cue) = slot else {
            blocks.push(None);
            continue;
        };
        let Some(lines) = compose_lyric(cue, mode) else {
            blocks.push(None);
            continue;
        };
        // 主行与译文行整次滚动共用一个全尺寸布局；相邻行的强调只通过绘制
        // 变换缩放这个布局，所以换行不会在滚动中变化。
        let main = TextLayout::build(fonts, &lines.main, main_fs, Weight::Bold, text_w, main_max, true)?;
        let secondary = match lines.secondary.as_deref() {
            Some(text) => Some(TextLayout::build(fonts, text, sec_fs, Weight::Normal, text_w, sec_max, true)?),
            None => None,
        };
        blocks.push(Some(LyricBlock { main, secondary, gap }));
    }
    Some(blocks)
}

/// 绘制一个歌词槽位（Windows `draw_lyric_block`）。调用前画布已应用视口裁剪。
#[allow(clippy::too_many_arguments)]
fn draw_lyric_block(
    canvas: &Canvas,
    shadow: &ShadowSpec,
    rgb: (f32, f32, f32),
    pad_x: f32,
    text_w: f32,
    block: &LyricBlock,
    rect: LyricBox,
    emphasis: f32,
    exit_fade: f32,
) {
    let e = if emphasis.is_finite() { emphasis.clamp(0.0, 1.0) } else { 0.0 };
    let fade = if exit_fade.is_finite() { exit_fade.clamp(0.0, 1.0) } else { 0.0 };
    if fade <= 0.0 {
        return;
    }
    let s = lyric_role_scale(e);
    let main_h = block.main.height() * s;
    let sec_state = block.secondary.as_ref().filter(|_| e > 0.001).map(|sec| {
        let sec_scale = s * e;
        (sec, sec_scale, sec.height() * sec_scale, block.gap * e)
    });
    let content_h = main_h + sec_state.as_ref().map_or(0.0, |(_, _, sec_h, gap)| sec_h + gap);
    let content_top = rect.center_y() - content_h / 2.0;
    let col_cx = pad_x + text_w / 2.0;

    // 主行：围绕文本列中心缩放，再平移到内容顶部。
    canvas.save();
    let main_brush_alpha = lyric_main_alpha(e) * fade;
    let main_tx = col_cx - s * col_cx;
    canvas.translate(main_tx, content_top);
    canvas.scale(s);
    shadow.draw_with_opacity(canvas, &block.main, pad_x, 0.0, rgb, main_brush_alpha, fade);
    canvas.restore();

    if let Some((sec, sec_scale, _, gap)) = sec_state {
        let sec_alpha = FOCUS_SECONDARY_ALPHA * e * fade;
        if sec_alpha > 0.001 {
            canvas.save();
            let sec_tx = col_cx - sec_scale * col_cx;
            canvas.translate(sec_tx, content_top + main_h + gap);
            canvas.scale(sec_scale);
            shadow.draw_with_opacity(canvas, sec, pad_x, 0.0, rgb, sec_alpha, fade);
            canvas.restore();
        }
    }
}

/// 音乐卡片：标签胶囊、标题·歌手、歌词滚动列 / 占位文案（Windows `draw_music`）。
pub fn draw_music(
    canvas: &Canvas,
    fonts: &FontBook,
    music: &MusicState,
    frame: &LyricFrame<'_>,
    mode: CaptionMode,
    rc: &RegionConfig,
) -> Option<()> {
    let w = canvas.width();
    let h = canvas.height();
    let rgb = region_rgb(rc);
    draw_card_background(canvas, w, h, rc);
    let shadow = ShadowSpec::for_region(rc);

    let pad_x = 30.0f32.min(w * 0.08).max(6.0);
    let pad_y = 17.0f32.min(h * 0.08).max(4.0);
    let text_w = (w - 2.0 * pad_x).max(40.0);
    let label_size = 13.0f32.max(9.0);
    let label_line = label_size * 1.45;
    let label_layout =
        TextLayout::build(fonts, "音乐", label_size, Weight::SemiBold, text_w, label_line + 2.0, false)?;
    let pill_h = label_line + 2.0;
    let pill_w = label_layout.width() + 18.0;
    canvas.fill_rounded_rect(pad_x, pad_y, pill_w, pill_h, pill_h / 2.0, color(rgb, 0.17));
    shadow.draw(canvas, &label_layout, pad_x + 9.0, pad_y + 1.0, rgb, 1.0);

    // 胶囊旁的小字：标题 · 歌手。
    let title = match (music.title.trim(), music.artist.trim()) {
        ("", "") => String::new(),
        (title, "") => title.to_string(),
        ("", artist) => artist.to_string(),
        (title, artist) => format!("{title} · {artist}"),
    };
    if !title.is_empty() {
        let title_x = pad_x + pill_w + 10.0;
        let title_w = (w - pad_x - title_x).max(10.0);
        let title_layout =
            TextLayout::build(fonts, &title, label_size, Weight::Normal, title_w, label_line + 2.0, false)?;
        shadow.draw(canvas, &title_layout, title_x, pad_y + 1.0, rgb, 0.62);
    }

    let main_fs = rc.font_size;
    let sec_fs = main_fs * 0.66;
    let main_line_h = main_fs * 1.34;
    let sec_line_h = sec_fs * 1.34;
    let lyrics_top = pad_y + pill_h + 8.0;
    let lyrics_bottom = h - pad_y;
    let lyrics_center = (lyrics_top + lyrics_bottom) / 2.0;
    let lyric_h = (lyrics_bottom - lyrics_top).max(1.0);

    if let Some(message) = music_placeholder(music, mode) {
        let size = (main_fs * 0.82).max(12.0);
        let layout = TextLayout::build(fonts, message, size, Weight::Normal, text_w, size * 1.34 * 1.3, true)?;
        let y = lyrics_center - layout.height() / 2.0;
        shadow.draw(canvas, &layout, pad_x, y, rgb, 0.52);
        return Some(());
    }

    // 可见条目 = 配置的 N；控制器缓冲多带一个隐藏槽位，所以总槽位是 N + 1。
    let visible_lines = frame.slots.len().saturating_sub(1).max(1);
    let focus = focus_slot(visible_lines);
    let base_pair_gap = 4.0f32;
    let any_secondary = frame
        .slots
        .iter()
        .flatten()
        .any(|cue| compose_lyric(cue, mode).is_some_and(|lines| lines.secondary.is_some()));
    let (main_max, sec_max) = if any_secondary {
        ((lyric_h * 0.68).max(main_line_h), (lyric_h * 0.32 - base_pair_gap).max(sec_line_h))
    } else {
        (lyric_h.max(main_line_h), sec_line_h)
    };
    // 一列可见条目放不进歌词视口时，统一缩小整列字号（下限 34%），而不是
    // 裁掉外侧相邻行。因子只按名义行高（焦点主行 + 其译文行、每行相邻单项行）
    // 计算，不看换行后的实际布局高度；滚动起点与终点共用同一因子。
    let typography_scale = lyric_adaptive_scale(
        frame.slots,
        mode,
        focus,
        main_line_h,
        sec_line_h,
        base_pair_gap,
        8.0,
        lyrics_top,
        lyrics_center,
        lyrics_bottom,
    );
    let blocks = build_lyric_blocks(
        fonts,
        frame.slots,
        mode,
        main_fs * typography_scale,
        sec_fs * typography_scale,
        text_w,
        main_max,
        sec_max,
        base_pair_gap * typography_scale,
    )?;

    // 静止布局：所有源槽位；隐藏的最后槽位由 lyric_slot_layout 推到视口下方。
    let role_gap = 8.0 * typography_scale;
    let mut source_heights = vec![None; blocks.len()];
    for (slot, block) in blocks.iter().enumerate() {
        if let Some(block) = block {
            source_heights[slot] = Some(if slot == focus { block.focus_height() } else { block.neighbor_height() });
        }
    }
    let (source_boxes, _) = lyric_slot_layout(&source_heights, focus, lyrics_center, role_gap, lyrics_bottom, None);

    // 滚动中：源行 s 移到目标槽位 s-1；原顶部行额外从上方一格退出；新附加
    // 的底部 cue 要等动画结束后才由控制器写入，所以这里不参与布局。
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
        let exit_h = blocks.first().and_then(|b| b.as_ref()).map(LyricBlock::neighbor_height);
        let (boxes, extra) =
            lyric_slot_layout(&dest_heights, focus, lyrics_center, role_gap, lyrics_bottom, exit_h);
        (boxes, extra)
    } else {
        (Vec::new(), None)
    };

    let progress = if frame.progress.is_finite() { frame.progress.clamp(0.0, 1.0) } else { 0.0 };
    canvas.save();
    canvas.clip_rect(0.0, lyrics_top, w, lyrics_bottom - lyrics_top);
    for (slot, block) in blocks.iter().enumerate() {
        let Some(block) = block else { continue };
        let (rect, emphasis, exit_fade) = if frame.rolling {
            let Some(src) = source_boxes.get(slot).copied().flatten() else { continue };
            let dst = if slot == 0 { exit_box } else { dest_boxes.get(slot - 1).copied().flatten() };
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
        draw_lyric_block(canvas, &shadow, rgb, pad_x, text_w, block, rect, emphasis, exit_fade);
    }
    canvas.restore();
    Some(())
}
