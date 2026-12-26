//! 主窗口的绘制部分：从 Windows `src/gui/main_window.rs` 的 Direct2D/DirectWrite 绘制代码逐段移植。
//!
//! 只把 `ID2D1HwndRenderTarget`/`IDWriteFactory`/`ID2D1StrokeStyle` 换成 macOS 基座的
//! [`Target`] 与 `draw::*`，布局、字号、颜色、文案、状态机与悬停/禁用逻辑与 Windows 保持一致。
//! 平台差异：眉题写 macOS 桌面端；全局热键键帽按 macOS 的 Control+Option 实际修饰键显示。

use super::super::backend::{BackendStatus, DEFAULT_DEVICE_LABEL};
use super::super::draw::{self, Target};
use super::super::theme::{self, Color};
use super::{
    device_label_text, dropdown_geom, error_bar, is_default_selected, kind_hit_id, kind_label, phys,
    preset_hit_id, preset_rect, AppCtx, DropdownGeom,
};
use crate::{config, resources};

// ---------------------------------------------------------------------------
// Painting
// ---------------------------------------------------------------------------

const COL_CARD_TITLE: Color = theme::rgba(0xDF, 0xE7, 0xF2, 1.0);
const COL_DEVICE_TEXT: Color = theme::rgba(0xDC, 0xE4, 0xEF, 1.0);
const COL_RUNTIME_VALUE: Color = theme::rgba(0xE1, 0xE9, 0xF3, 1.0);
const COL_PACKETS: Color = theme::rgba(0xED, 0xF3, 0xFB, 1.0);
const COL_OPTION_TEXT: Color = theme::rgba(0xD6, 0xDF, 0xEC, 1.0);
const COL_RESOURCE_DIM: Color = theme::rgba(0x5A, 0x66, 0x79, 1.0);
const COL_EXIT_TEXT: Color = theme::rgba(0xB7, 0xC2, 0xD4, 1.0);
const COL_EXIT_HOVER: Color = theme::rgba(0xFF, 0xB0, 0xB0, 1.0);
const COL_SETTINGS_TEXT: Color = theme::rgba(0xDF, 0xE7, 0xF2, 1.0);
const COL_ALERT_ICON: Color = theme::rgba(0xFF, 0x9D, 0x9D, 1.0);
const COL_INK: Color = theme::rgba(0x21, 0x15, 0x06, 1.0);

fn pill_label(status: &BackendStatus) -> &'static str {
    match status {
        BackendStatus::Idle => "未启动",
        BackendStatus::Starting => "启动中…",
        BackendStatus::Running => "运行中",
        BackendStatus::Stopping => "停止中…",
        BackendStatus::Error(_) => "出错",
    }
}

fn aux_text(status: &BackendStatus) -> &'static str {
    match status {
        BackendStatus::Idle => "还没有开始识别",
        BackendStatus::Starting => "正在连接本地字幕服务…",
        BackendStatus::Running => "字幕正在显示到桌面",
        BackendStatus::Stopping => "正在停止本地字幕服务…",
        BackendStatus::Error(_) => "启动未完成，请查看下方提示",
    }
}

pub(super) fn draw_frame(
    rt: &Target,
    ctx: &AppCtx,
) {
    let s = ctx.scale;
    let w = rt.width_px() as f32;
    let h = rt.height_px() as f32;
    if s <= 0.0 || w <= 0.0 || h <= 0.0 {
        return;
    }
    let snap = &ctx.snapshot;
    let status = &snap.status;
    let idle = matches!(status, BackendStatus::Idle);
    let starting = matches!(status, BackendStatus::Starting);
    let running = matches!(status, BackendStatus::Running);
    let stopping = matches!(status, BackendStatus::Stopping);
    let is_error = matches!(status, BackendStatus::Error(_));
    let busy = starting || stopping;
    let exiting = ctx.exiting;
    let settings_enabled = !busy && !exiting;
    let exit_enabled = !exiting;
    let device_enabled = (idle || is_error) && !exiting;
    let hover = |id: &str| ctx.hover.as_deref() == Some(id);
    let now_ms = ctx.started_at.elapsed().as_millis() as u64;
    let spin = (now_ms % 900) as f32 / 900.0;

    // ---- background --------------------------------------------------------
    draw::clear(rt, theme::BG_TOP);
    draw::fill_linear_rect(
        rt,
        0.0,
        0.0,
        w,
        h,
        (w * 0.28, 0.0),
        (w * 0.42, h),
        &[(0.0, theme::BG_TOP), (1.0, theme::BG_BOTTOM)],
    );
    draw::radial_glow(rt, 880.0 * s, 76.0 * s, 380.0 * s, 250.0 * s, theme::GLOW_WARM, theme::GLOW_EDGE_WARM);
    draw::radial_glow(rt, 10.0 * s, 690.0 * s, 520.0 * s, 330.0 * s, theme::GLOW_COOL, theme::GLOW_EDGE_COOL);

    // ---- title bar ---------------------------------------------------------
    let logo_x = 36.0 * s;
    let logo_y = 13.0 * s;
    let logo = 18.0 * s;
    draw::fill_linear_rr(rt, logo_x, logo_y, logo, logo, 6.0 * s, theme::AMBER_GRAD_TOP, theme::AMBER_GRAD_BOTTOM);
    draw::stroke_rr(rt, logo_x, logo_y, logo, logo, 6.0 * s, theme::white(0.18), 1.0 * s);
    {
        let g = logo / 20.0;
        let vp = [
            (logo_x + 5.3 * g, logo_y + 6.0 * g),
            (logo_x + 10.0 * g, logo_y + 14.1 * g),
            (logo_x + 14.7 * g, logo_y + 6.0 * g),
        ];
        draw::polyline(rt, &vp, COL_INK, 1.9 * g);
        draw::fill_circle(rt, logo_x + 15.55 * g, logo_y + 5.5 * g, 1.25 * g, COL_INK);
    }
    let brand_font = draw::bold(12.5 * s);
    draw::draw_text(rt, "VeyraSub", 62.0 * s, 10.5 * s, 200.0 * s, 24.0 * s, brand_font, theme::TEXT1, draw::ALIGN_LEFT, true);
    let brand_w = draw::measure("VeyraSub", brand_font);
    let sep_x = 62.0 * s + brand_w + 8.0 * s;
    draw::fill_rect(rt, sep_x, 18.0 * s, 1.0 * s, 10.0 * s, theme::white(0.13));
    draw::draw_text(rt, theme::VERSION, sep_x + 9.0 * s, 12.0 * s, 60.0 * s, 22.0 * s, draw::reg(10.5 * s), theme::TEXT3, draw::ALIGN_LEFT, true);

    for (id, rect, is_close) in [
        ("main.win_min", theme::WIN_MIN, false),
        ("main.win_close", theme::WIN_CLOSE, true),
    ] {
        let (bx, by, bw, bh) = phys(rect, s);
        let hov = hover(id);
        if hov {
            let bg = if is_close { theme::rgba(0xFF, 0x7A, 0x7A, 0.16) } else { theme::white(0.06) };
            draw::fill_rr(rt, bx, by, bw, bh, 8.0 * s, bg);
        }
        let cx = bx + bw / 2.0;
        let cy = by + bh / 2.0;
        let col = if is_close {
            if hov { theme::rgba(0xFF, 0xC1, 0xC1, 1.0) } else { theme::TEXT2 }
        } else if hov {
            theme::TEXT1
        } else {
            theme::TEXT2
        };
        if is_close {
            icon_close(rt, cx, cy, 5.0 * s, col, 1.5 * s);
        } else {
            icon_minimize(rt, cx, cy, 5.0 * s, col, 1.4 * s);
        }
    }

    // ---- hero --------------------------------------------------------------
    draw::stroke_circle(rt, 41.0 * s, 73.0 * s, 5.6 * s, theme::with_a(theme::AMBER, 0.22), 1.0 * s);
    draw::fill_circle(rt, 41.0 * s, 73.0 * s, 3.2 * s, theme::AMBER);
    draw::draw_text(rt, "本地字幕 · macOS 桌面端", 54.0 * s, 62.0 * s, 360.0 * s, 22.0 * s, draw::reg(11.0 * s), theme::EYEBROW, draw::ALIGN_LEFT, true);

    let h1_font = draw::bold(36.0 * s);
    let mut hx = 36.0 * s;
    for (part, col) in [
        ("游戏里的", theme::TEXT1),
        ("每一句话", theme::H1_AMBER),
        ("，都不该被错过。", theme::TEXT1),
    ] {
        let pw = draw::measure(part, h1_font);
        draw::draw_text(rt, part, hx, 88.0 * s, pw + 2.0 * s, 50.0 * s, h1_font, col, draw::ALIGN_LEFT, true);
        hx += pw;
    }
    draw::draw_text(
        rt, "识别与字幕都在本机完成。把电台、歌词与对白，放在画面合适的位置。",
        36.0 * s,
        144.0 * s,
        780.0 * s,
        22.0 * s,
        draw::reg(13.5 * s),
        theme::SUBTITLE,
        draw::ALIGN_LEFT,
        true,
    );
    draw::draw_text(rt, "字幕状态", 804.0 * s, 55.0 * s, 200.0 * s, 22.0 * s, draw::reg(11.0 * s), theme::TEXT3, draw::ALIGN_RIGHT, true);

    // ---- status pill -------------------------------------------------------
    let (pbg, pbd, ptc) = if starting || stopping {
        (theme::with_a(theme::AMBER, 0.10), theme::with_a(theme::AMBER, 0.32), theme::AMBER_TEXT)
    } else if running {
        (theme::with_a(theme::SUCCESS, 0.095), theme::with_a(theme::SUCCESS, 0.32), theme::SUCCESS_TEXT)
    } else if is_error {
        (theme::with_a(theme::DANGER, 0.10), theme::with_a(theme::DANGER, 0.32), theme::ERROR_TEXT)
    } else {
        (theme::white(0.047), theme::white(0.12), theme::IDLE_TEXT)
    };
    let (px, py, pw, ph) = phys((864.0, 80.0, 140.0, 40.0), s);
    draw::fill_rr(rt, px, py, pw, ph, 20.0 * s, pbg);
    draw::stroke_rr(rt, px, py, pw, ph, 20.0 * s, pbd, 1.0 * s);
    let dcx = 888.0 * s;
    let dcy = 100.0 * s;
    if starting || stopping {
        draw::stroke_circle(rt, dcx, dcy, 6.0 * s, theme::with_a(theme::AMBER, 0.25), 1.8 * s);
        let pts = draw::arc_points(dcx, dcy, 6.0 * s, 6.0 * s, -90.0 + spin * 360.0, 265.0, 20);
        draw::polyline(rt, &pts, theme::AMBER, 1.8 * s);
    } else if running {
        draw::fill_circle(rt, dcx, dcy, 9.5 * s, theme::with_a(theme::SUCCESS, 0.10));
        draw::stroke_circle(rt, dcx, dcy, 6.5 * s, theme::with_a(theme::SUCCESS, 0.22), 1.0 * s);
        draw::fill_circle(rt, dcx, dcy, 4.2 * s, theme::RUNNING_DOT);
    } else if is_error {
        draw::fill_circle(rt, dcx, dcy, 8.4 * s, theme::with_a(theme::DANGER, 0.10));
        draw::fill_circle(rt, dcx, dcy, 4.2 * s, theme::DANGER);
    } else {
        draw::fill_circle(rt, dcx, dcy, 8.4 * s, theme::with_a(theme::IDLE_DOT, 0.10));
        draw::fill_circle(rt, dcx, dcy, 4.2 * s, theme::IDLE_DOT);
    }
    draw::draw_text(rt, pill_label(status), 904.0 * s, py, 94.0 * s, ph, draw::bold(15.0 * s), ptc, draw::ALIGN_LEFT, true);
    draw::draw_text(rt, aux_text(status), 664.0 * s, 126.0 * s, 340.0 * s, 22.0 * s, draw::reg(11.5 * s), theme::TEXT3, draw::ALIGN_RIGHT, true);

    // ---- audio source card -------------------------------------------------
    {
        let (cx, cy, cw, ch) = phys(theme::AUDIO_CARD, s);
        draw::fill_rr(rt, cx, cy, cw, ch, 20.0 * s, theme::CARD);
        draw::stroke_rr(rt, cx, cy, cw, ch, 20.0 * s, theme::white(0.085), 1.0 * s);
    }
    draw::fill_rr(rt, 58.0 * s, 239.0 * s, 40.0 * s, 40.0 * s, 12.0 * s, theme::with_a(theme::AMBER, 0.105));
    draw::stroke_rr(rt, 58.0 * s, 239.0 * s, 40.0 * s, 40.0 * s, 12.0 * s, theme::with_a(theme::AMBER, 0.22), 1.0 * s);
    icon_waveform(rt, 78.0 * s, 259.5 * s, 23.0 * s, theme::AMBER);
    draw::draw_text(rt, "音频来源", 112.0 * s, 231.0 * s, 220.0 * s, 22.0 * s, draw::bold(13.0 * s), COL_CARD_TITLE, draw::ALIGN_LEFT, true);
    let device_desc = if starting {
        "正在启动，暂时不能切换设备"
    } else if running || stopping {
        "运行中不可切换设备，请先停止字幕"
    } else {
        "从所选设备采集声音，仅在本机处理"
    };
    draw::draw_text(rt, device_desc, 112.0 * s, 255.0 * s, 360.0 * s, 22.0 * s, draw::reg(11.5 * s), theme::TEXT3, draw::ALIGN_LEFT, true);

    {
        let (x, y, ww, hh) = phys(theme::DEVICE_SELECT, s);
        let dev_hover = device_enabled && hover("main.device");
        let dev_open = ctx.drop_open && device_enabled;
        let bg = if dev_hover || dev_open { theme::rgba(0x0F, 0x16, 0x22, 1.0) } else { theme::FIELD };
        let bd = if !device_enabled {
            theme::white(0.055)
        } else if dev_hover || dev_open {
            theme::white(0.22)
        } else {
            theme::white(0.10)
        };
        draw::fill_rr(rt, x, y, ww, hh, 12.0 * s, bg);
        draw::stroke_rr(rt, x, y, ww, hh, 12.0 * s, bd, 1.0 * s);
        let tf = draw::reg(13.0 * s);
        let raw = device_label_text(ctx);
        let txt = draw::truncate(&raw, tf, 272.0 * s);
        let tc = if device_enabled { COL_DEVICE_TEXT } else { theme::DEVICE_DISABLED_TEXT };
        draw::draw_text(rt, &txt, 634.0 * s, y, 272.0 * s, hh, tf, tc, draw::ALIGN_LEFT, true);
        icon_chevron(rt, 916.5 * s, 260.0 * s, 11.0 * s, if device_enabled { theme::TEXT2 } else { theme::DEVICE_DISABLED_CHEVRON }, 1.5 * s, dev_open);
    }
    {
        let (x, y, ww, hh) = phys(theme::DEVICE_REFRESH, s);
        let hov = device_enabled && hover("main.device.refresh");
        let bg = if !device_enabled { theme::white(0.012) } else if hov { theme::white(0.06) } else { theme::white(0.028) };
        let bd = if !device_enabled { theme::white(0.035) } else if hov { theme::white(0.16) } else { theme::white(0.07) };
        let ic = if !device_enabled { theme::REFRESH_DISABLED } else if hov { theme::TEXT1 } else { theme::TEXT2 };
        draw::fill_rr(rt, x, y, ww, hh, 10.0 * s, bg);
        draw::stroke_rr(rt, x, y, ww, hh, 10.0 * s, bd, 1.0 * s);
        let cx = 964.0 * s;
        let cy = 259.0 * s;
        if snap.devices_loading {
            draw_spinner(rt, cx, cy, 6.0 * s, 1.6 * s, spin, ic, theme::with_a(ic, 0.22));
        } else {
            icon_refresh(rt, cx, cy, 6.4 * s, ic, 1.5 * s);
        }
    }

    // ---- action row --------------------------------------------------------
    {
        let (x, y, bw, bh) = phys(theme::BTN_MAIN, s);
        let label = if starting {
            "启动中…"
        } else if stopping {
            "停止中…"
        } else if running {
            "停止字幕"
        } else {
            "启动字幕"
        };
        let font = draw::bold(15.0 * s);
        let tw = draw::measure(label, font);
        let slot = 15.0 * s;
        let gap = 10.0 * s;
        let start_x = x + (bw - (slot + gap + tw)) / 2.0;
        let cy = y + bh / 2.0;
        let icon_cx = start_x + slot / 2.0;
        if !busy {
            let hov = (hover("main.start_stop") || hover("main.stop")) && !exiting;
            let (top, bot) = if hov {
                (theme::rgba(0xFF, 0xE0, 0xA0, 1.0), theme::rgba(0xFF, 0xC7, 0x67, 1.0))
            } else {
                (theme::AMBER_GRAD_TOP, theme::AMBER_GRAD_BOTTOM)
            };
            draw::fill_linear_rr(rt, x, y, bw, bh, 16.0 * s, top, bot);
            draw::stroke_rr(rt, x, y, bw, bh, 16.0 * s, theme::white(0.16), 1.0 * s);
            if running {
                icon_stop(rt, icon_cx, cy, slot, theme::TEXT_INVERSE);
            } else {
                icon_play(rt, icon_cx, cy, slot, theme::TEXT_INVERSE);
            }
            draw::draw_text(rt, label, start_x + slot + gap, y, tw + 2.0 * s, bh, font, theme::TEXT_INVERSE, draw::ALIGN_LEFT, true);
        } else {
            draw::fill_rr(rt, x, y, bw, bh, 16.0 * s, theme::AMBER_DISABLED_BG);
            draw::stroke_rr(rt, x, y, bw, bh, 16.0 * s, theme::with_a(theme::AMBER, 0.22), 1.0 * s);
            draw_spinner(rt, icon_cx, cy, 6.5 * s, 1.8 * s, spin, theme::AMBER_DISABLED_TEXT, theme::with_a(theme::AMBER_DISABLED_TEXT, 0.22));
            draw::draw_text(rt, label, start_x + slot + gap, y, tw + 2.0 * s, bh, font, theme::AMBER_DISABLED_TEXT, draw::ALIGN_LEFT, true);
        }
    }
    // 识别模式预设：与识别区域编辑器底部的预设胶囊同款样式，当前配置恰好
    // 等于某个预设时高亮；不可编辑（运行中/导入中/编辑器打开）时整体变暗。
    {
        let presets_enabled = matches!(status, BackendStatus::Idle | BackendStatus::Error(_))
            && !exiting
            && !ctx.editor_open
            && ctx.resource_import.is_none();
        let active_preset = ctx.config.recognition_preset();
        for preset in [config::RecognitionPreset::Music, config::RecognitionPreset::Game] {
            let (x, y, bw, bh) = phys(preset_rect(preset), s);
            let active = active_preset == Some(preset);
            let hov = presets_enabled && hover(preset_hit_id(preset));
            let dim = if presets_enabled { 1.0 } else { 0.42 };
            let tint = if active { theme::AMBER } else { theme::TEXT1 };
            let bg_a = if active { 0.17 } else if hov { 0.12 } else { 0.04 };
            let bd_a = if active { 0.48 } else if hov { 0.22 } else { 0.12 };
            let ink = if active { theme::AMBER_TEXT } else { theme::TEXT1 };
            let font = if active { draw::bold(13.0 * s) } else { draw::reg(13.0 * s) };
            draw::fill_rr(rt, x, y, bw, bh, 16.0 * s, theme::with_a(tint, bg_a * dim));
            draw::stroke_rr(rt, x, y, bw, bh, 16.0 * s, theme::with_a(tint, bd_a * dim), 1.0 * s);
            draw::draw_text(rt, preset.label(), x, y, bw, bh, font, theme::with_a(ink, dim), draw::ALIGN_CENTER, true);
        }
    }
    {
        let (x, y, bw, bh) = phys(theme::BTN_SETTINGS, s);
        let enabled = settings_enabled;
        let hov = enabled && hover("main.settings");
        let dim = if enabled { 1.0 } else { 0.42 };
        let bg = if hov { theme::mix(theme::BTN, theme::WHITE, 0.06) } else { theme::BTN };
        let bd = if hov { theme::white(0.16) } else { theme::white(0.10) };
        let tc = if hov { theme::TEXT1 } else { COL_SETTINGS_TEXT };
        draw::fill_rr(rt, x, y, bw, bh, 16.0 * s, theme::with_a(bg, dim));
        draw::stroke_rr(rt, x, y, bw, bh, 16.0 * s, theme::with_a(bd, bd.a * dim), 1.0 * s);
        let font = draw::bold(14.0 * s);
        let tw = draw::measure("设置", font);
        let slot = 16.0 * s;
        let gap = 9.0 * s;
        let start_x = x + (bw - (slot + gap + tw)) / 2.0;
        let cy = y + bh / 2.0;
        let kb = if enabled { bg } else { theme::mix(theme::BG_TOP, theme::BTN, 0.42) };
        let tc_dim = theme::with_a(tc, dim);
        icon_sliders(rt, start_x, cy - 8.0 * s, 16.0 * s, tc_dim, kb);
        draw::draw_text(rt, "设置", start_x + slot + gap, y, tw + 2.0 * s, bh, font, tc_dim, draw::ALIGN_LEFT, true);
    }
    {
        let (x, y, bw, bh) = phys(theme::BTN_EXIT, s);
        let enabled = exit_enabled;
        let hov = enabled && hover("main.exit");
        let dim = if enabled { 1.0 } else { 0.42 };
        let bg = if hov { theme::rgba(0xFF, 0x7A, 0x7A, 0.10) } else { theme::white(0.015) };
        let bd = if hov { theme::rgba(0xFF, 0x7A, 0x7A, 0.32) } else { theme::white(0.055) };
        let tc = if hov { COL_EXIT_HOVER } else { COL_EXIT_TEXT };
        let ic = if hov { COL_EXIT_HOVER } else { theme::TEXT2 };
        draw::fill_rr(rt, x, y, bw, bh, 16.0 * s, theme::with_a(bg, bg.a * dim));
        draw::stroke_rr(rt, x, y, bw, bh, 16.0 * s, theme::with_a(bd, bd.a * dim), 1.0 * s);
        let font = draw::reg(14.0 * s);
        let tw = draw::measure("退出", font);
        let slot = 15.0 * s;
        let gap = 9.0 * s;
        let start_x = x + (bw - (slot + gap + tw)) / 2.0;
        let cy = y + bh / 2.0;
        icon_power(rt, start_x + slot / 2.0, cy, slot, theme::with_a(ic, dim), 1.7 * s);
        draw::draw_text(rt, "退出", start_x + slot + gap, y, tw + 2.0 * s, bh, font, theme::with_a(tc, dim), draw::ALIGN_LEFT, true);
    }
    // 0.6.0: hide the main window to the notification area. Same neutral
    // ghost skin as the exit button (without the red hover), enabled on the
    // same terms (only exiting disables it).
    {
        let (x, y, bw, bh) = phys(theme::BTN_TRAY, s);
        let enabled = exit_enabled;
        let hov = enabled && (hover("main.tray") || hover("main.hide_tray"));
        let dim = if enabled { 1.0 } else { 0.42 };
        let bg = if hov { theme::white(0.065) } else { theme::white(0.015) };
        let bd = if hov { theme::white(0.16) } else { theme::white(0.055) };
        let tc = if hov { theme::TEXT1 } else { COL_EXIT_TEXT };
        let ic = if hov { theme::TEXT1 } else { theme::TEXT2 };
        draw::fill_rr(rt, x, y, bw, bh, 16.0 * s, theme::with_a(bg, bg.a * dim));
        draw::stroke_rr(rt, x, y, bw, bh, 16.0 * s, theme::with_a(bd, bd.a * dim), 1.0 * s);
        let font = draw::reg(14.0 * s);
        let tw = draw::measure("隐藏到托盘", font);
        let slot = 16.0 * s;
        let gap = 8.0 * s;
        let start_x = x + (bw - (slot + gap + tw)) / 2.0;
        let cy = y + bh / 2.0;
        icon_tray(rt, start_x + slot / 2.0, cy, slot, theme::with_a(ic, dim), 1.55 * s);
        draw::draw_text(rt, "隐藏到托盘", start_x + slot + gap, y, tw + 2.0 * s, bh, font, theme::with_a(tc, dim), draw::ALIGN_LEFT, true);
    }

    // ---- status cards ------------------------------------------------------
    for rect in [theme::CARD_RESOURCES, theme::CARD_RUNTIME, theme::CARD_HOTKEYS] {
        let (x, y, cw, ch) = phys(rect, s);
        draw::fill_rr(rt, x, y, cw, ch, 20.0 * s, theme::CARD);
        draw::stroke_rr(rt, x, y, cw, ch, 20.0 * s, theme::white(0.08), 1.0 * s);
    }

    // Card 1 — recognition resources
    {
        draw::draw_text(rt, "识别资源", 58.0 * s, 407.0 * s, 180.0 * s, 22.0 * s, draw::reg(12.0 * s), theme::CARD_HEAD, draw::ALIGN_LEFT, true);
        let total = snap.resources_total;
        let loaded = snap.resources_loaded.min(if total > 0 { total } else { snap.resources_loaded });
        let all_ready = total > 0 && loaded >= total;
        let importing = ctx.resource_import.is_some();
        // While a run is warming up, the core reports the resource count a
        // moment after the backend URL is up. That is "loading", not a
        // missing-resource problem (which only matters at rest).
        let warming_up = starting || running || stopping;
        // 0.5.0: the worker only loads the categories enabled in
        // `Config.enabled_kinds`, so it may truthfully report 2/2 loaded.
        // "全部就绪" therefore only describes the all-category setup; a subset
        // reads "已启用 N 类" instead of sounding like resources are missing.
        let enabled_kinds = ctx.config.enabled_region_keys().len();
        let (label, dotcolor, textcolor) = if importing {
            ("正在导入…".to_string(), theme::AMBER, theme::AMBER)
        } else if let Some(preset) = ctx.config.recognition_preset().filter(|_| all_ready) {
            (preset.label().to_string(), theme::SUCCESS, theme::SUCCESS_SOFT_TEXT)
        } else if all_ready && enabled_kinds > 0 && enabled_kinds < 4 {
            (format!("已启用 {} 类", enabled_kinds), theme::SUCCESS, theme::SUCCESS_SOFT_TEXT)
        } else if all_ready {
            ("全部就绪".to_string(), theme::SUCCESS, theme::SUCCESS_SOFT_TEXT)
        } else if warming_up {
            ("加载中".to_string(), theme::WAITING_DOT, theme::TEXT3)
        } else if total == 0 {
            ("未配置资源".to_string(), theme::AMBER, theme::AMBER)
        } else {
            ("资源不完整".to_string(), theme::AMBER, theme::AMBER)
        };
        let f = draw::reg(11.0 * s);
        let tw = draw::measure(&label, f);
        draw::draw_text(rt, &label, 342.0 * s - tw - 2.0 * s, 407.0 * s, tw + 2.0 * s, 22.0 * s, f, textcolor, draw::ALIGN_RIGHT, true);
        draw::fill_circle(rt, 342.0 * s - tw - 9.0 * s, 418.0 * s, 2.6 * s, dotcolor);

        let num = format!("{} / {}", loaded, total);
        let nf = draw::bold(27.0 * s);
        let nw = draw::measure(&num, nf);
        draw::draw_text(rt, &num, 58.0 * s, 430.0 * s, nw + 4.0 * s, 40.0 * s, nf, theme::TEXT1, draw::ALIGN_LEFT, true);
        draw::draw_text(rt, "类资源可用", 58.0 * s + nw + 9.0 * s, 442.0 * s, 140.0 * s, 22.0 * s, draw::reg(11.5 * s), theme::TEXT3, draw::ALIGN_LEFT, true);

        // Category chips: clickable toggles for Config.enabled_kinds. A
        // selected chip gets a soft accent tint + dot; an unselected one is
        // dim. They share the resource buttons' gating, so they are disabled
        // while Starting/Running/Stopping, exiting, editor open or importing.
        let buttons_enabled = matches!(status, BackendStatus::Idle | BackendStatus::Error(_))
            && !exiting
            && !ctx.editor_open
            && !importing;
        for key in config::RegionKey::ALL {
            let i = key.index();
            let (rx, ry, rw, rh) = phys(theme::KIND_CHIPS[i], s);
            let selected = ctx.config.is_region_enabled(key);
            let accent = theme::RESOURCE_DOTS[i];
            let hov = buttons_enabled && hover(&kind_hit_id(key));
            if selected {
                let a = if !buttons_enabled {
                    0.05
                } else if hov {
                    0.20
                } else {
                    0.10
                };
                let bd = if !buttons_enabled {
                    0.18
                } else if hov {
                    0.62
                } else {
                    0.32
                };
                draw::fill_rr(rt, rx, ry, rw, rh, 12.0 * s, theme::with_a(accent, a));
                draw::stroke_rr(rt, rx, ry, rw, rh, 12.0 * s, theme::with_a(accent, bd), 1.0 * s);
            } else {
                let (bg, bd) = if hov {
                    (theme::white(0.075), theme::white(0.22))
                } else {
                    (theme::white(0.022), theme::white(0.055))
                };
                draw::fill_rr(rt, rx, ry, rw, rh, 12.0 * s, bg);
                draw::stroke_rr(rt, rx, ry, rw, rh, 12.0 * s, bd, 1.0 * s);
            }
            let dot = if selected { accent } else { COL_RESOURCE_DIM };
            draw::fill_circle(rt, rx + 11.5 * s, ry + rh / 2.0, 3.0 * s, dot);
            let tc = if selected {
                if hov && buttons_enabled { theme::WHITE } else { COL_OPTION_TEXT }
            } else if hov {
                COL_OPTION_TEXT
            } else {
                COL_RESOURCE_DIM
            };
            draw::draw_text(rt, kind_label(key), rx + 19.0 * s, ry, 42.0 * s, rh, draw::reg(11.0 * s), tc, draw::ALIGN_LEFT, true);
        }

        let configured = ctx.config.resource_dir.trim().to_string();
        let app_dir = ctx.app_dir.clone();
        let dir_line = match resources::resolve_resource_root(&app_dir, &configured) {
            Some(root) => {
                if resources::config_value_for_root(&app_dir, &root) == "data" {
                    "目录：data（应用根目录下，默认）".to_string()
                } else {
                    format!("目录：{}", root.display())
                }
            }
            None => {
                if configured.is_empty() {
                    "目录：data（默认；尚未找到识别资源）".to_string()
                } else {
                    format!("目录：{configured}（未找到识别资源）")
                }
            }
        };
        let df = draw::reg(9.5 * s);
        let dir_shown = draw::truncate(&dir_line, df, 282.0 * s);
        draw::draw_text(rt, &dir_shown, 58.0 * s, 499.0 * s, 286.0 * s, 17.0 * s, df, theme::TEXT3, draw::ALIGN_LEFT, true);

        let resource_buttons: [(&str, (f32, f32, f32, f32), &str); 2] = [
            ("main.resources.choose", theme::RESOURCES_CHOOSE, "选择目录"),
            ("main.resources.import", theme::RESOURCES_IMPORT, if importing { "导入中…" } else { "导入资源" }),
        ];
        for (id, rect, text) in resource_buttons {
            let (bx, by, bw, bh) = phys(rect, s);
            let hov = buttons_enabled && hover(id);
            let bg = if hov { theme::rgba(0xFF, 0xC1, 0x5A, 0.16) } else { theme::white(0.045) };
            let bd = if hov { theme::rgba(0xFF, 0xC1, 0x5A, 0.55) } else { theme::white(0.10) };
            let tc = if !buttons_enabled {
                theme::TEXT4
            } else if hov {
                theme::AMBER_HOVER
            } else {
                theme::TEXT1
            };
            draw::fill_rr(rt, bx, by, bw, bh, 9.0 * s, bg);
            draw::stroke_rr(rt, bx, by, bw, bh, 9.0 * s, bd, 1.0 * s);
            draw::draw_text(rt, text, bx, by, bw, bh, draw::reg(10.5 * s), tc, draw::ALIGN_CENTER, true);
        }
    }

    // Card 2 — runtime state
    {
        draw::draw_text(rt, "运行状态", 400.0 * s, 410.0 * s, 180.0 * s, 22.0 * s, draw::reg(12.0 * s), theme::CARD_HEAD, draw::ALIGN_LEFT, true);
        draw::draw_text(rt, "本机", 600.0 * s, 410.0 * s, 96.0 * s, 22.0 * s, draw::reg(10.5 * s), theme::CARD_MICRO, draw::ALIGN_RIGHT, true);

        let (title, worker_text): (&str, String) = match status {
            BackendStatus::Idle => ("等待开始", "worker 未启动".to_string()),
            BackendStatus::Starting => ("正在启动", "worker 启动中".to_string()),
            BackendStatus::Running => {
                let all_ready = snap.resources_total > 0
                    && snap.resources_loaded >= snap.resources_total;
                if all_ready {
                    ("识别进行中", "worker 已连接 · 本地识别".to_string())
                } else {
                    let detail = snap.worker_detail.trim();
                    let line = if detail.is_empty() {
                        "worker 已连接 · 正在加载资源".to_string()
                    } else {
                        format!("worker 已连接 · {detail}")
                    };
                    ("识别进行中", line)
                }
            }
            BackendStatus::Stopping => ("正在停止", "worker 正在退出".to_string()),
            BackendStatus::Error(_) => ("启动失败", "worker 未运行".to_string()),
        };
        let dot_c = if running {
            theme::SUCCESS
        } else if is_error {
            theme::DANGER
        } else {
            theme::WAITING_DOT
        };
        if running {
            draw::fill_circle(rt, 403.0 * s, 459.0 * s, 7.0 * s, theme::with_a(theme::SUCCESS, 0.10));
            draw::stroke_circle(rt, 403.0 * s, 459.0 * s, 5.6 * s, theme::with_a(theme::SUCCESS, 0.22), 1.0 * s);
        } else if is_error {
            draw::fill_circle(rt, 403.0 * s, 459.0 * s, 7.0 * s, theme::with_a(theme::DANGER, 0.10));
        }
        draw::fill_circle(rt, 403.0 * s, 459.0 * s, 3.6 * s, dot_c);
        draw::draw_text(rt, title, 416.0 * s, 443.0 * s, 260.0 * s, 28.0 * s, draw::bold(18.0 * s), if is_error { theme::ERROR_TEXT } else { theme::TEXT1 }, draw::ALIGN_LEFT, true);
        draw::draw_text(rt, &worker_text, 400.0 * s, 475.0 * s, 300.0 * s, 22.0 * s, draw::reg(11.5 * s), if running { theme::SUCCESS_SOFT_TEXT } else { theme::TEXT3 }, draw::ALIGN_LEFT, true);
        draw::fill_rect(rt, 400.0 * s, 501.0 * s, 296.0 * s, 1.0 * s, theme::white(0.065));

        draw::draw_text(rt, "输出设备", 400.0 * s, 506.0 * s, 120.0 * s, 22.0 * s, draw::reg(11.5 * s), theme::TEXT3, draw::ALIGN_LEFT, true);
        let dev_short = if snap.selected_device.is_none() || snap.selected_device_name.trim().is_empty() {
            "系统默认输出".to_string()
        } else {
            snap.selected_device_name.clone()
        };
        let dev_short = draw::truncate(&dev_short, draw::reg(12.0 * s), 190.0 * s);
        draw::draw_text(rt, &dev_short, 506.0 * s, 506.0 * s, 190.0 * s, 22.0 * s, draw::reg(12.0 * s), COL_RUNTIME_VALUE, draw::ALIGN_RIGHT, true);

        draw::draw_text(rt, "已发送", 400.0 * s, 528.0 * s, 120.0 * s, 22.0 * s, draw::reg(11.5 * s), theme::TEXT3, draw::ALIGN_LEFT, true);
        let packets = format!("{} packets", draw::thousands(snap.packets_sent));
        let pf = if running { draw::bold(12.0 * s) } else { draw::reg(12.0 * s) };
        draw::draw_text(rt, &packets, 506.0 * s, 528.0 * s, 190.0 * s, 22.0 * s, pf, COL_PACKETS, draw::ALIGN_RIGHT, true);
    }

    // Card 3 — global hotkeys
    {
        draw::draw_text(rt, "快捷键", 754.0 * s, 410.0 * s, 150.0 * s, 22.0 * s, draw::reg(12.0 * s), theme::CARD_HEAD, draw::ALIGN_LEFT, true);
        draw::draw_text(rt, "全局", 882.0 * s, 410.0 * s, 100.0 * s, 22.0 * s, draw::reg(10.5 * s), theme::CARD_MICRO, draw::ALIGN_RIGHT, true);
        let rows: [([&str; 3], &str); 3] = [
            (["⌃", "⌥", "O"], "打开设置"),
            (["⌃", "⌥", "H"], "显示 / 隐藏字幕"),
            (["⌃", "⌥", "Q"], "退出 VeyraSub"),
        ];
        let centers = [455.0f32, 485.0, 515.0];
        let kf = draw::bold(10.5 * s);
        for (i, (keys, desc)) in rows.iter().enumerate() {
            let cy = centers[i] * s;
            let mut kx = 754.0 * s;
            for key in keys.iter() {
                let kw = draw::measure(key, kf) + 12.0 * s;
                draw::fill_rr(rt, kx, cy - 11.0 * s, kw, 22.0 * s, 6.0 * s, theme::KEYCAP);
                draw::stroke_rr(rt, kx, cy - 11.0 * s, kw, 22.0 * s, 6.0 * s, theme::white(0.12), 1.0 * s);
                draw::draw_text(rt, key, kx, cy - 11.0 * s, kw, 22.0 * s, kf, theme::KEYCAP_TEXT, draw::ALIGN_CENTER, true);
                kx += kw + 3.0 * s;
            }
            draw::draw_text(rt, desc, kx + 7.0 * s, cy - 11.0 * s, 150.0 * s, 22.0 * s, draw::reg(12.0 * s), theme::HINT_TEXT, draw::ALIGN_LEFT, true);
        }
    }

    // ---- error bar ---------------------------------------------------------
    if let Some((title, msg)) = error_bar(ctx) {
        let (x, y, bw, bh) = phys(theme::ERROR_BAR, s);
        draw::fill_rr(rt, x, y, bw, bh, 14.0 * s, theme::rgba(0xFF, 0x7A, 0x7A, 0.09));
        draw::stroke_rr(rt, x, y, bw, bh, 14.0 * s, theme::rgba(0xFF, 0x7A, 0x7A, 0.30), 1.0 * s);
        icon_alert(rt, 62.0 * s, 590.0 * s, 16.0 * s, COL_ALERT_ICON, 1.45 * s);
        let tf = draw::bold(12.5 * s);
        let tw = draw::measure(&title, tf);
        draw::draw_text(rt, &title, 78.0 * s, 576.0 * s, tw + 2.0 * s, 28.0 * s, tf, theme::DANGER_TEXT, draw::ALIGN_LEFT, true);
        let bx = 78.0 * s + tw + 8.0 * s;
        let avail = 990.0 * s - bx;
        if avail > 10.0 * s {
            let bf = draw::reg(12.5 * s);
            let body = draw::truncate(&msg, bf, avail);
            draw::draw_text(rt, &body, bx, 576.0 * s, avail, 28.0 * s, bf, theme::DANGER_SOFT_TEXT, draw::ALIGN_LEFT, true);
        }
    }

    // ---- footer ------------------------------------------------------------
    draw::fill_rect(rt, 36.0 * s, 628.0 * s, 968.0 * s, 1.0 * s, theme::white(0.065));
    icon_shield(rt, 44.0 * s, 649.5 * s, 16.0 * s, theme::FOOTER, 1.4 * s);
    draw::draw_text(rt, "本地处理 · 不上传音频", 58.0 * s, 639.0 * s, 300.0 * s, 22.0 * s, draw::reg(11.5 * s), theme::FOOTER, draw::ALIGN_LEFT, true);
    draw::draw_text(rt, &format!("版本 {}", theme::VERSION), 804.0 * s, 639.0 * s, 200.0 * s, 22.0 * s, draw::reg(11.5 * s), theme::FOOTER, draw::ALIGN_RIGHT, true);

    // ---- device dropdown overlay ------------------------------------------
    if ctx.drop_open && device_enabled {
        let g = dropdown_geom(ctx);
        draw_dropdown(rt, ctx, &g, spin);
    }

    // keep the unused-variable checker honest about state booleans that are
    // only meaningful to readers of this layout
    let _ = (idle, exit_enabled, w, h);
}

fn draw_dropdown(
    rt: &Target,
    ctx: &AppCtx,
    g: &DropdownGeom,
    spin: f32,
) {
    let s = ctx.scale;
    let snap = &ctx.snapshot;
    // soft two-layer shadow + popover body
    draw::fill_rr(rt, g.x - 1.0 * s, g.y + 8.0 * s, g.w + 2.0 * s, g.h + 2.0 * s, 18.0 * s, theme::black(0.18));
    draw::fill_rr(rt, g.x - 2.0 * s, g.y + 16.0 * s, g.w + 4.0 * s, g.h + 6.0 * s, 24.0 * s, theme::black(0.14));
    draw::fill_rr(rt, g.x, g.y, g.w, g.h, 14.0 * s, theme::POPOVER);
    draw::stroke_rr(rt, g.x, g.y, g.w, g.h, 14.0 * s, theme::white(0.14), 1.0 * s);

    let rf = draw::reg(13.0 * s);

    // row 0 — system default
    {
        let (ox, oy, ow, oh) = g.option0;
        let sel = is_default_selected(ctx);
        let hov = ctx.hover.as_deref() == Some("main.device.option.0");
        if sel {
            draw::fill_rr(rt, ox, oy, ow, oh, 10.0 * s, theme::with_a(theme::AMBER, 0.10));
        } else if hov {
            draw::fill_rr(rt, ox, oy, ow, oh, 10.0 * s, theme::white(0.06));
        }
        let tc = if sel { theme::AMBER_TEXT } else if hov { theme::TEXT1 } else { COL_OPTION_TEXT };
        let avail = ow - 24.0 * s - 30.0 * s;
        let txt = draw::truncate(DEFAULT_DEVICE_LABEL, rf, avail);
        draw::draw_text(rt, &txt, ox + 12.0 * s, oy, avail, oh, rf, tc, draw::ALIGN_LEFT, true);
        if sel {
            icon_check(rt, ox + ow - 20.0 * s, oy + oh / 2.0, 16.0 * s, theme::AMBER, 1.8 * s);
        }
    }
    draw::fill_rect(rt, g.x + 10.0 * s, g.sep_y, g.w - 20.0 * s, 1.0 * s, theme::white(0.08));

    if let Some((sx, sy, sw, sh)) = g.status {
        let cf = draw::reg(11.5 * s);
        if snap.devices_loading {
            draw_spinner(rt, sx + 22.0 * s, sy + sh / 2.0, 6.0 * s, 1.6 * s, spin, theme::AMBER, theme::with_a(theme::AMBER, 0.25));
            draw::draw_text(rt, "正在查找播放设备…", sx + 40.0 * s, sy, sw - 48.0 * s, sh, draw::reg(12.0 * s), theme::TEXT3, draw::ALIGN_LEFT, true);
        } else {
            draw::draw_text(rt, "未检测到其他播放设备", sx + 12.0 * s, sy, sw - 24.0 * s, sh, cf, theme::TEXT3, draw::ALIGN_LEFT, true);
        }
    }

    for row in &g.rows {
        let Some(dev) = snap.devices.get(row.dev_index) else { continue };
        let hid = format!("main.device.option.{}", row.abs_index);
        let hov = ctx.hover.as_deref() == Some(hid.as_str());
        let sel = match snap.selected_device.as_deref() {
            Some(v) if !v.is_empty() => v == dev.id.as_str(),
            _ => false,
        };
        if sel {
            draw::fill_rr(rt, row.x, row.y, row.w, row.h, 10.0 * s, theme::with_a(theme::AMBER, 0.10));
        } else if hov {
            draw::fill_rr(rt, row.x, row.y, row.w, row.h, 10.0 * s, theme::white(0.06));
        }
        let tc = if sel { theme::AMBER_TEXT } else if hov { theme::TEXT1 } else { COL_OPTION_TEXT };
        let avail = row.w - 24.0 * s - 30.0 * s;
        let txt = draw::truncate(&dev.name, rf, avail);
        let tw = draw::measure(&txt, rf);
        draw::draw_text(rt, &txt, row.x + 12.0 * s, row.y, avail, row.h, rf, tc, draw::ALIGN_LEFT, true);
        if dev.is_default {
            let cf = draw::reg(10.5 * s);
            let cw = draw::measure("默认", cf) + 12.0 * s;
            let cx = row.x + 12.0 * s + tw + 8.0 * s;
            if cx + cw <= row.x + row.w - 34.0 * s {
                let cy = row.y + (row.h - 18.0 * s) / 2.0;
                draw::fill_rr(rt, cx, cy, cw, 18.0 * s, 9.0 * s, theme::white(0.06));
                draw::stroke_rr(rt, cx, cy, cw, 18.0 * s, 9.0 * s, theme::white(0.10), 1.0 * s);
                draw::draw_text(rt, "默认", cx, cy, cw, 18.0 * s, cf, theme::CARD_MICRO, draw::ALIGN_CENTER, true);
            }
        }
        if sel {
            icon_check(rt, row.x + row.w - 20.0 * s, row.y + row.h / 2.0, 16.0 * s, theme::AMBER, 1.8 * s);
        }
    }

    if let (Some(track), Some(thumb)) = (g.track, g.thumb) {
        draw::fill_rr(rt, track.0, track.1, track.2, track.3, 1.5 * s, theme::white(0.06));
        draw::fill_rr(rt, thumb.0, thumb.1, thumb.2, thumb.3, 1.5 * s, theme::white(0.22));
    }
}
// ---------------------------------------------------------------------------
// Vector icons (Direct2D geometry, physical pixels)
// ---------------------------------------------------------------------------

fn draw_spinner(
    rt: &Target,
    cx: f32,
    cy: f32,
    r: f32,
    thick: f32,
    t: f32,
    color: Color,
    base: Color,
) {
    draw::stroke_circle(rt, cx, cy, r, base, thick);
    let pts = draw::arc_points(cx, cy, r, r, -90.0 + t * 360.0, 250.0, 18);
    draw::polyline(rt, &pts, color, thick);
}

fn icon_minimize(rt: &Target, cx: f32, cy: f32, half: f32, color: Color, thick: f32) {
    draw::line(rt, cx - half, cy, cx + half, cy, color, thick);
}

fn icon_close(rt: &Target, cx: f32, cy: f32, half: f32, color: Color, thick: f32) {
    draw::line(rt, cx - half, cy - half, cx + half, cy + half, color, thick);
    draw::line(rt, cx - half, cy + half, cx + half, cy - half, color, thick);
}

fn icon_play(rt: &Target, cx: f32, cy: f32, size: f32, color: Color) {
    let w = size * 0.80;
    let h = size * 0.92;
    let x0 = cx - w * 0.44;
    draw::fill_triangle(rt, (x0, cy - h * 0.5), (x0 + w, cy + 0.01 * size), (x0, cy + h * 0.5), color);
}

fn icon_stop(rt: &Target, cx: f32, cy: f32, size: f32, color: Color) {
    let side = size * 0.613;
    draw::fill_rr(rt, cx - side / 2.0, cy - side / 2.0, side, side, size * 0.147, color);
}

fn icon_chevron(rt: &Target, cx: f32, cy: f32, width: f32, color: Color, thick: f32, up: bool) {
    let half = width * 0.42;
    let hh = width * 0.27;
    let pts = if up {
        [(cx - half, cy + hh), (cx, cy - hh), (cx + half, cy + hh)]
    } else {
        [(cx - half, cy - hh), (cx, cy + hh), (cx + half, cy - hh)]
    };
    draw::polyline(rt, &pts, color, thick);
}

fn icon_check(rt: &Target, cx: f32, cy: f32, size: f32, color: Color, thick: f32) {
    let k = size / 16.0;
    let pts = [
        (cx - 4.4 * k, cy + 0.2 * k),
        (cx - 1.3 * k, cy + 3.3 * k),
        (cx + 4.6 * k, cy - 3.6 * k),
    ];
    draw::polyline(rt, &pts, color, thick);
}

fn icon_refresh(rt: &Target, cx: f32, cy: f32, r: f32, color: Color, thick: f32) {
    let start = -50.0f32;
    let sweep = 282.0f32;
    let pts = draw::arc_points(cx, cy, r, r, start, sweep, 22);
    draw::polyline(rt, &pts, color, thick);
    let end = (start + sweep).to_radians();
    let tip = (cx + r * end.cos(), cy + r * end.sin());
    let back = end - std::f32::consts::FRAC_PI_2;
    for d in [-0.62f32, 0.62] {
        let a = back + d;
        draw::line(rt, tip.0, tip.1, tip.0 + r * 0.55 * a.cos(), tip.1 + r * 0.55 * a.sin(), color, thick);
    }
}

fn icon_power(rt: &Target, cx: f32, cy: f32, size: f32, color: Color, thick: f32) {
    let r = size * 0.36;
    let pts = draw::arc_points(cx, cy, r, r, -52.0, 284.0, 24);
    draw::polyline(rt, &pts, color, thick);
    draw::line(rt, cx, cy - r * 1.32, cx, cy - r * 0.12, color, thick);
}

/// Down-arrow into an open tray (hide-to-tray). Drawn on the same 16-unit
/// grid as the other action-row glyphs.
fn icon_tray(rt: &Target, cx: f32, cy: f32, size: f32, color: Color, thick: f32) {
    let k = size / 16.0;
    draw::line(rt, cx, cy - 6.6 * k, cx, cy - 0.2 * k, color, thick);
    let head = [(cx - 3.2 * k, cy - 3.0 * k), (cx, cy + 0.4 * k), (cx + 3.2 * k, cy - 3.0 * k)];
    draw::polyline(rt, &head, color, thick);
    let tray = [
        (cx - 6.6 * k, cy + 2.4 * k),
        (cx - 6.6 * k, cy + 6.4 * k),
        (cx + 6.6 * k, cy + 6.4 * k),
        (cx + 6.6 * k, cy + 2.4 * k),
    ];
    draw::polyline(rt, &tray, color, thick);
}

fn icon_sliders(rt: &Target, x: f32, y: f32, size: f32, color: Color, bg: Color) {
    let k = size / 16.0;
    for yy in [4.0f32, 8.0, 12.0] {
        draw::line(rt, x + 1.0 * k, y + yy * k, x + 15.0 * k, y + yy * k, color, 1.4 * k);
    }
    for (kx, ky) in [(9.8f32, 4.0f32), (5.0, 8.0), (10.5, 12.0)] {
        let px = x + kx * k;
        let py = y + ky * k;
        let rr = 2.1 * k;
        draw::fill_circle(rt, px, py, rr, bg);
        draw::stroke_circle(rt, px, py, rr, color, 1.35 * k);
    }
}

fn icon_waveform(rt: &Target, cx: f32, cy: f32, size: f32, color: Color) {
    let offs = [-0.34f32, -0.17, 0.0, 0.17, 0.34];
    let hs = [0.36f32, 0.66, 0.94, 0.58, 0.28];
    let thick = (size * 0.105).max(1.2);
    for i in 0..5 {
        let x = cx + offs[i] * size;
        let hh = hs[i] * size;
        draw::line(rt, x, cy - hh / 2.0, x, cy + hh / 2.0, color, thick);
    }
}

fn icon_alert(rt: &Target, cx: f32, cy: f32, size: f32, color: Color, thick: f32) {
    let hw = size * 0.44;
    let hh = size * 0.40;
    let pts = [
        (cx, cy - hh),
        (cx + hw, cy + hh * 0.82),
        (cx - hw, cy + hh * 0.82),
        (cx, cy - hh),
    ];
    draw::polyline(rt, &pts, color, thick);
    draw::line(rt, cx, cy - hh * 0.24, cx, cy + hh * 0.28, color, thick);
    draw::fill_circle(rt, cx, cy + hh * 0.58, thick * 0.62, color);
}

fn icon_shield(rt: &Target, cx: f32, cy: f32, size: f32, color: Color, thick: f32) {
    let k = size / 16.0;
    let pts = [
        (cx - 5.9 * k, cy - 5.6 * k),
        (cx, cy - 7.2 * k),
        (cx + 5.9 * k, cy - 5.6 * k),
        (cx + 5.9 * k, cy + 0.6 * k),
        (cx + 3.4 * k, cy + 4.4 * k),
        (cx, cy + 6.9 * k),
        (cx - 3.4 * k, cy + 4.4 * k),
        (cx - 5.9 * k, cy + 0.6 * k),
        (cx - 5.9 * k, cy - 5.6 * k),
    ];
    draw::polyline(rt, &pts, color, thick);
    let ck = [
        (cx - 2.6 * k, cy + 0.1 * k),
        (cx - 0.6 * k, cy + 2.2 * k),
        (cx + 3.0 * k, cy - 2.1 * k),
    ];
    draw::polyline(rt, &ck, color, thick);
}
