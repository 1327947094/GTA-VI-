//! Loopback test API (`VEYRASUB_GUI_TEST=1` only).
//!
//! A tiny HTTP server bound to `127.0.0.1:0` exposes `GET /api/gui-state` for
//! automated QA. The port is published to `<app_dir>/runtime/gui-test-port.txt`
//! and removed again when the app exits. Normal users never start this server
//! and are unaware of it.

use std::io::{ErrorKind, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::Serialize;
use serde_json::{json, Value};

use super::backend::Device;
use super::editor;

/// One clickable rectangle in a window's client coordinates (physical px).
#[derive(Clone, Debug, Serialize, Default)]
pub struct Hit {
    pub id: String,
    pub window: String,
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub on: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disabled: Option<bool>,
}

impl Hit {
    #[allow(clippy::too_many_arguments)]
    pub fn new(id: impl Into<String>, x: i32, y: i32, w: i32, h: i32, label: impl Into<String>, kind: &str, color: Option<&str>, disabled: bool) -> Self {
        Hit {
            id: id.into(),
            window: "main".to_string(),
            x,
            y,
            w,
            h,
            label: Some(label.into()),
            kind: Some(kind.to_string()),
            color: color.map(|s| s.to_string()),
            on: None,
            disabled: Some(disabled),
        }
    }
}

/// Everything the UI thread shares with the test-API thread. Re-published on
/// every state change / timer tick so the HTTP handler never touches UI state
/// directly (it only appends the editor's own snapshot at request time).
#[derive(Clone, Debug, Default)]
pub struct SharedGuiState {
    pub dpi_scale: f32,
    pub main_window_rect: [i32; 4],
    pub main_window_client: (u32, u32),
    pub main_window_hwnd: isize,
    pub status: String,
    pub backend_url: Option<String>,
    pub backend_pid: Option<u32>,
    pub devices: Vec<Device>,
    pub devices_loading: bool,
    pub selected_device: Option<String>,
    pub selected_device_name: String,
    pub config: Value,
    pub last_error: Option<String>,
    pub hits: Vec<Hit>,
    pub resources_loaded: u32,
    pub resources_total: u32,
    pub packets_sent: u64,
    pub worker: String,
    pub worker_detail: String,
    pub generation: u64,
    pub updated_ms: u64,
    /// 0.6.0 tray support: `IsWindowVisible(main_window_hwnd)` at publish time.
    pub main_window_visible: bool,
    /// 0.6.0 tray support: whether `Shell_NotifyIconW(NIM_ADD)` succeeded.
    pub tray_installed: bool,
}

/// Handle to the running test server. Dropping it stops the accept loop and
/// deletes the port file.
pub struct TestApi {
    pub port: u16,
    port_file: PathBuf,
    stop: Arc<AtomicBool>,
}

impl Drop for TestApi {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let _ = std::fs::remove_file(&self.port_file);
    }
}

/// Start the test API when `VEYRASUB_GUI_TEST=1`. Returns `None` otherwise (or
/// if binding/writing the port file failed — QA then reports a timeout).
pub fn start_if_enabled(app_dir: &Path, shared: Arc<Mutex<SharedGuiState>>) -> Option<TestApi> {
    if std::env::var("VEYRASUB_GUI_TEST").ok().as_deref() != Some("1") {
        return None;
    }
    match start(app_dir, shared) {
        Ok(api) => Some(api),
        Err(err) => {
            eprintln!("[veyrasub] gui test api disabled: {err}");
            None
        }
    }
}

fn start(app_dir: &Path, shared: Arc<Mutex<SharedGuiState>>) -> std::io::Result<TestApi> {
    let listener = TcpListener::bind(("127.0.0.1", 0))?;
    let port = listener.local_addr()?.port();
    let runtime = app_dir.join("runtime");
    std::fs::create_dir_all(&runtime)?;
    let port_file = runtime.join("gui-test-port.txt");
    // Only the port digits, no trailing newline.
    std::fs::write(&port_file, port.to_string())?;
    listener.set_nonblocking(true)?;
    let stop = Arc::new(AtomicBool::new(false));
    let stop_thread = Arc::clone(&stop);
    let result = thread::Builder::new().name("veyrasub-gui-test-api".into()).spawn(move || {
        while !stop_thread.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((stream, _addr)) => {
                    handle_connection(stream, &shared);
                }
                Err(err) if err.kind() == ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(5));
                }
                Err(_) => thread::sleep(Duration::from_millis(20)),
            }
        }
    });
    if result.is_err() {
        let _ = std::fs::remove_file(&port_file);
        return Err(std::io::Error::new(ErrorKind::Other, "failed to spawn test api thread"));
    }
    Ok(TestApi { port, port_file, stop })
}

#[cfg(test)]
impl TestApi {
    pub fn stop_requested(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }
}

fn handle_connection(mut stream: TcpStream, shared: &Arc<Mutex<SharedGuiState>>) {
    // On Windows an accepted socket inherits the listening socket's
    // non-blocking mode. Force it back to blocking so a request whose bytes
    // have not fully arrived yet doesn't fail with WouldBlock halfway.
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_millis(1500)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(1500)));
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 1024];
    loop {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                buf.extend_from_slice(&chunk[..n]);
                if buf.windows(4).any(|w| w == b"\r\n\r\n") || buf.len() > 16 * 1024 {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    let request = String::from_utf8_lossy(&buf);
    let first = request.lines().next().unwrap_or("");
    let mut parts = first.split_whitespace();
    let method = parts.next().unwrap_or("");
    let target = parts.next().unwrap_or("");
    let path = target.split('?').next().unwrap_or("");

    if method == "GET" && path == "/api/gui-state" {
        let body = build_state(shared);
        respond(&mut stream, "200 OK", &body);
    } else if method == "GET" && (path == "/health" || path == "/api/health") {
        respond(&mut stream, "200 OK", "{\"ok\":true}");
    } else {
        respond(&mut stream, "404 Not Found", "{\"error\":\"not found\"}");
    }
}

fn respond(stream: &mut TcpStream, status: &str, body: &str) {
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        body.as_bytes().len()
    );
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(body.as_bytes());
    let _ = stream.flush();
}

/// Assemble the JSON document for `GET /api/gui-state`: the shared UI snapshot
/// plus the editor's live snapshot (rect/hwnd/draft/hits).
pub fn build_state(shared: &Arc<Mutex<SharedGuiState>>) -> String {
    let st = shared.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let mut hits: Vec<Value> = st.hits.iter().filter_map(|h| serde_json::to_value(h).ok()).collect();

    let mut editor_open = false;
    let mut editor_rect: Value = Value::Null;
    let mut editor_hwnd: Value = Value::Null;
    let mut draft: Value = Value::Null;
    if let Some(ed) = editor::snapshot_json() {
        editor_open = ed.get("open").and_then(Value::as_bool).unwrap_or(true);
        editor_rect = ed
            .get("editor_rect")
            .or_else(|| ed.get("window_rect"))
            .cloned()
            .unwrap_or(Value::Null);
        editor_hwnd = ed.get("editor_hwnd").cloned().unwrap_or(Value::Null);
        draft = ed.get("draft").cloned().unwrap_or(Value::Null);
        if let Some(arr) = ed.get("hits").and_then(Value::as_array) {
            for hit in arr {
                let mut hit = hit.clone();
                if let Some(obj) = hit.as_object_mut() {
                    obj.insert("window".to_string(), Value::String("editor".to_string()));
                }
                hits.push(hit);
            }
        }
    }

    let devices = serde_json::to_value(&st.devices).unwrap_or_else(|_| Value::Array(Vec::new()));
    let state = json!({
        "gui_pid": std::process::id(),
        "pid": std::process::id(),
        "dpi_scale": st.dpi_scale,
        "main_window_rect": st.main_window_rect,
        "main_window_client": { "w": st.main_window_client.0, "h": st.main_window_client.1 },
        "main_window_hwnd": st.main_window_hwnd,
        "main_hwnd": st.main_window_hwnd,
        "window_rect": st.main_window_rect,
        "editor_rect": editor_rect,
        "editor_hwnd": editor_hwnd,
        "editor_open": editor_open,
        "draft": draft,
        "status": st.status,
        "backend_url": st.backend_url,
        "backend_pid": st.backend_pid,
        "devices": devices,
        "devices_loading": st.devices_loading,
        "selected_device": st.selected_device,
        "selected_device_name": st.selected_device_name,
        "config": st.config,
        "last_error": st.last_error,
        "hits": hits,
        "resources_loaded": st.resources_loaded,
        "resources_total": st.resources_total,
        "packets_sent": st.packets_sent,
        "worker": st.worker,
        "worker_detail": st.worker_detail,
        "generation": st.generation,
        "updated_ms": st.updated_ms,
        "main_window_visible": st.main_window_visible,
        "tray_installed": st.tray_installed,
    });
    state.to_string()
}

pub fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hit_serializes_optional_fields_only_when_present() {
        let hit = Hit::new("main.exit", 10, 20, 30, 40, "退出", "button", Some("#FF7A7A"), false);
        let v = serde_json::to_value(&hit).unwrap();
        assert_eq!(v["window"], "main");
        assert_eq!(v["id"], "main.exit");
        assert_eq!(v["disabled"], false);
        assert_eq!(v["color"], "#FF7A7A");
        let opt = Hit { on: None, ..hit };
        let v = serde_json::to_value(&opt).unwrap();
        assert!(v.get("on").is_none());
    }

    #[test]
    fn build_state_contains_required_fields() {
        let shared = Arc::new(Mutex::new(SharedGuiState {
            dpi_scale: 1.0,
            main_window_rect: [10, 20, 1060, 720],
            main_window_client: (1040, 690),
            main_window_hwnd: 123,
            status: "Idle".into(),
            selected_device_name: "系统默认输出（跟随 Windows 切换）".into(),
            config: json!({"opacity": 0.94, "regions": {}}),
            ..Default::default()
        }));
        let state: Value = serde_json::from_str(&build_state(&shared)).unwrap();
        assert_eq!(state["status"], "Idle");
        assert_eq!(state["main_window_rect"], json!([10, 20, 1060, 720]));
        assert_eq!(state["main_window_client"], json!({"w": 1040, "h": 690}));
        assert_eq!(state["gui_pid"], std::process::id());
        assert!(state["hits"].is_array());
        assert!(state.get("editor_rect").is_some());
        assert!(state.get("draft").is_some());
        assert!(state.get("last_error").is_some());
        assert_eq!(state["devices"], json!([]));
    }
}
