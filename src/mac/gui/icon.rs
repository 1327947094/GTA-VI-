//! 应用图标与托盘模板图标（macOS 版，对应 Windows `src/gui/icon.rs`）。
//!
//! Windows 用 `LoadImageW` 从 exe 内嵌的 `RT_GROUP_ICON` 取 `HICON`；macOS 版从
//! `crate::mac_sys::install_root()/assets/icons/app-*.png` 读取 PNG，用
//! CoreGraphics 解码成 `CGImage`（可直接给 `draw::draw_image`），或包成 `NSImage`
//! 给 Dock/托盘用。
//!
//! 托盘图标不是 PNG 直接缩放，而是用代码在 36×36 位图上画一个“V + 下划线”的
//! 模板图（`NSImage.setTemplate(true)`）：模板图只取 alpha，由系统按菜单栏明暗着色
//! 成白/黑，和 Designed-for-macOS 的状态项视觉一致。

use std::path::PathBuf;
use std::ptr;

use objc2::{AnyThread, MainThreadMarker};
use objc2_app_kit::{NSApplication, NSImage};
use objc2_core_foundation::{CFData, CFRetained, CGSize};
use objc2_core_graphics::{CGColorRenderingIntent, CGDataProvider, CGImage};

use super::draw::{self, Target};
use super::theme::Color;

/// 保留 Windows `icon.rs` 的常量名（mac 上没有资源 id，仅作兼容占位）。
pub const APP_ICON_RESOURCE_ID: u32 = 1;

/// `assets/icons` 里可用的应用图标尺寸（PNG 像素边长）。
const APP_ICON_SIZES: [u32; 8] = [16, 24, 32, 48, 64, 128, 256, 512];

fn icons_dir() -> PathBuf {
    crate::mac_sys::install_root().join("assets").join("icons")
}

/// 某个尺寸的 PNG 路径（存在才返回）。
pub fn app_icon_path(px: u32) -> Option<PathBuf> {
    let p = icons_dir().join(format!("app-{px}.png"));
    if p.is_file() { Some(p) } else { None }
}

/// 把 PNG 文件解码成 `CGImage`（解码失败返回 None）。
pub fn cg_image_from_png(path: &std::path::Path) -> Option<CFRetained<CGImage>> {
    let bytes = std::fs::read(path).ok()?;
    if bytes.is_empty() {
        return None;
    }
    let data = CFData::from_bytes(&bytes);
    let provider = CGDataProvider::with_cf_data(Some(&data))?;
    unsafe {
        CGImage::with_png_data_provider(
            Some(&provider),
            ptr::null(),
            true,
            CGColorRenderingIntent::RenderingIntentDefault,
        )
    }
}

/// 选一个最接近 `want_px` 的应用图标 PNG（优先 ≥ 需求的最近尺寸，否则最大的可用尺寸），
/// 解码成 `CGImage`。`want_px` 是物理像素边长。
pub fn app_cg_image(want_px: u32) -> Option<CFRetained<CGImage>> {
    let mut chosen: Option<u32> = None;
    for &s in &APP_ICON_SIZES {
        if app_icon_path(s).is_none() {
            continue;
        }
        if s >= want_px {
            chosen = Some(s);
            break;
        }
        chosen = Some(s);
    }
    let size = chosen?;
    cg_image_from_png(&app_icon_path(size)?)
}

/// 应用图标 `NSImage`，逻辑尺寸 `size_pt` 点（位图用 ≥ `size_pt * 2` 的 PNG 保证 Retina 清晰）。
pub fn app_ns_image(size_pt: f32) -> Option<objc2::rc::Retained<NSImage>> {
    let want = (size_pt.max(1.0) * 2.0).round() as u32;
    let cg = app_cg_image(want)?;
    let image = NSImage::initWithCGImage_size(NSImage::alloc(), &cg, CGSize::new(size_pt as f64, size_pt as f64));
    Some(image)
}

/// 设置 Dock 图标（`NSApplication.setApplicationIconImage`）。成功返回 true。
/// 应用以裸二进制/未签名 .app 运行、Info.plist 里没有 CFBundleIconFile 时尤其需要这一步。
pub fn install_dock_icon(mtm: MainThreadMarker) -> bool {
    let Some(image) = app_ns_image(256.0) else { return false };
    let app = NSApplication::sharedApplication(mtm);
    unsafe {
        app.setApplicationIconImage(Some(&image));
    }
    true
}

/// 托盘模板图标（18pt，36×36 物理像素，alpha-only 模板图）：V 字形 + 下划线。
/// 用 `draw` 的圆头折线直接画到位图上；`NSImage.setTemplate(true)` 后由系统按菜单栏
/// 明暗自动着色（无需彩色 PNG）。
pub fn tray_template_image() -> Option<objc2::rc::Retained<NSImage>> {
    let target = Target::new(18, 18, 2.0); // 36×36 px；所有绘制坐标均为物理像素
    draw::clear(&target, Color { r: 0.0, g: 0.0, b: 0.0, a: 0.0 });
    let ink = Color { r: 0.0, g: 0.0, b: 0.0, a: 1.0 };
    // V 字形（圆头折线）与底部下划线；位置按 36×36 画布调好，12~18pt 下都清晰。
    draw::polyline(&target, &[(9.5, 7.0), (18.0, 25.5), (26.5, 7.0)], ink, 5.0);
    draw::line(&target, 13.0, 30.0, 23.0, 30.0, ink, 3.6);
    let cg = target.snapshot()?;
    let image = NSImage::initWithCGImage_size(NSImage::alloc(), &cg, CGSize::new(18.0, 18.0));
    image.setTemplate(true);
    Some(image)
}

/// 备用：直接把 16px 的 `app-16.png` 包成 16pt 模板 `NSImage`（若想用彩色图标而非 V 字形）。
pub fn app_template_small_image() -> Option<objc2::rc::Retained<NSImage>> {
    let cg = app_cg_image(32)?;
    let image = NSImage::initWithCGImage_size(NSImage::alloc(), &cg, CGSize::new(16.0, 16.0));
    image.setTemplate(true);
    Some(image)
}

/// 读取 `assets/icons` 下的任意 PNG 为 `NSImage`（调试/高级用途）。
pub fn ns_image_named(file_name: &str, size_pt: f32) -> Option<objc2::rc::Retained<NSImage>> {
    let cg = cg_image_from_png(&icons_dir().join(file_name))?;
    let image = NSImage::initWithCGImage_size(NSImage::alloc(), &cg, CGSize::new(size_pt as f64, size_pt as f64));
    Some(image)
}
