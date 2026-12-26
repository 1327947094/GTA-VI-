//! Persistent overlay configuration. Values are deliberately kept small and
//! human editable; the settings page updates the same file.
//!
//! Schema v2 stores one independent region per scene (`talk`, `music`, `npc`,
//! `police`). There are no global font-size / position fields any more.
//! Legacy files still load: unknown keys are ignored and the missing `regions`
//! object or missing `police` entry falls back to its defaults.

use crate::error::{Context, Result};
use serde::{Deserialize, Deserializer, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptionMode {
    /// Translated line on top, original line below. Falls back to the original
    /// when the local resource has no Chinese translation for the cue.
    Bilingual,
    /// Show the Chinese line only when a real translation exists.
    ZhOnly,
    /// Prefer Chinese; fall back to the original when no translation exists.
    ZhPriority,
    /// Show the original line only.
    SourceOnly,
}

/// The four independent subtitle regions. The order is also the index used by
/// the render loop (`0 = talk/radio+podcast`, `1 = music`, `2 = npc`,
/// `3 = police`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RegionKey {
    Talk,
    Music,
    Npc,
    Police,
}

impl RegionKey {
    pub const ALL: [RegionKey; 4] = [
        RegionKey::Talk,
        RegionKey::Music,
        RegionKey::Npc,
        RegionKey::Police,
    ];

    pub fn index(self) -> usize {
        match self {
            RegionKey::Talk => 0,
            RegionKey::Music => 1,
            RegionKey::Npc => 2,
            RegionKey::Police => 3,
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            RegionKey::Talk => "talk",
            RegionKey::Music => "music",
            RegionKey::Npc => "npc",
            RegionKey::Police => "police",
        }
    }

    /// Category name used by `Config.enabled_kinds` and the settings UI.
    pub fn kind_key(self) -> &'static str {
        match self {
            RegionKey::Talk => "radio",
            RegionKey::Music => "music",
            RegionKey::Npc => "npc",
            RegionKey::Police => "police",
        }
    }

    /// Recognition resource id in the GameSub resource manifest.
    pub fn resource_id(self) -> &'static str {
        match self {
            RegionKey::Talk => "radio",
            RegionKey::Music => "music",
            RegionKey::Npc => "npc",
            RegionKey::Police => "police_unified",
        }
    }

    pub fn from_kind_key(kind: &str) -> Option<RegionKey> {
        match kind {
            "radio" => Some(RegionKey::Talk),
            "music" => Some(RegionKey::Music),
            "npc" => Some(RegionKey::Npc),
            "police" => Some(RegionKey::Police),
            _ => None,
        }
    }

    /// Fixed top-level window title for this region.
    pub fn window_title(self) -> String {
        format!("VeyraSub Overlay · {}", self.key())
    }

    /// Caption events are routed by `source_kind`: radio/podcast/mixed and
    /// unknown kinds share the talk region, while music, npc and police each
    /// own an independent region.
    pub fn from_source_kind(kind: &str) -> Self {
        match kind {
            "npc" => RegionKey::Npc,
            "music" => RegionKey::Music,
            "police" => RegionKey::Police,
            _ => RegionKey::Talk,
        }
    }
}

pub const DEFAULT_LINGER_MS: u32 = 1_000;
pub const MAX_LINGER_MS: u32 = 60_000;
/// Number of visible lyric entries in the music region (the rolling buffer
/// keeps exactly one extra entry hidden below them).
pub const DEFAULT_LYRIC_LINES: u32 = 3;
pub const MIN_LYRIC_LINES: u32 = 1;
pub const MAX_LYRIC_LINES: u32 = 7;
pub const DEFAULT_ENABLED_KINDS: [&str; 4] = ["radio", "music", "npc", "police"];

/// Shared card/shadow style defaults (identical for all regions).
pub const DEFAULT_BACKGROUND_COLOR: &str = "#0B0E17";
pub const DEFAULT_BACKGROUND_OPACITY: f32 = 0.76;
pub const DEFAULT_SHADOW_ENABLED: bool = true;
pub const DEFAULT_SHADOW_COLOR: &str = "#000000";
pub const DEFAULT_SHADOW_OPACITY: f32 = 0.86;
pub const DEFAULT_SHADOW_BLUR: f32 = 2.0;
pub const DEFAULT_SHADOW_OFFSET_X: f32 = 1.5;
pub const DEFAULT_SHADOW_OFFSET_Y: f32 = 2.0;

pub const MIN_SHADOW_BLUR: f32 = 0.0;
pub const MAX_SHADOW_BLUR: f32 = 16.0;
pub const MIN_SHADOW_OFFSET: f32 = -8.0;
pub const MAX_SHADOW_OFFSET: f32 = 8.0;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RegionConfig {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub font_size: f32,
    pub color: String,
    /// How long the last cue stays visible after its upstream validity ends or
    /// a clear event arrives, in milliseconds (`0..=60000`, default 1000).
    pub linger_ms: u32,
    /// Card background fill, `#RRGGBB` (normalised uppercase by `sanitize`).
    pub background_color: String,
    /// Card background alpha, clamped to `0.0..=1.0`.
    pub background_opacity: f32,
    /// Whether any text shadow is drawn for this region.
    pub shadow_enabled: bool,
    /// Text shadow colour, `#RRGGBB` (normalised uppercase by `sanitize`).
    pub shadow_color: String,
    /// Text shadow alpha, clamped to `0.0..=1.0`.
    pub shadow_opacity: f32,
    /// Soft-shadow radius in logical pixels, clamped to `0.0..=16.0`.
    pub shadow_blur: f32,
    /// Horizontal shadow offset in logical pixels, clamped to `-8.0..=8.0`.
    pub shadow_offset_x: f32,
    /// Vertical shadow offset in logical pixels, clamped to `-8.0..=8.0`.
    pub shadow_offset_y: f32,
    /// Visible lyric entries for the music region (`1..=7`, default 3).
    /// The other regions ignore this value.
    pub lyric_lines: u32,
}

impl RegionConfig {
    /// Geometry/colour defaults from 0.2.1 plus the shared 0.3.0 style values.
    fn styled(x: f32, y: f32, width: f32, height: f32, font_size: f32, color: &str) -> Self {
        Self {
            x,
            y,
            width,
            height,
            font_size,
            color: color.to_string(),
            linger_ms: DEFAULT_LINGER_MS,
            background_color: DEFAULT_BACKGROUND_COLOR.to_string(),
            background_opacity: DEFAULT_BACKGROUND_OPACITY,
            shadow_enabled: DEFAULT_SHADOW_ENABLED,
            shadow_color: DEFAULT_SHADOW_COLOR.to_string(),
            shadow_opacity: DEFAULT_SHADOW_OPACITY,
            shadow_blur: DEFAULT_SHADOW_BLUR,
            shadow_offset_x: DEFAULT_SHADOW_OFFSET_X,
            shadow_offset_y: DEFAULT_SHADOW_OFFSET_Y,
            lyric_lines: DEFAULT_LYRIC_LINES,
        }
    }

    pub fn talk_default() -> Self {
        Self::styled(48.0, 500.0, 1270.0, 200.0, 32.0, "#FFFFFF")
    }

    pub fn music_default() -> Self {
        Self::styled(48.0, 24.0, 1270.0, 300.0, 36.0, "#FFE4A3")
    }

    pub fn npc_default() -> Self {
        Self::styled(48.0, 340.0, 820.0, 145.0, 30.0, "#DDF4FF")
    }

    pub fn police_default() -> Self {
        Self::styled(888.0, 340.0, 430.0, 145.0, 30.0, "#FFE4D6")
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn default_for(key: RegionKey) -> Self {
        match key {
            RegionKey::Talk => Self::talk_default(),
            RegionKey::Music => Self::music_default(),
            RegionKey::Npc => Self::npc_default(),
            RegionKey::Police => Self::police_default(),
        }
    }

    /// Sanitize against this type's own default (talk). Region collections use
    /// `sanitize_against` so a broken music/npc value falls back to that
    /// region's default colour and geometry.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn sanitize(&mut self) {
        let defaults = Self::default();
        sanitize_region(self, &defaults);
    }

    fn sanitize_against(&mut self, defaults: &Self) {
        sanitize_region(self, defaults);
    }
}

impl Default for RegionConfig {
    fn default() -> Self {
        Self::talk_default()
    }
}

fn finite_clamp(value: f32, default: f32, min: f32, max: f32) -> f32 {
    if value.is_finite() {
        value.clamp(min, max)
    } else {
        default
    }
}

fn normalize_color(value: &str, default: &str) -> String {
    let trimmed = value.trim();
    if trimmed.len() == 7 && trimmed.starts_with('#') && trimmed[1..].chars().all(|c| c.is_ascii_hexdigit()) {
        format!("#{}", trimmed[1..].to_ascii_uppercase())
    } else {
        default.to_string()
    }
}

fn sanitize_region(region: &mut RegionConfig, defaults: &RegionConfig) {
    region.x = finite_clamp(region.x, defaults.x, 0.0, 7680.0);
    region.y = finite_clamp(region.y, defaults.y, 0.0, 4320.0);
    region.width = finite_clamp(region.width, defaults.width, 200.0, 3840.0);
    region.height = finite_clamp(region.height, defaults.height, 100.0, 2160.0);
    region.font_size = finite_clamp(region.font_size, defaults.font_size, 16.0, 96.0);
    region.color = normalize_color(&region.color, &defaults.color);
    region.linger_ms = region.linger_ms.min(MAX_LINGER_MS);
    region.background_color = normalize_color(&region.background_color, &DEFAULT_BACKGROUND_COLOR);
    region.background_opacity = finite_clamp(
        region.background_opacity,
        DEFAULT_BACKGROUND_OPACITY,
        0.0,
        1.0,
    );
    region.shadow_color = normalize_color(&region.shadow_color, &DEFAULT_SHADOW_COLOR);
    region.shadow_opacity = finite_clamp(region.shadow_opacity, DEFAULT_SHADOW_OPACITY, 0.0, 1.0);
    region.shadow_blur = finite_clamp(region.shadow_blur, DEFAULT_SHADOW_BLUR, MIN_SHADOW_BLUR, MAX_SHADOW_BLUR);
    region.shadow_offset_x = finite_clamp(region.shadow_offset_x, DEFAULT_SHADOW_OFFSET_X, MIN_SHADOW_OFFSET, MAX_SHADOW_OFFSET);
    region.shadow_offset_y = finite_clamp(region.shadow_offset_y, DEFAULT_SHADOW_OFFSET_Y, MIN_SHADOW_OFFSET, MAX_SHADOW_OFFSET);
    region.lyric_lines = if region.lyric_lines == 0 {
        defaults.lyric_lines
    } else {
        region.lyric_lines.clamp(MIN_LYRIC_LINES, MAX_LYRIC_LINES)
    };
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct RegionsConfig {
    pub talk: RegionConfig,
    pub music: RegionConfig,
    pub npc: RegionConfig,
    pub police: RegionConfig,
}

impl Default for RegionsConfig {
    fn default() -> Self {
        Self {
            talk: RegionConfig::talk_default(),
            music: RegionConfig::music_default(),
            npc: RegionConfig::npc_default(),
            police: RegionConfig::police_default(),
        }
    }
}

impl RegionsConfig {
    pub fn get(&self, key: RegionKey) -> &RegionConfig {
        match key {
            RegionKey::Talk => &self.talk,
            RegionKey::Music => &self.music,
            RegionKey::Npc => &self.npc,
            RegionKey::Police => &self.police,
        }
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn get_mut(&mut self, key: RegionKey) -> &mut RegionConfig {
        match key {
            RegionKey::Talk => &mut self.talk,
            RegionKey::Music => &mut self.music,
            RegionKey::Npc => &mut self.npc,
            RegionKey::Police => &mut self.police,
        }
    }

    pub fn sanitize(&mut self) {
        let talk_default = RegionConfig::talk_default();
        let music_default = RegionConfig::music_default();
        let npc_default = RegionConfig::npc_default();
        let police_default = RegionConfig::police_default();
        self.talk.sanitize_against(&talk_default);
        self.music.sanitize_against(&music_default);
        self.npc.sanitize_against(&npc_default);
        self.police.sanitize_against(&police_default);
    }
}

/// A partial region object. Every field is optional so a missing field takes
/// the default of *that* region (music keeps music defaults even when only
/// `x` was sent). Wrong JSON types still fail deserialization (HTTP 400).
#[derive(Deserialize)]
struct RawRegion {
    #[serde(default)]
    x: Option<f32>,
    #[serde(default)]
    y: Option<f32>,
    #[serde(default)]
    width: Option<f32>,
    #[serde(default)]
    height: Option<f32>,
    #[serde(default)]
    font_size: Option<f32>,
    #[serde(default)]
    color: Option<String>,
    #[serde(default)]
    linger_ms: Option<u32>,
    #[serde(default)]
    background_color: Option<String>,
    #[serde(default)]
    background_opacity: Option<f32>,
    #[serde(default)]
    shadow_enabled: Option<bool>,
    #[serde(default)]
    shadow_color: Option<String>,
    #[serde(default)]
    shadow_opacity: Option<f32>,
    #[serde(default)]
    shadow_blur: Option<f32>,
    #[serde(default)]
    shadow_offset_x: Option<f32>,
    #[serde(default)]
    shadow_offset_y: Option<f32>,
    #[serde(default)]
    lyric_lines: Option<u32>,
}

impl RawRegion {
    fn with_defaults(self, defaults: RegionConfig) -> RegionConfig {
        RegionConfig {
            x: self.x.unwrap_or(defaults.x),
            y: self.y.unwrap_or(defaults.y),
            width: self.width.unwrap_or(defaults.width),
            height: self.height.unwrap_or(defaults.height),
            font_size: self.font_size.unwrap_or(defaults.font_size),
            color: self.color.unwrap_or(defaults.color),
            linger_ms: self.linger_ms.unwrap_or(defaults.linger_ms),
            background_color: self.background_color.unwrap_or(defaults.background_color),
            background_opacity: self.background_opacity.unwrap_or(defaults.background_opacity),
            shadow_enabled: self.shadow_enabled.unwrap_or(defaults.shadow_enabled),
            shadow_color: self.shadow_color.unwrap_or(defaults.shadow_color),
            shadow_opacity: self.shadow_opacity.unwrap_or(defaults.shadow_opacity),
            shadow_blur: self.shadow_blur.unwrap_or(defaults.shadow_blur),
            shadow_offset_x: self.shadow_offset_x.unwrap_or(defaults.shadow_offset_x),
            shadow_offset_y: self.shadow_offset_y.unwrap_or(defaults.shadow_offset_y),
            lyric_lines: self.lyric_lines.unwrap_or(defaults.lyric_lines),
        }
    }
}

#[derive(Deserialize, Default)]
struct RawRegions {
    #[serde(default)]
    talk: Option<RawRegion>,
    #[serde(default)]
    music: Option<RawRegion>,
    #[serde(default)]
    npc: Option<RawRegion>,
    #[serde(default)]
    police: Option<RawRegion>,
}

impl<'de> Deserialize<'de> for RegionsConfig {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        // `#[derive(Deserialize)]` on a struct also accepts a JSON sequence
        // (field values by position); `regions: []` must be a 400 instead.
        let value = serde_json::Value::deserialize(deserializer)?;
        if !value.is_object() {
            return Err(serde::de::Error::custom("regions 必须是一个对象（talk / music / npc / police）"));
        }
        let raw: RawRegions = serde_json::from_value(value).map_err(serde::de::Error::custom)?;
        Ok(Self {
            talk: raw.talk.map(|r| r.with_defaults(RegionConfig::talk_default())).unwrap_or_else(RegionConfig::talk_default),
            music: raw.music.map(|r| r.with_defaults(RegionConfig::music_default())).unwrap_or_else(RegionConfig::music_default),
            npc: raw.npc.map(|r| r.with_defaults(RegionConfig::npc_default())).unwrap_or_else(RegionConfig::npc_default),
            police: raw.police.map(|r| r.with_defaults(RegionConfig::police_default())).unwrap_or_else(RegionConfig::police_default),
        })
    }
}

/// Presets are derived from the saved categories so custom selections remain valid.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecognitionPreset {
    Music,
    Game,
}

impl RecognitionPreset {
    pub fn label(self) -> &'static str {
        match self {
            Self::Music => "音乐模式",
            Self::Game => "游戏模式",
        }
    }

    pub fn kinds(self) -> &'static [&'static str] {
        match self {
            Self::Music => &["radio", "music"],
            Self::Game => &DEFAULT_ENABLED_KINDS,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Config {
    /// Overall card/text opacity from 0.20 to 1.0 (0.3.0 editor contract).
    pub opacity: f32,
    pub mode: CaptionMode,
    /// Positive delays captions (queued), negative retires them earlier.
    /// Music snapshots are not delayed by this value.
    pub delay_ms: i32,
    pub visible: bool,
    pub regions: RegionsConfig,
    /// Recognition resource root selected in the desktop app (the GameSub
    /// folder holding `.distribution/resources.json` and radio/music/npc/police).
    /// Empty means "auto-discover next to the app".
    pub resource_dir: String,
    /// Enabled recognition categories in canonical order, a subset of
    /// `radio` / `music` / `npc` / `police`. At least one remains enabled.
    pub enabled_kinds: Vec<String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            opacity: 0.94,
            mode: CaptionMode::Bilingual,
            delay_ms: 0,
            visible: true,
            regions: RegionsConfig::default(),
            resource_dir: String::new(),
            enabled_kinds: DEFAULT_ENABLED_KINDS.iter().map(|kind| (*kind).to_string()).collect(),
        }
    }
}

/// Strict wire-format validation for a config document (used by the HTTP API
/// before deserialising, and mirrored by `Config::deserialize`).
///
/// Serde's derived `Deserialize` accepts a JSON array for any struct, treating
/// it as positional fields; `[]` would therefore silently become "all
/// defaults". A config must always be a JSON object with object `regions` and
/// object region entries, numeric geometry/style/opacity/delay, boolean
/// `visible` / `shadow_enabled`, string `mode` and string colour fields. Value
/// ranges and unknown mode strings are left to `sanitize` / the `CaptionMode`
/// enum.
pub fn validate_wire(value: &serde_json::Value) -> std::result::Result<(), String> {
    let Some(obj) = value.as_object() else {
        return Err("配置必须是 JSON 对象".into());
    };
    if let Some(v) = obj.get("opacity") {
        if !v.is_number() {
            return Err("opacity 必须是数字".into());
        }
    }
    if let Some(v) = obj.get("delay_ms") {
        if !v.is_number() {
            return Err("delay_ms 必须是数字".into());
        }
    }
    if let Some(v) = obj.get("visible") {
        if !v.is_boolean() {
            return Err("visible 必须是布尔值".into());
        }
    }
    if let Some(v) = obj.get("mode") {
        if !v.is_string() {
            return Err("mode 必须是字符串".into());
        }
    }
    if let Some(v) = obj.get("resource_dir") {
        if !v.is_string() {
            return Err("resource_dir 必须是字符串".into());
        }
    }
    if let Some(v) = obj.get("enabled_kinds") {
        let Some(items) = v.as_array() else {
            return Err("enabled_kinds 必须是字符串数组".into());
        };
        if items.is_empty() {
            return Err("enabled_kinds 至少需要选择一个识别类别".into());
        }
        for (index, item) in items.iter().enumerate() {
            let Some(kind) = item.as_str() else {
                return Err(format!("enabled_kinds[{index}] 必须是字符串"));
            };
            if RegionKey::from_kind_key(kind).is_none() {
                return Err(format!("enabled_kinds 含未知识别类别：{kind}"));
            }
        }
    }
    if let Some(regions) = obj.get("regions") {
        let Some(rmap) = regions.as_object() else {
            return Err("regions 必须是对象".into());
        };
        for key in ["talk", "music", "npc", "police"] {
            let Some(region) = rmap.get(key) else { continue };
            let Some(rmap) = region.as_object() else {
                return Err(format!("regions.{key} 必须是对象"));
            };
            for field in [
                "x",
                "y",
                "width",
                "height",
                "font_size",
                "background_opacity",
                "shadow_opacity",
                "shadow_blur",
                "shadow_offset_x",
                "shadow_offset_y",
            ] {
                if let Some(v) = rmap.get(field) {
                    if !v.is_number() {
                        return Err(format!("regions.{key}.{field} 必须是数字"));
                    }
                }
            }
            for field in ["color", "background_color", "shadow_color"] {
                if let Some(v) = rmap.get(field) {
                    if !v.is_string() {
                        return Err(format!("regions.{key}.{field} 必须是字符串"));
                    }
                }
            }
            if let Some(v) = rmap.get("shadow_enabled") {
                if !v.is_boolean() {
                    return Err(format!("regions.{key}.shadow_enabled 必须是布尔值"));
                }
            }
            if let Some(v) = rmap.get("linger_ms") {
                if v.as_u64().is_none_or(|value| value > u64::from(u32::MAX)) {
                    return Err(format!("regions.{key}.linger_ms 必须是非负整数"));
                }
            }
            if let Some(v) = rmap.get("lyric_lines") {
                if v.as_u64().is_none_or(|value| value > u64::from(u32::MAX)) {
                    return Err(format!("regions.{key}.lyric_lines 必须是非负整数"));
                }
            }
        }
    }
    Ok(())
}

impl<'de> Deserialize<'de> for Config {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = serde_json::Value::deserialize(deserializer)?;
        validate_wire(&value).map_err(serde::de::Error::custom)?;
        #[derive(Deserialize)]
        struct Fields {
            #[serde(default)]
            opacity: Option<f32>,
            #[serde(default)]
            mode: Option<CaptionMode>,
            #[serde(default)]
            delay_ms: Option<i32>,
            #[serde(default)]
            visible: Option<bool>,
            #[serde(default)]
            regions: RegionsConfig,
            #[serde(default)]
            resource_dir: Option<String>,
            #[serde(default)]
            enabled_kinds: Option<Vec<String>>,
        }
        let fields: Fields = serde_json::from_value(value).map_err(serde::de::Error::custom)?;
        let defaults = Config::default();
        Ok(Config {
            opacity: fields.opacity.unwrap_or(defaults.opacity),
            mode: fields.mode.unwrap_or(defaults.mode),
            delay_ms: fields.delay_ms.unwrap_or(defaults.delay_ms),
            visible: fields.visible.unwrap_or(defaults.visible),
            regions: fields.regions,
            resource_dir: fields.resource_dir.unwrap_or(defaults.resource_dir),
            enabled_kinds: fields.enabled_kinds.unwrap_or(defaults.enabled_kinds),
        })
    }
}

impl Config {
    pub fn sanitize(&mut self) {
        if !self.opacity.is_finite() {
            self.opacity = 0.94;
        }
        self.opacity = self.opacity.clamp(0.20, 1.0);
        self.delay_ms = self.delay_ms.clamp(-2000, 5000);
        self.resource_dir = self.resource_dir.trim().to_string();
        self.regions.sanitize();
        let mut selected = [false; 4];
        for kind in &self.enabled_kinds {
            if let Some(key) = RegionKey::from_kind_key(kind) {
                selected[key.index()] = true;
            }
        }
        if !selected.iter().any(|chosen| *chosen) {
            selected = [true; 4];
        }
        self.enabled_kinds = RegionKey::ALL
            .iter()
            .filter(|key| selected[key.index()])
            .map(|key| key.kind_key().to_string())
            .collect();
    }

    pub fn recognition_preset(&self) -> Option<RecognitionPreset> {
        [RecognitionPreset::Music, RecognitionPreset::Game]
            .into_iter()
            .find(|p| self.enabled_kinds == p.kinds())
    }

    pub fn is_region_enabled(&self, key: RegionKey) -> bool {
        self.enabled_kinds.iter().any(|kind| kind == key.kind_key())
    }

    /// Enabled categories in canonical order (Talk, Music, Npc, Police).
    pub fn enabled_region_keys(&self) -> Vec<RegionKey> {
        RegionKey::ALL
            .into_iter()
            .filter(|key| self.is_region_enabled(*key))
            .collect()
    }

    pub fn region(&self, key: RegionKey) -> &RegionConfig {
        self.regions.get(key)
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn region_mut(&mut self, key: RegionKey) -> &mut RegionConfig {
        self.regions.get_mut(key)
    }
}

/// Windows：可执行文件所在目录（便携布局，程序与 runtime/data 同级）。
#[cfg(not(target_os = "macos"))]
pub fn default_app_dir() -> PathBuf {
    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("veyrasub.exe"));
    let dir = exe.parent().map(Path::to_path_buf).unwrap_or_else(|| PathBuf::from("."));
    // Shipping layout: VeyraSub/bin/veyrasub.exe -> VeyraSub.
    if dir.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.eq_ignore_ascii_case("bin")) {
        if let Some(parent) = dir.parent() {
            if parent.join("runtime").is_dir() || parent.join("data").is_dir() {
                return parent.to_path_buf();
            }
        }
    }
    dir
}

/// macOS：可写的用户数据目录。`.app` 包内已签名不可写，配置、日志、识别资源、
/// 过滤清单都放这里；可用 `VEYRASUB_APP_DIR` 覆盖（测试隔离用）。
#[cfg(target_os = "macos")]
pub fn default_app_dir() -> PathBuf {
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

pub fn load(path: &Path) -> Result<Config> {
    if !path.exists() {
        let cfg = Config::default();
        save(path, &cfg)?;
        return Ok(cfg);
    }
    let text = fs::read_to_string(path).with_context(|| format!("读取配置失败：{}", path.display()))?;
    let mut cfg: Config = serde_json::from_str(&text).with_context(|| format!("配置不是有效 JSON：{}", path.display()))?;
    cfg.sanitize();
    Ok(cfg)
}

pub fn save(path: &Path, cfg: &Config) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, serde_json::to_string_pretty(cfg)? + "\n")?;
    fs::rename(&tmp, path).with_context(|| format!("保存配置失败：{}", path.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn defaults_are_valid_and_match_the_contract() {
        let mut cfg = Config::default();
        cfg.sanitize();
        assert_eq!(cfg.mode, CaptionMode::Bilingual);
        assert_eq!(cfg.opacity, 0.94);
        assert_eq!(cfg.delay_ms, 0);
        assert!(cfg.visible);
        assert_eq!(cfg.regions.talk, RegionConfig::talk_default());
        assert_eq!(cfg.regions.music, RegionConfig::music_default());
        assert_eq!(cfg.regions.npc, RegionConfig::npc_default());
        assert_eq!(cfg.regions.police, RegionConfig::police_default());
        assert_eq!(
            cfg.enabled_kinds,
            vec!["radio".to_string(), "music".into(), "npc".into(), "police".into()]
        );
        assert_eq!(cfg.enabled_region_keys(), RegionKey::ALL.to_vec());
        // 0.2.1 geometry / font / text colour defaults are unchanged.
        assert_eq!(
            (cfg.regions.talk.x, cfg.regions.talk.y, cfg.regions.talk.width, cfg.regions.talk.height, cfg.regions.talk.font_size),
            (48.0, 500.0, 1270.0, 200.0, 32.0)
        );
        assert_eq!(cfg.regions.talk.color, "#FFFFFF");
        assert_eq!(
            (cfg.regions.music.x, cfg.regions.music.y, cfg.regions.music.width, cfg.regions.music.height, cfg.regions.music.font_size),
            (48.0, 24.0, 1270.0, 300.0, 36.0)
        );
        assert_eq!(cfg.regions.music.color, "#FFE4A3");
        assert_eq!(
            (cfg.regions.npc.x, cfg.regions.npc.y, cfg.regions.npc.width, cfg.regions.npc.height, cfg.regions.npc.font_size),
            (48.0, 340.0, 820.0, 145.0, 30.0)
        );
        assert_eq!(cfg.regions.npc.color, "#DDF4FF");
        // 0.5.0 adds an independent police region.
        assert_eq!(
            (
                cfg.regions.police.x,
                cfg.regions.police.y,
                cfg.regions.police.width,
                cfg.regions.police.height,
                cfg.regions.police.font_size
            ),
            (888.0, 340.0, 430.0, 145.0, 30.0)
        );
        assert_eq!(cfg.regions.police.color, "#FFE4D6");
        // Card/shadow style and linger defaults, identical for every region.
        for region in [&cfg.regions.talk, &cfg.regions.music, &cfg.regions.npc, &cfg.regions.police] {
            assert_eq!(region.linger_ms, 1_000);
            assert_eq!(region.background_color, "#0B0E17");
            assert_eq!(region.background_opacity, 0.76);
            assert!(region.shadow_enabled);
            assert_eq!(region.shadow_color, "#000000");
            assert_eq!(region.shadow_opacity, 0.86);
            assert_eq!(region.shadow_blur, 2.0);
            assert_eq!(region.shadow_offset_x, 1.5);
            assert_eq!(region.shadow_offset_y, 2.0);
        }
    }

    #[test]
    fn legacy_regions_missing_style_fields_load_style_defaults() {
        // Literal 0.2.1 region objects: only the six old fields exist on disk.
        let mut cfg: Config = serde_json::from_value(json!({
            "regions": {
                "talk": {"x": 48, "y": 500, "width": 1270, "height": 200, "font_size": 32, "color": "#ffffff"},
                "music": {"x": 10, "y": 20, "width": 600, "height": 240, "font_size": 36, "color": "#FFE4A3"},
                "npc": {}
            }
        }))
        .unwrap();
        // `load()` sanitises after deserialising; plain serde does not.
        cfg.sanitize();
        assert_eq!(cfg.regions.talk, RegionConfig::talk_default());
        assert_eq!(cfg.regions.music.background_color, "#0B0E17");
        assert_eq!(cfg.regions.music.background_opacity, 0.76);
        assert!(cfg.regions.music.shadow_enabled);
        assert_eq!(cfg.regions.music.shadow_color, "#000000");
        assert_eq!(cfg.regions.music.shadow_opacity, 0.86);
        assert_eq!(cfg.regions.music.shadow_blur, 2.0);
        assert_eq!(cfg.regions.music.shadow_offset_x, 1.5);
        assert_eq!(cfg.regions.music.shadow_offset_y, 2.0);
        // Old fields still take their own region's defaults when missing.
        assert_eq!(cfg.regions.music.x, 10.0);
        assert_eq!(cfg.regions.music.font_size, 36.0);
        assert_eq!(cfg.regions.npc, RegionConfig::npc_default());
        // 0.5.0 legacy files without `police` get that region's default
        // geometry/colour, and every region defaults to linger 1000 ms.
        assert_eq!(cfg.regions.police, RegionConfig::police_default());
        for region in [&cfg.regions.talk, &cfg.regions.music, &cfg.regions.npc, &cfg.regions.police] {
            assert_eq!(region.linger_ms, 1_000);
        }
        // `RegionConfig` also deserialises on its own (GUI working copies):
        // missing style fields fall back to the shared defaults.
        let solo: RegionConfig = serde_json::from_value(json!({"color": "#FFFFFF"})).unwrap();
        assert_eq!(solo.background_color, "#0B0E17");
        assert_eq!(solo.background_opacity, 0.76);
        assert!(solo.shadow_enabled);
        assert_eq!(solo.shadow_blur, 2.0);
        // Unknown keys are ignored, not rejected.
        let extra: Config = serde_json::from_value(json!({
            "regions": {"talk": {"background_color": "#112233", "future_field": 1}}
        }))
        .unwrap();
        assert_eq!(extra.regions.talk.background_color, "#112233");
        assert_eq!(extra.regions.talk.x, 48.0);
    }

    #[test]
    fn style_fields_clamp_to_contract_ranges() {
        let mut high = Config::default();
        high.regions.talk.background_opacity = 9.0;
        high.regions.talk.shadow_opacity = 2.5;
        high.regions.talk.shadow_blur = 99.0;
        high.regions.talk.shadow_offset_x = 100.0;
        high.regions.talk.shadow_offset_y = -100.0;
        high.regions.music.background_opacity = -0.5;
        high.regions.music.shadow_opacity = -0.25;
        high.regions.music.shadow_blur = -3.0;
        high.regions.music.shadow_offset_x = -20.0;
        high.regions.music.shadow_offset_y = 20.0;
        high.regions.npc.background_opacity = 1.5;
        high.regions.npc.shadow_blur = 16.5;
        high.regions.npc.shadow_offset_x = 8.25;
        high.regions.npc.shadow_offset_y = -8.25;
        high.sanitize();
        assert_eq!(high.regions.talk.background_opacity, 1.0);
        assert_eq!(high.regions.talk.shadow_opacity, 1.0);
        assert_eq!(high.regions.talk.shadow_blur, 16.0);
        assert_eq!(high.regions.talk.shadow_offset_x, 8.0);
        assert_eq!(high.regions.talk.shadow_offset_y, -8.0);
        assert_eq!(high.regions.music.background_opacity, 0.0);
        assert_eq!(high.regions.music.shadow_opacity, 0.0);
        assert_eq!(high.regions.music.shadow_blur, 0.0);
        assert_eq!(high.regions.music.shadow_offset_x, -8.0);
        assert_eq!(high.regions.music.shadow_offset_y, 8.0);
        assert_eq!(high.regions.npc.background_opacity, 1.0);
        assert_eq!(high.regions.npc.shadow_blur, 16.0);
        assert_eq!(high.regions.npc.shadow_offset_x, 8.0);
        assert_eq!(high.regions.npc.shadow_offset_y, -8.0);
        // `shadow_enabled` is a plain flag: sanitize must not flip it.
        high.regions.talk.shadow_enabled = false;
        high.sanitize();
        assert!(!high.regions.talk.shadow_enabled);
        assert!(high.regions.music.shadow_enabled);
        // Sanitize is idempotent.
        let stable = high.clone();
        high.sanitize();
        assert_eq!(high, stable);
    }

    #[test]
    fn non_finite_style_values_fall_back_to_defaults() {
        let mut cfg = Config::default();
        cfg.regions.talk.background_opacity = f32::NAN;
        cfg.regions.talk.shadow_opacity = f32::INFINITY;
        cfg.regions.talk.shadow_blur = f32::NEG_INFINITY;
        cfg.regions.talk.shadow_offset_x = f32::NAN;
        cfg.regions.talk.shadow_offset_y = f32::INFINITY;
        cfg.regions.music.background_opacity = f32::NEG_INFINITY;
        cfg.regions.music.shadow_opacity = f32::NAN;
        cfg.regions.music.shadow_blur = f32::NAN;
        cfg.regions.music.shadow_offset_x = f32::INFINITY;
        cfg.regions.music.shadow_offset_y = f32::NAN;
        cfg.sanitize();
        for region in [&cfg.regions.talk, &cfg.regions.music] {
            assert_eq!(region.background_opacity, 0.76);
            assert_eq!(region.shadow_opacity, 0.86);
            assert_eq!(region.shadow_blur, 2.0);
            assert_eq!(region.shadow_offset_x, 1.5);
            assert_eq!(region.shadow_offset_y, 2.0);
        }
        assert_eq!(cfg.regions.npc, RegionConfig::npc_default());
    }

    #[test]
    fn style_colors_are_normalized_and_invalid_values_fall_back() {
        let mut cfg = Config::default();
        cfg.regions.talk.background_color = " #1a2b3c ".into();
        cfg.regions.talk.shadow_color = "#aBcDeF".into();
        cfg.regions.music.background_color = "#12345G".into();
        cfg.regions.music.shadow_color = "black".into();
        cfg.regions.npc.background_color = "".into();
        cfg.regions.npc.shadow_color = "#abc".into();
        cfg.sanitize();
        assert_eq!(cfg.regions.talk.background_color, "#1A2B3C");
        assert_eq!(cfg.regions.talk.shadow_color, "#ABCDEF");
        assert_eq!(cfg.regions.music.background_color, "#0B0E17");
        assert_eq!(cfg.regions.music.shadow_color, "#000000");
        assert_eq!(cfg.regions.npc.background_color, "#0B0E17");
        assert_eq!(cfg.regions.npc.shadow_color, "#000000");
        // Existing text colours are untouched by the new normalisation.
        assert_eq!(cfg.regions.talk.color, "#FFFFFF");
        assert_eq!(cfg.regions.music.color, "#FFE4A3");
    }

    #[test]
    fn style_fields_round_trip_through_json_with_snake_case_names() {
        let mut cfg = Config::default();
        cfg.regions.talk.background_color = "#112233".into();
        cfg.regions.talk.background_opacity = 0.4;
        cfg.regions.talk.shadow_enabled = false;
        cfg.regions.talk.shadow_color = "#445566".into();
        cfg.regions.talk.shadow_opacity = 0.5;
        cfg.regions.talk.shadow_blur = 7.0;
        cfg.regions.talk.shadow_offset_x = -3.0;
        cfg.regions.talk.shadow_offset_y = 4.5;
        cfg.regions.music.background_color = "#778899".into();
        cfg.regions.music.shadow_color = "#AABBCC".into();
        cfg.sanitize();
        let wire = serde_json::to_value(&cfg).unwrap();
        let talk = &wire["regions"]["talk"];
        assert_eq!(talk["background_color"], "#112233");
        assert!((talk["background_opacity"].as_f64().unwrap() as f32 - 0.4).abs() < 1e-6);
        assert_eq!(talk["shadow_enabled"], false);
        assert_eq!(talk["shadow_color"], "#445566");
        assert_eq!(talk["shadow_opacity"], 0.5);
        assert_eq!(talk["shadow_blur"], 7.0);
        assert_eq!(talk["shadow_offset_x"], -3.0);
        assert_eq!(talk["shadow_offset_y"], 4.5);
        // Existing keys are serialized next to the new style keys.
        assert_eq!(talk["x"], 48.0);
        assert_eq!(talk["color"], "#FFFFFF");
        assert_eq!(wire["regions"]["music"]["background_color"], "#778899");
        assert_eq!(wire["regions"]["music"]["shadow_color"], "#AABBCC");
        let back: Config = serde_json::from_value(wire).unwrap();
        assert_eq!(back, cfg);
    }

    #[test]
    fn partial_region_update_keeps_omitted_style_fields_from_region_defaults() {
        let cfg: Config = serde_json::from_value(json!({
            "regions": {"music": {"x": 120, "shadow_enabled": false, "shadow_blur": 8.0}}
        }))
        .unwrap();
        assert_eq!(cfg.regions.music.x, 120.0);
        assert_eq!(cfg.regions.music.y, 24.0);
        assert!(!cfg.regions.music.shadow_enabled);
        assert_eq!(cfg.regions.music.shadow_blur, 8.0);
        assert_eq!(cfg.regions.music.background_color, "#0B0E17");
        assert_eq!(cfg.regions.music.background_opacity, 0.76);
        assert_eq!(cfg.regions.music.shadow_color, "#000000");
        assert_eq!(cfg.regions.music.shadow_opacity, 0.86);
        assert_eq!(cfg.regions.music.shadow_offset_x, 1.5);
        assert_eq!(cfg.regions.music.shadow_offset_y, 2.0);
        assert_eq!(cfg.regions.talk, RegionConfig::talk_default());
    }

    #[test]
    fn new_style_fields_reject_wrong_json_types() {
        for bad in [
            json!({"regions": {"talk": {"background_color": 123}}}),
            json!({"regions": {"talk": {"background_color": null}}}),
            json!({"regions": {"talk": {"background_opacity": "0.5"}}}),
            json!({"regions": {"talk": {"shadow_enabled": 1}}}),
            json!({"regions": {"talk": {"shadow_enabled": "true"}}}),
            json!({"regions": {"talk": {"shadow_color": 0}}}),
            json!({"regions": {"talk": {"shadow_color": null}}}),
            json!({"regions": {"talk": {"shadow_opacity": true}}}),
            json!({"regions": {"talk": {"shadow_blur": "2"}}}),
            json!({"regions": {"talk": {"shadow_offset_x": []}}}),
            json!({"regions": {"talk": {"shadow_offset_y": {}}}}),
            json!({"regions": {"talk": {"linger_ms": "1000"}}}),
            json!({"regions": {"talk": {"linger_ms": -1}}}),
            json!({"regions": {"talk": {"linger_ms": 1.5}}}),
            json!({"regions": {"talk": {"linger_ms": null}}}),
            json!({"regions": {"police": {"linger_ms": true}}}),
        ] {
            assert!(serde_json::from_value::<Config>(bad.clone()).is_err(), "should reject {bad}");
        }
    }

    #[test]
    fn extreme_finite_values_clamp_to_bounds() {
        let mut cfg = Config {
            opacity: 9.0,
            mode: CaptionMode::ZhOnly,
            delay_ms: -99999,
            visible: false,
            regions: RegionsConfig::default(),
            resource_dir: "  ".into(),
            enabled_kinds: Vec::new(),
        };
        cfg.regions.talk.x = -10.0;
        cfg.regions.talk.y = 99_999.0;
        cfg.regions.talk.width = 100.0;
        cfg.regions.talk.height = 99_999.0;
        cfg.regions.talk.font_size = 200.0;
        cfg.regions.talk.linger_ms = u32::MAX;
        cfg.regions.music.x = 0.0;
        cfg.regions.music.width = 5000.0;
        cfg.regions.music.height = 99.0;
        cfg.regions.music.font_size = 2.0;
        cfg.regions.music.linger_ms = 60_001;
        cfg.regions.npc.y = -5.0;
        cfg.regions.npc.linger_ms = 0;
        cfg.regions.police.linger_ms = 999;
        cfg.sanitize();
        assert_eq!(cfg.opacity, 1.0);
        assert_eq!(cfg.delay_ms, -2000);
        assert_eq!(cfg.regions.talk.x, 0.0);
        assert_eq!(cfg.regions.talk.y, 4320.0);
        assert_eq!(cfg.regions.talk.width, 200.0);
        assert_eq!(cfg.regions.talk.height, 2160.0);
        assert_eq!(cfg.regions.talk.font_size, 96.0);
        assert_eq!(cfg.regions.music.x, 0.0);
        assert_eq!(cfg.regions.music.width, 3840.0);
        assert_eq!(cfg.regions.music.height, 100.0);
        assert_eq!(cfg.regions.music.font_size, 16.0);
        assert_eq!(cfg.regions.npc.y, 0.0);
        assert_eq!(cfg.regions.talk.linger_ms, 60_000);
        assert_eq!(cfg.regions.music.linger_ms, 60_000);
        assert_eq!(cfg.regions.npc.linger_ms, 0, "zero linger is valid");
        assert_eq!(cfg.regions.police.linger_ms, 999);
        assert_eq!(
            cfg.enabled_kinds,
            vec!["radio".to_string(), "music".into(), "npc".into(), "police".into()],
            "empty enabled_kinds falls back to all four categories"
        );
        assert!(!cfg.visible);
        assert_eq!(cfg.resource_dir, "");

        let mut low = Config::default();
        low.opacity = 0.1;
        low.delay_ms = 9000;
        low.sanitize();
        assert_eq!(low.opacity, 0.20);
        assert_eq!(low.delay_ms, 5000);

        // 0.3.0 widened the overall opacity floor from 0.25 to 0.20; values
        // just below the new floor still clamp up to it.
        let mut floor = Config::default();
        floor.opacity = 0.19;
        floor.sanitize();
        assert_eq!(floor.opacity, 0.20);
        floor.opacity = 0.20;
        floor.sanitize();
        assert_eq!(floor.opacity, 0.20);
    }

    #[test]
    fn resource_dir_defaults_roundtrips_and_rejects_non_string() {
        let legacy: Config = serde_json::from_value(json!({"opacity": 0.9})).unwrap();
        assert_eq!(legacy.resource_dir, "");
        let round: Config = serde_json::from_value(serde_json::to_value(&legacy).unwrap()).unwrap();
        assert_eq!(round, legacy);

        let mut cfg = Config::default();
        cfg.resource_dir = "  D:\\GameSub  ".into();
        cfg.sanitize();
        assert_eq!(cfg.resource_dir, "D:\\GameSub");

        assert!(serde_json::from_value::<Config>(json!({"resource_dir": 5})).is_err());
        assert!(validate_wire(&json!({"resource_dir": []})).is_err());
    }

    #[test]
    fn non_finite_values_fall_back_to_region_defaults() {
        let mut cfg = Config::default();
        cfg.regions.talk.x = f32::NAN;
        cfg.regions.music.y = f32::INFINITY;
        cfg.regions.npc.font_size = f32::NEG_INFINITY;
        cfg.regions.music.color = "not-a-colour".into();
        cfg.opacity = f32::NAN;
        cfg.sanitize();
        assert_eq!(cfg.opacity, 0.94);
        assert_eq!(cfg.regions.talk.x, 48.0);
        assert_eq!(cfg.regions.music.y, 24.0);
        assert_eq!(cfg.regions.npc.font_size, 30.0);
        assert_eq!(cfg.regions.music.color, "#FFE4A3");
    }

    #[test]
    fn colors_are_validated_and_uppercased() {
        let mut cfg = Config::default();
        cfg.regions.talk.color = " #abcdef ".into();
        cfg.regions.music.color = "#12345G".into();
        cfg.regions.npc.color = "#abc".into();
        cfg.sanitize();
        assert_eq!(cfg.regions.talk.color, "#ABCDEF");
        assert_eq!(cfg.regions.music.color, "#FFE4A3");
        assert_eq!(cfg.regions.npc.color, "#DDF4FF");
    }

    #[test]
    fn legacy_flat_config_loads_with_default_regions_and_keeps_shared_fields() {
        let legacy = json!({
            "font_size": 36, "opacity": 0.8, "position": "top", "mode": "zh_only",
            "delay_ms": 250, "max_width_percent": 86, "visible": false
        });
        let cfg: Config = serde_json::from_value(legacy).unwrap();
        assert_eq!(cfg.opacity, 0.8);
        assert_eq!(cfg.mode, CaptionMode::ZhOnly);
        assert_eq!(cfg.delay_ms, 250);
        assert!(!cfg.visible);
        assert_eq!(cfg.regions, RegionsConfig::default());
        let wire = serde_json::to_value(&cfg).unwrap();
        assert!(wire.get("font_size").is_none());
        assert!(wire.get("position").is_none());
        assert!(wire.get("max_width_percent").is_none());
        assert!(wire["regions"]["talk"]["font_size"].is_number());
        assert!(wire["regions"]["music"]["color"].is_string());
    }

    #[test]
    fn missing_fields_and_regions_use_their_own_defaults() {
        let cfg: Config = serde_json::from_value(json!({
            "opacity": 0.7,
            "regions": { "music": { "x": 100 } }
        }))
        .unwrap();
        assert_eq!(cfg.opacity, 0.7);
        assert_eq!(cfg.mode, CaptionMode::Bilingual);
        assert_eq!(cfg.regions.talk, RegionConfig::talk_default());
        assert_eq!(cfg.regions.npc, RegionConfig::npc_default());
        assert_eq!(cfg.regions.music.x, 100.0);
        assert_eq!(cfg.regions.music.y, 24.0);
        assert_eq!(cfg.regions.music.width, 1270.0);
        assert_eq!(cfg.regions.music.height, 300.0);
        assert_eq!(cfg.regions.music.font_size, 36.0);
        assert_eq!(cfg.regions.music.color, "#FFE4A3");

        let empty: Config = serde_json::from_value(json!({})).unwrap();
        assert_eq!(empty, Config::default());
    }

    #[test]
    fn wrong_json_types_fail_deserialization() {
        assert!(serde_json::from_value::<Config>(json!({"opacity": "high"})).is_err());
        assert!(serde_json::from_value::<Config>(json!({"regions": []})).is_err());
        assert!(serde_json::from_value::<Config>(json!({"regions": {"talk": {"x": "left"}}})).is_err());
        assert!(serde_json::from_value::<Config>(json!({"mode": "nope"})).is_err());
    }

    #[test]
    fn region_titles_and_source_kind_routing_match_the_contract() {
        assert_eq!(RegionKey::Talk.window_title(), "VeyraSub Overlay · talk");
        assert_eq!(RegionKey::Music.window_title(), "VeyraSub Overlay · music");
        assert_eq!(RegionKey::Npc.window_title(), "VeyraSub Overlay · npc");
        assert_eq!(RegionKey::Police.window_title(), "VeyraSub Overlay · police");
        assert_eq!(RegionKey::ALL.len(), 4);
        assert_eq!(
            RegionKey::ALL.map(RegionKey::kind_key),
            ["radio", "music", "npc", "police"]
        );
        assert_eq!(
            RegionKey::ALL.map(RegionKey::resource_id),
            ["radio", "music", "npc", "police_unified"]
        );
        for key in RegionKey::ALL {
            assert_eq!(RegionKey::from_kind_key(key.kind_key()), Some(key));
            let expected = (key.key() == key.kind_key()).then_some(key);
            assert_eq!(
                RegionKey::from_kind_key(key.key()),
                expected,
                "only the kind name shared with a JSON region key is accepted"
            );
        }
        assert_eq!(RegionKey::from_kind_key("talk"), None, "JSON region key is not a kind key");
        assert_eq!(RegionKey::from_kind_key("unknown"), None);
        assert_eq!(RegionKey::from_kind_key(""), None);
        assert_eq!(RegionKey::from_source_kind("radio"), RegionKey::Talk);
        assert_eq!(RegionKey::from_source_kind("podcast"), RegionKey::Talk);
        assert_eq!(RegionKey::from_source_kind("police"), RegionKey::Police);
        assert_eq!(RegionKey::from_source_kind("mixed"), RegionKey::Talk);
        assert_eq!(RegionKey::from_source_kind("weird"), RegionKey::Talk);
        assert_eq!(RegionKey::from_source_kind("music"), RegionKey::Music);
        assert_eq!(RegionKey::from_source_kind("npc"), RegionKey::Npc);
        for (i, key) in RegionKey::ALL.into_iter().enumerate() {
            assert_eq!(key.index(), i);
        }
    }

    #[test]
    fn enabled_kinds_sanitize_filters_dedupes_and_orders_canonically() {
        let mut cfg = Config::default();
        cfg.enabled_kinds = vec![
            "police".into(),
            "bogus".into(),
            "radio".into(),
            "police".into(),
            "npc".into(),
        ];
        cfg.sanitize();
        assert_eq!(cfg.enabled_kinds, vec!["radio", "npc", "police"]);
        assert!(cfg.is_region_enabled(RegionKey::Talk));
        assert!(!cfg.is_region_enabled(RegionKey::Music));
        assert!(cfg.is_region_enabled(RegionKey::Npc));
        assert!(cfg.is_region_enabled(RegionKey::Police));
        assert_eq!(
            cfg.enabled_region_keys(),
            vec![RegionKey::Talk, RegionKey::Npc, RegionKey::Police]
        );

        // Only unknown entries: nothing valid was selected, so all four win.
        cfg.enabled_kinds = vec!["talk".into(), "radio ".into(), "RADIO".into()];
        cfg.sanitize();
        assert_eq!(cfg.enabled_kinds, vec!["radio", "music", "npc", "police"]);
        assert!(RegionKey::ALL.iter().all(|key| cfg.is_region_enabled(*key)));

        // A single explicit category is preserved as-is.
        cfg.enabled_kinds = vec!["music".into()];
        cfg.sanitize();
        assert_eq!(cfg.enabled_region_keys(), vec![RegionKey::Music]);
        assert!(!cfg.is_region_enabled(RegionKey::Police));
    }

    #[test]
    fn enabled_kinds_wire_validation_requires_nonempty_known_string_array() {
        let all = json!(["radio", "music", "npc", "police"]);
        let cfg: Config = serde_json::from_value(json!({"enabled_kinds": all})).unwrap();
        assert_eq!(cfg.enabled_kinds, vec!["radio", "music", "npc", "police"]);
        // Omitted from older files falls back to all four.
        let legacy: Config = serde_json::from_value(json!({"opacity": 0.9})).unwrap();
        assert_eq!(legacy.enabled_kinds, vec!["radio", "music", "npc", "police"]);

        for bad in [
            json!({"enabled_kinds": "radio"}),
            json!({"enabled_kinds": ["radio", 1]}),
            json!({"enabled_kinds": []}),
            json!({"enabled_kinds": ["radio", "bogus"]}),
            json!({"enabled_kinds": ["talk"]}),
            json!({"enabled_kinds": null}),
            json!({"enabled_kinds": {"radio": true}}),
        ] {
            assert!(validate_wire(&bad).is_err(), "should reject {bad}");
            assert!(serde_json::from_value::<Config>(bad.clone()).is_err());
        }
        // Duplicates pass wire validation (shape/values) and sanitize dedupes.
        assert!(validate_wire(&json!({"enabled_kinds": ["police", "police", "radio"]})).is_ok());
        let mut dup: Config =
            serde_json::from_value(json!({"enabled_kinds": ["police", "police", "radio"]})).unwrap();
        dup.sanitize();
        assert_eq!(dup.enabled_kinds, vec!["radio", "police"]);
        assert_eq!(dup.enabled_region_keys(), vec![RegionKey::Talk, RegionKey::Police]);
    }

    #[test]
    fn police_region_defaults_round_trip_and_linger_serializes_as_integer() {
        let mut cfg = Config::default();
        cfg.regions.police.linger_ms = 2_500;
        cfg.enabled_kinds = vec!["radio".into(), "police".into()];
        cfg.sanitize();
        let wire = serde_json::to_value(&cfg).unwrap();
        assert_eq!(wire["regions"]["police"]["linger_ms"], 2_500);
        assert_eq!(wire["regions"]["talk"]["linger_ms"], 1_000);
        assert_eq!(wire["enabled_kinds"], json!(["radio", "police"]));
        let regions = wire["regions"].as_object().unwrap();
        assert_eq!(
            regions.keys().map(String::as_str).collect::<Vec<_>>(),
            vec!["music", "npc", "police", "talk"]
        );
        let back: Config = serde_json::from_value(wire).unwrap();
        assert_eq!(back, cfg);
        // A partial police update keeps the remaining police defaults.
        let partial: Config =
            serde_json::from_value(json!({"regions": {"police": {"x": 100, "linger_ms": 3000}}})).unwrap();
        assert_eq!(partial.regions.police.x, 100.0);
        assert_eq!(partial.regions.police.y, 340.0);
        assert_eq!(partial.regions.police.width, 430.0);
        assert_eq!(partial.regions.police.height, 145.0);
        assert_eq!(partial.regions.police.font_size, 30.0);
        assert_eq!(partial.regions.police.color, "#FFE4D6");
        assert_eq!(partial.regions.police.linger_ms, 3_000);
    }

    #[test]
    fn mode_wire_names_match_settings_page() {
        assert_eq!(serde_json::to_string(&CaptionMode::ZhOnly).unwrap(), "\"zh_only\"");
        assert_eq!(serde_json::to_string(&CaptionMode::ZhPriority).unwrap(), "\"zh_priority\"");
        assert_eq!(serde_json::to_string(&CaptionMode::SourceOnly).unwrap(), "\"source_only\"");
        assert_eq!(serde_json::to_string(&CaptionMode::Bilingual).unwrap(), "\"bilingual\"");
    }

    #[test]
    fn music_lyric_lines_defaults_to_three_and_clamps_to_one_through_seven() {
        let mut cfg = Config::default();
        assert_eq!(cfg.regions.music.lyric_lines, 3);
        let wire = serde_json::to_value(&cfg).unwrap();
        assert_eq!(wire["regions"]["music"]["lyric_lines"], 3);
        // Sparse old configs and partial updates keep the region default.
        let old: Config = serde_json::from_value(json!({"regions": {"music": {"x": 10}}})).unwrap();
        assert_eq!(old.regions.music.lyric_lines, 3);
        let partial: Config =
            serde_json::from_value(json!({"regions": {"music": {"lyric_lines": 5}}})).unwrap();
        assert_eq!(partial.regions.music.lyric_lines, 5);
        assert_eq!(partial.regions.talk.lyric_lines, 3);
        // Validation rejects wrong JSON types; sanitize falls back/clamps and
        // never produces zero or more than seven visible slots.
        assert!(validate_wire(&json!({"regions": {"music": {"lyric_lines": 4}}})).is_ok());
        assert!(validate_wire(&json!({"regions": {"music": {"lyric_lines": "3"}}})).is_err());
        assert!(validate_wire(&json!({"regions": {"music": {"lyric_lines": -1}}})).is_err());
        for (input, expected) in [(0, 3), (1, 1), (7, 7), (8, 7), (u32::MAX, 7)] {
            cfg.regions.music.lyric_lines = input;
            cfg.sanitize();
            assert_eq!(cfg.regions.music.lyric_lines, expected, "input {input}");
        }
        let back: Config = serde_json::from_value(serde_json::to_value(&cfg).unwrap()).unwrap();
        assert_eq!(back, cfg);
    }
}
