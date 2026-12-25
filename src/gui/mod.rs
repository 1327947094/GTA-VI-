//! VeyraSub 0.3.0 native desktop shell.
//!
//! Module root: CLI parsing for the desktop path, the single-instance mutex
//! and the process entry into [`app::run`]. Rendering lives in
//! [`main_window`], [`draw`] and [`theme`]; backend/editor integration is
//! provided by the sibling `backend` and `editor` modules.

pub mod app;
pub mod backend;
pub mod draw;
pub mod editor;
pub mod folder_picker;
pub mod icon;
pub mod main_window;
pub mod test_api;
pub mod theme;
pub mod tray;

// Import `CreateMutexW` directly so the last-error check immediately follows
// the kernel32 call, without helper wrappers between them.
#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateMutexW(
        lp_mutex_attributes: *const c_void,
        b_initial_owner: i32,
        lp_name: *const u16,
    ) -> *mut c_void;
    fn GetLastError() -> u32;
    fn CloseHandle(h_object: *mut c_void) -> i32;
}

const ERROR_ALREADY_EXISTS: u32 = 183;
/// Versioned, private object name. A generic `VeyraSubApp` name collides with
/// unrelated objects and can make `CreateMutexW` fail with access denied.
const INSTANCE_MUTEX_NAME: &str =
    "Local\\VeyraSub.Desktop.SingleInstance.{7F3D8B52-6F7B-4E9C-9A41-9A0A0D14B6E1}.v1";

use std::ffi::{c_void, OsString};
use std::path::PathBuf;

use windows::core::w;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowW, IsIconic, IsWindowVisible, SetForegroundWindow, ShowWindow, SW_RESTORE, SW_SHOWNORMAL,
};

/// Parsed desktop-app command line (also accepts the core passthrough options
/// so `--app-dir DIR --manifest FILE` launches the GUI, per the CLI ruling).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Cli {
    pub app_dir: Option<PathBuf>,
    pub config: Option<PathBuf>,
    pub python: Option<PathBuf>,
    pub manifest: Option<PathBuf>,
    pub core: Option<PathBuf>,
    pub device_id: Option<String>,
    pub device_label: Option<String>,
    pub verbose: bool,
    pub gui: bool,
}

/// Split `--name=value` into its parts; plain arguments are returned as-is.
fn split_flag(arg: &str) -> (&str, Option<&str>) {
    match arg.split_once('=') {
        Some((name, value)) => (name, Some(value)),
        None => (arg, None),
    }
}

impl Cli {
    /// Parse the GUI-side arguments. Unknown tokens are ignored so that a
    /// future flag from a launcher never blocks startup.
    pub fn parse(args: &[OsString]) -> Cli {
        let mut cli = Cli::default();
        let mut i = 0usize;
        while i < args.len() {
            let text = args[i].to_string_lossy().into_owned();
            i += 1;
            let (name, inline) = split_flag(&text);
            let mut take_value = |inline: Option<&str>, i: &mut usize| -> Option<String> {
                if let Some(v) = inline {
                    return Some(v.to_string());
                }
                if *i < args.len() {
                    let v = args[*i].to_string_lossy().into_owned();
                    *i += 1;
                    Some(v)
                } else {
                    None
                }
            };
            match name {
                "--app-dir" => {
                    if let Some(v) = take_value(inline, &mut i) {
                        if !v.is_empty() {
                            cli.app_dir = Some(PathBuf::from(v));
                        }
                    }
                }
                "--config" => {
                    if let Some(v) = take_value(inline, &mut i) {
                        if !v.is_empty() {
                            cli.config = Some(PathBuf::from(v));
                        }
                    }
                }
                "--python" => {
                    if let Some(v) = take_value(inline, &mut i) {
                        if !v.is_empty() {
                            cli.python = Some(PathBuf::from(v));
                        }
                    }
                }
                "--manifest" => {
                    if let Some(v) = take_value(inline, &mut i) {
                        if !v.is_empty() {
                            cli.manifest = Some(PathBuf::from(v));
                        }
                    }
                }
                "--core" => {
                    if let Some(v) = take_value(inline, &mut i) {
                        if !v.is_empty() {
                            cli.core = Some(PathBuf::from(v));
                        }
                    }
                }
                "--device-id" => {
                    if let Some(v) = take_value(inline, &mut i) {
                        cli.device_id = Some(v);
                    }
                }
                "--device-label" => {
                    if let Some(v) = take_value(inline, &mut i) {
                        cli.device_label = Some(v);
                    }
                }
                "--verbose" | "-v" => cli.verbose = true,
                "--gui" => cli.gui = true,
                _ => {}
            }
        }
        cli
    }
}

/// Holds the single-instance mutex for the lifetime of the first instance.
pub struct InstanceGuard {
    mutex: *mut c_void,
}

impl Drop for InstanceGuard {
    fn drop(&mut self) {
        if !self.mutex.is_null() {
            unsafe {
                let _ = CloseHandle(self.mutex);
            }
        }
    }
}

pub enum Instance {
    First(InstanceGuard),
    AlreadyRunning,
}

/// Acquire [`INSTANCE_MUTEX_NAME`]. When another instance already owns the mutex,
/// bring its main window to the foreground (best effort; it may still be
/// creating its window) and report `AlreadyRunning`.
pub fn acquire_instance() -> Instance {
    let name: Vec<u16> = format!("{INSTANCE_MUTEX_NAME}\0").encode_utf16().collect();
    let mutex = unsafe { CreateMutexW(std::ptr::null(), 1, name.as_ptr()) };
    if mutex.is_null() {
        // Mutex creation failed for an unexpected reason: do not lock the
        // user out of the app, continue as a normal instance.
        return Instance::First(InstanceGuard { mutex });
    }
    let already = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
    if !already {
        return Instance::First(InstanceGuard { mutex });
    }
    unsafe {
        let _ = CloseHandle(mutex);
    }
    focus_existing_instance();
    Instance::AlreadyRunning
}

fn focus_existing_instance() {
    for attempt in 0..12 {
        match unsafe { FindWindowW(w!("VeyraSubAppClass"), None) } {
            Ok(hwnd) if !hwnd.0.is_null() => {
                bring_to_front(hwnd);
                return;
            }
            _ => {
                if attempt < 11 {
                    std::thread::sleep(std::time::Duration::from_millis(80));
                }
            }
        }
    }
}

fn bring_to_front(hwnd: HWND) {
    unsafe {
        // The main window may be hidden in the tray: SW_RESTORE alone is not
        // reliable for a window hidden with SW_HIDE, so show it explicitly
        // first. SW_SHOWNORMAL also restores a minimized window.
        if !IsWindowVisible(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_SHOWNORMAL);
        }
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        let _ = SetForegroundWindow(hwnd);
    }
}

/// Process entry for the GUI path (called from `src/bin/veyrasub.rs`).
pub fn run(cli: Cli) -> i32 {
    // Per-monitor v2 DPI awareness must be set before any window exists.
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    match acquire_instance() {
        Instance::AlreadyRunning => 0,
        Instance::First(guard) => {
            let code = app::run(cli);
            drop(guard);
            code
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn os(args: &[&str]) -> Vec<OsString> {
        args.iter().map(OsString::from).collect()
    }

    #[test]
    fn parses_gui_flags_with_both_separator_styles() {
        let cli = Cli::parse(&os(&[
            "--app-dir",
            "C:\\App",
            "--config=D:\\cfg.json",
            "--python",
            "py.exe",
            "--manifest=m.json",
            "--verbose",
            "--gui",
        ]));
        assert_eq!(cli.app_dir, Some(PathBuf::from("C:\\App")));
        assert_eq!(cli.config, Some(PathBuf::from("D:\\cfg.json")));
        assert_eq!(cli.python, Some(PathBuf::from("py.exe")));
        assert_eq!(cli.manifest, Some(PathBuf::from("m.json")));
        assert!(cli.verbose);
        assert!(cli.gui);
    }

    #[test]
    fn parses_core_override_and_device_flags() {
        let cli = Cli::parse(&os(&["--core", "x.exe", "--device-id", "id-1", "--device-label=Speakers", "-v"]));
        assert_eq!(cli.core, Some(PathBuf::from("x.exe")));
        assert_eq!(cli.device_id.as_deref(), Some("id-1"));
        assert_eq!(cli.device_label.as_deref(), Some("Speakers"));
        assert!(cli.verbose);
    }

    #[test]
    fn empty_and_unknown_args_are_safe() {
        assert_eq!(Cli::parse(&[]), Cli::default());
        let cli = Cli::parse(&os(&["--unknown", "value", "--app-dir"]));
        assert_eq!(cli, Cli::default());
    }
    #[test]
    fn second_instance_is_reported_as_already_running() {
        let first = acquire_instance();
        let guard = match first {
            Instance::First(guard) => guard,
            Instance::AlreadyRunning => panic!("first acquire should own the mutex"),
        };
        let second = acquire_instance();
        let already = matches!(&second, Instance::AlreadyRunning);
        // Release before asserting so a failure cannot leak the mutex into later tests.
        drop(second);
        drop(guard);
        assert!(already);
    }
}
