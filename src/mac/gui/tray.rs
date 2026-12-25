//! 菜单栏状态项（`NSStatusItem`），对应 Windows 的托盘图标 `src/gui/tray.rs`。
//!
//! 与 Windows 的差异：
//! * Windows 用 `Shell_NotifyIconW` 挂到主窗口 HWND 上，**左键**恢复主窗口、**右键**弹菜单。
//!   macOS 的惯例是点击菜单栏图标直接弹出 `NSMenu`，所以这里把 Windows 右键菜单的三项
//!   原样做成菜单项（第一项 “显示主窗口” 加粗，等同 Windows 的默认菜单项/左键行为）：
//!   显示主窗口 / 显示·隐藏字幕 / 退出 VeyraSub。
//! * 动作通过 `install(handler)` 的闭包回调；最省事的是 `install_for_window(&win)`：
//!   它把动作作为 [`UiEvent::Tray`] 投递到该窗口的事件队列（handler 收到的 `UiEvent::Tray`
//!   里带同样的 `TrayAction`）。
//! * 状态项/菜单/target 保存在线程本地 `TRAY` 里，直到 [`remove`]（或进程退出）。

use std::cell::RefCell;
use std::rc::Rc;

use objc2::runtime::{AnyObject, NSObjectProtocol};
use objc2::{define_class, msg_send, sel, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{NSMenu, NSMenuItem, NSStatusBar, NSStatusItem, NSSquareStatusItemLength};
use objc2_foundation::{NSObject, NSString};

use super::icon;
use super::mac_window::{MacWindow, UiEvent};

/// 状态项 tooltip（同 Windows `TRAY_TIP`）。
pub const TRAY_TIP: &str = "VeyraSub · 本地字幕";

/// 菜单命令 tag（与 Windows `CMD_SHOW` / `CMD_TOGGLE_CAPTIONS` / `CMD_EXIT` 数值一致）。
pub const CMD_SHOW: u32 = 1;
pub const CMD_TOGGLE_CAPTIONS: u32 = 2;
pub const CMD_EXIT: u32 = 3;

/// 托盘菜单动作。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrayAction {
    /// 显示主窗口（Windows 左键 / 菜单第一项）。
    Show,
    /// 显示 / 隐藏字幕（`main_window::tray_toggle_captions`）。
    ToggleCaptions,
    /// 退出 VeyraSub（`main_window::request_exit`）。
    Exit,
}

type Handler = Rc<dyn Fn(TrayAction)>;

struct TrayState {
    item: RefCell<Option<objc2::rc::Retained<NSStatusItem>>>,
    _menu: objc2::rc::Retained<NSMenu>,
    _target: objc2::rc::Retained<TrayTarget>,
    handler: Handler,
}

thread_local! {
    static TRAY: RefCell<Option<TrayState>> = const { RefCell::new(None) };
}

struct TrayTargetIvars {}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = TrayTargetIvars]
    struct TrayTarget;

    impl TrayTarget {
        #[unsafe(method(onTrayAction:))]
        fn on_tray_action(&self, sender: Option<&NSMenuItem>) {
            let Some(item) = sender else { return };
            let action = match item.tag() as u32 {
                CMD_SHOW => TrayAction::Show,
                CMD_TOGGLE_CAPTIONS => TrayAction::ToggleCaptions,
                CMD_EXIT => TrayAction::Exit,
                _ => return,
            };
            dispatch(action);
        }
    }

    unsafe impl NSObjectProtocol for TrayTarget {}
);

fn dispatch(action: TrayAction) {
    // 先克隆 handler（Rc）再在借用之外调用：handler 内部可以安全地调用 tray::remove()/install()。
    let handler = TRAY.with(|cell| cell.borrow().as_ref().map(|s| s.handler.clone()));
    if let Some(h) = handler {
        h(action);
    }
}

fn make_item(mtm: MainThreadMarker, title: &str, tag: u32, target: &TrayTarget) -> objc2::rc::Retained<NSMenuItem> {
    let item = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            &NSString::from_str(title),
            Some(sel!(onTrayAction:)),
            &NSString::from_str(""),
        )
    };
    item.setTag(tag as isize);
    unsafe {
        item.setTarget(Some(target.as_any()));
    }
    item.setEnabled(true);
    item
}

impl TrayTarget {
    fn as_any(&self) -> &AnyObject {
        unsafe { &*(self as *const TrayTarget as *const AnyObject) }
    }
}

/// 安装菜单栏状态项；若此前已安装则先移除（不会泄漏旧的状态项）。
///
/// `handler` 在主线程、用户点选菜单项时同步调用（不在任何 `RefCell` 借用期间）。
/// 必须在主线程调用且 `NSApplication` 已初始化（见 `mac_window::init_app`）。
pub fn install<F>(handler: F) -> bool
where
    F: Fn(TrayAction) + 'static,
{
    remove();
    let Some(mtm) = MainThreadMarker::new() else { return false };

    let target: objc2::rc::Retained<TrayTarget> = unsafe {
        let this = TrayTarget::alloc(mtm).set_ivars(TrayTargetIvars {});
        msg_send![super(this), init]
    };

    let bar = NSStatusBar::systemStatusBar();
    // NSSquareStatusItemLength 是 AppKit 的全局常量（不可变 static，读取无需 unsafe）。
    let item = bar.statusItemWithLength(NSSquareStatusItemLength);
    if let Some(button) = item.button(mtm) {
        match icon::tray_template_image() {
            Some(image) => button.setImage(Some(&image)),
            None => button.setTitle(&NSString::from_str("V")),
        }
        button.setToolTip(Some(&NSString::from_str(TRAY_TIP)));
    }

    let menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &NSString::from_str("VeyraSub"));
    menu.setAutoenablesItems(false);
    let show = make_item(mtm, "显示主窗口", CMD_SHOW, &target);
    let toggle = make_item(mtm, "显示 / 隐藏字幕", CMD_TOGGLE_CAPTIONS, &target);
    let exit = make_item(mtm, "退出 VeyraSub", CMD_EXIT, &target);
    menu.addItem(&show);
    menu.addItem(&NSMenuItem::separatorItem(mtm));
    menu.addItem(&toggle);
    menu.addItem(&NSMenuItem::separatorItem(mtm));
    menu.addItem(&exit);
    item.setMenu(Some(&menu));

    TRAY.with(|cell| {
        *cell.borrow_mut() = Some(TrayState {
            item: RefCell::new(Some(item.clone())),
            _menu: menu,
            _target: target,
            handler: Rc::new(handler),
        });
    });
    true
}

/// 便捷入口：把托盘动作作为 `UiEvent::Tray(TrayAction)` 投递到 `win` 的事件队列。
pub fn install_for_window(win: &MacWindow) -> bool {
    let w = win.clone();
    install(move |action| {
        w.post_event(UiEvent::Tray(action));
    })
}

/// 移除菜单栏状态项并卸载 handler。
pub fn remove() {
    let state = TRAY.with(|cell| cell.borrow_mut().take());
    if let Some(state) = state {
        if let Some(item) = state.item.borrow_mut().take() {
            NSStatusBar::systemStatusBar().removeStatusItem(&item);
        }
        // state 的 _menu/_target 随 state 一起释放（NSMenu 的 target 是弱引用，菜单已随状态项移除）。
    }
}

/// 是否已安装状态项。
pub fn is_installed() -> bool {
    TRAY.with(|cell| cell.borrow().is_some())
}

/// 更新状态项 tooltip。
pub fn set_tooltip(text: &str) {
    TRAY.with(|cell| {
        if let Some(state) = cell.borrow().as_ref() {
            if let Some(item) = state.item.borrow().as_ref() {
                if let Some(mtm) = MainThreadMarker::new() {
                    if let Some(button) = item.button(mtm) {
                        button.setToolTip(Some(&NSString::from_str(text)));
                    }
                }
            }
        }
    });
}

/// 显示/隐藏状态项图标（不卸载菜单与 handler）。
pub fn set_visible(visible: bool) {
    TRAY.with(|cell| {
        if let Some(state) = cell.borrow().as_ref() {
            if let Some(item) = state.item.borrow().as_ref() {
                item.setVisible(visible);
            }
        }
    });
}
