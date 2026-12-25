//! Supervises the unmodified upstream Veyra worker and pumps VASR v2 PCM into
//! its stdin with credit-based backpressure. It restarts the worker if it exits.

use crate::error::{Context, Result};
use crate::protocol::{encode_frame, parse_caption_line, parse_music_line, write_frame, AudioFormat, FrameKind};
use crate::AppEvent;
use crate::anyhow;
use serde_json::Value;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

#[cfg(windows)]
use std::os::windows::process::CommandExt;
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Clone, Debug)]
pub struct WorkerConfig {
    pub python: PathBuf,
    pub app_dir: PathBuf,
    pub manifest: PathBuf,
}

#[derive(Default)]
struct CreditInner {
    in_flight: usize,
    budget: usize,
    dead: bool,
}

struct CreditState {
    inner: Mutex<CreditInner>,
    cv: Condvar,
}

impl CreditState {
    fn new() -> Self {
        Self { inner: Mutex::new(CreditInner::default()), cv: Condvar::new() }
    }
    fn set_format(&self, fmt: &AudioFormat) {
        let mut g = self.inner.lock().unwrap();
        g.budget = fmt.credit_bytes();
        self.cv.notify_all();
    }
    fn on_credit(&self, bytes: usize) {
        let mut g = self.inner.lock().unwrap();
        g.in_flight = g.in_flight.saturating_sub(bytes);
        self.cv.notify_all();
    }
    fn mark_dead(&self) {
        let mut g = self.inner.lock().unwrap();
        g.dead = true;
        self.cv.notify_all();
    }
}

struct RunningWorker {
    child: Child,
    stdin: ChildStdin,
    credit: Arc<CreditState>,
    reader: JoinHandle<()>,
    stderr: JoinHandle<()>,
}

fn spawn_worker(cfg: &WorkerConfig, events: Sender<AppEvent>) -> Result<RunningWorker> {
    let mut command = Command::new(&cfg.python);
    command
        .arg("-m")
        .arg("gamesub")
        .arg("--resources")
        .arg(&cfg.manifest)
        .arg("--language")
        .arg("zh-Hans")
        .arg("veyra-worker")
        .current_dir(&cfg.app_dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env("PYTHONUTF8", "1")
        .env("PYTHONIOENCODING", "utf-8")
        .env("PYTHONUNBUFFERED", "1");
    #[cfg(windows)]
    command.creation_flags(CREATE_NO_WINDOW);
    // macOS: python-build-standalone 没有 Windows embeddable 的 `python312._pth`，
    // 需要显式把随包的 `runtime/app`（gamesub 包所在处）加入模块搜索路径；
    // 同时禁止向只读的 .app 包内写 __pycache__。
    #[cfg(target_os = "macos")]
    {
        command.env("PYTHONDONTWRITEBYTECODE", "1");
        // numba 的 @njit(cache=True) 默认想把缓存写进只读的 .app 包；统一指到可写数据目录。
        command.env("NUMBA_CACHE_DIR", cfg.app_dir.join("cache").join("numba"));
        if let Some(runtime_dir) = cfg.python.parent().and_then(|bin| bin.parent()) {
            let app_dir = runtime_dir.join("app");
            if app_dir.is_dir() {
                command.env("PYTHONPATH", &app_dir);
            }
        }
    }

    let mut child = command.spawn().with_context(|| {
        format!("启动识别引擎失败：{}（请确认 runtime 已由 scripts/setup_runtime.py 安装）", cfg.python.display())
    })?;
    let stdin = child.stdin.take().ok_or_else(|| anyhow!("无法打开 worker stdin"))?;
    let stdout = child.stdout.take().ok_or_else(|| anyhow!("无法打开 worker stdout"))?;
    let stderr = child.stderr.take().ok_or_else(|| anyhow!("无法打开 worker stderr"))?;
    let credit = Arc::new(CreditState::new());

    let reader_credit = Arc::clone(&credit);
    let reader_events = events.clone();
    let reader = thread::Builder::new()
        .name("worker-stdout".into())
        .spawn(move || {
            let reader = BufReader::new(stdout);
            for line in reader.lines() {
                let Ok(line) = line else { break };
                if line.trim().is_empty() {
                    continue;
                }
                let value: Value = match serde_json::from_str(&line) {
                    Ok(v) => v,
                    Err(_) => {
                        let _ = reader_events.send(AppEvent::WorkerLog(format!("stdout: {line}")));
                        continue;
                    }
                };
                // The upstream worker writes `{"event": "...", ...}`. Accept a
                // legacy `type` key as well so recorded/mock streams still work.
                let kind = value
                    .get("event")
                    .and_then(Value::as_str)
                    .or_else(|| value.get("type").and_then(Value::as_str))
                    .unwrap_or("");
                match kind {
                    "credit" => {
                        let bytes = value.get("bytes").and_then(Value::as_u64).unwrap_or(0) as usize;
                        reader_credit.on_credit(bytes);
                    }
                    "ready" => {
                        let channels = value
                            .get("channels")
                            .and_then(Value::as_array)
                            .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
                            .unwrap_or_default();
                        let _ = reader_events.send(AppEvent::WorkerReady { channels });
                    }
                    "resource_status" => {
                        let loaded = value.get("loaded").and_then(Value::as_u64).unwrap_or(0) as u32;
                        let loading = value.get("loading").and_then(Value::as_u64).unwrap_or(0) as u32;
                        let issues = parse_issues(value.get("issues"));
                        let _ = reader_events.send(AppEvent::WorkerResources { loaded, loading, issues });
                    }
                    "resource_error" => {
                        let channel = value.get("channel").and_then(Value::as_str).unwrap_or("resource");
                        let message = value.get("message").and_then(Value::as_str).unwrap_or("未知错误");
                        let _ = reader_events.send(AppEvent::WorkerError(format!("{channel}: {message}")));
                    }
                    "error" => {
                        let message = value.get("message").and_then(Value::as_str).unwrap_or("识别引擎报告错误");
                        let issues = parse_issues(value.get("issues"));
                        let suffix = if issues.is_empty() { String::new() } else { format!("（{}）", issues.join("；")) };
                        let _ = reader_events.send(AppEvent::WorkerError(format!("{message}{suffix}")));
                    }
                    "caption" => match parse_caption_line(&line) {
                        Ok(Some(caption)) => {
                            let _ = reader_events.send(AppEvent::Caption(Some(caption)));
                        }
                        Ok(None) => {
                            let _ = reader_events.send(AppEvent::Caption(None));
                        }
                        Err(err) => {
                            let _ = reader_events.send(AppEvent::WorkerLog(format!("caption 解析失败：{err}")));
                        }
                    },
                    "music" => match parse_music_line(&line) {
                        Ok(Some(music)) => {
                            let _ = reader_events.send(AppEvent::Music(Some(music)));
                        }
                        Ok(None) => {
                            let _ = reader_events.send(AppEvent::Music(None));
                        }
                        Err(err) => {
                            let _ = reader_events.send(AppEvent::WorkerLog(format!("music event ignored: {err}")));
                        }
                    },
                    "resources_reloaded" => {
                        let _ = reader_events.send(AppEvent::WorkerLog("资源清单已热重载".into()));
                    }
                    other => {
                        let _ = reader_events.send(AppEvent::WorkerLog(format!("worker event: {other}")));
                    }
                }
            }
            reader_credit.mark_dead();
        })
        .context("启动 worker stdout 读取线程失败")?;

    let stderr_events = events.clone();
    let stderr = thread::Builder::new()
        .name("worker-stderr".into())
        .spawn(move || {
            let mut text = String::new();
            let mut reader = BufReader::new(stderr);
            let _ = reader.read_to_string(&mut text);
            for line in text.lines().filter(|l| !l.trim().is_empty()) {
                let _ = stderr_events.send(AppEvent::WorkerLog(format!("stderr: {line}")));
            }
        })
        .context("启动 worker stderr 读取线程失败")?;

    Ok(RunningWorker { child, stdin, credit, reader, stderr })
}

fn parse_issues(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .map(|item| {
                    if let Some(s) = item.as_str() {
                        s.to_string()
                    } else {
                        let channel = item.get("channel").and_then(Value::as_str).unwrap_or("resource");
                        let message = item.get("message").and_then(Value::as_str).unwrap_or("未知错误");
                        format!("{channel}: {message}")
                    }
                })
                .collect()
        })
        .unwrap_or_default()
}

fn shutdown_worker(mut worker: RunningWorker, graceful: bool) {
    worker.credit.mark_dead();
    if graceful {
        let _ = write_frame(&mut worker.stdin, FrameKind::Quit, 0, 0, &[]);
    }
    drop(worker.stdin);
    let deadline = Instant::now() + Duration::from_millis(1800);
    loop {
        match worker.child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(20)),
            _ => {
                let _ = worker.child.kill();
                let _ = worker.child.wait();
                break;
            }
        }
    }
    let _ = worker.reader.join();
    let _ = worker.stderr.join();
}

fn configure(worker: &mut RunningWorker, epoch: u64, fmt: &AudioFormat) -> Result<()> {
    write_frame(&mut worker.stdin, FrameKind::Reset, epoch, 0, &[])?;
    write_frame(&mut worker.stdin, FrameKind::Config, epoch, 0, fmt.config_json().as_bytes())?;
    worker.credit.set_format(fmt);
    Ok(())
}

pub fn spawn_manager(
    cfg: WorkerConfig,
    stop: Arc<AtomicBool>,
    events: Sender<AppEvent>,
    audio_rx: Receiver<crate::audio::AudioPacket>,
) -> JoinHandle<()> {
    thread::Builder::new()
        .name("worker-manager".into())
        .spawn(move || {
            let mut worker: Option<RunningWorker> = None;
            let mut configured: Option<(u64, AudioFormat)> = None;
            let mut restart_at: Option<Instant> = None;
            let mut backoff = Duration::from_secs(1);
            while !stop.load(Ordering::Relaxed) {
                if worker.is_none() {
                    let due = restart_at.is_none_or(|t| Instant::now() >= t);
                    if due {
                        let _ = events.send(AppEvent::WorkerStarting);
                        match spawn_worker(&cfg, events.clone()) {
                            Ok(mut w) => {
                                backoff = Duration::from_secs(1);
                                restart_at = None;
                                configured = None;
                                // Keep the first epoch's RESET+CONFIG ready; they are
                                // sent as soon as the capture thread reports its format.
                                let _ = &mut w;
                                worker = Some(w);
                            }
                            Err(err) => {
                                let _ = events.send(AppEvent::WorkerError(format!("{err:#}")));
                                restart_at = Some(Instant::now() + backoff);
                                backoff = (backoff * 2).min(Duration::from_secs(10));
                                let _ = events.send(AppEvent::WorkerExited {
                                    detail: format!("识别引擎启动失败，{:?} 后重试", backoff),
                                });
                            }
                        }
                    } else {
                        // Drain and discard capture packets while the worker restarts.
                        match audio_rx.recv_timeout(Duration::from_millis(25)) {
                            Ok(_) => {}
                            Err(RecvTimeoutError::Timeout) => {}
                            Err(RecvTimeoutError::Disconnected) => {
                                // No capture thread (for example `--no-capture`):
                                // keep supervising the worker without audio.
                                thread::sleep(Duration::from_millis(25));
                            }
                        }
                        continue;
                    }
                }

                let Some(w) = worker.as_mut() else { continue };

                let exited = match w.child.try_wait() {
                    Ok(Some(status)) => Some(format!("退出码 {status}")),
                    Ok(None) => None,
                    Err(e) => Some(format!("无法查询进程状态：{e}")),
                };
                if let Some(detail) = exited {
                    let _ = events.send(AppEvent::WorkerExited { detail });
                    let _ = events.send(AppEvent::Caption(None));
                    let old = worker.take().unwrap();
                    shutdown_worker(old, false);
                    configured = None;
                    restart_at = Some(Instant::now() + Duration::from_secs(2));
                    continue;
                }

                match audio_rx.recv_timeout(Duration::from_millis(8)) {
                    Ok(packet) => {
                        let format = packet.format;
                        if let Err(e) = format.validate() {
                            let _ = events.send(AppEvent::WorkerError(format!("{e:#}")));
                            continue;
                        }
                        let needs_config = match configured {
                            Some((epoch, fmt)) => epoch != packet.epoch || fmt != format,
                            None => true,
                        };
                        if needs_config {
                            match configure(w, packet.epoch, &format) {
                                Ok(()) => {
                                    configured = Some((packet.epoch, format));
                                }
                                Err(e) => {
                                    let _ = events.send(AppEvent::WorkerError(format!("发送音频配置失败：{e:#}")));
                                    w.credit.mark_dead();
                                    continue;
                                }
                            }
                        }
                        let payload_bytes = packet.samples.len() * 4;
                        if payload_bytes == 0 {
                            continue;
                        }
                        if payload_bytes > crate::protocol::MAX_PAYLOAD {
                            let _ = events.send(AppEvent::WorkerError(format!(
                                "采集包过大（{payload_bytes} 字节），已丢弃"
                            )));
                            continue;
                        }
                        // Wait for credit. Reserve in-flight bytes before writing so a
                        // credit event cannot race ahead of the increment.
                        let mut waited = Duration::ZERO;
                        let mut got_credit = false;
                        {
                            let mut g = w.credit.inner.lock().unwrap();
                            loop {
                                if g.dead {
                                    break;
                                }
                                let budget = g.budget.max(payload_bytes);
                                if g.in_flight + payload_bytes <= budget {
                                    g.in_flight += payload_bytes;
                                    got_credit = true;
                                    break;
                                }
                                if stop.load(Ordering::Relaxed) || waited > Duration::from_secs(3) {
                                    break;
                                }
                                let (ng, timeout) = w.credit.cv.wait_timeout(g, Duration::from_millis(20)).unwrap();
                                g = ng;
                                if timeout.timed_out() {
                                    waited += Duration::from_millis(20);
                                }
                            }
                        }
                        if !got_credit {
                            // Worker died or stalled: keep the old packet out and let
                            // the main loop detect the dead child.
                            continue;
                        }
                        let payload: Vec<u8> = packet.samples.iter().flat_map(|s| s.to_le_bytes()).collect();
                        let frame = match encode_frame(FrameKind::Audio, packet.epoch, packet.playout_us, &payload) {
                            Ok(f) => f,
                            Err(e) => {
                                let _ = events.send(AppEvent::WorkerError(format!("编码音频帧失败：{e:#}")));
                                let mut g = w.credit.inner.lock().unwrap();
                                g.in_flight = g.in_flight.saturating_sub(payload_bytes);
                                continue;
                            }
                        };
                        if let Err(e) = w.stdin.write_all(&frame).and_then(|_| w.stdin.flush()) {
                            let _ = events.send(AppEvent::WorkerError(format!("写入识别引擎失败：{e}")));
                            w.credit.mark_dead();
                            let _ = events.send(AppEvent::WorkerLog(format!("audio write failed: {e}")));
                        } else {
                            let _ = events.send(AppEvent::AudioSent { epoch: packet.epoch, bytes: payload_bytes });
                        }
                    }
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => {
                        thread::sleep(Duration::from_millis(25));
                    }
                }
            }

            if let Some(w) = worker.take() {
                shutdown_worker(w, true);
            }
        })
        .expect("spawn worker manager thread")
}
