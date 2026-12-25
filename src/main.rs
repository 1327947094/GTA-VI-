//! VeyraSub desktop subtitle overlay: process entry, wiring and event loop.
//!
//! Threads: the main thread owns the layered overlay and message loop; a
//! WASAPI loopback capture thread feeds the worker manager thread; the local
//! settings HTTP server lives on its own thread. Caption scheduling (delay,
//! expiry, mode filtering) is in `caption`, the filtered resource manifest
//! in `manifest`.

#[cfg_attr(target_os = "macos", path = "mac/audio.rs")]
mod audio;
mod caption;
mod config;
mod error;
mod events;
#[cfg_attr(target_os = "macos", path = "mac/font.rs")]
mod font;
mod manifest;
mod music;
#[cfg_attr(target_os = "macos", path = "mac/overlay.rs")]
mod overlay;
mod protocol;
mod resources;
mod settings;
mod worker;
#[cfg(target_os = "macos")]
#[path = "mac/sys.rs"]
mod mac_sys;

use crate::caption::CaptionState;
use crate::config::{Config, RegionKey};
use crate::error::{Context, Result};
use crate::events::AppEvent;
use crate::music::MusicController;
use crate::overlay::{CaptionContent, Overlay};
use crate::protocol::{AudioFormat, CaptionEvent, MusicCue, MusicState};
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE};
#[cfg(windows)]
use windows::Win32::System::Console::SetConsoleCtrlHandler;
#[cfg(windows)]
use windows::Win32::System::Threading::CreateMutexW;
#[cfg(windows)]
use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, VK_H, VK_O, VK_Q,
};
#[cfg(windows)]
use windows::Win32::UI::Shell::ShellExecuteW;
#[cfg(windows)]
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, PeekMessageW, TranslateMessage, MSG, PM_REMOVE, SW_SHOWNORMAL, WM_HOTKEY, WM_QUIT,
};
#[cfg(windows)]
use windows::core::{w, BOOL, PCWSTR};

const VERSION: &str = env!("CARGO_PKG_VERSION");
#[cfg(windows)]
const MUTEX_NAME_W: windows::core::PCWSTR = w!("Local\\VeyraSubOverlay");
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

const HOTKEY_QUIT: i32 = 1;
const HOTKEY_TOGGLE: i32 = 2;
const HOTKEY_SETTINGS: i32 = 3;

/// Fade speed (opacity units per second) while a caption appears.
const FADE_IN_SPEED: f32 = 14.0;
/// Fade speed while a caption disappears. Slightly slower, like the UI motion.
const FADE_OUT_SPEED: f32 = 5.0;

const REGION_COUNT: usize = 4;

// ---------------------------------------------------------------------------
// Logging
// ---------------------------------------------------------------------------

struct Logger {
    file: Mutex<Option<File>>,
    verbose: bool,
    start: Instant,
}

static LOGGER: OnceLock<Logger> = OnceLock::new();

/// Append one line to `logs/veyrasub.log` (with startup-relative seconds). In
/// `--verbose` mode the same line is echoed to stderr. Safe to call from any
/// thread, including before logging is initialised (then it only prints).
pub fn log_line(message: &str) {
    match LOGGER.get() {
        Some(logger) => logger.write(message),
        None => eprintln!("{message}"),
    }
}

impl Logger {
    fn write(&self, message: &str) {
        let elapsed = self.start.elapsed().as_secs_f64();
        let stamp = format!("[{elapsed:9.3}s]");
        if let Ok(mut guard) = self.file.lock() {
            if let Some(file) = guard.as_mut() {
                let _ = writeln!(file, "{stamp} {message}");
                let _ = file.flush();
            }
        }
        if self.verbose {
            eprintln!("{stamp} {message}");
        }
    }
}

/// Set up `app_dir/logs/veyrasub.log` in append mode. Failure to open the log
/// is not fatal: the app keeps running (verbose output still goes to stderr).
fn init_logging(app_dir: &Path, verbose: bool) {
    let logs_dir = app_dir.join("logs");
    let log_path = logs_dir.join("veyrasub.log");
    let file = match fs::create_dir_all(&logs_dir) {
        Ok(()) => match OpenOptions::new().create(true).append(true).open(&log_path) {
            Ok(file) => Some(file),
            Err(err) => {
                eprintln!("警告：无法打开日志文件 {}：{err}", log_path.display());
                None
            }
        },
        Err(err) => {
            eprintln!("警告：无法创建日志目录 {}：{err}", logs_dir.display());
            None
        }
    };
    let logger = Logger { file: Mutex::new(file), verbose, start: Instant::now() };
    let _ = LOGGER.set(logger);
}

// ---------------------------------------------------------------------------
// Console Ctrl+C handler: graceful shutdown through the normal cleanup path
// ---------------------------------------------------------------------------

pub(crate) static CTRL_STOP: AtomicBool = AtomicBool::new(false);

#[cfg(windows)]
unsafe extern "system" fn console_ctrl_handler(kind: u32) -> BOOL {
    // CTRL_C_EVENT=0, CTRL_BREAK_EVENT=1, CTRL_CLOSE_EVENT=2, CTRL_SHUTDOWN_EVENT=5.
    match kind {
        0 | 1 | 2 | 5 => {
            CTRL_STOP.store(true, Ordering::SeqCst);
            BOOL(1)
        }
        _ => BOOL(0),
    }
}

#[cfg(windows)]
fn install_ctrl_handler() -> bool {
    unsafe { SetConsoleCtrlHandler(Some(console_ctrl_handler), true).is_ok() }
}

#[cfg(target_os = "macos")]
fn install_ctrl_handler() -> bool {
    mac_sys::install_signal_handler(&CTRL_STOP)
}

// ---------------------------------------------------------------------------
// Single instance
// ---------------------------------------------------------------------------

#[cfg(windows)]
struct InstanceLock {
    handle: HANDLE,
}

#[cfg(windows)]
impl InstanceLock {
    /// `Ok(None)` means another VeyraSub already owns the named mutex.
    fn acquire() -> Result<Option<Self>> {
        unsafe {
            let handle = CreateMutexW(None, false, MUTEX_NAME_W).context("创建单实例互斥量失败")?;
            if GetLastError() == ERROR_ALREADY_EXISTS {
                let _ = CloseHandle(handle);
                Ok(None)
            } else {
                Ok(Some(Self { handle }))
            }
        }
    }
}

#[cfg(windows)]
impl Drop for InstanceLock {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.handle);
        }
    }
}

#[cfg(target_os = "macos")]
use mac_sys::InstanceLock;

fn read_instance_url(path: &Path) -> Option<String> {
    let text = fs::read_to_string(path).ok()?;
    let value: serde_json::Value = serde_json::from_str(&text).ok()?;
    value
        .get("settings_url")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// Returns the loopback port encoded in a settings URL we are willing to open.
fn local_settings_port(url: &str) -> Option<u16> {
    let rest = url.strip_prefix("http://127.0.0.1:")?;
    let port = rest.split('/').next()?;
    let port = port.parse::<u16>().ok()?;
    (port > 0).then_some(port)
}

fn is_local_settings_url(url: &str) -> bool {
    local_settings_port(url).is_some()
}

fn settings_port_open(port: u16) -> bool {
    use std::net::{SocketAddr, TcpStream};
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    TcpStream::connect_timeout(&addr, Duration::from_millis(150)).is_ok()
}

fn url_port_open(url: &str) -> bool {
    local_settings_port(url).is_some_and(settings_port_open)
}

/// Second instance: never start another overlay. Try briefly to find the
/// running instance's settings page and open it, then exit cleanly. Never
/// touches the instance file (the first instance owns it).
fn handle_existing_instance(paths: &AppPaths) -> i32 {
    eprintln!("已有 VeyraSub 实例在运行，已退出（由现有实例继续提供字幕）。");
    let deadline = Instant::now() + Duration::from_millis(1200);
    loop {
        if let Some(url) = read_instance_url(&paths.instance) {
            if is_local_settings_url(&url) && url_port_open(&url) {
                log_line(&format!("已有 VeyraSub 实例在运行，正在打开其设置页：{url}"));
                open_settings_page(&url);
                return 0;
            }
        }
        if Instant::now() >= deadline {
            break;
        }
        thread::sleep(Duration::from_millis(100));
    }
    log_line("已有 VeyraSub 实例在运行，未找到可用的设置页地址；已退出。");
    0
}

// ---------------------------------------------------------------------------
// Opening the settings page (never bypasses VEYRASUB_NO_BROWSER)
// ---------------------------------------------------------------------------

fn browser_suppressed() -> bool {
    match std::env::var_os("VEYRASUB_NO_BROWSER") {
        Some(value) => {
            let text = value.to_string_lossy();
            matches!(text.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on")
        }
        None => false,
    }
}

fn open_settings_page(url: &str) {
    if !is_local_settings_url(url) {
        log_line(&format!("拒绝打开非本机设置地址：{url}"));
        return;
    }
    if browser_suppressed() {
        log_line(&format!("VEYRASUB_NO_BROWSER 已设置，跳过打开浏览器：{url}"));
        return;
    }
    match shell_open(url) {
        Ok(()) => log_line(&format!("已在默认浏览器打开设置页：{url}")),
        Err(err) => log_line(&format!("打开设置页失败：{err:#}")),
    }
}

fn open_settings_from_shared(shared: &Arc<settings::Shared>) {
    let url = shared.settings_url.lock().map(|guard| guard.clone()).unwrap_or_default();
    if url.is_empty() {
        log_line("设置服务未启用，无法打开设置页");
    } else {
        open_settings_page(&url);
    }
}

#[cfg(windows)]
fn shell_open(url: &str) -> Result<()> {
    let wide: Vec<u16> = url.encode_utf16().chain(std::iter::once(0)).collect();
    let result = unsafe { ShellExecuteW(None, w!("open"), PCWSTR(wide.as_ptr()), None, None, SW_SHOWNORMAL) };
    if result.0 as isize > 32 {
        return Ok(());
    }
    // ShellExecuteW can fail for shell-less or unusual sessions; fall back to
    // the classic `start` handler. The URL has already been restricted to
    // http://127.0.0.1:<port>/ so no shell metacharacters can occur.
    let status = std::process::Command::new("cmd")
        .args(["/C", "start", "", url])
        .creation_flags(CREATE_NO_WINDOW)
        .status();
    match status {
        Ok(status) if status.success() => Ok(()),
        Ok(status) => Err(crate::anyhow!("ShellExecuteW 返回 {}，cmd start 退出状态 {status}", result.0 as isize)),
        Err(err) => Err(crate::anyhow!("ShellExecuteW 返回 {}，cmd start 失败：{err}", result.0 as isize)),
    }
}

#[cfg(target_os = "macos")]
fn shell_open(url: &str) -> Result<()> {
    mac_sys::shell_open(url)
}

// ---------------------------------------------------------------------------
// CLI
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default, PartialEq)]
struct Cli {
    device_id: Option<String>,
    device_label: Option<String>,
    open_settings: bool,
    no_settings_server: bool,
    no_capture: bool,
    /// Skip `RegisterHotKey` in the core. The desktop app registers its own
    /// global hotkeys and launches the core with this flag to avoid conflicts.
    no_hotkeys: bool,
    config: Option<PathBuf>,
    app_dir: Option<PathBuf>,
    python: Option<PathBuf>,
    manifest: Option<PathBuf>,
    verbose: bool,
    list_devices: bool,
    demo: bool,
    demo_once: bool,
    help: bool,
    version: bool,
}

const USAGE: &str = "\
VeyraSub 0.6.1 — Veyra GameSub 外挂字幕（不修改游戏文件）

用法:
  veyrasub.exe                 桌面 App（默认入口：原生窗口、无控制台）
  veyrasub.exe --app-dir <path> [--config <path>] [--verbose] [--gui]
                               桌面 App：指定数据目录 / 配置文件等（完整桌面选项由桌面 App 解析）
  veyrasub.exe <旧核心参数>... 兼容转发：自动转给同目录或 bin 子目录下的 veyrasub-core.exe，继承 stdio 并返回其退出码
  veyrasub.exe --core <参数>   显式转发到同目录或 bin 子目录下的 veyrasub-core.exe（--core 本身不传给核心）
  veyrasub-core.exe [选项]     核心 / CLI 兼容入口（后台识别引擎、字幕叠加、本地设置服务）；以下为核心选项

字幕与界面（核心）:
  --device-id <id>        采集指定音频输出设备（默认跟随系统默认输出）
  --device-label <名称>   状态页显示的设备名称
  --demo                  演示模式：不采集音频、不启动识别引擎，循环播放示例时间线
  --demo-once             演示模式：按同一时间线播放一轮后自动退出
  --no-capture            不采集音频（仅用于诊断）
  --no-hotkeys            不注册核心全局快捷键（桌面 App 托管核心时使用，避免与 App 热键冲突）
  --config <path>         配置文件路径（默认 <app-dir>/config.json）
  --app-dir <path>        应用数据目录（默认可执行文件所在安装目录）
  --verbose               同时把重要日志输出到 stderr

设置页与快捷键（核心 CLI 模式）:
  --open-settings         启动后在默认浏览器打开设置页（桌面 App 不打开网页）
  --no-settings-server    不启动本地设置服务，也不写 runtime/instance.json

识别引擎:
  --python <path>         内置 Python 路径（默认 <app-dir>/runtime/python.exe）
  --manifest <path>       原始 GameSub resources.json（默认自动查找 data 下清单，兼容旧版 data/GameSub）
                          运行时按配置 enabled_kinds（radio/music/npc/police，默认全选）保留对应资源，
                          生成 runtime/manifests/veyrasub-resources.json

其他:
  --list-devices          仅列出系统音频输出设备（JSON），不启动窗口或服务
  --help, -h              显示本帮助
  --version, -V           显示版本

快捷键: Ctrl+Alt+Q 退出 · Ctrl+Alt+H 显示/隐藏字幕 · Ctrl+Alt+O 打开设置页
  以上为核心 CLI 模式的快捷键（--no-hotkeys 可关闭）；桌面 App 模式由 App 自己管理全局热键。
环境变量: VEYRASUB_NO_BROWSER=1 可禁止任何自动打开浏览器的行为（核心兼容保留）。
";

fn take_value<I: Iterator<Item = String>>(
    flag: &str,
    inline: Option<String>,
    iter: &mut I,
) -> std::result::Result<String, String> {
    match inline {
        Some(value) => Ok(value),
        None => iter.next().ok_or_else(|| format!("参数 {flag} 缺少取值")),
    }
}

fn parse_args<I: IntoIterator<Item = String>>(args: I) -> std::result::Result<Cli, String> {
    let mut cli = Cli::default();
    let mut iter = args.into_iter();
    while let Some(arg) = iter.next() {
        let (name, inline) = match arg.split_once('=') {
            Some((name, value)) if name.starts_with('-') => (name.to_string(), Some(value.to_string())),
            _ => (arg.clone(), None),
        };
        match name.as_str() {
            "--device-id" => cli.device_id = Some(take_value(&name, inline, &mut iter)?),
            "--device-label" => cli.device_label = Some(take_value(&name, inline, &mut iter)?),
            "--config" => cli.config = Some(PathBuf::from(take_value(&name, inline, &mut iter)?)),
            "--app-dir" => cli.app_dir = Some(PathBuf::from(take_value(&name, inline, &mut iter)?)),
            "--python" => cli.python = Some(PathBuf::from(take_value(&name, inline, &mut iter)?)),
            "--manifest" => cli.manifest = Some(PathBuf::from(take_value(&name, inline, &mut iter)?)),
            "--open-settings" if inline.is_none() => cli.open_settings = true,
            "--no-settings-server" if inline.is_none() => cli.no_settings_server = true,
            "--no-capture" if inline.is_none() => cli.no_capture = true,
            "--no-hotkeys" if inline.is_none() => cli.no_hotkeys = true,
            "--verbose" | "-v" if inline.is_none() => cli.verbose = true,
            "--list-devices" if inline.is_none() => cli.list_devices = true,
            "--demo" if inline.is_none() => cli.demo = true,
            "--demo-once" if inline.is_none() => cli.demo_once = true,
            "--help" | "-h" if inline.is_none() => cli.help = true,
            "--version" | "-V" if inline.is_none() => cli.version = true,
            _ => return Err(format!("未知参数：{arg}")),
        }
    }
    Ok(cli)
}

// ---------------------------------------------------------------------------
// Resolved paths and small helpers
// ---------------------------------------------------------------------------

struct AppPaths {
    app_dir: PathBuf,
    /// 只读安装目录：macOS 下为 .app/Contents/Resources（assets/、runtime/ 所在处）；
    /// Windows 下与 app_dir 相同。
    install_dir: PathBuf,
    config: PathBuf,
    python: PathBuf,
    manifest: Option<PathBuf>,
    filtered_manifest: PathBuf,
    instance: PathBuf,
}

fn absolute_path(path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        match std::env::current_dir() {
            Ok(cwd) => cwd.join(path),
            Err(_) => path.to_path_buf(),
        }
    }
}

fn resolve_paths(cli: &Cli) -> AppPaths {
    let raw_app_dir = match &cli.app_dir {
        Some(path) => path.clone(),
        None => config::default_app_dir(),
    };
    let app_dir = absolute_path(&raw_app_dir);
    let config_path = match &cli.config {
        Some(path) => absolute_path(path),
        None => app_dir.join("config.json"),
    };
    let install_dir = default_install_dir();
    let python = match &cli.python {
        Some(path) => absolute_path(path),
        None => default_python_path(&install_dir, &app_dir),
    };
    let manifest = cli.manifest.as_ref().map(|path| absolute_path(path));
    let filtered_manifest = app_dir.join(manifest::FILTERED_RELATIVE_OUTPUT);
    let instance = app_dir.join("runtime").join("instance.json");
    AppPaths { app_dir, install_dir, config: config_path, python, manifest, filtered_manifest, instance }
}

fn default_install_dir() -> PathBuf {
    #[cfg(target_os = "macos")]
    {
        mac_sys::install_root()
    }
    #[cfg(not(target_os = "macos"))]
    {
        config::default_app_dir()
    }
}

fn default_python_path(install_dir: &Path, app_dir: &Path) -> PathBuf {
    #[cfg(target_os = "macos")]
    {
        let bundled = install_dir.join("runtime").join("bin").join("python3");
        if bundled.is_file() {
            return bundled;
        }
        app_dir.join("runtime").join("bin").join("python3")
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = install_dir;
        app_dir.join("runtime").join("python.exe")
    }
}

fn locate_bundled_font(app_dir: &Path) -> Option<PathBuf> {
    let rel = Path::new("assets").join("fonts").join("NotoSansSC-VF.ttf");
    let mut roots: Vec<PathBuf> = vec![default_install_dir(), app_dir.to_path_buf()];
    if let Some(parent) = app_dir.parent() {
        roots.push(parent.to_path_buf());
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            roots.push(dir.to_path_buf());
            if let Some(parent) = dir.parent() {
                roots.push(parent.to_path_buf());
                if let Some(grandparent) = parent.parent() {
                    roots.push(grandparent.to_path_buf());
                }
            }
        }
    }
    roots.into_iter().map(|root| root.join(&rel)).find(|candidate| candidate.is_file())
}

fn resolve_device_label(cli: &Cli) -> String {
    if let Some(label) = cli.device_label.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        return label.to_string();
    }
    if let Some(id) = cli.device_id.as_deref().filter(|s| !s.is_empty()) {
        if let Ok(devices) = audio::list_devices() {
            if let Some(device) = devices.into_iter().find(|d| d.id == id) {
                if !device.name.trim().is_empty() {
                    return device.name;
                }
            }
        }
        return format!("指定的音频输出设备（{id}）");
    }
    "系统默认输出".to_string()
}

fn prepare_manifest(
    paths: &AppPaths,
    demo: bool,
    resource_hint: &str,
    selected: &[RegionKey],
) -> Result<Option<manifest::FilteredManifest>> {
    let Some(source) = paths.manifest.as_ref() else {
        if demo {
            log_line("DEMO 未找到原始资源清单，跳过过滤清单生成");
            return Ok(None);
        }
        let hint = if resource_hint.trim().is_empty() {
            format!(
                "默认位置：{}（查找 .distribution/resources.json 或 resources.json，并兼容旧版 data/GameSub）",
                resources::default_resource_root(&paths.app_dir).display()
            )
        } else {
            format!("已配置的资源目录：{}（其中未找到识别资源清单 resources.json）", resource_hint.trim())
        };
        crate::bail!(
            "未找到原始识别资源清单。{hint}。请在 VeyraSub 桌面应用中“选择资源目录”或“导入资源”，或用 --manifest 指定 resources.json"
        );
    };
    match manifest::prepare_selected(source, &paths.filtered_manifest, selected) {
        Ok(info) => {
            let excluded = if info.excluded.is_empty() { "无".to_string() } else { info.excluded.join(", ") };
            log_line(&format!(
                "识别资源清单已过滤：启用 [{}]，排除 [{}]；{} → {}",
                info.enabled.join(", "),
                excluded,
                info.source.display(),
                info.path.display()
            ));
            Ok(Some(info))
        }
        Err(err) => {
            if demo {
                log_line(&format!("DEMO 资源清单准备失败（演示模式忽略）：{err:#}"));
                Ok(None)
            } else {
                Err(err).context("准备过滤后的识别资源清单失败")
            }
        }
    }
}

fn audio_format_description(format: AudioFormat, bits: u16, float: bool) -> String {
    format!(
        "{} Hz · {} 声道 · {}-bit {}（mask 0x{:X}）",
        format.sample_rate,
        format.channels,
        bits,
        if float { "float" } else { "int" },
        format.channel_mask
    )
}

// ---------------------------------------------------------------------------
// Hotkeys
// ---------------------------------------------------------------------------

#[cfg(windows)]
fn register_hotkeys() {
    let modifiers = MOD_CONTROL | MOD_ALT | MOD_NOREPEAT;
    let hotkeys: [(i32, u32, &str); 3] = [
        (HOTKEY_QUIT, VK_Q.0 as u32, "Ctrl+Alt+Q（退出）"),
        (HOTKEY_TOGGLE, VK_H.0 as u32, "Ctrl+Alt+H（显示/隐藏字幕）"),
        (HOTKEY_SETTINGS, VK_O.0 as u32, "Ctrl+Alt+O（打开设置页）"),
    ];
    for (id, vk, label) in hotkeys {
        unsafe {
            match RegisterHotKey(None, id, modifiers, vk) {
                Ok(()) => log_line(&format!("已注册快捷键 {label}")),
                Err(err) => log_line(&format!("注册快捷键 {label} 失败（不会退出）：{err}")),
            }
        }
    }
}

#[cfg(windows)]
fn unregister_hotkeys() {
    for id in [HOTKEY_QUIT, HOTKEY_TOGGLE, HOTKEY_SETTINGS] {
        unsafe {
            let _ = UnregisterHotKey(None, id);
        }
    }
}

#[cfg(windows)]
/// Drain this thread's window message queue and act on WM_HOTKEY messages.
fn pump_messages(shared: &Arc<settings::Shared>, quit: &mut bool) {
    let mut message = MSG::default();
    unsafe {
        while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
            if message.message == WM_HOTKEY {
                match message.wParam.0 as i32 {
                    HOTKEY_QUIT => {
                        log_line("快捷键 Ctrl+Alt+Q：退出");
                        *quit = true;
                    }
                    HOTKEY_TOGGLE => {
                        log_line("快捷键 Ctrl+Alt+H：切换字幕显示");
                        toggle_visible(shared);
                    }
                    HOTKEY_SETTINGS => {
                        log_line("快捷键 Ctrl+Alt+O：打开设置页");
                        open_settings_from_shared(shared);
                    }
                    _ => {}
                }
            } else if message.message == WM_QUIT {
                log_line("收到窗口退出消息");
                *quit = true;
            } else {
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
    }
}

#[cfg(target_os = "macos")]
fn register_hotkeys() {
    mac_sys::hotkeys::register();
}

#[cfg(target_os = "macos")]
fn unregister_hotkeys() {
    mac_sys::hotkeys::unregister_all();
}

/// macOS：Carbon 热键回调只把事件 id 记进原子槽，这里在主线程每帧取出并执行。
#[cfg(target_os = "macos")]
fn pump_messages(shared: &Arc<settings::Shared>, quit: &mut bool) {
    mac_sys::hotkeys::pump();
    while let Some(id) = mac_sys::hotkeys::take_pressed() {
        match id as i32 {
            HOTKEY_QUIT => {
                log_line("快捷键 ⌃⌥Q：退出");
                *quit = true;
            }
            HOTKEY_TOGGLE => {
                log_line("快捷键 ⌃⌥H：切换字幕显示");
                toggle_visible(shared);
            }
            HOTKEY_SETTINGS => {
                log_line("快捷键 ⌃⌥O：打开设置页");
                open_settings_from_shared(shared);
            }
            _ => {}
        }
    }
}

// ---------------------------------------------------------------------------
// Shared state updates
// ---------------------------------------------------------------------------

fn toggle_visible(shared: &Arc<settings::Shared>) {
    let mut next = shared.config.lock().unwrap().clone();
    next.visible = !next.visible;
    next.sanitize();
    match config::save(&shared.config_path, &next) {
        Ok(()) => {
            *shared.config.lock().unwrap() = next.clone();
            shared.config_rev.fetch_add(1, Ordering::SeqCst);
            log_line(&format!("切换字幕显示：visible={}", next.visible));
        }
        Err(err) => {
            log_line(&format!("切换字幕显示失败（保留原设置）：{err:#}"));
        }
    }
}

fn initialize_status(shared: &Arc<settings::Shared>, demo: bool, no_capture: bool, expected: u32, device_label: &str) {
    let mut status = shared.status.lock().unwrap();
    if demo {
        status.worker = "演示模式".into();
        status.worker_detail = "示例字幕循环（未启动识别引擎）".into();
        status.capture = "演示模式（未采集音频）".into();
        status.device = String::new();
        status.audio_format = String::new();
        status.resources_loaded = expected;
        status.resources_total = expected;
        status.resources_issues.clear();
    } else {
        status.worker = "启动中…".into();
        status.worker_detail = "正在启动识别引擎…".into();
        status.resources_loaded = 0;
        status.resources_total = expected;
        status.resources_issues.clear();
        if no_capture {
            status.capture = "未采集音频（--no-capture）".into();
            status.device = "未采集".into();
        } else {
            status.capture = "等待音频采集".into();
            status.device = device_label.to_string();
        }
    }
}

fn handle_event(
    event: AppEvent,
    shared: &Arc<settings::Shared>,
    captions: &mut CaptionState,
    music: &mut MusicController,
    cfg: &Config,
    expected: u32,
) {
    match event {
        AppEvent::WorkerStarting => {
            let mut status = shared.status.lock().unwrap();
            status.worker = "启动中…".into();
            status.worker_detail = "正在启动识别引擎…".into();
            status.resources_loaded = 0;
            status.resources_total = expected;
            status.resources_issues.clear();
        }
        AppEvent::WorkerReady { channels } => {
            let detail = if channels.is_empty() {
                "识别引擎已就绪".to_string()
            } else {
                format!("通道：{}", channels.join("、"))
            };
            shared.status.lock().unwrap().worker_detail = detail;
            log_line(&format!("识别引擎就绪，通道：[{}]", channels.join(", ")));
        }
        AppEvent::WorkerResources { loaded, loading, issues } => {
            let total = loaded.saturating_add(loading).max(expected);
            let all_ready = loading == 0 && issues.is_empty() && loaded >= expected;
            {
                let mut status = shared.status.lock().unwrap();
                status.resources_loaded = loaded;
                status.resources_total = total;
                status.resources_issues = issues.clone();
                if all_ready {
                    status.worker = "运行中".into();
                    status.worker_detail = format!("已加载 {loaded} 个本地资源");
                    status.last_error = None;
                } else {
                    status.worker = if loading > 0 { "加载资源中…".into() } else { "加载中…".into() };
                    status.worker_detail = if issues.is_empty() {
                        format!("已加载 {loaded} / {total} 个本地资源")
                    } else {
                        format!("{} 个资源有问题：{}", issues.len(), issues.join("；"))
                    };
                }
            }
            log_line(&format!(
                "资源状态：loaded={loaded} loading={loading} total={total} issues={}",
                issues.len()
            ));
        }
        AppEvent::WorkerError(message) => {
            shared.status.lock().unwrap().last_error = Some(message.clone());
            log_line(&format!("识别引擎错误：{message}"));
        }
        AppEvent::WorkerExited { detail } => {
            {
                let mut status = shared.status.lock().unwrap();
                status.worker = "已退出，准备重启…".into();
                status.worker_detail = detail.clone();
                status.resources_loaded = 0;
                status.resources_total = expected;
                status.resources_issues.clear();
            }
            captions.clear();
            music.clear();
            log_line(&format!("识别引擎退出：{detail}"));
        }
        AppEvent::WorkerLog(line) => {
            log_line(&format!("[worker] {line}"));
        }
        AppEvent::Caption(event) => {
            // Captions are routed per region by `CaptionState`: disabled
            // categories are skipped, `npc`/`police`/talk cues are independent
            // of music and of each other. A `music`-kind caption is ignored
            // here (music is driven exclusively by real `music` snapshots) and
            // must never suppress or clear the other regions.
            captions.on_event(event, audio::qpc_now_us(), cfg);
        }
        AppEvent::Music(snapshot) => {
            if !cfg.is_region_enabled(RegionKey::Music) {
                // Disabled category: never keep or accept a music snapshot.
                if music.is_active() {
                    music.clear();
                }
                return;
            }
            let now_us = audio::qpc_now_us();
            let now = Instant::now();
            let linger_ms = cfg.regions.get(RegionKey::Music).linger_ms;
            match snapshot {
                Some(snapshot) => {
                    let title = snapshot.title.clone();
                    let artist = snapshot.artist.clone();
                    let index = snapshot.current_index;
                    let cues = snapshot.cues.len();
                    let valid_until_us = snapshot.valid_until_us;
                    let accepted = music.on_event(Some(snapshot), now_us, now, linger_ms);
                    if accepted {
                        log_line(&format!(
                            "收到音乐歌词快照：{title} · {artist}；current_index={index}，cues={cues}，valid_until_us={valid_until_us}"
                        ));
                    } else {
                        log_line(&format!(
                            "收到已过期的音乐快照（valid_until_us={valid_until_us}，now_us={now_us}），忽略"
                        ));
                    }
                }
                None => {
                    let was_active = music.is_active();
                    music.on_event(None, now_us, now, linger_ms);
                    if was_active {
                        if music.is_active() {
                            log_line(&format!(
                                "收到音乐清空，歌词延后消失（linger_ms={linger_ms}）"
                            ));
                        } else {
                            log_line("音乐歌词已清空");
                        }
                    }
                }
            }
        }
        AppEvent::AudioSent { epoch: _, bytes: _ } => {
            let mut status = shared.status.lock().unwrap();
            status.packets_sent = status.packets_sent.saturating_add(1);
        }
        AppEvent::CaptureStarted { format, bits, float, device_label } => {
            let description = audio_format_description(format, bits, float);
            {
                let mut status = shared.status.lock().unwrap();
                status.capture = "采集中".into();
                status.device = device_label.clone();
                status.audio_format = description.clone();
                status.last_error = None;
            }
            log_line(&format!("音频采集已开始：设备={device_label}，格式={description}"));
        }
        AppEvent::CaptureError(message) => {
            {
                let mut status = shared.status.lock().unwrap();
                status.capture = "采集失败，正在重试…".into();
                status.last_error = Some(message.clone());
            }
            log_line(&format!("音频采集错误：{message}"));
        }
    }
}

/// Mirror the per-region caption state and the music controller into the
/// status page.
///
/// `caption_shown[i]` is true only when region `i`'s caption has faded to the
/// configured opacity, so `caption_active` always means the reported region's
/// card is actually visible at full strength. While a music snapshot is active
/// (including its linger window) the caption fields stay `false` / `null`
/// (music keeps observable precedence); otherwise the first visible non-music
/// region in Talk → Npc → Police order is reported.
fn sync_caption_status(
    shared: &Arc<settings::Shared>,
    captions: &CaptionState,
    music: &MusicController,
    caption_shown: [bool; REGION_COUNT],
) {
    let music_active = music.is_active();
    let mut active = false;
    let mut source_kind = None;
    let mut translation_available = false;
    if !music_active {
        for key in [RegionKey::Talk, RegionKey::Npc, RegionKey::Police] {
            if !caption_shown[key.index()] {
                continue;
            }
            if let Some(caption) = captions.active_for(key) {
                active = true;
                // Report the region category, not the raw channel event kind:
                // a merged Talk card (radio + podcast) is still the "radio"
                // region in the status page. The raw source_kind remains on
                // the caption event itself.
                source_kind = Some(key.kind_key().to_string());
                translation_available = caption.event.is_translated();
                break;
            }
        }
    }
    let (title, artist, current_index, cues_count) = match music.active() {
        Some(snapshot) => (
            Some(snapshot.title.clone()),
            Some(snapshot.artist.clone()),
            Some(snapshot.current_index),
            snapshot.cues.len().min(u32::MAX as usize) as u32,
        ),
        None => (None, None, None, 0),
    };
    let mut status = shared.status.lock().unwrap();
    status.caption_active = active;
    status.source_kind = source_kind;
    status.translation_available = translation_available;
    status.music_active = music_active;
    status.music_title = title;
    status.music_artist = artist;
    status.music_current_index = current_index;
    status.music_cues_count = cues_count;
}

fn remove_instance_if_ours(path: &Path, pid: u32, our_url: &str) {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return,
        Err(err) => {
            log_line(&format!("读取实例描述文件失败，未删除：{err}"));
            return;
        }
    };
    let value: serde_json::Value = match serde_json::from_str(&text) {
        Ok(value) => value,
        Err(err) => {
            log_line(&format!("实例描述文件无法解析，未删除：{err}"));
            return;
        }
    };
    let file_pid = value.get("pid").and_then(|v| v.as_u64());
    let file_url = value.get("settings_url").and_then(|v| v.as_str());
    if file_pid == Some(u64::from(pid)) && file_url == Some(our_url) {
        match fs::remove_file(path) {
            Ok(()) => log_line(&format!("已移除实例描述文件：{}", path.display())),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => log_line(&format!("移除实例描述文件失败：{err}")),
        }
    } else {
        log_line(&format!("实例描述文件已属于其他实例或已变更，保留不动：{}", path.display()));
    }
}

// ---------------------------------------------------------------------------
// Demo mode: one real AppEvent timeline shared by --demo (loops) and
// --demo-once (plays one round and exits). No audio or worker is started.
// ---------------------------------------------------------------------------

const DEMO_CAPTION_VALID_US: i64 = 4_500_000;
const DEMO_MUSIC_VALID_US: i64 = 2_000_000;
const DEMO_TITLE: &str = "Neon Rain";
const DEMO_ARTIST: &str = "Veyra FM";
const DEMO_AUDIO_ID: &str = "demo-neon-rain";

struct DemoText {
    label: &'static str,
    source: &'static str,
    translation: &'static str,
}

const DEMO_RADIO: DemoText = DemoText {
    label: "radio",
    source: "Good morning, Veyra. Let's check the roads before you head out.",
    translation: "早上好，Veyra。出门前先看看今天的路况。",
};
const DEMO_NPC: DemoText = DemoText {
    label: "npc",
    source: "The market closes at dusk. Come back tomorrow.",
    translation: "",
};
const DEMO_PODCAST: DemoText = DemoText {
    label: "podcast",
    source: "So what does it take to keep a small radio station on the air?",
    translation: "那么，要让一家小型电台持续播出，需要付出什么？",
};

struct DemoLyric {
    index: i64,
    start_seconds: f64,
    end_seconds: f64,
    original: &'static str,
    translation: &'static str,
}

const DEMO_LYRICS: [DemoLyric; 4] = [
    DemoLyric {
        index: 0,
        start_seconds: 12.0,
        end_seconds: 16.0,
        original: "I hear the echoes in the rain, calling out your name again.",
        translation: "我听见雨中的回响，又一次呼唤着你的名字。",
    },
    DemoLyric {
        index: 1,
        start_seconds: 16.0,
        end_seconds: 20.0,
        original: "Every streetlight remembers the way we were.",
        translation: "每一盏路灯都记得我们曾经的模样。",
    },
    DemoLyric {
        index: 2,
        start_seconds: 20.0,
        end_seconds: 24.0,
        original: "Hold on to the night, let the city sing us home.",
        translation: "留住这一夜，让城市用歌声送我们回家。",
    },
    DemoLyric {
        index: 3,
        start_seconds: 24.0,
        end_seconds: 28.0,
        original: "We were only passing through, but the melody stays.",
        translation: "我们只是路过，可旋律却留了下来。",
    },
];

#[derive(Clone, Copy, Debug, PartialEq)]
enum DemoStep {
    Caption(&'static str),
    CaptionClear,
    Music { current_index: i64, cues: &'static [usize] },
    MusicClear,
    RoundEnd,
}

const DEMO_MUSIC_WINDOW_01: &[usize] = &[0, 1];
const DEMO_MUSIC_WINDOW_012: &[usize] = &[0, 1, 2];
const DEMO_MUSIC_WINDOW_123: &[usize] = &[1, 2, 3];
const DEMO_MUSIC_WINDOW_23: &[usize] = &[2, 3];

/// (milliseconds since the start of the round, step). The round lasts 11.95 s.
const DEMO_TIMELINE: [(u64, DemoStep); 11] = [
    (0, DemoStep::Caption("radio")),
    (2_400, DemoStep::Caption("npc")),
    (4_800, DemoStep::Music { current_index: -1, cues: &[0] }),
    (5_300, DemoStep::Music { current_index: 0, cues: DEMO_MUSIC_WINDOW_01 }),
    (6_100, DemoStep::Music { current_index: 1, cues: DEMO_MUSIC_WINDOW_012 }),
    (6_900, DemoStep::Music { current_index: 2, cues: DEMO_MUSIC_WINDOW_123 }),
    (7_700, DemoStep::Music { current_index: 3, cues: DEMO_MUSIC_WINDOW_23 }),
    (8_950, DemoStep::MusicClear),
    (9_250, DemoStep::Caption("podcast")),
    (11_350, DemoStep::CaptionClear),
    (11_950, DemoStep::RoundEnd),
];

fn demo_cue(index: usize) -> MusicCue {
    let lyric = &DEMO_LYRICS[index];
    MusicCue {
        index: lyric.index,
        start_seconds: lyric.start_seconds,
        end_seconds: lyric.end_seconds,
        original: lyric.original.to_string(),
        translation: lyric.translation.to_string(),
    }
}

fn demo_music_snapshot(current_index: i64, cues: &[usize], now_us: i64) -> MusicState {
    let position_seconds =
        if current_index >= 0 && (current_index as usize) < DEMO_LYRICS.len() {
            DEMO_LYRICS[current_index as usize].start_seconds
        } else {
            0.0
        };
    MusicState {
        title: DEMO_TITLE.to_string(),
        artist: DEMO_ARTIST.to_string(),
        instrumental: false,
        audio_id: DEMO_AUDIO_ID.to_string(),
        current_index,
        cues: cues.iter().map(|&index| demo_cue(index)).collect(),
        position_seconds,
        playout_us: now_us,
        valid_until_us: now_us.saturating_add(DEMO_MUSIC_VALID_US),
    }
}

fn demo_caption_event(kind: &str, now_us: i64) -> Option<CaptionEvent> {
    let text = match kind {
        "radio" => &DEMO_RADIO,
        "npc" => &DEMO_NPC,
        "podcast" => &DEMO_PODCAST,
        _ => return None,
    };
    Some(CaptionEvent {
        source: text.source.to_string(),
        translation: text.translation.to_string(),
        has_translation: !text.translation.is_empty(),
        valid_until_us: now_us.saturating_add(DEMO_CAPTION_VALID_US),
        source_kind: text.label.to_string(),
        channels: Vec::new(),
    })
}

/// Convert one timeline step into the same worker-shaped AppEvent that real
/// messages produce. `None` is returned only for the RoundEnd marker.
fn demo_app_event(step: DemoStep, now_us: i64) -> Option<AppEvent> {
    match step {
        DemoStep::Caption(kind) => Some(AppEvent::Caption(demo_caption_event(kind, now_us))),
        DemoStep::CaptionClear => Some(AppEvent::Caption(None)),
        DemoStep::Music { current_index, cues } => {
            Some(AppEvent::Music(Some(demo_music_snapshot(current_index, cues, now_us))))
        }
        DemoStep::MusicClear => Some(AppEvent::Music(None)),
        DemoStep::RoundEnd => None,
    }
}

struct DemoState {
    round_start: Instant,
    next_step: usize,
    round: u64,
    finished: bool,
}

impl DemoState {
    fn new() -> Self {
        Self { round_start: Instant::now(), next_step: 0, round: 0, finished: false }
    }

    /// Called once per main-loop iteration. Sends the timeline's AppEvents
    /// into the normal event channel at their due times, so demo exercises the
    /// real event handler, caption state machine, music controller, fades and
    /// all three windows. Returns true once a `--demo-once` round has ended
    /// (the timeline already emitted its explicit caption/music clears).
    fn tick(&mut self, events_tx: &Sender<AppEvent>, once: bool) -> bool {
        if self.finished {
            return true;
        }
        let now = Instant::now();
        loop {
            let Some(&(at_ms, step)) = DEMO_TIMELINE.get(self.next_step) else {
                if once {
                    self.finished = true;
                    return true;
                }
                self.round = self.round.wrapping_add(1);
                self.round_start = now;
                self.next_step = 0;
                continue;
            };
            let elapsed_ms = now.saturating_duration_since(self.round_start).as_millis() as u64;
            if elapsed_ms < at_ms {
                break;
            }
            self.next_step += 1;
            if step == DemoStep::RoundEnd {
                log_line(&format!("DEMO 第 {} 轮时间线播放结束", self.round + 1));
                if once {
                    self.finished = true;
                    return true;
                }
                self.round = self.round.wrapping_add(1);
                self.round_start = now;
                self.next_step = 0;
                continue;
            }
            let now_us = audio::qpc_now_us();
            if let Some(event) = demo_app_event(step, now_us) {
                match &event {
                    AppEvent::Caption(Some(cue)) => log_line(&format!(
                        "DEMO 时间线 +{at_ms}ms：caption source_kind={} translated={} valid_until_us={}",
                        cue.source_kind,
                        cue.is_translated(),
                        cue.valid_until_us
                    )),
                    AppEvent::Caption(None) => log_line(&format!("DEMO 时间线 +{at_ms}ms：caption 清空")),
                    AppEvent::Music(Some(snapshot)) => log_line(&format!(
                        "DEMO 时间线 +{at_ms}ms：music current_index={} cues={:?} valid_until_us={}",
                        snapshot.current_index,
                        snapshot.cues.iter().map(|c| c.index).collect::<Vec<_>>(),
                        snapshot.valid_until_us
                    )),
                    AppEvent::Music(None) => log_line(&format!("DEMO 时间线 +{at_ms}ms：music:null")),
                    _ => {}
                }
                let _ = events_tx.send(event);
            }
        }
        false
    }
}

// ---------------------------------------------------------------------------
// Application run
// ---------------------------------------------------------------------------

#[cfg(windows)]
/// Winmm's timer-resolution API (the windows crate does not project these
/// legacy exports). Linking winmm.lib directly keeps the call tiny.
#[link(name = "winmm")]
unsafe extern "system" {
    fn timeBeginPeriod(period: u32) -> u32;
    fn timeEndPeriod(period: u32) -> u32;
}

#[cfg(windows)]
/// RAII wrapper for `timeBeginPeriod`. The multimedia API takes an unsigned
/// milliseconds value and returns TIMERR_NOERROR (0) on success.
struct TimerResolutionGuard;

#[cfg(windows)]
impl TimerResolutionGuard {
    fn acquire(ms: u32) -> Self {
        unsafe {
            let _ = timeBeginPeriod(ms);
        }
        Self
    }
}

#[cfg(windows)]
impl Drop for TimerResolutionGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = timeEndPeriod(1);
        }
    }
}

/// macOS 上 `thread::sleep` 已是高精度定时，无需调整系统定时器分辨率。
#[cfg(target_os = "macos")]
struct TimerResolutionGuard;

#[cfg(target_os = "macos")]
impl TimerResolutionGuard {
    fn acquire(_ms: u32) -> Self {
        Self
    }
}

fn run_app(cli: Cli) -> Result<i32> {
    // 0.6.0 smooth lyrics: ask Windows for a 1 ms scheduler tick while the
    // overlay is running. Without it thread::sleep(16 ms) lands on the default
    // 15.625 ms granularity and jitters into ~30-48 fps, which made the scroll
    // look stepped. The guard restores the previous resolution on exit.
    let _timer_resolution = TimerResolutionGuard::acquire(1);
    let mut paths = resolve_paths(&cli);
    fs::create_dir_all(&paths.app_dir)
        .with_context(|| format!("无法创建应用目录：{}", paths.app_dir.display()))?;
    init_logging(&paths.app_dir, cli.verbose);
    log_line(&format!("VeyraSub {VERSION} 启动（app_dir={}）", paths.app_dir.display()));

    let Some(instance_lock) = InstanceLock::acquire()? else {
        return Ok(handle_existing_instance(&paths));
    };
    let _instance_lock = instance_lock;

    if !install_ctrl_handler() {
        log_line("警告：安装控制台 Ctrl+C 处理器失败（不影响界面退出）");
    }

    let demo = cli.demo || cli.demo_once;
    let mut cfg = match config::load(&paths.config) {
        Ok(cfg) => cfg,
        Err(err) => {
            log_line(&format!("加载配置失败，本次使用默认配置：{err:#}"));
            let mut fallback = Config::default();
            fallback.sanitize();
            fallback
        }
    };

    // CLI `--manifest` wins. Otherwise a resource root saved by the desktop
    // app is authoritative (an invalid choice is reported, never silently
    // replaced); an empty value uses the app-managed `<app_dir>\data` folder,
    // falling back to the legacy `<app_dir>\data\GameSub` layout when it has
    // no manifest of its own.
    if paths.manifest.is_none() {
        let configured = cfg.resource_dir.trim();
        let selection = resources::configured_selection(&paths.app_dir, configured);
        let resolved_root = resources::resolve_resource_root(&paths.app_dir, configured);
        paths.manifest = resolved_root
            .as_ref()
            .and_then(|root| resources::find_manifest(root));
        match (&paths.manifest, &resolved_root) {
            (Some(found), Some(root)) => {
                let label = if configured.is_empty() {
                    "使用默认识别资源目录"
                } else {
                    "使用配置的识别资源目录"
                };
                log_line(&format!("{label}：{}（清单 {}）", root.display(), found.display()));
            }
            (None, _) if !configured.is_empty() => {
                log_line(&format!(
                    "已配置的识别资源目录无效（未找到识别资源清单 resources.json）：{}",
                    selection.display()
                ));
            }
            _ => {}
        }
    }
    let selected_regions = cfg.enabled_region_keys();
    let filtered = prepare_manifest(&paths, demo, &cfg.resource_dir, &selected_regions)?;
    let expected = if demo {
        selected_regions.len() as u32
    } else {
        filtered
            .as_ref()
            .map(|info| info.expected_resources())
            .unwrap_or_else(|| selected_regions.len() as u32)
    };

    let shared = settings::Shared::new(paths.config.clone(), cfg.clone());

    let font_arg = match locate_bundled_font(&paths.app_dir) {
        Some(path) => {
            log_line(&format!("内置字体文件：{}", path.display()));
            path
        }
        None => {
            log_line("警告：未找到内置字体文件 NotoSansSC-VF.ttf，将使用系统字体");
            paths.app_dir.join("assets").join("fonts").join("NotoSansSC-VF.ttf")
        }
    };
    let mut overlay = Overlay::create(&font_arg).context("创建字幕叠加窗口失败")?;
    let font_desc = overlay.font_description();
    *shared.font.lock().unwrap() = font_desc.clone();
    log_line(&format!("字幕字体：{font_desc}"));
    let work_area = overlay.work_area_logical();
    *shared.work_area.lock().unwrap() = work_area;
    log_line(&format!("主显示器工作区（逻辑像素）：{} × {}", work_area.0, work_area.1));
    // Give the two initially-hidden regions their configured rectangle right
    // away; otherwise Windows leaves them at the default 400x125 placeholder
    // until their first paint.
    overlay.sync_layout(&cfg);

    let device_label = if demo || cli.no_capture { String::new() } else { resolve_device_label(&cli) };
    initialize_status(&shared, demo, cli.no_capture, expected, &device_label);
    if demo {
        log_line(if cli.demo_once {
            "DEMO 模式（--demo-once）：跳过音频采集与识别引擎，播放一轮示例时间线后退出"
        } else {
            "DEMO 模式：跳过音频采集与识别引擎，循环播放示例时间线"
        });
    }

    // Settings server + instance descriptor. `--no-settings-server` writes no
    // instance file and never opens a browser; the first instance owns the
    // descriptor and removes it again on every graceful exit path.
    let mut our_instance_url: Option<String> = None;
    if cli.no_settings_server {
        log_line("设置服务已禁用（--no-settings-server）");
        if cli.open_settings {
            log_line("设置服务已禁用，忽略 --open-settings");
        }
    } else {
        match settings::start_server(shared.clone()) {
            Ok(port) => {
                let url = shared.settings_url.lock().map(|guard| guard.clone()).unwrap_or_default();
                log_line(&format!("本地设置服务已启动：{url}（端口 {port}）"));
                if !url.is_empty() {
                    match settings::write_instance_file(&paths.instance, &url, &font_desc) {
                        Ok(()) => {
                            our_instance_url = Some(url.clone());
                            log_line(&format!("实例描述文件已写入：{}", paths.instance.display()));
                        }
                        Err(err) => log_line(&format!("写入实例描述文件失败：{err:#}")),
                    }
                    if cli.open_settings {
                        open_settings_page(&url);
                    }
                } else if cli.open_settings {
                    log_line("设置服务未提供地址，忽略 --open-settings");
                }
            }
            Err(err) => {
                log_line(&format!("启动本地设置服务失败：{err:#}"));
                shared.status.lock().unwrap().last_error = Some(format!("设置服务启动失败：{err:#}"));
                if cli.open_settings {
                    log_line("设置服务不可用，忽略 --open-settings");
                }
            }
        }
    }

    if cli.no_hotkeys {
        log_line("已禁用核心全局快捷键（--no-hotkeys），由桌面 App 管理热键");
    } else {
        register_hotkeys();
    }

    let stop = Arc::new(AtomicBool::new(false));
    let (events_tx, events_rx): (Sender<AppEvent>, Receiver<AppEvent>) = mpsc::channel();
    let mut capture_handle: Option<JoinHandle<()>> = None;
    let mut manager_handle: Option<JoinHandle<()>> = None;
    if !demo {
        let (audio_tx, audio_rx) = mpsc::sync_channel::<audio::AudioPacket>(16);
        if cli.no_capture {
            drop(audio_tx);
        } else {
            let device_id = cli.device_id.clone().filter(|id| !id.is_empty());
            capture_handle = Some(audio::spawn_capture(
                device_id,
                device_label.clone(),
                stop.clone(),
                audio_tx,
                events_tx.clone(),
            ));
        }
        let manifest_path = filtered
            .as_ref()
            .map(|info| info.path.clone())
            .unwrap_or_else(|| paths.filtered_manifest.clone());
        manager_handle = Some(worker::spawn_manager(
            worker::WorkerConfig {
                python: paths.python.clone(),
                app_dir: paths.app_dir.clone(),
                manifest: manifest_path,
            },
            stop.clone(),
            events_tx.clone(),
            audio_rx,
        ));
    }

    let mut captions = CaptionState::new();
    let mut music = MusicController::new();
    let mut last_rev = shared.config_rev.load(Ordering::SeqCst);
    let mut demo_state = DemoState::new();
    let mut quit = false;

    // Per-region fade and render bookkeeping. Region order is RegionKey::ALL
    // (0 = talk, 1 = music, 2 = npc).
    let region_keys = RegionKey::ALL;
    let mut alpha: [f32; REGION_COUNT] = [0.0; REGION_COUNT];
    let mut caption_display: [Option<CaptionContent>; REGION_COUNT] = std::array::from_fn(|_| None);
    let mut needs_draw = [true; REGION_COUNT];
    let mut region_visible = [false; REGION_COUNT];
    let mut last_drawn_alpha = [-1.0f32; REGION_COUNT];
    let mut last_music_rev = u64::MAX;
    let mut last_tick = Instant::now();
    let mut last_render_error: Option<String> = None;
    let mut last_render_error_at: Option<Instant> = None;
    // ~59.94 Hz paced frame clock: sleep until the next deadline instead of
    // sleeping a fixed 16 ms after whatever the frame's work took, so scroll
    // frames arrive at even spacing. If a frame ran long (compositor stall),
    // resynchronise instead of bursting several catch-up frames.
    const FRAME_INTERVAL: Duration = Duration::from_micros(16_667);
    let mut next_frame = Instant::now();

    while !quit {
        if CTRL_STOP.load(Ordering::SeqCst) {
            log_line("收到控制台中断信号（Ctrl+C），准备退出");
            quit = true;
        }
        if !quit {
            pump_messages(&shared, &mut quit);
        }

        let actions = shared.action.swap(0, Ordering::SeqCst);
        if actions != 0 {
            if actions & settings::ACTION_TOGGLE_VISIBLE != 0 {
                log_line("控制面板请求：切换字幕显示");
                toggle_visible(&shared);
            }
            if actions & settings::ACTION_OPEN_SETTINGS != 0 {
                log_line("控制面板请求：打开设置页");
                open_settings_from_shared(&shared);
            }
            if actions & settings::ACTION_QUIT != 0 {
                log_line("控制面板请求：退出");
                quit = true;
            }
        }

        // Snapshot music activity before applying a config revision: disabling
        // the music category clears the controller inside the revision block,
        // and the reset below must still tear its region down in that frame.
        let was_music_active = music.is_active();

        let rev = shared.config_rev.load(Ordering::SeqCst);
        if rev != last_rev {
            let new_cfg = shared.config.lock().map(|guard| guard.clone()).unwrap_or_else(|_| cfg.clone());
            let old = std::mem::replace(&mut cfg, new_cfg);
            last_rev = rev;
            captions.on_config_change(&old, &cfg, audio::qpc_now_us());
            if !cfg.is_region_enabled(RegionKey::Music) && music.is_active() {
                music.clear();
                log_line("配置已禁用音乐类别，清空音乐歌词");
            }
            // Reposition every window (including currently hidden regions) so
            // its rectangle always matches the configured region.
            overlay.sync_layout(&cfg);
            // A config revision can change geometry, colours, font sizes or
            // the display mode of every region: repaint all visible regions.
            needs_draw = [true; REGION_COUNT];
            let regions = &cfg.regions;
            let region_summary = RegionKey::ALL
                .iter()
                .map(|key| {
                    let region = regions.get(*key);
                    format!(
                        "{}=({:.0},{:.0},{:.0}x{:.0},fs={:.0},{},linger={}ms)",
                        key.key(),
                        region.x,
                        region.y,
                        region.width,
                        region.height,
                        region.font_size,
                        region.color,
                        region.linger_ms
                    )
                })
                .collect::<Vec<_>>()
                .join(" ");
            log_line(&format!(
                "配置已更新：opacity={:.2} mode={:?} delay_ms={} visible={} enabled_kinds=[{}] | {region_summary}",
                cfg.opacity,
                cfg.mode,
                cfg.delay_ms,
                cfg.visible,
                cfg.enabled_region_keys().iter().map(|key| key.key()).collect::<Vec<_>>().join(","),
            ));
        }

        // The demo timeline is fed through the same AppEvent channel a real
        // worker uses; everything below is shared by demo and real modes.
        let mut demo_finished = false;
        if demo {
            demo_finished = demo_state.tick(&events_tx, cli.demo_once);
        }
        for _ in 0..1024 {
            match events_rx.try_recv() {
                Ok(event) => handle_event(event, &shared, &mut captions, &mut music, &cfg, expected),
                Err(mpsc::TryRecvError::Empty) | Err(mpsc::TryRecvError::Disconnected) => break,
            }
        }
        let now = Instant::now();
        let now_us = audio::qpc_now_us();
        // Keep the rolling buffer in step with the music region's configured
        // visible lyric count (default 3, 1..=7). A change rebuilds at rest.
        music.set_visible_lines(cfg.regions.music.lyric_lines, now);
        captions.tick(now_us, &cfg);
        music.tick(now_us, now, cfg.regions.get(RegionKey::Music).linger_ms);
        let mi = RegionKey::Music.index();

        // A cleared music controller (linger elapsed / disabled / reset) hides
        // the music region immediately instead of fading a card.
        if was_music_active && !music.is_active() {
            alpha[mi] = 0.0;
            caption_display[mi] = None;
            needs_draw[mi] = false;
            last_drawn_alpha[mi] = -1.0;
            last_music_rev = u64::MAX;
            if region_visible[mi] {
                overlay.hide_region(RegionKey::Music);
                region_visible[mi] = false;
            }
        }
        if demo_finished {
            log_line("DEMO 单轮播放完成，准备自动退出");
            quit = true;
        }

        // Mirror every active region's caption card into its own retained
        // display slot. Cleared/lingering-out captions keep their slot until
        // the fade-out reaches zero so the card fades instead of blinking.
        for key in RegionKey::ALL {
            if key == RegionKey::Music {
                continue;
            }
            let idx = key.index();
            if let Some(active) = captions.active_for(key) {
                let content = active.content.clone();
                if caption_display[idx].as_ref() != Some(&content) {
                    caption_display[idx] = Some(content);
                    needs_draw[idx] = true;
                }
            }
        }

        // ---- fade + render -------------------------------------------------
        let now = Instant::now();
        let dt = now.duration_since(last_tick).as_secs_f32().clamp(0.0, 0.1);
        last_tick = now;

        let mut targets = [0.0f32; REGION_COUNT];
        if cfg.visible {
            for key in [RegionKey::Talk, RegionKey::Npc, RegionKey::Police] {
                if captions.active_for(key).is_some() {
                    targets[key.index()] = cfg.opacity;
                }
            }
            if music.is_active() {
                targets[mi] = cfg.opacity;
            }
        }
        let music_scene = music.is_active();
        if music_scene {
            if music.revision() != last_music_rev || music.is_animating(now) {
                needs_draw[mi] = true;
            }
        }
        for i in 0..REGION_COUNT {
            if targets[i] > alpha[i] {
                alpha[i] = (alpha[i] + dt * FADE_IN_SPEED).min(targets[i]);
            } else if targets[i] < alpha[i] {
                alpha[i] = (alpha[i] - dt * FADE_OUT_SPEED).max(targets[i]);
            }
        }

        for i in 0..REGION_COUNT {
            let key = region_keys[i];
            if alpha[i] <= 0.0005 && targets[i] <= 0.0 {
                alpha[i] = 0.0;
                if region_visible[i] {
                    overlay.hide_region(key);
                    region_visible[i] = false;
                }
                caption_display[i] = None;
                last_drawn_alpha[i] = -1.0;
                needs_draw[i] = false;
                continue;
            }
            let alpha_moved = (alpha[i] - last_drawn_alpha[i]).abs() > 0.0001;
            if !(needs_draw[i] || alpha_moved) {
                continue;
            }
            let result = if i == mi && music_scene {
                match music.active() {
                    Some(snapshot) => overlay.render_music(
                        snapshot,
                        &music.lyric_frame(now),
                        &cfg,
                        alpha[i],
                    ),
                    None => Ok(()),
                }
            } else if let Some(content) = caption_display[i].as_ref() {
                overlay.render_caption(key, content, &cfg, alpha[i])
            } else {
                Ok(())
            };
            match result {
                Ok(()) => {
                    region_visible[i] = true;
                    last_drawn_alpha[i] = alpha[i];
                    needs_draw[i] = false;
                    if i == mi && music_scene {
                        last_music_rev = music.revision();
                        // Keep the music region dirty while the column rolls;
                        // the completion tick commits the queue and bumps the
                        // revision once, producing one final resting frame.
                        if music.is_animating(now) {
                            needs_draw[mi] = true;
                        }
                    }
                }
                Err(err) => {
                    // Keep the region dirty so the next frame retries, but
                    // avoid filling the log if the compositor is unhappy.
                    needs_draw[i] = true;
                    let text = format!("{err:#}");
                    let now = Instant::now();
                    let should_log = last_render_error.as_deref() != Some(text.as_str())
                        || last_render_error_at.is_none_or(|at| now.duration_since(at) >= Duration::from_secs(2));
                    if should_log {
                        log_line(&format!("绘制字幕失败（{}）：{text}", key.key()));
                        last_render_error = Some(text);
                        last_render_error_at = Some(now);
                    }
                }
            }
        }

        // A caption counts as shown in status only when its own region is fully
        // faded in and visible. `sync_caption_status` reports the first such
        // non-music region (Talk → Npc → Police) and keeps the caption fields
        // false while music is active (including its linger window).
        let mut caption_shown = [false; REGION_COUNT];
        if cfg.visible {
            for key in [RegionKey::Talk, RegionKey::Npc, RegionKey::Police] {
                let idx = key.index();
                if captions.active_for(key).is_some() && alpha[idx] + 0.001 >= cfg.opacity {
                    caption_shown[idx] = true;
                }
            }
        }
        sync_caption_status(&shared, &captions, &music, caption_shown);
        // Publish "this config revision has been applied" only after the
        // caption/music states and the mirrored status are all updated.
        // `POST /api/config` waits for this flag before answering.
        shared.config_applied_rev.store(rev, Ordering::SeqCst);

        if quit {
            break;
        }
        // Advance the frame clock by exactly one interval and sleep the
        // remainder. 1 ms timer resolution (set above) keeps the wake-up
        // within ~1 ms, so the eased lyric scroll advances in even steps.
        next_frame += FRAME_INTERVAL;
        let now = Instant::now();
        if next_frame > now {
            thread::sleep(next_frame - now);
        } else if now.duration_since(next_frame) > FRAME_INTERVAL {
            next_frame = now;
        }
    }

    // ---- graceful shutdown ----------------------------------------------
    log_line("正在退出…");
    stop.store(true, Ordering::SeqCst);

    if let Some(handle) = capture_handle.take() {
        let started = Instant::now();
        match handle.join() {
            Ok(()) => log_line(&format!("音频采集线程已停止（{} ms）", started.elapsed().as_millis())),
            Err(_) => log_line("音频采集线程异常结束"),
        }
    }
    if let Some(handle) = manager_handle.take() {
        log_line("等待识别引擎退出（发送 QUIT，最多约 1.8 秒）…");
        let started = Instant::now();
        match handle.join() {
            Ok(()) => log_line(&format!("识别引擎管理线程已停止（{} ms）", started.elapsed().as_millis())),
            Err(_) => log_line("识别引擎管理线程异常结束"),
        }
    }

    overlay.hide_all();
    if !cli.no_hotkeys {
        unregister_hotkeys();
    }
    if let Some(url) = &our_instance_url {
        remove_instance_if_ours(&paths.instance, std::process::id(), url);
    }
    log_line("已退出");
    Ok(0)
}

// ---------------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------------

fn run_list_devices() -> i32 {
    match audio::list_devices() {
        Ok(devices) => match serde_json::to_string(&devices) {
            Ok(json) => {
                println!("{json}");
                0
            }
            Err(err) => {
                eprintln!("无法序列化音频输出设备列表：{err}");
                1
            }
        },
        Err(err) => {
            eprintln!("无法枚举音频输出设备：{err:#}");
            1
        }
    }
}

fn real_main() -> i32 {
    let cli = match parse_args(std::env::args().skip(1)) {
        Ok(cli) => cli,
        Err(err) => {
            eprintln!("veyrasub: {err}");
            eprintln!("运行 `veyrasub --help` 查看可用参数。");
            return 2;
        }
    };
    if cli.help {
        print!("{USAGE}");
        return 0;
    }
    if cli.version {
        println!("veyrasub {VERSION}");
        return 0;
    }
    if cli.list_devices {
        return run_list_devices();
    }
    match run_app(cli) {
        Ok(code) => code,
        Err(err) => {
            log_line(&format!("启动失败：{err:#}"));
            eprintln!("veyrasub: {err:#}");
            1
        }
    }
}

fn main() {
    let code = real_main();
    std::process::exit(code);
}

// ---------------------------------------------------------------------------
// Tests (pure logic; no window, audio device or Python needed)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::atomic::AtomicU32;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn parse(args: &[&str]) -> std::result::Result<Cli, String> {
        parse_args(args.iter().map(|s| s.to_string()))
    }

    fn temp_file(tag: &str, content: &str) -> PathBuf {
        static COUNTER: AtomicU32 = AtomicU32::new(0);
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let path = std::env::temp_dir().join(format!(
            "veyrasub-main-{tag}-{}-{nanos}-{}.json",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::SeqCst)
        ));
        fs::write(&path, content).unwrap();
        path
    }

    #[test]
    fn cli_defaults_are_empty_and_flags_parse() {
        let defaults = parse(&[]).unwrap();
        assert_eq!(defaults, Cli::default());
        let cli = parse(&[
            "--demo",
            "--demo-once",
            "--verbose",
            "--no-settings-server",
            "--open-settings",
            "--no-capture",
            "--list-devices",
            "--help",
            "--version",
            "--no-hotkeys",
        ])
        .unwrap();
        assert!(cli.demo && cli.demo_once && cli.verbose && cli.no_settings_server && cli.open_settings);
        assert!(cli.no_capture && cli.list_devices && cli.help && cli.version && cli.no_hotkeys);
    }

    #[test]
    fn cli_no_hotkeys_defaults_off_and_rejects_values() {
        assert!(!Cli::default().no_hotkeys, "core CLI keeps registering hotkeys by default");
        let cli = parse(&["--no-hotkeys"]).unwrap();
        assert!(cli.no_hotkeys);
        assert_eq!(cli, Cli { no_hotkeys: true, ..Cli::default() });
        assert!(parse(&["--no-hotkeys=1"]).is_err());
        assert!(parse(&["--no-hotkeys", "--bogus"]).is_err());
        let cli = parse(&["--app-dir", "C:\\App", "--no-hotkeys", "--no-settings-server", "--demo"]).unwrap();
        assert!(cli.no_hotkeys && cli.no_settings_server && cli.demo);
        assert_eq!(cli.app_dir.as_deref(), Some(Path::new("C:\\App")));
    }

    #[test]
    fn usage_documents_050_entries_and_flags() {
        assert_eq!(VERSION, "0.6.1");
        assert!(USAGE.contains("0.6.1"));
        assert!(USAGE.contains("enabled_kinds"));
        assert!(USAGE.contains("veyrasub-core"));
        assert!(USAGE.contains("veyrasub.exe"));
        assert!(USAGE.contains("桌面 App"));
        for flag in [
            "--device-id",
            "--device-label",
            "--demo",
            "--demo-once",
            "--no-capture",
            "--no-hotkeys",
            "--config",
            "--app-dir",
            "--verbose",
            "--open-settings",
            "--no-settings-server",
            "--python",
            "--manifest",
            "--list-devices",
            "--help",
            "--version",
            "--core",
        ] {
            assert!(USAGE.contains(flag), "USAGE should document {flag}");
        }
    }

    #[test]
    fn cli_value_options_accept_separate_and_equals_forms() {
        let cli = parse(&["--config", "cfg.json", "--python=py.exe", "--app-dir", "C:\\App", "--manifest=raw.json"]).unwrap();
        assert_eq!(cli.config.as_deref(), Some(Path::new("cfg.json")));
        assert_eq!(cli.python.as_deref(), Some(Path::new("py.exe")));
        assert_eq!(cli.app_dir.as_deref(), Some(Path::new("C:\\App")));
        assert_eq!(cli.manifest.as_deref(), Some(Path::new("raw.json")));
        let cli = parse(&["--device-id", "{0.0.0.00000000}.{abc}", "--device-label", "扬声器", "--device-id={x}"]).unwrap();
        assert_eq!(cli.device_id.as_deref(), Some("{x}"));
        assert_eq!(cli.device_label.as_deref(), Some("扬声器"));
    }

    #[test]
    fn cli_rejects_unknown_or_incomplete_arguments() {
        assert!(parse(&["--nope"]).is_err());
        assert!(parse(&["--config"]).is_err());
        assert!(parse(&["positional"]).is_err());
        assert!(parse(&["--demo=1"]).is_err());
        assert!(parse(&["--verbose=true"]).is_err());
        assert!(parse(&["--list-devices", "--bogus"]).is_err());
    }

    #[test]
    fn local_url_validation_and_port_parsing() {
        assert_eq!(local_settings_port("http://127.0.0.1:54321/"), Some(54321));
        assert_eq!(local_settings_port("http://127.0.0.1:1"), Some(1));
        assert_eq!(local_settings_port("http://127.0.0.1:0/"), None);
        assert_eq!(local_settings_port("http://evil.example:80/"), None);
        assert_eq!(local_settings_port("https://127.0.0.1:80/"), None);
        assert_eq!(local_settings_port("http://127.0.0.1:notaport/"), None);
        assert!(is_local_settings_url("http://127.0.0.1:8080/"));
        assert!(!is_local_settings_url("file:///C:/Windows/System32/calc.exe"));
    }

    #[test]
    fn format_description_matches_status_contract() {
        let format = AudioFormat { sample_rate: 48000, channels: 2, channel_mask: 0x3 };
        assert_eq!(audio_format_description(format, 32, true), "48000 Hz · 2 声道 · 32-bit float（mask 0x3）");
        assert_eq!(audio_format_description(format, 16, false), "48000 Hz · 2 声道 · 16-bit int（mask 0x3）");
    }

    #[test]
    fn demo_timeline_is_sorted_and_covers_every_region() {
        let mut last = 0;
        for (at, _) in DEMO_TIMELINE {
            assert!(at >= last, "timeline must be ordered");
            last = at;
        }
        assert_eq!(last, 11_950, "round duration stays within the 10-13 s contract");
        assert_eq!(DEMO_TIMELINE.first().map(|(_, step)| *step), Some(DemoStep::Caption("radio")));
        assert_eq!(DEMO_TIMELINE.last().map(|(_, step)| *step), Some(DemoStep::RoundEnd));

        // Captions: radio at 0, npc at 2.4 s, podcast at 9.25 s; one explicit
        // caption clear at 11.35 s after podcast.
        let captions: Vec<(u64, &str)> = DEMO_TIMELINE
            .iter()
            .filter_map(|(at, step)| match step {
                DemoStep::Caption(kind) => Some((*at, *kind)),
                _ => None,
            })
            .collect();
        assert_eq!(captions, vec![(0, "radio"), (2_400, "npc"), (9_250, "podcast")]);
        assert_eq!(DEMO_TIMELINE.iter().filter(|(_, s)| *s == DemoStep::CaptionClear).count(), 1);
        assert_eq!(DEMO_TIMELINE.iter().filter(|(_, s)| *s == DemoStep::MusicClear).count(), 1);

        // Music snapshots: intro -1 followed by current indices 0..=3, each
        // window sorted and at most three cues (previous / current / next).
        let music: Vec<(u64, i64, Vec<i64>)> = DEMO_TIMELINE
            .iter()
            .filter_map(|(at, step)| match step {
                DemoStep::Music { current_index, cues } => Some((
                    *at,
                    *current_index,
                    cues.iter().map(|&i| DEMO_LYRICS[i].index).collect(),
                )),
                _ => None,
            })
            .collect();
        assert_eq!(music.iter().map(|m| m.1).collect::<Vec<_>>(), vec![-1, 0, 1, 2, 3]);
        assert_eq!(
            music.iter().map(|m| m.0).collect::<Vec<_>>(),
            vec![4_800, 5_300, 6_100, 6_900, 7_700]
        );
        for (_, current, cues) in &music {
            assert!(cues.windows(2).all(|w| w[0] < w[1]), "cues must be sorted by index");
            assert!(cues.len() <= 3, "at most previous/current/next");
            if *current >= 0 {
                assert!(cues.contains(current), "current cue is inside the window");
            }
        }
        assert_eq!(
            music.iter().map(|m| m.2.clone()).collect::<Vec<_>>(),
            vec![vec![0], vec![0, 1], vec![0, 1, 2], vec![1, 2, 3], vec![2, 3]]
        );
    }

    #[test]
    fn demo_app_events_are_real_shaped_and_npc_stays_untranslated() {
        let now_us = 50_000_000;
        match demo_app_event(DemoStep::Caption("radio"), now_us).unwrap() {
            AppEvent::Caption(Some(cue)) => {
                assert_eq!(cue.source_kind, "radio");
                assert!(cue.has_translation && cue.is_translated());
                assert!(!cue.source.is_empty() && !cue.translation.is_empty());
                assert_eq!(cue.valid_until_us, now_us + DEMO_CAPTION_VALID_US);
                assert_eq!(cue.label(), "电台");
            }
            other => panic!("expected radio caption, got {other:?}"),
        }
        match demo_app_event(DemoStep::Caption("npc"), now_us).unwrap() {
            AppEvent::Caption(Some(cue)) => {
                assert_eq!(cue.source_kind, "npc");
                assert!(!cue.has_translation);
                assert!(!cue.is_translated());
                assert!(cue.translation.is_empty());
                assert_eq!(cue.label(), "对话");
            }
            other => panic!("expected npc caption, got {other:?}"),
        }
        match demo_app_event(DemoStep::Caption("podcast"), now_us).unwrap() {
            AppEvent::Caption(Some(cue)) => {
                assert_eq!(cue.source_kind, "podcast");
                assert!(cue.is_translated());
                assert_eq!(cue.label(), "播客");
                // Podcast shares the talk region.
                assert_eq!(RegionKey::from_source_kind(&cue.source_kind), RegionKey::Talk);
            }
            other => panic!("expected podcast caption, got {other:?}"),
        }
        assert!(matches!(demo_app_event(DemoStep::CaptionClear, now_us), Some(AppEvent::Caption(None))));
        assert!(matches!(demo_app_event(DemoStep::MusicClear, now_us), Some(AppEvent::Music(None))));
        assert!(demo_app_event(DemoStep::RoundEnd, now_us).is_none());

        match demo_app_event(DemoStep::Music { current_index: -1, cues: &[0] }, now_us).unwrap() {
            AppEvent::Music(Some(snapshot)) => {
                assert_eq!(snapshot.title, DEMO_TITLE);
                assert_eq!(snapshot.artist, DEMO_ARTIST);
                assert_eq!(snapshot.audio_id, DEMO_AUDIO_ID);
                assert!(!snapshot.instrumental);
                assert_eq!(snapshot.current_index, -1);
                assert_eq!(snapshot.cues.len(), 1);
                assert_eq!(snapshot.cues[0].index, 0);
                assert!(!snapshot.cues[0].original.is_empty());
                assert!(!snapshot.cues[0].translation.is_empty());
                assert!(snapshot.cues[0].is_translated());
                assert_eq!(snapshot.playout_us, now_us);
                assert_eq!(snapshot.valid_until_us, now_us + DEMO_MUSIC_VALID_US);
            }
            other => panic!("expected music snapshot, got {other:?}"),
        }
        match demo_app_event(DemoStep::Music { current_index: 3, cues: &[2, 3] }, now_us).unwrap() {
            AppEvent::Music(Some(snapshot)) => {
                assert_eq!(snapshot.current_index, 3);
                assert_eq!(snapshot.cues.iter().map(|c| c.index).collect::<Vec<_>>(), vec![2, 3]);
                assert_eq!(snapshot.cues[1].original, DEMO_LYRICS[3].original);
                assert_eq!(snapshot.cues[1].translation, DEMO_LYRICS[3].translation);
                assert_eq!(snapshot.cues[0].index, 2);
            }
            other => panic!("expected trailing music snapshot, got {other:?}"),
        }
    }

    #[test]
    fn instance_cleanup_removes_only_our_own_file() {
        let pid = std::process::id();
        let url = "http://127.0.0.1:5000/";
        let ours = temp_file("ours", &json!({"pid": pid, "settings_url": url, "font": "x"}).to_string());
        remove_instance_if_ours(&ours, pid, url);
        assert!(!ours.exists(), "our matching instance file must be removed");

        let foreign_pid = temp_file(
            "foreign-pid",
            &json!({"pid": pid.wrapping_add(1), "settings_url": url}).to_string(),
        );
        remove_instance_if_ours(&foreign_pid, pid, url);
        assert!(foreign_pid.exists(), "file from another pid must be preserved");

        let foreign_url = temp_file(
            "foreign-url",
            &json!({"pid": pid, "settings_url": "http://127.0.0.1:5001/"}).to_string(),
        );
        remove_instance_if_ours(&foreign_url, pid, url);
        assert!(foreign_url.exists(), "file with another URL must be preserved");

        let corrupt = temp_file("corrupt", "{not json");
        remove_instance_if_ours(&corrupt, pid, url);
        assert!(corrupt.exists(), "unparseable file must not be deleted blindly");

        // A missing file is a quiet no-op.
        remove_instance_if_ours(&ours, pid, url);
        let _ = fs::remove_file(&foreign_pid);
        let _ = fs::remove_file(&foreign_url);
        let _ = fs::remove_file(&corrupt);
    }

    #[test]
    fn read_instance_url_ignores_missing_or_empty_urls() {
        let missing = std::env::temp_dir().join(format!("veyrasub-missing-{}.json", std::process::id()));
        let _ = fs::remove_file(&missing);
        assert_eq!(read_instance_url(&missing), None);
        let empty = temp_file("empty-url", &json!({"pid": 1, "settings_url": "   "}).to_string());
        assert_eq!(read_instance_url(&empty), None);
        let ok = temp_file("ok-url", &json!({"pid": 1, "settings_url": "http://127.0.0.1:12345/"}).to_string());
        assert_eq!(read_instance_url(&ok).as_deref(), Some("http://127.0.0.1:12345/"));
        let _ = fs::remove_file(&empty);
        let _ = fs::remove_file(&ok);
    }

    #[test]
    fn bundled_font_lookup_prefers_app_dir_assets() {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("veyrasub-font-{}-{nanos}", std::process::id()));
        let font = dir.join("assets").join("fonts").join("NotoSansSC-VF.ttf");
        fs::create_dir_all(font.parent().unwrap()).unwrap();
        fs::write(&font, b"fake font").unwrap();
        assert_eq!(locate_bundled_font(&dir), Some(font.clone()));
        let _ = fs::remove_dir_all(&dir);
    }

    fn test_shared(cfg: &Config) -> Arc<settings::Shared> {
        static COUNTER: AtomicU32 = AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!(
            "veyrasub-main-shared-{}-{}.json",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::SeqCst)
        ));
        settings::Shared::new(path, cfg.clone())
    }

    fn test_caption(kind: &str, source: &str, translation: &str, valid_until_us: i64) -> CaptionEvent {
        CaptionEvent {
            source: source.to_string(),
            translation: translation.to_string(),
            has_translation: !translation.is_empty(),
            valid_until_us,
            source_kind: kind.to_string(),
            channels: Vec::new(),
        }
    }

    fn test_music_snapshot(now_us: i64) -> MusicState {
        MusicState {
            title: "Status Song".into(),
            artist: "Tester".into(),
            instrumental: false,
            audio_id: "status-song".into(),
            current_index: -1,
            cues: Vec::new(),
            position_seconds: 0.0,
            playout_us: now_us,
            valid_until_us: now_us + 5_000_000,
        }
    }

    #[test]
    fn status_reports_first_shown_nonmusic_region_and_music_takes_precedence() {
        let mut cfg = Config::default();
        cfg.sanitize();
        let shared = test_shared(&cfg);
        let mut captions = CaptionState::new();
        let mut music = MusicController::new();
        let now_us = audio::qpc_now_us();
        let valid = now_us + 10_000_000;
        captions.on_event(Some(test_caption("radio", "Good morning.", "早上好。", valid)), now_us, &cfg);
        captions.on_event(Some(test_caption("npc", "The market closes at dusk.", "", valid)), now_us, &cfg);
        assert!(captions.active_for(RegionKey::Talk).is_some());
        assert!(captions.active_for(RegionKey::Npc).is_some());

        // Npc is fully shown while Talk is still fading in: report Npc.
        sync_caption_status(&shared, &captions, &music, [false, false, true, false]);
        {
            let status = shared.status.lock().unwrap();
            assert!(status.caption_active);
            assert_eq!(status.source_kind.as_deref(), Some("npc"));
            assert!(!status.translation_available, "npc is source-only");
            assert!(!status.music_active);
            assert!(status.music_title.is_none() && status.music_artist.is_none());
            assert_eq!(status.music_current_index, None);
            assert_eq!(status.music_cues_count, 0);
        }

        // Both shown: Talk wins by the documented Talk → Npc → Police order.
        sync_caption_status(&shared, &captions, &music, [true, false, true, false]);
        {
            let status = shared.status.lock().unwrap();
            assert!(status.caption_active);
            assert_eq!(status.source_kind.as_deref(), Some("radio"));
            assert!(status.translation_available, "radio is translated");
        }

        // Nothing fully shown: caption fields are cleared.
        sync_caption_status(&shared, &captions, &music, [false, false, false, false]);
        {
            let status = shared.status.lock().unwrap();
            assert!(!status.caption_active);
            assert_eq!(status.source_kind, None);
            assert!(!status.translation_available);
        }

        // Music active (and lingering) keeps the caption fields false/null even
        // when a caption region is fully shown.
        let now = Instant::now();
        assert!(music.on_event(Some(test_music_snapshot(now_us)), now_us, now, 1_000));
        sync_caption_status(&shared, &captions, &music, [true, true, true, true]);
        {
            let status = shared.status.lock().unwrap();
            assert!(!status.caption_active);
            assert_eq!(status.source_kind, None);
            assert!(!status.translation_available);
            assert!(status.music_active);
            assert_eq!(status.music_title.as_deref(), Some("Status Song"));
            assert_eq!(status.music_artist.as_deref(), Some("Tester"));
            assert_eq!(status.music_current_index, Some(-1));
            assert_eq!(status.music_cues_count, 0);
        }
        // After clear + linger the controller is no longer active, so caption
        // reporting resumes.
        let now = Instant::now();
        assert!(!music.on_event(None, now_us + 5_000_001, now, 1_000));
        assert!(music.is_active(), "music lingers on a clear event");
        sync_caption_status(&shared, &captions, &music, [true, true, true, true]);
        assert!(!shared.status.lock().unwrap().caption_active);
        let now = Instant::now();
        assert!(
            !music.tick(now_us + 5_000_001 + 1_000_000, now, 1_000),
            "linger deadline is still inclusive"
        );
        assert!(music.is_active());
        assert!(music.tick(now_us + 5_000_001 + 1_000_001, now, 1_000));
        assert!(!music.is_active());
        sync_caption_status(&shared, &captions, &music, [true, false, true, false]);
        let status = shared.status.lock().unwrap();
        assert!(status.caption_active);
        assert_eq!(status.source_kind.as_deref(), Some("radio"));
        assert!(status.translation_available);
        assert!(!status.music_active);
    }

    #[test]
    fn handle_event_keeps_regions_independent_and_ignores_music_kind_captions() {
        let mut cfg = Config::default();
        cfg.sanitize();
        let shared = test_shared(&cfg);
        let mut captions = CaptionState::new();
        let mut music = MusicController::new();
        let valid = audio::qpc_now_us() + 10_000_000;

        handle_event(AppEvent::Caption(Some(test_caption("radio", "On the road.", "在路上。", valid))), &shared, &mut captions, &mut music, &cfg, 4);
        assert!(captions.active_for(RegionKey::Talk).is_some());

        // A valid music snapshot starts music but must not clear the radio cue
        // in the talk region.
        let now_us = audio::qpc_now_us();
        handle_event(AppEvent::Music(Some(test_music_snapshot(now_us))), &shared, &mut captions, &mut music, &cfg, 4);
        assert!(music.is_active());
        assert!(captions.active_for(RegionKey::Talk).is_some(), "music must not clear talk");

        // A music-kind caption is not used as a fallback: it neither clears
        // talk nor makes the music region active through CaptionState.
        handle_event(AppEvent::Caption(Some(test_caption("music", "Fallback lyric", "备用歌词", valid))), &shared, &mut captions, &mut music, &cfg, 4);
        assert!(captions.active_for(RegionKey::Music).is_none());
        assert!(captions.active_for(RegionKey::Talk).is_some());

        // Npc joins talk independently while music stays active.
        handle_event(AppEvent::Caption(Some(test_caption("npc", "Market closes at dusk.", "", valid))), &shared, &mut captions, &mut music, &cfg, 4);
        assert!(captions.active_for(RegionKey::Talk).is_some());
        assert!(captions.active_for(RegionKey::Npc).is_some());
        assert!(music.is_active());

        // A music:null with the default 1000 ms linger keeps music_active;
        // the region clears only after the linger deadline.
        handle_event(AppEvent::Music(None), &shared, &mut captions, &mut music, &cfg, 4);
        assert!(music.is_active(), "music:null lingers by default");
        assert!(captions.active_for(RegionKey::Talk).is_some(), "clearing music leaves talk alone");
        assert!(captions.active_for(RegionKey::Npc).is_some(), "clearing music leaves npc alone");
        let clear_now = Instant::now();
        assert!(music.tick(audio::qpc_now_us() + 2_000_000, clear_now, cfg.regions.get(RegionKey::Music).linger_ms));
        assert!(!music.is_active());

        // Disabled categories: their events are ignored and any active music
        // is cleared when the config disables music.
        let mut talk_only = cfg.clone();
        talk_only.enabled_kinds = vec!["radio".into()];
        talk_only.sanitize();
        let shared = test_shared(&talk_only);
        let mut captions = CaptionState::new();
        let mut music = MusicController::new();
        let now_us = audio::qpc_now_us();
        handle_event(AppEvent::Caption(Some(test_caption("npc", "Hidden npc", "", valid))), &shared, &mut captions, &mut music, &talk_only, 1);
        assert!(captions.active_for(RegionKey::Npc).is_none());
        handle_event(AppEvent::Music(Some(test_music_snapshot(now_us))), &shared, &mut captions, &mut music, &talk_only, 1);
        assert!(!music.is_active(), "disabled music category ignores snapshots");
    }
}
