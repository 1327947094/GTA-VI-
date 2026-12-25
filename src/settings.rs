//! Tiny loopback-only HTTP server hosting the control panel and JSON API.
//! Binding to 127.0.0.1 with an ephemeral port means no firewall prompt and no
//! exposure on the LAN.

use crate::config::{self, Config};
use crate::events::RuntimeStatus;
use crate::bail;
use crate::error::{Context, Result};
use serde_json::{json, Value};
use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

pub const ACTION_QUIT: u32 = 1;
pub const ACTION_TOGGLE_VISIBLE: u32 = 2;
pub const ACTION_OPEN_SETTINGS: u32 = 4;

pub struct Shared {
    pub config: Mutex<Config>,
    pub status: Mutex<RuntimeStatus>,
    pub config_path: PathBuf,
    pub config_rev: AtomicU64,
    /// Highest `config_rev` the main loop has already applied to the caption
    /// state machine and mirrored into `status`. A config POST waits for this
    /// (bounded) before answering so a following `/api/state` never pairs a
    /// new `mode` with the previous caption's `caption_active`/`translation_available`.
    pub config_applied_rev: AtomicU64,
    pub action: AtomicU32,
    pub settings_url: Mutex<String>,
    pub font: Mutex<String>,
    /// Logical (96-DPI) primary work-area size, published to the settings page
    /// so its region preview can scale logical coordinates correctly.
    pub work_area: Mutex<(u32, u32)>,
}

impl Shared {
    pub fn new(config_path: PathBuf, config: Config) -> Arc<Self> {
        Arc::new(Self {
            config: Mutex::new(config),
            status: Mutex::new(RuntimeStatus::default()),
            config_path,
            config_rev: AtomicU64::new(1),
            config_applied_rev: AtomicU64::new(0),
            action: AtomicU32::new(0),
            settings_url: Mutex::new(String::new()),
            font: Mutex::new(String::new()),
            work_area: Mutex::new((1920, 1080)),
        })
    }
}

pub fn start_server(shared: Arc<Shared>) -> Result<u16> {
    let listener = TcpListener::bind("127.0.0.1:0").context("无法绑定本地设置服务端口")?;
    let port = listener.local_addr()?.port();
    let url = format!("http://127.0.0.1:{port}/");
    *shared.settings_url.lock().unwrap() = url;
    thread::Builder::new()
        .name("settings-http".into())
        .spawn(move || {
            for incoming in listener.incoming() {
                let Ok(stream) = incoming else { continue };
                let shared = Arc::clone(&shared);
                // Handle each request quickly; browsers may open several sockets.
                let _ = thread::Builder::new()
                    .name("settings-request".into())
                    .spawn(move || {
                        let _ = handle_connection(stream, shared);
                    });
            }
        })
        .context("启动设置服务线程失败")?;
    Ok(port)
}

fn read_request(stream: &mut TcpStream) -> Result<(String, String, Vec<u8>)> {
    stream.set_read_timeout(Some(Duration::from_secs(3)))?;
    stream.set_write_timeout(Some(Duration::from_secs(3)))?;
    let mut buf = Vec::with_capacity(4096);
    let mut tmp = [0u8; 4096];
    let header_end = loop {
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos;
        }
        if buf.len() > 64 * 1024 {
            bail!("请求头过大");
        }
        let n = stream.read(&mut tmp)?;
        if n == 0 {
            bail!("请求不完整");
        }
        buf.extend_from_slice(&tmp[..n]);
    };
    let head = String::from_utf8_lossy(&buf[..header_end]).to_string();
    let mut lines = head.lines();
    let request_line = lines.next().unwrap_or_default();
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or_default().to_string();
    let target = parts.next().unwrap_or_default().to_string();
    let mut content_length = 0usize;
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            if name.trim().eq_ignore_ascii_case("content-length") {
                content_length = value.trim().parse().unwrap_or(0);
            }
        }
    }
    if content_length > 256 * 1024 {
        bail!("请求体过大");
    }
    let mut body = buf[header_end + 4..].to_vec();
    while body.len() < content_length {
        let n = stream.read(&mut tmp)?;
        if n == 0 {
            break;
        }
        body.extend_from_slice(&tmp[..n]);
    }
    body.truncate(content_length);
    Ok((method, target, body))
}

fn respond(stream: &mut TcpStream, status: u16, content_type: &str, body: &[u8]) {
    let reason = match status {
        200 => "OK",
        204 => "No Content",
        400 => "Bad Request",
        404 => "Not Found",
        405 => "Method Not Allowed",
        500 => "Internal Server Error",
        _ => "OK",
    };
    let head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\nX-Content-Type-Options: nosniff\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(body);
    let _ = stream.flush();
}

fn handle_connection(mut stream: TcpStream, shared: Arc<Shared>) -> Result<()> {
    let (method, target, body) = match read_request(&mut stream) {
        Ok(v) => v,
        Err(_) => return Ok(()),
    };
    let path = target.split('?').next().unwrap_or("/");
    match (method.as_str(), path) {
        ("GET", "/") | ("GET", "/settings") => {
            respond(&mut stream, 200, "text/html; charset=utf-8", SETTINGS_HTML.as_bytes());
        }
        ("GET", "/api/state") => {
            let config = shared.config.lock().unwrap().clone();
            let status = shared.status.lock().unwrap().clone();
            let url = shared.settings_url.lock().unwrap().clone();
            let font = shared.font.lock().unwrap().clone();
            let work_area = *shared.work_area.lock().unwrap();
            let payload = json!({
                "config": config,
                "status": status,
                "settings_url": url,
                "font": font,
                "work_area": {"width": work_area.0, "height": work_area.1},
                "version": env!("CARGO_PKG_VERSION"),
                "hotkeys": [
                    {"keys": "Ctrl+Alt+Q", "action": "退出字幕"},
                    {"keys": "Ctrl+Alt+H", "action": "显示/隐藏字幕"},
                    {"keys": "Ctrl+Alt+O", "action": "打开本设置页"}
                ]
            });
            respond(&mut stream, 200, "application/json; charset=utf-8", payload.to_string().as_bytes());
        }
        ("POST", "/api/config") => match parse_config_body(&body) {
            Ok(mut cfg) => {
                cfg.sanitize();
                match config::save(&shared.config_path, &cfg) {
                    Ok(()) => {
                        *shared.config.lock().unwrap() = cfg.clone();
                        let target_rev = shared.config_rev.fetch_add(1, Ordering::SeqCst) + 1;
                        // The main loop wakes every ~16 ms and applies the new
                        // config (re-composes/filters the current caption and
                        // syncs status). Wait a bounded time for that so the
                        // HTTP response does not race the caption invariant.
                        // Never hold the config lock while waiting, and fall
                        // back to answering `ok` at the deadline: the client
                        // can keep polling state as before.
                        let deadline = Instant::now() + Duration::from_millis(250);
                        while shared.config_applied_rev.load(Ordering::SeqCst) < target_rev
                            && Instant::now() < deadline
                        {
                            thread::sleep(Duration::from_millis(2));
                        }
                        let payload = json!({"ok": true, "config": cfg});
                        respond(&mut stream, 200, "application/json; charset=utf-8", payload.to_string().as_bytes());
                    }
                    Err(err) => {
                        let payload = json!({"ok": false, "error": format!("{err:#}")});
                        respond(&mut stream, 500, "application/json; charset=utf-8", payload.to_string().as_bytes());
                    }
                }
            }
            Err(err) => {
                let payload = json!({"ok": false, "error": format!("配置无效：{err}")});
                respond(&mut stream, 400, "application/json; charset=utf-8", payload.to_string().as_bytes());
            }
        },
        ("POST", "/api/action") => {
            let value: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
            let action = value.get("action").and_then(Value::as_str).unwrap_or("");
            let flag = match action {
                "quit" => ACTION_QUIT,
                "toggle_visible" => ACTION_TOGGLE_VISIBLE,
                "open_settings" => ACTION_OPEN_SETTINGS,
                _ => 0,
            };
            if flag == 0 {
                let payload = json!({"ok": false, "error": "未知操作"});
                respond(&mut stream, 400, "application/json; charset=utf-8", payload.to_string().as_bytes());
            } else {
                shared.action.fetch_or(flag, Ordering::SeqCst);
                respond(&mut stream, 200, "application/json; charset=utf-8", br#"{"ok":true}"#);
            }
        }
        ("GET", "/favicon.ico") => respond(&mut stream, 204, "image/x-icon", &[]),
        _ => respond(&mut stream, 404, "application/json; charset=utf-8", br#"{"ok":false,"error":"not found"}"#),
    }
    Ok(())
}

/// Write an instance descriptor so a second launch can reopen this instance's
/// settings page instead of starting a duplicate overlay.
pub fn write_instance_file(path: &PathBuf, url: &str, font: &str) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let data = json!({"pid": std::process::id(), "settings_url": url, "font": font});
    fs::write(path, serde_json::to_string_pretty(&data)? + "\n")?;
    Ok(())
}

const SETTINGS_HTML: &str = include_str!("../assets/settings.html");

/// Parse and strictly validate a `POST /api/config` body. A JSON array is not
/// a config object even though serde-derived structs would accept it field by
/// field, so JSON types are checked before deserialising into `Config`.
fn parse_config_body(body: &[u8]) -> std::result::Result<Config, String> {
    let value: Value = serde_json::from_slice(body).map_err(|e| format!("不是有效 JSON：{e}"))?;
    config::validate_wire(&value)?;
    serde_json::from_value::<Config>(value).map_err(|e| format!("字段无效：{e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn parse(value: serde_json::Value) -> std::result::Result<Config, String> {
        parse_config_body(value.to_string().as_bytes())
    }

    #[test]
    fn config_api_rejects_json_arrays_in_every_object_position() {
        assert!(parse(json!([])).is_err(), "top-level array");
        assert!(parse(json!({"regions": []})).is_err(), "regions as array");
        assert!(parse(json!({"regions": {"talk": []}})).is_err(), "region as array");
        assert!(parse(json!({"regions": {"music": ["x"]}})).is_err());
        assert!(parse(json!({"regions": {"npc": null}})).is_err(), "null region");
        assert!(parse(json!({"regions": null})).is_err(), "null regions");
        assert!(parse(json!(null)).is_err());
        assert!(parse(json!("config")).is_err());
    }

    #[test]
    fn config_api_rejects_wrong_scalar_types_without_touching_defaults() {
        for bad in [
            json!({"opacity": "high"}),
            json!({"delay_ms": "0"}),
            json!({"visible": 1}),
            json!({"visible": "true"}),
            json!({"mode": 1}),
            json!({"mode": "nope"}),
            json!({"regions": {"talk": {"x": "left"}}}),
            json!({"regions": {"talk": {"width": true}}}),
            json!({"regions": {"npc": {"font_size": null}}}),
            json!({"regions": {"music": {"color": 16777215}}}),
            json!({"regions": {"music": {"color": null}}}),
        ] {
            assert!(parse(bad.clone()).is_err(), "should reject {bad}");
        }
    }

    #[test]
    fn config_api_accepts_partial_and_full_objects() {
        let empty = parse(json!({})).unwrap();
        assert_eq!(empty, Config::default());

        let partial = parse(json!({
            "mode": "zh_only",
            "regions": {"music": {"x": 120}}
        }))
        .unwrap();
        assert_eq!(partial.mode, config::CaptionMode::ZhOnly);
        assert_eq!(partial.regions.music.x, 120.0);
        assert_eq!(partial.regions.music.y, 24.0);
        assert_eq!(partial.regions.talk, config::RegionConfig::talk_default());

        let mut full = parse(json!({
            "opacity": 0.8, "mode": "bilingual", "delay_ms": 250, "visible": true,
            "regions": {
                "talk": {"x": 10, "y": 20, "width": 600, "height": 180, "font_size": 30, "color": "#ffd166"},
                "music": {"x": 30, "y": 40, "width": 700, "height": 220, "font_size": 34, "color": "#7de2ff"},
                "npc": {"x": 50, "y": 60, "width": 500, "height": 130, "font_size": 26, "color": "#ff8fb3"}
            }
        }))
        .unwrap();
        full.sanitize();
        assert_eq!(full.regions.talk.color, "#FFD166");
        assert_eq!(full.regions.music.width, 700.0);
        assert_eq!(full.delay_ms, 250);

        // Legacy flat files are still accepted; the removed keys are ignored.
        let legacy = parse(json!({
            "opacity": 0.8, "mode": "zh_only", "font_size": 44, "position": "top",
            "max_width_percent": 86, "delay_ms": 250, "visible": false
        }))
        .unwrap();
        assert_eq!(legacy.regions, config::RegionsConfig::default());
        assert_eq!(legacy.opacity, 0.8);
        assert!(!legacy.visible);
    }

    #[test]
    fn config_deserialize_itself_rejects_sequences() {
        assert!(serde_json::from_value::<Config>(json!([])).is_err());
        assert!(serde_json::from_value::<Config>(json!({"regions": {"talk": []}})).is_err());
        assert!(serde_json::from_value::<Config>(json!({"visible": 1})).is_err());
        assert!(serde_json::from_value::<Config>(json!({"opacity": "high"})).is_err());
        assert!(serde_json::from_value::<Config>(json!({"regions": []})).is_err());
    }
}
