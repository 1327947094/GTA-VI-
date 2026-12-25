//! WASAPI shared-mode loopback capture.
//!
//! We open the *render* endpoint with AUDCLNT_STREAMFLAGS_LOOPBACK, convert the
//! endpoint mix format to interleaved f32le and stamp every packet with the
//! device QPC time so the worker can compare it against its own QPC clock.

use crate::error::{Context, Result};
use crate::{anyhow, bail};
use serde::Serialize;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::SyncSender;
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;
use windows::core::{GUID, PCWSTR};
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Media::Audio::{
    eConsole, eRender, IAudioCaptureClient, IAudioClient, IMMDevice, IMMDeviceCollection, IMMDeviceEnumerator,
    MMDeviceEnumerator, AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY, AUDCLNT_BUFFERFLAGS_SILENT,
    AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_LOOPBACK, DEVICE_STATE_ACTIVE,
    WAVEFORMATEX, WAVEFORMATEXTENSIBLE,
};
use windows::Win32::System::Com::StructuredStorage::{PropVariantClear, PropVariantToStringAlloc};
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL, COINIT_MULTITHREADED, STGM_READ};
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};

use crate::protocol::AudioFormat;

const WAVE_FORMAT_PCM: u16 = 1;
const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;
const WAVE_FORMAT_EXTENSIBLE: u16 = 0xFFFE;
const SUBTYPE_PCM: GUID = GUID::from_u128(0x00000001_0000_0010_8000_00aa00389b71);
const SUBTYPE_IEEE_FLOAT: GUID = GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71);

#[derive(Clone, Debug, Serialize)]
pub struct DeviceInfo {
    pub id: String,
    pub name: String,
    pub is_default: bool,
}

#[derive(Clone, Debug)]
pub struct AudioPacket {
    pub epoch: u64,
    pub playout_us: i64,
    pub format: AudioFormat,
    pub samples: Vec<f32>,
}

#[derive(Clone, Copy, Debug)]
enum SampleKind {
    Float32,
    Float64,
    Pcm16,
    Pcm24,
    Pcm32,
}

#[derive(Clone, Debug)]
struct MixFormat {
    format: AudioFormat,
    kind: SampleKind,
    block_align: usize,
    bits: u16,
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn qpc_now_us() -> i64 {
    unsafe {
        let mut counter = 0i64;
        let mut frequency = 0i64;
        let _ = QueryPerformanceCounter(&mut counter);
        let _ = QueryPerformanceFrequency(&mut frequency);
        if frequency > 0 {
            ((counter as i128 * 1_000_000) / frequency as i128) as i64
        } else {
            0
        }
    }
}

fn default_channel_mask(channels: u16) -> u32 {
    match channels {
        1 => 0x4,
        2 => 0x3,
        3 => 0x7,
        4 => 0x33,
        5 => 0x37,
        6 => 0x3F,
        7 => 0x13F,
        8 => 0x63F,
        _ => 0,
    }
}

unsafe fn parse_mix_format(ptr: *const WAVEFORMATEX) -> Result<MixFormat> {
    let base = unsafe { &*ptr };
    let channels = base.nChannels;
    let rate = base.nSamplesPerSec;
    let bits = base.wBitsPerSample;
    let block_align = usize::from(base.nBlockAlign);
    let mut tag = base.wFormatTag;
    let mut channel_mask = default_channel_mask(channels);

    if tag == WAVE_FORMAT_EXTENSIBLE {
        let ext = unsafe { &*(ptr as *const WAVEFORMATEXTENSIBLE) };
        if ext.dwChannelMask != 0
            && ext.dwChannelMask & !0x3ffff == 0
            && ext.dwChannelMask.count_ones() == u32::from(channels)
        {
            channel_mask = ext.dwChannelMask;
        }
        let sub_format = ext.SubFormat;
        tag = if sub_format == SUBTYPE_IEEE_FLOAT {
            WAVE_FORMAT_IEEE_FLOAT
        } else if sub_format == SUBTYPE_PCM {
            WAVE_FORMAT_PCM
        } else {
            bail!("不支持的混音格式子类型（仅支持 PCM / IEEE float）");
        };
    }

    let kind = match (tag, bits) {
        (WAVE_FORMAT_IEEE_FLOAT, 32) => SampleKind::Float32,
        (WAVE_FORMAT_IEEE_FLOAT, 64) => SampleKind::Float64,
        (WAVE_FORMAT_PCM, 16) => SampleKind::Pcm16,
        (WAVE_FORMAT_PCM, 24) => SampleKind::Pcm24,
        (WAVE_FORMAT_PCM, 32) => SampleKind::Pcm32,
        _ => bail!("不支持的混音格式：tag={tag}, bits={bits}"),
    };
    if block_align < usize::from(channels) * (usize::from(bits) / 8) {
        bail!("混音格式 blockAlign 异常");
    }
    let format = AudioFormat { sample_rate: rate, channels, channel_mask };
    format.validate()?;
    Ok(MixFormat { format, kind, block_align, bits })
}

fn convert_packet(data: &[u8], frames: u32, fmt: &MixFormat) -> Result<Vec<f32>> {
    let channels = usize::from(fmt.format.channels);
    let bytes_per_sample = usize::from(fmt.bits / 8);
    let mut out = Vec::with_capacity(frames as usize * channels);
    for frame in 0..frames as usize {
        let base = frame * fmt.block_align;
        for ch in 0..channels {
            let off = base + ch * bytes_per_sample;
            let sample = match fmt.kind {
                SampleKind::Float32 => {
                    let v = f32::from_le_bytes(data[off..off + 4].try_into().unwrap());
                    if v.is_finite() { v } else { 0.0 }
                }
                SampleKind::Float64 => {
                    let v = f64::from_le_bytes(data[off..off + 8].try_into().unwrap()) as f32;
                    if v.is_finite() { v } else { 0.0 }
                }
                SampleKind::Pcm16 => f32::from(i16::from_le_bytes([data[off], data[off + 1]])) / 32768.0,
                SampleKind::Pcm24 => {
                    let raw = i32::from(data[off])
                        | (i32::from(data[off + 1]) << 8)
                        | (i32::from(data[off + 2] as i8) << 16);
                    raw as f32 / 8_388_608.0
                }
                SampleKind::Pcm32 => {
                    i32::from_le_bytes(data[off..off + 4].try_into().unwrap()) as f32 / 2_147_483_648.0
                }
            };
            out.push(sample);
        }
    }
    Ok(out)
}

struct Session {
    client: IAudioClient,
    capture: IAudioCaptureClient,
    fmt: MixFormat,
}

fn open_session(device_id: Option<&str>) -> Result<Session> {
    unsafe {
        let enumerator: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
            .context("创建 WASAPI 设备枚举器失败")?;
        let device: IMMDevice = match device_id {
            Some(id) if !id.is_empty() => {
                let w = wide(id);
                enumerator.GetDevice(PCWSTR(w.as_ptr())).with_context(|| format!("找不到所选输出设备：{id}"))?
            }
            _ => enumerator.GetDefaultAudioEndpoint(eRender, eConsole).context("没有可用的默认音频输出设备")?,
        };
        let client: IAudioClient = device.Activate(CLSCTX_ALL, None).context("激活 WASAPI 输出端点失败")?;
        let mix_ptr = client.GetMixFormat().context("读取输出设备混音格式失败")?;
        let parsed = parse_mix_format(mix_ptr);
        let init = match &parsed {
            Ok(_) => client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_LOOPBACK,
                0,
                0,
                mix_ptr,
                None,
            ),
            Err(_) => Ok(()),
        };
        CoTaskMemFree(Some(mix_ptr as *const c_void));
        init.context("初始化 WASAPI 共享模式回环失败（独占模式端点无法回环）")?;
        let capture: IAudioCaptureClient = client.GetService().context("获取 IAudioCaptureClient 失败")?;
        let fmt = parsed?;
        client.Start().context("启动 WASAPI 回环采集失败")?;
        Ok(Session { client, capture, fmt })
    }
}

pub fn list_devices() -> Result<Vec<DeviceInfo>> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let result = (|| -> Result<Vec<DeviceInfo>> {
            let enumerator: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let default_id = enumerator
                .GetDefaultAudioEndpoint(eRender, eConsole)
                .ok()
                .and_then(|d| d.GetId().ok())
                .map(|p| p.to_string().unwrap_or_default())
                .unwrap_or_default();
            let collection: IMMDeviceCollection = enumerator.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)?;
            let count = collection.GetCount()?;
            let mut devices = Vec::new();
            for index in 0..count {
                let Ok(device) = collection.Item(index) else { continue };
                let Ok(id_ptr) = device.GetId() else { continue };
                let id = id_ptr.to_string().unwrap_or_default();
                let mut name = String::new();
                if let Ok(store) = device.OpenPropertyStore(STGM_READ) {
                    if let Ok(prop) = store.GetValue(&PKEY_Device_FriendlyName) {
                        if let Ok(pw) = PropVariantToStringAlloc(&prop) {
                            name = pw.to_string().unwrap_or_default();
                            CoTaskMemFree(Some(pw.0 as *const c_void));
                        }
                        let mut prop = prop;
                        let _ = PropVariantClear(&mut prop);
                    }
                }
                if name.trim().is_empty() {
                    name = format!("音频输出 {}", index + 1);
                }
                devices.push(DeviceInfo { id: id.clone(), name, is_default: id == default_id });
            }
            Ok(devices)
        })();
        CoUninitialize();
        result
    }
}

fn now_us() -> i64 {
    qpc_now_us()
}

/// Capture loop. Reconnects on device invalidation; when `device_id` is None
/// it follows the current Windows default output device.
pub fn spawn_capture(
    device_id: Option<String>,
    device_label: String,
    stop: Arc<AtomicBool>,
    audio_tx: SyncSender<AudioPacket>,
    events: std::sync::mpsc::Sender<crate::AppEvent>,
) -> JoinHandle<()> {
    thread::Builder::new()
        .name("wasapi-loopback".into())
        .spawn(move || {
            unsafe {
                let init = CoInitializeEx(None, COINIT_MULTITHREADED);
                let mut reported_error = false;
                while !stop.load(Ordering::Relaxed) {
                    let session = match open_session(device_id.as_deref()) {
                        Ok(s) => s,
                        Err(err) => {
                            if !reported_error {
                                let _ = events.send(crate::AppEvent::CaptureError(format!("{err:#}")));
                                reported_error = true;
                            }
                            sleep_interruptible(&stop, Duration::from_millis(700));
                            continue;
                        }
                    };
                    reported_error = false;
                    let fmt = session.fmt.clone();
                    let _ = events.send(crate::AppEvent::CaptureStarted {
                        format: fmt.format,
                        bits: fmt.bits,
                        float: matches!(fmt.kind, SampleKind::Float32 | SampleKind::Float64),
                        device_label: device_label.clone(),
                    });
                    let mut epoch: u64 = 1;
                    let mut last_end_us: Option<i64> = None;
                    let mut last_qpc_us: Option<i64> = None;
                    let mut failure: Option<crate::error::Error> = None;

                    'capture: while !stop.load(Ordering::Relaxed) {
                        let mut packet_frames = match session.capture.GetNextPacketSize() {
                            Ok(n) => n,
                            Err(e) => {
                                failure = Some(anyhow!("GetNextPacketSize: {e}"));
                                break 'capture;
                            }
                        };
                        if packet_frames == 0 {
                            thread::sleep(Duration::from_millis(5));
                            continue;
                        }
                        while packet_frames > 0 {
                            if stop.load(Ordering::Relaxed) {
                                break 'capture;
                            }
                            let mut data: *mut u8 = std::ptr::null_mut();
                            let mut frames: u32 = 0;
                            let mut flags: u32 = 0;
                            let mut device_pos: u64 = 0;
                            let mut qpc_pos: u64 = 0;
                            if let Err(e) = session.capture.GetBuffer(
                                &mut data,
                                &mut frames,
                                &mut flags,
                                Some(&mut device_pos),
                                Some(&mut qpc_pos),
                            ) {
                                failure = Some(anyhow!("GetBuffer: {e}"));
                                break 'capture;
                            }
                            if frames == 0 {
                                let _ = session.capture.ReleaseBuffer(0);
                                break;
                            }
                            let sample_count = frames as usize * usize::from(fmt.format.channels);
                            let converted = if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null() {
                                Ok(vec![0.0f32; sample_count])
                            } else {
                                let byte_len = frames as usize * fmt.block_align;
                                let slice = std::slice::from_raw_parts(data, byte_len);
                                convert_packet(slice, frames, &fmt)
                            };
                            if let Err(e) = session.capture.ReleaseBuffer(frames) {
                                failure = Some(anyhow!("ReleaseBuffer: {e}"));
                                break 'capture;
                            }
                            let samples = match converted {
                                Ok(s) => s,
                                Err(e) => {
                                    failure = Some(e);
                                    break 'capture;
                                }
                            };

                            let now = now_us();
                            let rate = i64::from(fmt.format.sample_rate);
                            let duration_us = frames as i64 * 1_000_000 / rate;
                            let ts_error = flags & AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR.0 as u32 != 0;
                            let ts_valid = qpc_pos != 0 && !ts_error;
                            let base_us = if ts_valid {
                                (qpc_pos / 10) as i64
                            } else if let Some(end) = last_end_us {
                                end
                            } else {
                                now - duration_us
                            };
                            let discontinuity = flags & AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY.0 as u32 != 0;
                            let clock_jump = last_end_us.is_some_and(|last| base_us > last + 500_000 || base_us < last - 500_000);
                            let ts_regression = ts_valid && last_qpc_us.is_some_and(|last| base_us < last);
                            if discontinuity || clock_jump || ts_regression {
                                epoch = epoch.wrapping_add(1).max(1);
                            }
                            let end_us = base_us + duration_us;
                            last_end_us = Some(end_us);
                            if ts_valid {
                                last_qpc_us = Some(base_us);
                            }
                            let packet = AudioPacket { epoch, playout_us: base_us, format: fmt.format, samples };
                            match audio_tx.try_send(packet) {
                                Ok(()) => {}
                                Err(std::sync::mpsc::TrySendError::Full(_)) => {
                                    // The worker is behind. Bump epoch so the next
                                    // accepted packet starts with a clean reset window.
                                    epoch = epoch.wrapping_add(1).max(1);
                                    last_end_us = None;
                                }
                                Err(std::sync::mpsc::TrySendError::Disconnected(_)) => break 'capture,
                            }
                            packet_frames = match session.capture.GetNextPacketSize() {
                                Ok(n) => n,
                                Err(e) => {
                                    failure = Some(anyhow!("GetNextPacketSize: {e}"));
                                    break 'capture;
                                }
                            };
                        }
                    }
                    let _ = session.client.Stop();
                    drop(session);
                    if let Some(err) = failure {
                        if !stop.load(Ordering::Relaxed) {
                            let _ = events.send(crate::AppEvent::CaptureError(format!("{err:#}")));
                            reported_error = true;
                            sleep_interruptible(&stop, Duration::from_millis(700));
                        }
                    }
                }
                if init.is_ok() {
                    CoUninitialize();
                }
            }
        })
        .expect("spawn WASAPI capture thread")
}

fn sleep_interruptible(stop: &AtomicBool, duration: Duration) {
    let step = Duration::from_millis(25);
    let mut remaining = duration;
    while !remaining.is_zero() && !stop.load(Ordering::Relaxed) {
        let s = remaining.min(step);
        thread::sleep(s);
        remaining = remaining.saturating_sub(s);
    }
}

/// Helper used by the launcher to verify that the device list can be opened.
#[allow(dead_code)]
pub fn probe_default_device() -> Result<AudioFormat> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let result = (|| {
            let enumerator: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let device = enumerator.GetDefaultAudioEndpoint(eRender, eConsole)?;
            let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
            let ptr = client.GetMixFormat()?;
            let parsed = parse_mix_format(ptr);
            CoTaskMemFree(Some(ptr as *const c_void));
            parsed.map(|f| f.format)
        })();
        CoUninitialize();
        result
    }
}
