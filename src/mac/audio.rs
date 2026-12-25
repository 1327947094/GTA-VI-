//! macOS 系统音频采集：Core Audio Process Tap（macOS 14.4+）。
//!
//! 实现路线：
//! 1. [`CATapDescription`] 用 `initStereoGlobalTapButExcludeProcesses:`（排除列表为空）创建
//!    全局立体声 tap，并把 `deviceUID` 绑定到目标输出设备、`private = true`、
//!    `muteBehavior = Unmuted`（不静音系统输出、不改音量）；
//! 2. `AudioHardwareCreateProcessTap` 得到 tap 对象，读取 `kAudioTapPropertyFormat`
//!    （ASBD，要求本机字节序 32 位浮点 LinearPCM）；
//! 3. 创建私有 Aggregate Device：主设备 = 目标输出设备（时钟跟随输出设备），
//!    开启 tap 的 drift compensation（最高质量），`tapautostart` 让 tap 随聚合设备启动；
//! 4. `AudioDeviceCreateIOProcID` 挂 C 回调函数：把 ABL 末尾属于 tap 的缓冲区整理成交错
//!    f32le，按 `MAX_PACKET_SAMPLES` 切块，经有界 `sync_channel` 交给 worker 管理线程；
//! 5. 时间戳：`in_now.mHostTime`（mach_absolute_time ticks）经 `mach_timebase_info`
//!    换算为“开机以来的单调微秒”，与 Python worker 的 `time.monotonic_ns() // 1000`
//!    同一时基；[`qpc_now_us`] 用 `CLOCK_MONOTONIC`。
//!
//! epoch / 时间戳回退 / 重连语义与 Windows 实现（`src/audio.rs`）保持一致：
//! - 每次会话（重建 tap/aggregate）`epoch` 从 1 开始；
//! - `playout_us` 是该包首帧的采集时刻；优先用宿主时间，缺失时回退到上一包末尾，
//!   再没有就用 `now - duration`；
//! - 与上一包不连续 / 相对当前时钟跳变超过 ±500ms / 宿主时间回退，都会把 `epoch` +1；
//! - 队列满（worker 背压）丢弃该块并切换 `epoch`；接收端消失则停止上报。

use crate::error::Result;
use crate::protocol::AudioFormat;
use crate::{anyhow, bail};

use core::ffi::{c_void, CStr};
use core::ptr::{self, NonNull};
use objc2::rc::Retained;
use objc2::AnyThread;
use objc2_core_audio::*;
use objc2_core_audio_types::*;
use objc2_core_foundation::{
    CFArray, CFBoolean, CFDictionary, CFNumber, CFRetained, CFString, CFType,
};
use objc2_foundation::{NSArray, NSNumber, NSString, NSUUID};
use serde::Serialize;
use std::mem::{self, MaybeUninit};
use std::slice;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::mpsc::{Sender, SyncSender, TrySendError};
use std::sync::{Arc, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::Duration;

// ───────────────────────────── 对外契约类型 ─────────────────────────────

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

// ───────────────────────────── 常量 ─────────────────────────────

const SAMPLE_BITS: u32 = 32;
/// 单个 AudioPacket 最多携带的 f32 样本数（4096 × 4 = 16384 字节 = worker 的 MAX_PAYLOAD）。
const MAX_PACKET_SAMPLES: usize = 4096;
/// open 失败或会话失效后的重连间隔（与 Windows 一致，可被 stop 打断）。
const RETRY_INTERVAL: Duration = Duration::from_millis(700);
/// 监控采集会话的轮询间隔（决定 stop 的响应延迟）。
const MONITOR_TICK: Duration = Duration::from_millis(100);
/// 跟随默认输出设备 / 检查显式设备存活状态的间隔（tick 数，约 500ms）。
const DEVICE_CHECK_TICKS: u32 = 4;
/// 与 Windows 一致的 epoch 不连续阈值（微秒）。
const DISCONTINUITY_US: i64 = 500_000;

const GLOBAL_SCOPE: u32 = kAudioObjectPropertyScopeGlobal;
const OUTPUT_SCOPE: u32 = kAudioObjectPropertyScopeOutput;
const SYSTEM_OBJECT: AudioObjectID = kAudioObjectSystemObject as AudioObjectID;

// ───────────────────────────── 时钟 ─────────────────────────────

#[allow(deprecated)] // libc 已把 mach 计时 API 标记为 deprecated，但它无需额外依赖且行为稳定。
fn mach_timebase() -> (u64, u64) {
    static TIMEBASE: OnceLock<(u64, u64)> = OnceLock::new();
    *TIMEBASE.get_or_init(|| {
        let mut info = MaybeUninit::<libc::mach_timebase_info>::zeroed();
        // SAFETY: info 指向可写的 mach_timebase_info。
        let rc = unsafe { libc::mach_timebase_info(info.as_mut_ptr()) };
        if rc == 0 {
            // SAFETY: mach_timebase_info 成功时已填满结构体。
            let info = unsafe { info.assume_init() };
            if info.numer != 0 && info.denom != 0 {
                return (u64::from(info.numer), u64::from(info.denom));
            }
        }
        (1, 1)
    })
}

/// 把 `mach_absolute_time()` 的 ticks 换算为系统启动以来的单调微秒数。
fn host_ticks_to_us(ticks: u64) -> i64 {
    let (numer, denom) = mach_timebase();
    let nanos = u128::from(ticks) * u128::from(numer) / u128::from(denom);
    let us = nanos / 1_000;
    if us > i64::MAX as u128 { i64::MAX } else { us as i64 }
}

/// 单调时钟（微秒，系统启动以来的 CLOCK_MONOTONIC），与 worker 的
/// `time.monotonic_ns() // 1000` 同一时基。
#[allow(deprecated)] // 兜底分支的 libc::mach_absolute_time，原因同 mach_timebase。
pub fn qpc_now_us() -> i64 {
    let mut ts = MaybeUninit::<libc::timespec>::zeroed();
    // SAFETY: ts 指向可写的 timespec，CLOCK_MONOTONIC 是合法 clock id。
    let rc = unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, ts.as_mut_ptr()) };
    if rc == 0 {
        // SAFETY: clock_gettime 返回 0 时已填满 timespec。
        let ts = unsafe { ts.assume_init() };
        let us = i128::from(ts.tv_sec) * 1_000_000 + i128::from(ts.tv_nsec) / 1_000;
        if (0..=i128::from(i64::MAX)).contains(&us) {
            return us as i64;
        }
    }
    // 兜底：mach_absolute_time 与 CLOCK_MONOTONIC 同为“系统启动以来”的单调时钟。
    host_ticks_to_us(unsafe { libc::mach_absolute_time() })
}

// ───────────────────────────── Core Audio 属性读取工具 ─────────────────────────────

fn global_addr(selector: u32) -> AudioObjectPropertyAddress {
    AudioObjectPropertyAddress {
        mSelector: selector,
        mScope: GLOBAL_SCOPE,
        mElement: kAudioObjectPropertyElementMain,
    }
}

fn output_addr(selector: u32) -> AudioObjectPropertyAddress {
    AudioObjectPropertyAddress {
        mSelector: selector,
        mScope: OUTPUT_SCOPE,
        mElement: kAudioObjectPropertyElementMain,
    }
}

fn os_status_text(status: i32) -> String {
    let bytes = (status as u32).to_be_bytes();
    if bytes.iter().all(|b| b.is_ascii_graphic() || *b == b' ') {
        format!("{status}，'{}'", String::from_utf8_lossy(&bytes))
    } else {
        format!("{status}")
    }
}

/// 以 8 字节对齐的 `Vec<u64>` 承载任意 Core Audio 属性数据，避免依赖 `Vec<u8>` 的对齐。
struct RawProp {
    words: Vec<u64>,
    len: usize,
}

impl RawProp {
    fn bytes(&self) -> &[u8] {
        let n = self.len.min(self.words.len().saturating_mul(8));
        if n == 0 {
            return &[];
        }
        // SAFETY: words 至少 n 字节且连续；u64 对齐满足任意结构体对齐要求。
        unsafe { slice::from_raw_parts(self.words.as_ptr().cast::<u8>(), n) }
    }
}

fn get_raw(object: AudioObjectID, addr: AudioObjectPropertyAddress) -> std::result::Result<RawProp, i32> {
    let mut size: u32 = 0;
    // SAFETY: 指针参数均指向本栈上有效的变量。
    let status = unsafe {
        AudioObjectGetPropertyDataSize(
            object,
            NonNull::from(&addr),
            0,
            ptr::null(),
            NonNull::from(&mut size),
        )
    };
    if status != 0 {
        return Err(status);
    }
    if size == 0 {
        return Ok(RawProp { words: Vec::new(), len: 0 });
    }
    let mut prop = RawProp {
        words: vec![0u64; (size as usize).div_ceil(8)],
        len: size as usize,
    };
    let Some(out) = NonNull::new(prop.words.as_mut_ptr().cast::<c_void>()) else {
        return Err(-1);
    };
    let mut io_size = size;
    // SAFETY: out 指向 prop.words 的 size 字节可写区域；qualifier 为空。
    let status = unsafe {
        AudioObjectGetPropertyData(
            object,
            NonNull::from(&addr),
            0,
            ptr::null(),
            NonNull::from(&mut io_size),
            out,
        )
    };
    if status != 0 {
        return Err(status);
    }
    prop.len = (io_size as usize).min(size as usize);
    Ok(prop)
}

fn get_pod<T: Copy>(object: AudioObjectID, addr: AudioObjectPropertyAddress) -> std::result::Result<T, i32> {
    let mut value = MaybeUninit::<T>::zeroed();
    let mut size = mem::size_of::<T>() as u32;
    let Some(out) = NonNull::new((&mut value as *mut MaybeUninit<T>).cast::<c_void>()) else {
        return Err(-1);
    };
    // SAFETY: out 指向 size 字节的 MaybeUninit<T> 可写区域，Core Audio 成功时写入 T。
    let status = unsafe {
        AudioObjectGetPropertyData(
            object,
            NonNull::from(&addr),
            0,
            ptr::null(),
            NonNull::from(&mut size),
            out,
        )
    };
    if status != 0 {
        return Err(status);
    }
    if size as usize != mem::size_of::<T>() {
        return Err(-1);
    }
    // SAFETY: 状态为 0 且写入长度等于 T 的大小。
    Ok(unsafe { value.assume_init() })
}

/// 读取 CFString 属性。Core Audio 的 Get 规则返回 +1 引用，交给 CFRetained 释放。
fn get_cf_string(object: AudioObjectID, selector: u32) -> std::result::Result<CFRetained<CFString>, i32> {
    let addr = global_addr(selector);
    let mut raw: *const CFString = ptr::null();
    let mut size = mem::size_of::<*const CFString>() as u32;
    let Some(out) = NonNull::new((&mut raw as *mut *const CFString).cast::<c_void>()) else {
        return Err(-1);
    };
    // SAFETY: out 指向 size 字节的指针槽位，成功时写入一个 +1 的 CFString 引用。
    let status = unsafe {
        AudioObjectGetPropertyData(
            object,
            NonNull::from(&addr),
            0,
            ptr::null(),
            NonNull::from(&mut size),
            out,
        )
    };
    if status != 0 {
        return Err(status);
    }
    match NonNull::new(raw.cast_mut()) {
        // SAFETY: 属性读取返回 +1 引用，所有权移交给 CFRetained。
        Some(p) => Ok(unsafe { CFRetained::from_raw(p) }),
        None => Err(-1),
    }
}

// ───────────────────────────── 设备枚举 ─────────────────────────────

fn all_device_ids() -> std::result::Result<Vec<AudioObjectID>, i32> {
    let raw = get_raw(SYSTEM_OBJECT, global_addr(kAudioHardwarePropertyDevices))?;
    let mut ids = Vec::with_capacity(raw.bytes().len() / 4);
    for chunk in raw.bytes().chunks_exact(4) {
        ids.push(u32::from_ne_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]));
    }
    Ok(ids)
}

fn default_output_device() -> std::result::Result<AudioObjectID, i32> {
    let id: AudioObjectID =
        get_pod(SYSTEM_OBJECT, global_addr(kAudioHardwarePropertyDefaultOutputDevice))?;
    if id == 0 { Err(-1) } else { Ok(id) }
}

fn device_uid(device: AudioObjectID) -> std::result::Result<String, i32> {
    Ok(get_cf_string(device, kAudioDevicePropertyDeviceUID)?.to_string())
}

fn device_name(device: AudioObjectID) -> std::result::Result<String, i32> {
    Ok(get_cf_string(device, kAudioObjectPropertyName)?.to_string())
}

fn device_is_alive(device: AudioObjectID) -> bool {
    get_pod::<u32>(device, global_addr(kAudioDevicePropertyDeviceIsAlive))
        .map(|v| v != 0)
        .unwrap_or(false)
}

/// 统计设备输出方向的声道总数（kAudioDevicePropertyStreamConfiguration）。
fn output_channel_count(device: AudioObjectID) -> std::result::Result<u32, i32> {
    let raw = get_raw(device, output_addr(kAudioDevicePropertyStreamConfiguration))?;
    let bytes = raw.bytes();
    let header = mem::offset_of!(AudioBufferList, mBuffers);
    if bytes.len() < header + mem::size_of::<AudioBuffer>() {
        return Ok(0);
    }
    let number_buffers = u32::from_ne_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize;
    let capacity = (bytes.len() - header) / mem::size_of::<AudioBuffer>();
    let n = number_buffers.min(capacity).min(4096);
    let ch_off = mem::offset_of!(AudioBuffer, mNumberChannels);
    let mut channels = 0u32;
    for i in 0..n {
        let base = header + i * mem::size_of::<AudioBuffer>() + ch_off;
        if base + 4 <= bytes.len() {
            channels = channels.saturating_add(u32::from_ne_bytes([
                bytes[base],
                bytes[base + 1],
                bytes[base + 2],
                bytes[base + 3],
            ]));
        }
    }
    Ok(channels)
}

fn default_output_uid() -> std::result::Result<String, String> {
    let id = default_output_device()
        .map_err(|st| format!("读取默认输出设备失败（OSStatus {}）", os_status_text(st)))?;
    device_uid(id).map_err(|st| format!("读取默认输出设备 UID 失败（OSStatus {}）", os_status_text(st)))
}

fn describe_device(device: AudioObjectID, default_id: AudioObjectID) -> Option<DeviceInfo> {
    if !device_is_alive(device) {
        return None;
    }
    let transport = get_pod::<u32>(device, global_addr(kAudioDevicePropertyTransportType)).unwrap_or(0);
    if transport == kAudioDeviceTransportTypeAggregate {
        return None;
    }
    if output_channel_count(device).unwrap_or(0) == 0 {
        return None;
    }
    let uid = device_uid(device).ok()?;
    if uid.trim().is_empty() {
        return None;
    }
    let name = device_name(device)
        .ok()
        .filter(|n| !n.trim().is_empty())
        .unwrap_or_else(|| format!("音频输出设备（{uid}）"));
    Some(DeviceInfo { id: uid, name, is_default: device == default_id })
}

/// 列出可用的音频输出设备（跳过 aggregate 设备，排除没有输出通道的设备）。
/// `id` 为设备 UID 字符串，供 [`spawn_capture`] 的 `device_id` 使用。
pub fn list_devices() -> Result<Vec<DeviceInfo>> {
    let default_id = default_output_device().unwrap_or(0);
    let ids = all_device_ids()
        .map_err(|st| anyhow!("枚举 Core Audio 设备失败（OSStatus {}）", os_status_text(st)))?;
    let mut devices = Vec::new();
    for id in ids {
        if let Some(info) = describe_device(id, default_id) {
            devices.push(info);
        }
    }
    devices.sort_by(|a, b| {
        b.is_default
            .cmp(&a.is_default)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.id.cmp(&b.id))
    });
    Ok(devices)
}

/// 按 UID 找到输出设备对象。找不到时返回带 UID 的可读错误。
fn output_device_for_uid(uid: &str) -> Result<AudioObjectID> {
    let ids = all_device_ids()
        .map_err(|st| anyhow!("枚举 Core Audio 设备失败（OSStatus {}）", os_status_text(st)))?;
    for id in ids {
        if let Ok(candidate) = device_uid(id) {
            if candidate == uid {
                if !device_is_alive(id) {
                    bail!("音频输出设备（UID: {uid}）当前不可用。");
                }
                if output_channel_count(id).unwrap_or(0) == 0 {
                    bail!("音频输出设备（UID: {uid}）没有可用的输出通道，无法作为采集目标。");
                }
                return Ok(id);
            }
        }
    }
    bail!("找不到音频输出设备（UID: {uid}）；它可能已被断开，请重新选择输出设备。")
}

// ───────────────────────────── 格式 / 声道掩码 ─────────────────────────────

fn channel_mask_for(channels: u16) -> Option<u32> {
    match channels {
        1 => Some(0x4),  // 前置中置
        2 => Some(0x3),  // 前置左 / 右
        3 => Some(0x7),  // 前置左 / 右 / 中
        4 => Some(0x33), // 前置左 / 右 + 后置左 / 右
        5 => Some(0x37),
        6 => Some(0x3f), // 5.1
        7 => Some(0x70f),
        8 => Some(0x63f), // 7.1
        _ => None,
    }
}

/// 解析 `kAudioTapPropertyFormat` 返回的 ASBD，只接受本机字节序 f32 LinearPCM。
fn parse_tap_format(asbd: &AudioStreamBasicDescription) -> Result<AudioFormat> {
    if asbd.mFormatID != kAudioFormatLinearPCM {
        bail!(
            "系统音频 Tap 输出格式不是 LinearPCM（mFormatID=0x{:08x}），当前实现仅支持 32 位浮点 PCM。",
            asbd.mFormatID
        );
    }
    let flags = asbd.mFormatFlags;
    let is_float = flags & kAudioFormatFlagIsFloat != 0;
    let big_endian = flags & kAudioFormatFlagIsBigEndian != 0;
    let bits = asbd.mBitsPerChannel;
    if !is_float || big_endian || bits != SAMPLE_BITS {
        bail!(
            "系统音频 Tap 输出格式不受支持（bits={bits}，flags=0x{flags:08x}），需要本机字节序 32 位浮点 PCM。"
        );
    }
    let channels_u32 = asbd.mChannelsPerFrame;
    if channels_u32 == 0 || channels_u32 > 8 {
        bail!("系统音频 Tap 输出声道数不受支持：{channels_u32}（仅支持 1–8 声道）。");
    }
    let channels = channels_u32 as u16;
    let Some(channel_mask) = channel_mask_for(channels) else {
        bail!("系统音频 Tap 输出声道布局不受支持：{channels} 声道。");
    };
    let rate = asbd.mSampleRate;
    if !rate.is_finite() || !(6000.0..=192_000.0).contains(&rate) {
        bail!("系统音频 Tap 输出采样率不受支持：{rate} Hz。");
    }
    let sample_rate = rate.round() as u32;
    let format = AudioFormat { sample_rate, channels, channel_mask };
    if let Err(err) = format.validate() {
        bail!(
            "系统音频 Tap 输出格式未通过协议校验（{} Hz / {} 声道 / mask 0x{:x}）：{err:#}",
            format.sample_rate,
            format.channels,
            format.channel_mask
        );
    }
    Ok(format)
}

// ───────────────────────────── Aggregate Device 描述 ─────────────────────────────

fn cf_string_from_cstr(value: &'static CStr) -> CFRetained<CFString> {
    CFString::from_str(&value.to_string_lossy())
}

/// 构造私有 Aggregate Device 的字典描述：
/// - 主设备 / 时钟设备 = 目标输出设备（时钟跟随输出设备）；
/// - 子设备列表 = [目标输出设备]；
/// - tap 列表 = [该 tap：开启 drift compensation，质量取最大值]；
/// - private / 非 stacked / tap 自动随设备启动。
fn build_aggregate_description(output_uid: &str, tap_uuid: &str) -> CFRetained<CFDictionary<CFString, CFType>> {
    // 子设备项 [{ uid: output_uid }]
    let k_sub_device_uid = cf_string_from_cstr(kAudioSubDeviceUIDKey);
    let output_uid_cf = CFString::from_str(output_uid);
    let sub_keys: [&CFString; 1] = [k_sub_device_uid.as_ref()];
    let sub_values: [&CFType; 1] = [output_uid_cf.as_ref()];
    let sub_device: CFRetained<CFDictionary<CFString, CFType>> =
        CFDictionary::from_slices(&sub_keys, &sub_values);
    let sub_device_list: CFRetained<CFArray<CFDictionary<CFString, CFType>>> =
        CFArray::from_retained_objects(&[sub_device]);

    // tap 项 [{ uid: tap_uuid, drift: true, "drift quality": high }]
    let k_sub_tap_uid = cf_string_from_cstr(kAudioSubTapUIDKey);
    let k_sub_tap_drift = cf_string_from_cstr(kAudioSubTapDriftCompensationKey);
    let k_sub_tap_quality = cf_string_from_cstr(kAudioSubTapDriftCompensationQualityKey);
    let tap_uuid_cf = CFString::from_str(tap_uuid);
    let drift_enabled = CFBoolean::new(true);
    let drift_quality = CFNumber::new_i32(kAudioAggregateDriftCompensationHighQuality as i32);
    let tap_keys: [&CFString; 3] = [
        k_sub_tap_uid.as_ref(),
        k_sub_tap_drift.as_ref(),
        k_sub_tap_quality.as_ref(),
    ];
    let tap_values: [&CFType; 3] = [
        tap_uuid_cf.as_ref(),
        drift_enabled.as_ref(),
        drift_quality.as_ref(),
    ];
    let tap_entry: CFRetained<CFDictionary<CFString, CFType>> =
        CFDictionary::from_slices(&tap_keys, &tap_values);
    let tap_list: CFRetained<CFArray<CFDictionary<CFString, CFType>>> =
        CFArray::from_retained_objects(&[tap_entry]);

    // 顶层描述
    let k_uid = cf_string_from_cstr(kAudioAggregateDeviceUIDKey);
    let k_name = cf_string_from_cstr(kAudioAggregateDeviceNameKey);
    let k_main = cf_string_from_cstr(kAudioAggregateDeviceMainSubDeviceKey);
    let k_clock = cf_string_from_cstr(kAudioAggregateDeviceClockDeviceKey);
    let k_private = cf_string_from_cstr(kAudioAggregateDeviceIsPrivateKey);
    let k_stacked = cf_string_from_cstr(kAudioAggregateDeviceIsStackedKey);
    let k_tap_auto_start = cf_string_from_cstr(kAudioAggregateDeviceTapAutoStartKey);
    let k_sub_device_list = cf_string_from_cstr(kAudioAggregateDeviceSubDeviceListKey);
    let k_tap_list = cf_string_from_cstr(kAudioAggregateDeviceTapListKey);

    let aggregate_uid = CFString::from_str(&format!("com.veyrasub.tap.aggregate.{tap_uuid}"));
    let aggregate_name = CFString::from_str("VeyraSub System Tap");
    let is_private = CFBoolean::new(true);
    let is_stacked = CFBoolean::new(false);
    let tap_auto_start = CFBoolean::new(true);

    let keys: [&CFString; 9] = [
        k_uid.as_ref(),
        k_name.as_ref(),
        k_main.as_ref(),
        k_clock.as_ref(),
        k_private.as_ref(),
        k_stacked.as_ref(),
        k_tap_auto_start.as_ref(),
        k_sub_device_list.as_ref(),
        k_tap_list.as_ref(),
    ];
    let values: [&CFType; 9] = [
        aggregate_uid.as_ref(),
        aggregate_name.as_ref(),
        output_uid_cf.as_ref(),
        output_uid_cf.as_ref(),
        is_private.as_ref(),
        is_stacked.as_ref(),
        tap_auto_start.as_ref(),
        sub_device_list.as_ref(),
        tap_list.as_ref(),
    ];
    CFDictionary::from_slices(&keys, &values)
}

// ───────────────────────────── IOProc 回调上下文 ─────────────────────────────

fn next_epoch(epoch: u64) -> u64 {
    let next = epoch.wrapping_add(1);
    if next == 0 { 1 } else { next }
}

struct CallbackCtx {
    format: AudioFormat,
    /// tap 在聚合设备输入 ABL 中贡献的缓冲区个数：交错 1 个，非交错 = 声道数。
    tap_buffer_count: usize,
    /// 单包最大样本数（按声道数向下取整，保证整帧切分）。
    chunk_samples: usize,
    audio_tx: SyncSender<AudioPacket>,
    epoch: AtomicU64,
    last_end_us: AtomicI64,
    last_qpc_us: AtomicI64,
    fault: AtomicBool,
}

impl CallbackCtx {
    fn new(format: AudioFormat, audio_tx: &SyncSender<AudioPacket>, non_interleaved: bool) -> Self {
        let channels = usize::from(format.channels).max(1);
        let chunk_frames = (MAX_PACKET_SAMPLES / channels).max(1);
        let tap_buffer_count = if non_interleaved { channels } else { 1 };
        Self {
            format,
            tap_buffer_count,
            chunk_samples: chunk_frames * channels,
            audio_tx: audio_tx.clone(),
            epoch: AtomicU64::new(1),
            last_end_us: AtomicI64::new(0),
            last_qpc_us: AtomicI64::new(0),
            fault: AtomicBool::new(false),
        }
    }

    /// 实时线程回调主体：解析 ABL → 交错 f32 → 时间戳/epoch → 切块入队。
    fn handle(&self, host_time: u64, abl: &AudioBufferList) {
        let channels = usize::from(self.format.channels);
        let rate = i64::from(self.format.sample_rate);
        if channels == 0 || rate <= 0 {
            self.mark_fault();
            return;
        }
        let nb_raw = abl.mNumberBuffers as usize;
        if nb_raw == 0 {
            return;
        }
        if nb_raw > 256 || nb_raw < self.tap_buffer_count {
            self.mark_fault();
            return;
        }
        // SAFETY: Core Audio 提供的 inInputData 至少包含 mNumberBuffers 个 AudioBuffer；
        // nb_raw 已限制在合理范围内。
        let buffers: &[AudioBuffer] = unsafe { slice::from_raw_parts(abl.mBuffers.as_ptr(), nb_raw) };

        // 聚合设备把主输出设备的输入流排在前面，tap 的流排在最后（双工接口带麦克风时
        // 前面的缓冲区是硬件输入，不能当作系统音频），所以只取末尾属于 tap 的缓冲区。
        let tap_buffers = &buffers[nb_raw - self.tap_buffer_count..];
        let mut channel_counts = [0usize; 8];
        if tap_buffers.len() > channel_counts.len() {
            self.mark_fault();
            return;
        }

        let mut total_channels = 0usize;
        let mut frames = usize::MAX;
        for (idx, buf) in tap_buffers.iter().enumerate() {
            let mut ch = buf.mNumberChannels as usize;
            if ch == 0 && self.tap_buffer_count == 1 {
                ch = channels;
            }
            if ch == 0 || ch > channels {
                self.mark_fault();
                return;
            }
            let bytes = buf.mDataByteSize as usize;
            if bytes % 4 != 0 {
                self.mark_fault();
                return;
            }
            if buf.mData.is_null() {
                // 本周期没有数据：跳过，不视为故障。
                return;
            }
            let buf_frames = (bytes / 4) / ch;
            frames = frames.min(buf_frames);
            channel_counts[idx] = ch;
            total_channels += ch;
        }
        if total_channels != channels {
            self.mark_fault();
            return;
        }
        if frames == usize::MAX || frames == 0 {
            return;
        }
        if frames > 1_000_000 {
            self.mark_fault();
            return;
        }

        // 整理成交错 f32。
        let mut interleaved = vec![0f32; frames * channels];
        let mut dst_offset = 0usize;
        for (idx, buf) in tap_buffers.iter().enumerate() {
            let ch = channel_counts[idx];
            // SAFETY: 已确认 mData 非空，缓冲区至少包含 frames × ch 个 f32；
            // Core Audio 的 32 位浮点缓冲区按 4 字节对齐。
            let src = unsafe { slice::from_raw_parts(buf.mData.cast::<f32>(), frames * ch) };
            for (frame_idx, src_frame) in src.chunks_exact(ch).enumerate() {
                let start = frame_idx * channels + dst_offset;
                interleaved[start..start + ch].copy_from_slice(src_frame);
            }
            dst_offset += ch;
        }
        // 非有限值（NaN/Inf）会让 worker 的协议解析报错，这里归零。
        for sample in &mut interleaved {
            if !sample.is_finite() {
                *sample = 0.0;
            }
        }

        self.emit(host_time, &interleaved, frames, channels, rate);
    }

    fn mark_fault(&self) {
        self.fault.store(true, Ordering::Relaxed);
    }

    fn emit(&self, host_time: u64, samples: &[f32], frames: usize, channels: usize, rate: i64) {
        let duration_us = (frames as i64).saturating_mul(1_000_000) / rate;
        let now_us = qpc_now_us();
        let host_us = if host_time != 0 { Some(host_ticks_to_us(host_time)) } else { None };
        let ts_valid = matches!(host_us, Some(v) if v > 0);

        let prev_end = self.last_end_us.load(Ordering::Relaxed);
        let prev_qpc = self.last_qpc_us.load(Ordering::Relaxed);

        // 采集时刻：优先宿主时间；没有则接上一包末尾；再没有就用 now - duration。
        let mut base_us = match host_us {
            Some(v) if v > 0 => v,
            _ => {
                if prev_end > 0 { prev_end } else { now_us - duration_us }
            }
        };
        if base_us <= 0 {
            base_us = now_us - duration_us;
        }

        let clock_jump = base_us.abs_diff(now_us) > DISCONTINUITY_US as u64;
        let discontinuity = prev_end != 0 && base_us.abs_diff(prev_end) > DISCONTINUITY_US as u64;
        let regression = ts_valid && prev_qpc != 0 && base_us < prev_qpc;

        let mut epoch = self.epoch.load(Ordering::Relaxed).max(1);
        if discontinuity || clock_jump || regression {
            epoch = next_epoch(epoch);
        }
        self.epoch.store(epoch, Ordering::Relaxed);

        let total_samples = samples.len();
        let mut pos = 0usize;
        let mut chunk_base_us = base_us;
        let mut group_start_us = base_us;
        while pos < total_samples {
            let end = (pos + self.chunk_samples).min(total_samples);
            let chunk_frames = (end - pos) / channels;
            if chunk_frames == 0 {
                break;
            }
            let chunk_dur_us = (chunk_frames as i64).saturating_mul(1_000_000) / rate;
            let packet = AudioPacket {
                epoch,
                playout_us: chunk_base_us,
                format: self.format,
                samples: samples[pos..end].to_vec(),
            };
            match self.audio_tx.try_send(packet) {
                Ok(()) => {
                    self.last_end_us
                        .store(chunk_base_us.saturating_add(chunk_dur_us), Ordering::Relaxed);
                    if ts_valid {
                        // 记录本组（自上次成功投递或丢弃以来）首包的采集时刻，
                        // 下一次回调的宿主时间不应早于它。
                        self.last_qpc_us.store(group_start_us, Ordering::Relaxed);
                    }
                }
                Err(TrySendError::Full(_)) => {
                    // 有界队列已满：worker 暂时处理不过来，丢弃该块；后续块使用新 epoch。
                    epoch = next_epoch(epoch);
                    self.epoch.store(epoch, Ordering::Relaxed);
                    self.last_end_us.store(0, Ordering::Relaxed);
                    self.last_qpc_us.store(0, Ordering::Relaxed);
                    group_start_us = chunk_base_us.saturating_add(chunk_dur_us);
                }
                Err(TrySendError::Disconnected(_)) => {
                    // 接收端已消失（管理线程退出），不再上报；递增 epoch 避免与旧流混淆。
                    epoch = next_epoch(epoch);
                    self.epoch.store(epoch, Ordering::Relaxed);
                    self.last_end_us.store(0, Ordering::Relaxed);
                    self.last_qpc_us.store(0, Ordering::Relaxed);
                    return;
                }
            }
            pos = end;
            chunk_base_us = chunk_base_us.saturating_add(chunk_dur_us);
        }
    }
}

/// Core Audio 调用的 C IOProc：只做音频搬运与入队，绝不把 panic 展开回 Core Audio。
unsafe extern "C-unwind" fn tap_io_proc(
    _in_device: AudioObjectID,
    in_now: NonNull<AudioTimeStamp>,
    in_input_data: NonNull<AudioBufferList>,
    _in_input_time: NonNull<AudioTimeStamp>,
    _out_output_data: NonNull<AudioBufferList>,
    _in_output_time: NonNull<AudioTimeStamp>,
    in_client_data: *mut c_void,
) -> i32 {
    if in_client_data.is_null() {
        return 0;
    }
    // SAFETY: in_client_data 是我们传入的 Box<CallbackCtx> 裸指针，在 IOProc 销毁前一直有效。
    let ctx: &CallbackCtx = unsafe { &*in_client_data.cast::<CallbackCtx>() };
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // SAFETY: Core Audio 保证回调的 inNow / inInputData 指向有效结构体。
        let now = unsafe { in_now.as_ref() };
        let input = unsafe { in_input_data.as_ref() };
        ctx.handle(now.mHostTime, input);
    }));
    if result.is_err() {
        ctx.mark_fault();
    }
    0
}

// ───────────────────────────── 采集会话 ─────────────────────────────

struct CaptureSession {
    aggregate_id: AudioObjectID,
    tap_id: AudioObjectID,
    /// 绑定的物理输出设备对象（用于检查显式设备是否仍然存活）。
    source_device_id: AudioObjectID,
    output_uid: String,
    io_proc: AudioDeviceIOProcID,
    has_ioproc: bool,
    started: bool,
    /// Box<CallbackCtx> 的裸指针，Drop 时在销毁 IOProc 之后回收。
    ctx: *mut CallbackCtx,
    format: AudioFormat,
}

impl CaptureSession {
    fn faulted(&self) -> bool {
        if self.ctx.is_null() {
            return false;
        }
        // SAFETY: ctx 在本会话存活期间有效（Drop 时才释放），CallbackCtx 可跨线程读取原子字段。
        unsafe { (*self.ctx).fault.load(Ordering::Relaxed) }
    }
}

impl Drop for CaptureSession {
    fn drop(&mut self) {
        // SAFETY: 先停设备，再销毁 IOProc、聚合设备、tap，最后回收回调上下文。
        // 不会在 tap/aggregate 仍在运行时提前释放，也不让任何 OSStatus 在这里 panic。
        unsafe {
            if self.started {
                let _ = AudioDeviceStop(self.aggregate_id, self.io_proc);
            }
            if self.has_ioproc {
                let _ = AudioDeviceDestroyIOProcID(self.aggregate_id, self.io_proc);
            }
            let _ = AudioHardwareDestroyAggregateDevice(self.aggregate_id);
            let _ = AudioHardwareDestroyProcessTap(self.tap_id);
        }
        if !self.ctx.is_null() {
            let ctx = self.ctx;
            self.ctx = ptr::null_mut();
            // SAFETY: ctx 来自 Box::into_raw；此时 IOProc 已销毁，不会再被回调访问。
            unsafe {
                drop(Box::from_raw(ctx));
            }
        }
    }
}

/// 打开一轮采集：创建 tap → 私有 aggregate → 读取格式 → 注册 IOProc → 启动。
/// 任何一步失败都会通过 `CaptureSession::drop` 清理已创建的对象。
fn open_session(target_uid: &str, audio_tx: &SyncSender<AudioPacket>) -> Result<CaptureSession> {
    let source_device = output_device_for_uid(target_uid)?;

    // 1) 创建全局立体声 tap（不排除任何进程），绑定到目标输出设备。
    let excluded: Retained<NSArray<NSNumber>> = NSArray::from_slice(&[]);
    // SAFETY: CATapDescription 是有效的 Objective-C 类；空数组是合法的排除列表。
    let description: Retained<CATapDescription> = unsafe {
        CATapDescription::initStereoGlobalTapButExcludeProcesses(CATapDescription::alloc(), &excluded)
    };
    let uuid = NSUUID::UUID();
    // SAFETY: 以下 setter 均为 CATapDescription 的合法属性写入；只做私有 tap / 不静音，
    // 不改系统音量与输出路由。
    unsafe {
        description.setUUID(&uuid);
        description.setPrivate(true);
        description.setMuteBehavior(CATapMuteBehavior::Unmuted);
        description.setDeviceUID(Some(&NSString::from_str(target_uid)));
    }
    let mut tap_id: AudioObjectID = 0;
    // SAFETY: 传入有效的描述对象与可写的对象 ID 槽位。
    let status = unsafe { AudioHardwareCreateProcessTap(Some(&description), &mut tap_id) };
    if status != 0 {
        bail!(
            "创建系统音频 Process Tap 失败（OSStatus {}）。请确认系统为 macOS 14.4 及以上，并在「系统设置 → 隐私与安全性 → 音频录制」中允许 VeyraSub 采集音频（应用 Info.plist 需声明 NSAudioCaptureUsageDescription）。",
            os_status_text(status)
        );
    }
    if tap_id == 0 {
        bail!("创建系统音频 Process Tap 失败：Core Audio 返回了空对象。");
    }
    // SAFETY: 刚创建的 tap 对象的 UUID 属性有效。
    let tap_uuid = unsafe { description.UUID().UUIDString() }.to_string();

    // 2) 创建私有聚合设备（主设备 = 目标输出设备，tap 列表含该 tap）。
    let aggregate_description = build_aggregate_description(target_uid, &tap_uuid);
    let mut aggregate_id: AudioObjectID = 0;
    // SAFETY: 描述字典包含 Core Audio 规定的键值；输出槽位可写。
    let status = unsafe {
        AudioHardwareCreateAggregateDevice(aggregate_description.as_opaque(), NonNull::from(&mut aggregate_id))
    };
    if status != 0 || aggregate_id == 0 {
        // SAFETY: tap 尚未被使用，直接销毁。
        unsafe {
            let _ = AudioHardwareDestroyProcessTap(tap_id);
        }
        if status != 0 {
            bail!(
                "创建私有聚合音频设备失败（OSStatus {}）；无法把进程 Tap 接入输出设备（UID: {target_uid}）。",
                os_status_text(status)
            );
        }
        bail!("创建私有聚合音频设备失败：Core Audio 返回了空设备。");
    }

    // 从这里开始由 session 接管 tap/aggregate 的生命周期，出错时自动清理。
    let mut session = CaptureSession {
        aggregate_id,
        tap_id,
        source_device_id: source_device,
        output_uid: target_uid.to_string(),
        io_proc: None,
        has_ioproc: false,
        started: false,
        ctx: ptr::null_mut(),
        format: AudioFormat { sample_rate: 0, channels: 0, channel_mask: 0 },
    };

    // 3) 读取 tap 输出格式（ASBD）。
    let asbd: AudioStreamBasicDescription = match get_pod::<AudioStreamBasicDescription>(tap_id, global_addr(kAudioTapPropertyFormat)) {
        Ok(v) => v,
        Err(st) => bail!("读取系统音频 Tap 的输出格式失败（OSStatus {}）。", os_status_text(st)),
    };
    let non_interleaved = asbd.mFormatFlags & kAudioFormatFlagIsNonInterleaved != 0;
    session.format = parse_tap_format(&asbd)?;

    // 4) 注册 C IOProc（client_data 为 Box<CallbackCtx> 裸指针）。
    let ctx = Box::new(CallbackCtx::new(session.format, audio_tx, non_interleaved));
    session.ctx = Box::into_raw(ctx);
    let mut io_proc_id: AudioDeviceIOProcID = None;
    // SAFETY: aggregate_id 有效；tap_io_proc 的签名与 AudioDeviceIOProc 一致；
    // ctx 在 Drop 销毁 IOProc 之后才会回收。
    let status = unsafe {
        AudioDeviceCreateIOProcID(
            aggregate_id,
            Some(tap_io_proc),
            session.ctx.cast::<c_void>(),
            NonNull::from(&mut io_proc_id),
        )
    };
    if status != 0 {
        bail!("在聚合音频设备上注册 IOProc 失败（OSStatus {}）。", os_status_text(status));
    }
    if io_proc_id.is_none() {
        bail!("在聚合音频设备上注册 IOProc 失败：Core Audio 返回了空回调。");
    }
    session.io_proc = io_proc_id;
    session.has_ioproc = true;

    // 5) 启动采集。
    // SAFETY: 设备与 IOProc 均有效且已注册。
    let status = unsafe { AudioDeviceStart(aggregate_id, io_proc_id) };
    if status != 0 {
        bail!("启动聚合音频设备采集失败（OSStatus {}）。", os_status_text(status));
    }
    session.started = true;
    Ok(session)
}

// ───────────────────────────── 采集循环 / 监控 ─────────────────────────────

enum SessionEnd {
    Stopped,
    /// 会话失效的原因；外层会发送 CaptureError 并重建。
    Invalid(String),
}

/// 可被 stop 打断的 sleep；返回 true 表示已收到停止信号。
fn sleep_interruptible(stop: &AtomicBool, total: Duration) -> bool {
    let step = Duration::from_millis(25);
    let mut remaining = total;
    while !remaining.is_zero() {
        if stop.load(Ordering::Acquire) {
            return true;
        }
        let chunk = remaining.min(step);
        thread::sleep(chunk);
        remaining = remaining.saturating_sub(chunk);
    }
    stop.load(Ordering::Acquire)
}

/// 监控已启动的采集会话，直到 stop、会话失效或需要重建（默认输出设备切换 / 设备断开）。
fn monitor_session(session: &CaptureSession, stop: &AtomicBool, follow_default: bool) -> SessionEnd {
    let mut ticks_until_device_check = 0u32;
    loop {
        if stop.load(Ordering::Acquire) {
            return SessionEnd::Stopped;
        }
        thread::sleep(MONITOR_TICK);
        if stop.load(Ordering::Acquire) {
            return SessionEnd::Stopped;
        }
        if session.faulted() {
            return SessionEnd::Invalid(
                "Core Audio 回调返回了无法解析的音频缓冲区（Tap 声道布局与预期不一致），正在重新建立采集".to_string(),
            );
        }
        if !device_is_alive(session.aggregate_id) {
            return SessionEnd::Invalid(format!(
                "采集所用的聚合音频设备已失效（输出设备 UID: {} 可能已断开或被切换），正在重新建立采集",
                session.output_uid
            ));
        }
        if ticks_until_device_check == 0 {
            ticks_until_device_check = DEVICE_CHECK_TICKS;
            if follow_default {
                // 跟随默认输出设备：默认设备 UID 变化时重建 tap/aggregate。
                if let Ok(current_uid) = default_output_uid() {
                    if current_uid != session.output_uid {
                        return SessionEnd::Invalid(format!(
                            "默认输出设备已切换（{} → {}），正在重建系统音频采集",
                            session.output_uid, current_uid
                        ));
                    }
                }
            } else if !device_is_alive(session.source_device_id) {
                return SessionEnd::Invalid(format!(
                    "所选音频输出设备已断开（UID: {}），等待设备重新出现",
                    session.output_uid
                ));
            }
        }
        ticks_until_device_check = ticks_until_device_check.saturating_sub(1);
    }
}

fn capture_thread(
    device_id: Option<String>,
    device_label: String,
    stop: Arc<AtomicBool>,
    audio_tx: SyncSender<AudioPacket>,
    events: Sender<crate::AppEvent>,
) {
    let follow_default = device_id.is_none();
    let mut reported_error = false;

    loop {
        if stop.load(Ordering::Acquire) {
            break;
        }

        // 确定目标输出设备 UID：指定设备直接用 UID；未指定则读取当前默认输出设备。
        let target_uid = match &device_id {
            Some(uid) => Ok(uid.clone()),
            None => default_output_uid(),
        };
        let target_uid = match target_uid {
            Ok(uid) => uid,
            Err(text) => {
                if !reported_error && !stop.load(Ordering::Acquire) {
                    let _ = events.send(crate::AppEvent::CaptureError(format!(
                        "无法确定系统音频输出设备：{text}"
                    )));
                    reported_error = true;
                }
                if sleep_interruptible(&stop, RETRY_INTERVAL) {
                    break;
                }
                continue;
            }
        };

        match open_session(&target_uid, &audio_tx) {
            Ok(session) => {
                reported_error = false;
                let _ = events.send(crate::AppEvent::CaptureStarted {
                    format: session.format,
                    bits: SAMPLE_BITS as u16,
                    float: true,
                    device_label: device_label.clone(),
                });

                match monitor_session(&session, &stop, follow_default) {
                    SessionEnd::Stopped => {
                        // 退出 match/loop 时 session 被 drop：停设备 → 销毁 IOProc → 销毁聚合设备 → 销毁 tap。
                        break;
                    }
                    SessionEnd::Invalid(reason) => {
                        drop(session);
                        if stop.load(Ordering::Acquire) {
                            break;
                        }
                        if !reported_error {
                            let _ = events.send(crate::AppEvent::CaptureError(reason));
                            reported_error = true;
                        }
                        if sleep_interruptible(&stop, RETRY_INTERVAL) {
                            break;
                        }
                    }
                }
            }
            Err(err) => {
                if !reported_error && !stop.load(Ordering::Acquire) {
                    let _ = events.send(crate::AppEvent::CaptureError(format!("{err:#}")));
                    reported_error = true;
                }
                if sleep_interruptible(&stop, RETRY_INTERVAL) {
                    break;
                }
            }
        }
    }
}

// ───────────────────────────── 对外入口 ─────────────────────────────

/// 启动后台系统音频采集线程（线程名 `coreaudio-tap`）。
///
/// - `device_id = Some(uid)`：采集送到该输出设备（设备 UID）的全部系统音频；
/// - `device_id = None`：跟随当前默认输出设备，默认设备切换或设备断开时自动重建 tap；
/// - 打开失败 / 会话失效会通过 `events` 发送 `AppEvent::CaptureError`，约 700ms 后重试；
/// - `stop` 置位后约 100ms 内退出并完成清理。
pub fn spawn_capture(
    device_id: Option<String>,
    device_label: String,
    stop: Arc<AtomicBool>,
    audio_tx: SyncSender<AudioPacket>,
    events: Sender<crate::AppEvent>,
) -> JoinHandle<()> {
    let panic_events = events.clone();
    thread::Builder::new()
        .name("coreaudio-tap".into())
        .spawn(move || {
            let worker_events = events.clone();
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                capture_thread(device_id, device_label, stop, audio_tx, worker_events);
            }));
            if outcome.is_err() {
                let _ = panic_events.send(crate::AppEvent::CaptureError(
                    "Core Audio 采集线程发生内部错误，已停止采集；请重试。".to_string(),
                ));
            }
        })
        .expect("spawn coreaudio-tap thread")
}

/// 兼容占位：探测默认输出设备是否可用并给出近似“混音格式”。
///
/// 真正的采集格式由 process tap 的 `kAudioTapPropertyFormat` 决定，会在 `CaptureStarted`
/// 事件中上报；这里不创建 tap（不触发权限提示、无副作用），只返回默认输出设备的
/// 标称采样率 + 立体声布局，供启动器做无副作用的可用性探测。
#[allow(dead_code)]
pub fn probe_default_device() -> Result<AudioFormat> {
    let id = default_output_device()
        .map_err(|st| anyhow!("读取默认输出设备失败（OSStatus {}）", os_status_text(st)))?;
    let rate: f64 = get_pod::<f64>(id, global_addr(kAudioDevicePropertyNominalSampleRate))
        .map_err(|st| anyhow!("读取默认输出设备采样率失败（OSStatus {}）", os_status_text(st)))?;
    if !rate.is_finite() || !(6000.0..=192_000.0).contains(&rate) {
        bail!("默认输出设备标称采样率不受支持：{rate} Hz。");
    }
    let format = AudioFormat { sample_rate: rate.round() as u32, channels: 2, channel_mask: 0x3 };
    format.validate().map_err(|e| anyhow!("默认输出格式无效：{e:#}"))?;
    Ok(format)
}
