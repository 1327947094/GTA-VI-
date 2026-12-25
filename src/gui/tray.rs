//! Native notification-area (system tray) icon for the VeyraSub main window.
//!
//! The icon lives on the main window's HWND (no extra message-only window):
//! `Shell_NotifyIconW` delivers mouse events to [`WM_TRAY`] and popup-menu
//! commands arrive as ordinary `WM_COMMAND` notifications. Window show and
//! exit go through `super::main_window` helpers so tray commands take exactly
//! the same paths as the in-window buttons and hotkeys.

use std::ffi::c_void;
use std::mem::size_of;
use std::sync::OnceLock;

use windows::core::w;
use windows::Win32::Foundation::{HWND, LPARAM, POINT, WPARAM};
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DestroyMenu, GetCursorPos, GetSystemMetrics, PostMessageW,
    RegisterWindowMessageW, SetForegroundWindow, SetMenuDefaultItem, TrackPopupMenuEx, HICON, MF_SEPARATOR,
    MF_STRING, SM_CXSMICON, TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_RIGHTBUTTON, WM_APP, WM_CONTEXTMENU,
    WM_LBUTTONDBLCLK, WM_LBUTTONUP, WM_NULL, WM_RBUTTONUP,
};

/// Callback message the shell posts to the main window for this icon.
/// Distinct from `WM_APP_DESTROY` (`WM_APP + 0x51`) in `main_window`.
pub const WM_TRAY: u32 = WM_APP + 0x52;

/// `NOTIFYICONDATAW.uID`; unique for the main window (only one icon).
const TRAY_UID: u32 = 0x5653;
const TRAY_TIP: &str = "VeyraSub · 本地字幕";

/// Popup-menu command ids (sent back as `WM_COMMAND` low word).
pub const CMD_SHOW: u32 = 1;
pub const CMD_TOGGLE_CAPTIONS: u32 = 2;
pub const CMD_EXIT: u32 = 3;

static TASKBAR_CREATED: OnceLock<u32> = OnceLock::new();

/// `RegisterWindowMessageW("TaskbarCreated")`: broadcast by Explorer after a
/// restart, so the icon can be re-added when the taskbar reappears. Returns
/// `u32::MAX` when registration fails, a value no window message can have.
pub fn taskbar_created_message() -> u32 {
    *TASKBAR_CREATED.get_or_init(|| unsafe {
        let id = RegisterWindowMessageW(w!("TaskbarCreated"));
        if id != 0 {
            id
        } else {
            u32::MAX
        }
    })
}

fn icon_size() -> i32 {
    let cx = unsafe { GetSystemMetrics(SM_CXSMICON) };
    if cx > 0 {
        cx
    } else {
        16
    }
}

static TRAY_HICON: OnceLock<isize> = OnceLock::new();

/// The tray icon is loaded once and reused for re-adds (Explorer restart,
/// shell-not-ready retries); the handle stays valid until the process exits.
fn tray_icon() -> HICON {
    let raw = *TRAY_HICON.get_or_init(|| super::icon::load_app_icon(icon_size()).0 as isize);
    HICON(raw as *mut c_void)
}

fn tray_nid(hwnd: HWND) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: TRAY_UID,
        ..Default::default()
    }
}

fn fill_tip(nid: &mut NOTIFYICONDATAW, text: &str) {
    let max = nid.szTip.len().saturating_sub(1);
    for (slot, unit) in nid.szTip.iter_mut().zip(text.encode_utf16()).take(max) {
        *slot = unit;
    }
}

/// Add (or re-add) the notification-area icon. Returns false when the shell
/// is not ready yet; the main window's timer retries and the `TaskbarCreated`
/// broadcast triggers another attempt after an Explorer restart.
pub fn install(hwnd: HWND) -> bool {
    if hwnd.0.is_null() {
        return false;
    }
    unsafe {
        let mut nid = tray_nid(hwnd);
        nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        nid.uCallbackMessage = WM_TRAY;
        nid.hIcon = tray_icon();
        fill_tip(&mut nid, TRAY_TIP);
        Shell_NotifyIconW(NIM_ADD, &nid).as_bool()
    }
}

/// Remove the icon (`NIM_DELETE`). Called from `WM_DESTROY`; harmless if the
/// icon is already gone (e.g. Explorer restarted and had not been re-added).
pub fn remove(hwnd: HWND) {
    if hwnd.0.is_null() {
        return;
    }
    unsafe {
        let nid = tray_nid(hwnd);
        let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrayEvent {
    Show,
    Menu,
    Ignore,
}

/// Without `NOTIFYICON_VERSION_4` the low word of lParam is the mouse message
/// itself (the high word is zero, or the icon id on newer shells).
pub fn classify(lparam: LPARAM) -> TrayEvent {
    match (lparam.0 & 0xFFFF) as u32 {
        WM_LBUTTONUP | WM_LBUTTONDBLCLK => TrayEvent::Show,
        WM_RBUTTONUP | WM_CONTEXTMENU => TrayEvent::Menu,
        _ => TrayEvent::Ignore,
    }
}

/// `WM_TRAY` handler. Left click restores and activates the main window;
/// right click opens the popup menu (its commands come back as `WM_COMMAND`).
pub fn on_callback(hwnd: HWND, lparam: LPARAM) {
    match classify(lparam) {
        TrayEvent::Show => super::main_window::show_main_window(hwnd),
        TrayEvent::Menu => show_menu(hwnd),
        TrayEvent::Ignore => {}
    }
}

fn show_menu(hwnd: HWND) {
    unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        let _ = AppendMenuW(menu, MF_STRING, CMD_SHOW as usize, w!("显示主窗口"));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, w!(""));
        let _ = AppendMenuW(menu, MF_STRING, CMD_TOGGLE_CAPTIONS as usize, w!("显示 / 隐藏字幕"));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, w!(""));
        let _ = AppendMenuW(menu, MF_STRING, CMD_EXIT as usize, w!("退出 VeyraSub"));
        let _ = SetMenuDefaultItem(menu, CMD_SHOW, 0);
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        // Required by the shell so the menu closes when the user clicks
        // elsewhere (the classic notification-icon popup-menu recipe).
        let _ = SetForegroundWindow(hwnd);
        let _ = TrackPopupMenuEx(
            menu,
            (TPM_RIGHTBUTTON | TPM_LEFTALIGN | TPM_BOTTOMALIGN).0,
            pt.x,
            pt.y,
            hwnd,
            None,
        );
        let _ = DestroyMenu(menu);
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
    }
}

/// `WM_COMMAND` handler for the tray popup menu (lParam == 0 for menu items).
pub fn on_command(hwnd: HWND, cmd: u32) {
    match cmd {
        CMD_SHOW => super::main_window::show_main_window(hwnd),
        CMD_TOGGLE_CAPTIONS => super::main_window::tray_toggle_captions(),
        CMD_EXIT => super::main_window::request_exit(hwnd),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::WindowsAndMessaging::WM_MOUSEMOVE;

    #[test]
    fn click_classification_uses_the_low_word() {
        assert_eq!(classify(LPARAM(WM_LBUTTONUP as isize)), TrayEvent::Show);
        assert_eq!(classify(LPARAM(WM_LBUTTONDBLCLK as isize)), TrayEvent::Show);
        assert_eq!(classify(LPARAM(WM_RBUTTONUP as isize)), TrayEvent::Menu);
        assert_eq!(classify(LPARAM(WM_CONTEXTMENU as isize)), TrayEvent::Menu);
        // An icon id in the high word must not change the classification.
        assert_eq!(
            classify(LPARAM(((TRAY_UID as isize) << 16) | WM_LBUTTONUP as isize)),
            TrayEvent::Show
        );
        assert_eq!(classify(LPARAM(WM_MOUSEMOVE as isize)), TrayEvent::Ignore);
        assert_eq!(classify(LPARAM(0)), TrayEvent::Ignore);
    }
}
