//! 原生“选择文件夹”对话框（macOS：`NSOpenPanel`；对应 Windows `SHBrowseForFolderW`）。
//!
//! 模态调用（`runModal`），阻塞到用户选择或取消。必须在主线程调用。
//!
//! 与 Windows 签名对比：Windows 是 `pick_folder(owner: HWND, title: &str)`；
//! macOS 版第一个参数换成 [`MacWindow`]（仅用于签名对齐；模态面板本身不需要 owner）。
//! 不想传窗口时用 [`pick_folder_without_owner`] / [`pick_dir`]。

use std::path::PathBuf;

use objc2::MainThreadMarker;
use objc2_app_kit::NSOpenPanel;
use objc2_foundation::NSString;

use super::mac_window::MacWindow;

/// Show the modal folder chooser. Returns `None` on cancel/error.
///
/// `owner` 仅作签名对齐（Windows 的 `HWND` → `&MacWindow`）；面板用 `runModal` 显示。
pub fn pick_folder(_owner: &MacWindow, title: &str) -> Option<PathBuf> {
    pick_folder_without_owner(title)
}

/// 不指定 owner 窗口的模态目录选择。
pub fn pick_folder_without_owner(title: &str) -> Option<PathBuf> {
    pick_dir(title, None)
}

/// 通用入口：`title` 为面板标题；`start_dir` 可选起始目录（例如当前资源目录）。
pub fn pick_dir(title: &str, start_dir: Option<&std::path::Path>) -> Option<PathBuf> {
    let mtm = MainThreadMarker::new()?;
    let panel = NSOpenPanel::openPanel(mtm);
    panel.setCanChooseDirectories(true);
    panel.setCanChooseFiles(false);
    panel.setAllowsMultipleSelection(false);
    panel.setCanCreateDirectories(true);
    panel.setTitle(Some(&NSString::from_str(title)));
    panel.setPrompt(Some(&NSString::from_str("选择")));
    if let Some(dir) = start_dir {
        let dir_str = dir.to_string_lossy();
        if !dir_str.is_empty() {
            let url = objc2_foundation::NSURL::fileURLWithPath_isDirectory(&NSString::from_str(&dir_str), true);
            panel.setDirectoryURL(Some(&url));
        }
    }
    // NSModalResponseOK == 1；取消/失败都返回 None。
    if panel.runModal() != 1 {
        return None;
    }
    let url = panel.URL()?;
    let path = url.path()?;
    let text = path.to_string();
    if text.is_empty() { None } else { Some(PathBuf::from(text)) }
}
