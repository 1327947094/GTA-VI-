//! macOS 平台辅助层：信号处理、单实例文件锁、打开链接、全局热键（Carbon）、安装目录定位。
//!
//! 本文件同时被 `veyrasub-core`（src/main.rs）与 GUI 可执行文件（src/bin/veyrasub.rs）引用，
//! 因此不得依赖任一 crate 私有的模块；仅使用标准库、`libc` 与 `anyhow`。

use std::fs::{File, OpenOptions};
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicPtr, AtomicU32, AtomicU8, Ordering};

// ---------------------------------------------------------------------------
// 数据目录 / 安装目录
// ---------------------------------------------------------------------------

/// 可写的用户数据目录，与 `config::default_app_dir()` 的 macOS 分支保持一致。
pub fn default_data_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("VEYRASUB_APP_DIR") {
        if !dir.is_empty() {
            return PathBuf::from(dir);
        }
    }
    match std::env::var_os("HOME") {
        Some(home) if !home.is_empty() => {
            PathBuf::from(home).join("Library").join("Application Support").join("VeyraSub")
        }
        _ => std::env::temp_dir().join("VeyraSub"),
    }
}

/// 只读安装根目录：打包后的 `.app/Contents/Resources`，开发时为 `VeyraSub/` 源码目录。
/// 可用 `VEYRASUB_INSTALL_DIR` 显式覆盖（测试/特殊部署用）。
pub fn install_root() -> PathBuf {
    if let Some(dir) = std::env::var_os("VEYRASUB_INSTALL_DIR") {
        if !dir.is_empty() {
            return PathBuf::from(dir);
        }
    }
    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("veyrasub-core"));
    let dir = exe.parent().map(Path::to_path_buf).unwrap_or_else(|| PathBuf::from("."));
    if let Some(parent) = dir.parent() {
        // <App>.app/Contents/MacOS/<exe> -> <App>.app/Contents/Resources
        if dir.file_name().is_some_and(|n| n == "MacOS")
            && parent.file_name().is_some_and(|n| n == "Contents")
        {
            let resources = parent.join("Resources");
            if resources.is_dir() {
                return resources;
            }
        }
    }
    // 已在安装根目录内运行（例如 Contents/Resources/bin/veyrasub-core）。
    if dir.join("assets").join("fonts").is_dir() || dir.join("runtime").is_dir() {
        return dir;
    }
    // 开发布局：VeyraSub/target[/<triple>]/<profile>/<exe> -> 向上找含 Cargo.toml 的 VeyraSub。
    for ancestor in exe.ancestors().skip(1) {
        if ancestor.join("Cargo.toml").is_file()
            && ancestor.join("assets").join("fonts").join("NotoSansSC-VF.ttf").is_file()
        {
            return ancestor.to_path_buf();
        }
    }
    dir
}

// ---------------------------------------------------------------------------
// POSIX 信号 -> CTRL_STOP
// ---------------------------------------------------------------------------

static CTRL_STOP_PTR: AtomicPtr<std::sync::atomic::AtomicBool> = AtomicPtr::new(std::ptr::null_mut());

extern "C" fn handle_stop_signal(_sig: libc::c_int) {
    let ptr = CTRL_STOP_PTR.load(Ordering::SeqCst);
    if !ptr.is_null() {
        // 信号处理函数里只做无锁原子写。
        unsafe { (*ptr).store(true, Ordering::SeqCst) };
    }
}

/// 安装 SIGINT/SIGTERM/SIGHUP 处理：只把 `stop` 置 true，主循环下一帧自行收尾。
pub fn install_signal_handler(stop: &'static std::sync::atomic::AtomicBool) -> bool {
    CTRL_STOP_PTR.store(stop as *const _ as *mut _, Ordering::SeqCst);
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = handle_stop_signal as usize;
        libc::sigemptyset(&mut action.sa_mask);
        action.sa_flags = 0;
        let mut ok = true;
        for sig in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
            ok &= libc::sigaction(sig, &action, std::ptr::null_mut()) == 0;
        }
        // 终端里向后台进程组写日志不应被 SIGPIPE 杀掉。
        libc::signal(libc::SIGPIPE, libc::SIG_IGN);
        ok
    }
}

// ---------------------------------------------------------------------------
// 单实例文件锁（flock）
// ---------------------------------------------------------------------------

/// 进程级非阻塞文件锁：持有期间其它进程 `acquire` 返回 `Ok(None)`。
/// 文件描述符随进程退出自动释放，不会留下“僵尸锁”。
pub struct FileLock {
    file: File,
}

impl FileLock {
    pub fn try_acquire(name: &str) -> std::io::Result<Option<Self>> {
        let dir = default_data_dir();
        std::fs::create_dir_all(&dir)?;
        let path = dir.join(name);
        let file = OpenOptions::new().create(true).read(true).write(true).open(&path)?;
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if rc == 0 {
            return Ok(Some(Self { file }));
        }
        let err = std::io::Error::last_os_error();
        if err.kind() == std::io::ErrorKind::WouldBlock {
            Ok(None)
        } else {
            Err(err)
        }
    }
}

impl Drop for FileLock {
    fn drop(&mut self) {
        unsafe {
            libc::flock(self.file.as_raw_fd(), libc::LOCK_UN);
        }
    }
}

/// 核心进程单实例锁，对应 Windows 的 `Local\\VeyraSubOverlay` 互斥量。
pub struct InstanceLock {
    _lock: FileLock,
}

impl InstanceLock {
    pub fn acquire() -> std::io::Result<Option<Self>> {
        Ok(FileLock::try_acquire("core.instance.lock")?.map(|lock| Self { _lock: lock }))
    }
}

/// GUI 进程单实例锁（防止重复启动主窗口）。
pub struct GuiInstanceLock {
    _lock: FileLock,
}

impl GuiInstanceLock {
    pub fn acquire() -> std::io::Result<Option<Self>> {
        Ok(FileLock::try_acquire("gui.instance.lock")?.map(|lock| Self { _lock: lock }))
    }
}

// ---------------------------------------------------------------------------
// 打开默认浏览器
// ---------------------------------------------------------------------------

pub fn shell_open(url: &str) -> crate::error::Result<()> {
    use crate::error::Context;
    let status = std::process::Command::new("/usr/bin/open")
        .arg(url)
        .status()
        .with_context(|| format!("调用 open 打开链接失败：{url}"))?;
    if status.success() {
        Ok(())
    } else {
        crate::bail!("open 退出状态 {status}（{url}）")
    }
}

// ---------------------------------------------------------------------------
// 全局热键（Carbon RegisterEventHotKey）
// ---------------------------------------------------------------------------
//
// objc2-carbon 0.3.2 是空壳，这里直接声明所需的 Carbon HIToolbox 符号。
// 语义对应 Windows 的 RegisterHotKey(Ctrl+Alt+Q/H/O)；macOS 上 Control+Option 与
// Ctrl+Alt 是同一物理按键组合。热键回调在注册线程（主线程）的 Carbon 事件循环中执行：
//   - 核心进程每帧调用 `pump()`（RunCurrentEventLoop(0.0)）驱动；
//   - GUI 进程由 AppKit 主 RunLoop 驱动，无需额外 pump。

pub mod hotkeys {
    use super::*;

    type OSStatus = i32;
    type EventRef = *mut std::ffi::c_void;
    type EventHandlerRef = *mut std::ffi::c_void;
    type EventHandlerCallRef = *mut std::ffi::c_void;
    type EventHotKeyRef = *mut std::ffi::c_void;
    type EventTargetRef = *mut std::ffi::c_void;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct EventHotKeyID {
        signature: u32,
        id: u32,
    }

    #[repr(C)]
    struct EventTypeSpec {
        event_class: u32,
        event_kind: u32,
    }

    type EventHandlerProc = extern "C" fn(EventHandlerCallRef, EventRef, *mut std::ffi::c_void) -> OSStatus;

    #[link(name = "Carbon", kind = "framework")]
    unsafe extern "C" {
        fn GetApplicationEventTarget() -> EventTargetRef;
        fn InstallEventHandler(
            in_target: EventTargetRef,
            in_handler: Option<EventHandlerProc>,
            in_num_types: usize,
            in_list: *const EventTypeSpec,
            in_user_data: *mut std::ffi::c_void,
            out_ref: *mut EventHandlerRef,
        ) -> OSStatus;
        fn RemoveEventHandler(in_handler: EventHandlerRef) -> OSStatus;
        fn RegisterEventHotKey(
            in_hot_key_code: u32,
            in_hot_key_modifiers: u32,
            in_hot_key_id: EventHotKeyID,
            in_target: EventTargetRef,
            in_options: u32,
            out_ref: *mut EventHotKeyRef,
        ) -> OSStatus;
        fn UnregisterEventHotKey(in_hot_key: EventHotKeyRef) -> OSStatus;
        fn GetEventParameter(
            in_event: EventRef,
            in_name: u32,
            in_desired_type: u32,
            out_actual_type: *mut u32,
            in_buffer_size: usize,
            out_actual_size: *mut usize,
            out_data: *mut std::ffi::c_void,
        ) -> OSStatus;
        fn RunCurrentEventLoop(in_duration: f64) -> OSStatus;
    }

    const fn fourcc(s: &[u8; 4]) -> u32 {
        u32::from_be_bytes(*s)
    }

    const SIGNATURE: u32 = fourcc(b"VSub");
    const K_EVENT_CLASS_KEYBOARD: u32 = fourcc(b"keyb");
    const K_EVENT_HOT_KEY_PRESSED: u32 = 5;
    const K_EVENT_PARAM_DIRECT_OBJECT: u32 = fourcc(b"----");
    const TYPE_EVENT_HOT_KEY_ID: u32 = fourcc(b"hkid");

    // Carbon 修饰键（Events.h）：controlKey = 0x1000，optionKey = 0x0800。
    const CONTROL_KEY: u32 = 0x1000;
    const OPTION_KEY: u32 = 0x0800;

    // 虚拟键码（Events.h）：kVK_ANSI_Q = 0x0C，kVK_ANSI_H = 0x04，kVK_ANSI_O = 0x1F。
    pub const KEY_Q: u32 = 0x0C;
    pub const KEY_H: u32 = 0x04;
    pub const KEY_O: u32 = 0x1F;
    /// 约定的事件 id 基址：按下的热键 id 以位图形式暂存，供主循环 `take_pressed` 取出。
    pub const MAX_HOTKEYS: u32 = 32;

    static PRESSED: AtomicU32 = AtomicU32::new(0);
    static REGISTERED: AtomicU8 = AtomicU8::new(0);
    static HOTKEY_REFS: std::sync::Mutex<Vec<usize>> = std::sync::Mutex::new(Vec::new());
    static HANDLER_REF: AtomicPtr<std::ffi::c_void> = AtomicPtr::new(std::ptr::null_mut());

    extern "C" fn on_hotkey_event(
        _call: EventHandlerCallRef,
        event: EventRef,
        _user_data: *mut std::ffi::c_void,
    ) -> OSStatus {
        let mut id = EventHotKeyID { signature: 0, id: 0 };
        let status = unsafe {
            GetEventParameter(
                event,
                K_EVENT_PARAM_DIRECT_OBJECT,
                TYPE_EVENT_HOT_KEY_ID,
                std::ptr::null_mut(),
                std::mem::size_of::<EventHotKeyID>(),
                std::ptr::null_mut(),
                &mut id as *mut EventHotKeyID as *mut std::ffi::c_void,
            )
        };
        if status == 0 && id.signature == SIGNATURE && id.id < MAX_HOTKEYS {
            PRESSED.fetch_or(1u32 << id.id, Ordering::SeqCst);
        }
        0
    }

    /// 注册四个热键：id 0..=2 预留给 Q/H/O，由调用方按 id 匹配。
    /// id 必须 < MAX_HOTKEYS。
    pub fn register_with(id_q: u32, id_h: u32, id_o: u32) {
        if REGISTERED.swap(1, Ordering::SeqCst) == 1 {
            return;
        }
        unsafe {
            let target = GetApplicationEventTarget();
            let spec = EventTypeSpec {
                event_class: K_EVENT_CLASS_KEYBOARD,
                event_kind: K_EVENT_HOT_KEY_PRESSED,
            };
            let mut handler: EventHandlerRef = std::ptr::null_mut();
            let status = InstallEventHandler(
                target,
                Some(on_hotkey_event),
                1,
                &spec,
                std::ptr::null_mut(),
                &mut handler,
            );
            if status != 0 {
                eprintln!("安装热键事件处理器失败（OSStatus={status}）");
                REGISTERED.store(0, Ordering::SeqCst);
                return;
            }
            HANDLER_REF.store(handler, Ordering::SeqCst);
            let mut refs = HOTKEY_REFS.lock().unwrap_or_else(|e| e.into_inner());
            let modifiers = CONTROL_KEY | OPTION_KEY;
            for (code, id, label) in [
                (KEY_Q, id_q, "⌃⌥Q（退出）"),
                (KEY_H, id_h, "⌃⌥H（显示/隐藏字幕）"),
                (KEY_O, id_o, "⌃⌥O（打开设置页）"),
            ] {
                let hot_id = EventHotKeyID { signature: SIGNATURE, id };
                let mut href: EventHotKeyRef = std::ptr::null_mut();
                let rc = RegisterEventHotKey(code, modifiers, hot_id, target, 0, &mut href);
                if rc == 0 {
                    refs.push(href as usize);
                    eprintln!("已注册快捷键 {label}");
                } else {
                    eprintln!("注册快捷键 {label} 失败（OSStatus={rc}）");
                }
            }
        }
    }

    /// 核心进程用的固定热键注册：id 1=退出(Q)，id 2=显示/隐藏字幕(H)，id 3=打开设置页(O)。
    /// 与 `src/main.rs` 的 HOTKEY_QUIT/HOTKEY_TOGGLE/HOTKEY_SETTINGS 一致。
    pub fn register() {
        register_with(1, 2, 3);
    }

    pub fn unregister_all() {
        if REGISTERED.swap(0, Ordering::SeqCst) != 1 {
            return;
        }
        let mut refs = HOTKEY_REFS.lock().unwrap_or_else(|e| e.into_inner());
        for r in refs.drain(..) {
            unsafe {
                let _ = UnregisterEventHotKey(r as EventHotKeyRef);
            }
        }
        let handler = HANDLER_REF.swap(std::ptr::null_mut(), Ordering::SeqCst);
        if !handler.is_null() {
            unsafe {
                let _ = RemoveEventHandler(handler as EventHandlerRef);
            }
        }
    }

    /// 驱动当前线程的 Carbon 事件循环，让已排队的 kEventHotKeyPressed 回调尽快执行。
    /// 只应在注册热键的同一线程（主线程）调用；每帧调用一次即可。
    pub fn pump() {
        if REGISTERED.load(Ordering::SeqCst) == 1 {
            unsafe {
                let _ = RunCurrentEventLoop(0.0);
            }
        }
    }

    /// 取出并清除一个待处理的热键 id（位图低到高）。
    pub fn take_pressed() -> Option<u32> {
        loop {
            let mask = PRESSED.load(Ordering::SeqCst);
            if mask == 0 {
                return None;
            }
            let id = mask.trailing_zeros();
            let next = mask & !(1u32 << id);
            if PRESSED.compare_exchange(mask, next, Ordering::SeqCst, Ordering::SeqCst).is_ok() {
                return Some(id);
            }
        }
    }
}
