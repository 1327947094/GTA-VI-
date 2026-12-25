//! Application icon loading.
//!
//! `build.rs` embeds `assets/icons/app.ico` into the `veyrasub` binary as
//! an `RT_GROUP_ICON` resource with id 1 (its images have ids `1..=N`).
//! The helpers here load that embedded icon from the current module, so the
//! main window, taskbar button and tray icon can all use the same artwork
//! without shipping or locating a separate `.ico` file at runtime.

use windows::Win32::Foundation::HINSTANCE;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{HICON, IMAGE_ICON, LR_DEFAULTCOLOR, LoadImageW};
use windows::core::PCWSTR;

/// Resource id of the embedded `RT_GROUP_ICON` (see `build.rs`).
pub const APP_ICON_RESOURCE_ID: u32 = 1;

/// Load the embedded application icon at `size` x `size` pixels.
///
/// `size` is in physical pixels: use `GetSystemMetrics(SM_CXSMICON)` for the
/// notification-area / title-bar icon and `SM_CXICON` for a large icon.
/// The image is loaded with `IMAGE_ICON` and `LR_DEFAULTCOLOR` from the current
/// executable's own resources (not a shared or memory-only handle), so the
/// caller owns the returned `HICON` and releases it with `DestroyIcon` when it
/// is no longer shown.
///
/// Returns `HICON::default()` (a null handle) when `size` is not positive or
/// the resource cannot be loaded.
pub fn load_app_icon(size: i32) -> HICON {
    if size <= 0 {
        return HICON::default();
    }
    let Some(module) = current_module() else {
        return HICON::default();
    };
    // MAKEINTRESOURCEW(id): the id occupies the low word of the pointer.
    let resource = (APP_ICON_RESOURCE_ID & 0xFFFF) as u16;
    let resource = PCWSTR::from_raw(resource as usize as *const u16);
    unsafe {
        LoadImageW(
            Some(module),
            resource,
            IMAGE_ICON,
            size,
            size,
            LR_DEFAULTCOLOR,
        )
    }
    .map(|handle| HICON(handle.0))
    .unwrap_or_default()
}

/// Handle of the module this code is linked into (the GUI executable).
fn current_module() -> Option<HINSTANCE> {
    unsafe { GetModuleHandleW(None) }
        .ok()
        .map(|module| HINSTANCE(module.0))
}
