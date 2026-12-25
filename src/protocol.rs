//! VASR v2 framing shared with the unmodified upstream `veyra-worker`.
//!
//! Header (little endian): magic u32, kind u32, epoch u64, playout_us i64,
//! payload_size u32, reserved u32. Audio payload is interleaved f32le.

use crate::error::{Context, Result};
use crate::bail;
use crate::config::RegionKey;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::io::Write;

pub const MAGIC: u32 = 0x5253_4156;
pub const PROTOCOL_VERSION: u32 = 2;
pub const HEADER_SIZE: usize = 32;
pub const MAX_PAYLOAD: usize = 16_384;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum FrameKind {
    Config = 1,
    Reset = 2,
    Audio = 3,
    Quit = 4,
    #[allow(dead_code)]
    Gap = 5,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AudioFormat {
    pub sample_rate: u32,
    pub channels: u16,
    pub channel_mask: u32,
}

impl AudioFormat {
    pub fn validate(&self) -> Result<()> {
        if !(6000..=192_000).contains(&self.sample_rate)
            || !(1..=8).contains(&self.channels)
            || self.channel_mask == 0
            || self.channel_mask & !0x3ffff != 0
            || self.channel_mask.count_ones() != u32::from(self.channels)
        {
            bail!(
                "音频格式不受 VASR v2 支持：{} Hz / {} 声道 / mask {:#x}",
                self.sample_rate,
                self.channels,
                self.channel_mask
            );
        }
        Ok(())
    }

    pub fn bytes_per_frame(&self) -> usize {
        usize::from(self.channels) * 4
    }

    /// 128 ms of PCM, matching the upstream controller's in-flight window.
    pub fn credit_bytes(&self) -> usize {
        (self.sample_rate as usize * self.bytes_per_frame() * 128 / 1000).max(4096)
    }

    pub fn config_json(&self) -> String {
        serde_json::json!({
            "protocol": PROTOCOL_VERSION,
            "sample_rate": self.sample_rate,
            "channels": self.channels,
            "channel_mask": self.channel_mask,
            "sample_format": "f32le",
            "offset_ms": 0,
            "media_stereo_filter": true,
            "npc_mode": "precision",
            "radio_label": "电台",
            "podcast_label": "播客"
        })
        .to_string()
    }
}

pub fn encode_frame(kind: FrameKind, epoch: u64, playout_us: i64, payload: &[u8]) -> Result<Vec<u8>> {
    if payload.len() > MAX_PAYLOAD {
        bail!("VASR payload {} bytes exceeds {}", payload.len(), MAX_PAYLOAD);
    }
    // AUDIO carries PCM and CONFIG carries the JSON audio format. RESET, QUIT
    // and GAP must stay empty, mirroring upstream `_read_frame`.
    if !matches!(kind, FrameKind::Audio | FrameKind::Config) && !payload.is_empty() {
        bail!("VASR {kind:?} frame must not carry a payload");
    }
    let mut buf = Vec::with_capacity(HEADER_SIZE + payload.len());
    buf.extend_from_slice(&MAGIC.to_le_bytes());
    buf.extend_from_slice(&(kind as u32).to_le_bytes());
    buf.extend_from_slice(&epoch.to_le_bytes());
    buf.extend_from_slice(&playout_us.to_le_bytes());
    buf.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    buf.extend_from_slice(&0u32.to_le_bytes());
    buf.extend_from_slice(payload);
    Ok(buf)
}

pub fn write_frame<W: Write>(writer: &mut W, kind: FrameKind, epoch: u64, playout_us: i64, payload: &[u8]) -> Result<()> {
    let frame = encode_frame(kind, epoch, playout_us, payload)?;
    writer.write_all(&frame).context("写入 VASR 帧失败")?;
    writer.flush().context("刷新 VASR 管道失败")?;
    Ok(())
}

#[derive(Clone, Debug)]
pub struct CaptionChannel {
    pub source: String,
    pub translation: String,
    pub has_translation: bool,
    pub source_kind: String,
}

#[derive(Clone, Debug)]
pub struct CaptionEvent {
    pub source: String,
    pub translation: String,
    pub has_translation: bool,
    pub valid_until_us: i64,
    pub source_kind: String,
    /// Per-channel raw captions, used by `split_by_region` to route mixed
    /// stacks (for example radio + police) into independent regions.
    pub channels: Vec<CaptionChannel>,
}

impl CaptionEvent {
    /// Source label shown on the card. Unknown resources are reported honestly
    /// instead of being guessed as a radio broadcast.
    pub fn label(&self) -> &'static str {
        match self.source_kind.as_str() {
            "radio" => "电台",
            "podcast" => "播客",
            "music" => "音乐",
            "npc" => "对话",
            "police" => "警察",
            "mixed" => "对话",
            _ => "字幕",
        }
    }

    pub fn is_translated(&self) -> bool {
        self.has_translation && !self.translation.trim().is_empty()
    }

    /// Split this caption into at most one event per subtitle region.
    ///
    /// Events without channel details stay a single caption routed by their
    /// top-level `source_kind`. Multi-channel captions are grouped by each
    /// channel's `source_kind`; lines keep their order inside a group and
    /// untranslated channels fall back to their own source text in the joined
    /// translation so line counts stay aligned.
    pub fn split_by_region(&self) -> Vec<(RegionKey, CaptionEvent)> {
        if self.channels.is_empty() {
            return vec![(RegionKey::from_source_kind(&self.source_kind), self.clone())];
        }

        let mut groups: BTreeMap<usize, Vec<&CaptionChannel>> = BTreeMap::new();
        for channel in &self.channels {
            let key = RegionKey::from_source_kind(&channel.source_kind);
            groups.entry(key.index()).or_default().push(channel);
        }

        let mut split = Vec::with_capacity(groups.len());
        for (index, channels) in groups {
            let key = RegionKey::ALL[index];
            // Channels with blank source text have no visible line in the
            // group's source; they must not contribute an unmatched
            // translation line either.
            let channels: Vec<&CaptionChannel> = channels
                .iter()
                .copied()
                .filter(|channel| !channel.source.trim().is_empty())
                .collect();
            if channels.is_empty() {
                continue;
            }
            let source = channels
                .iter()
                .map(|channel| channel.source.as_str())
                .collect::<Vec<_>>()
                .join("\n");
            let has_translation = channels.iter().any(|channel| channel.has_translation);
            let translation = channels
                .iter()
                .map(|channel| {
                    if channel.has_translation && !channel.translation.trim().is_empty() {
                        channel.translation.as_str()
                    } else {
                        channel.source.as_str()
                    }
                })
                .collect::<Vec<_>>()
                .join("\n");
            let first_kind = channels[0].source_kind.as_str();
            let all_same = !first_kind.is_empty()
                && channels
                    .iter()
                    .all(|channel| channel.source_kind.as_str() == first_kind);
            let source_kind = if all_same {
                first_kind.to_string()
            } else {
                key.key().to_string()
            };
            split.push((
                key,
                CaptionEvent {
                    source,
                    translation,
                    has_translation,
                    valid_until_us: self.valid_until_us,
                    source_kind,
                    channels: Vec::new(),
                },
            ));
        }
        split
    }
}

/// One lyric cue from an upstream `music` snapshot. Cues are shown around the
/// current index (previous / current / next) and carry their original timing
/// so the renderer can place them by index rather than list position.
#[derive(Clone, Debug, PartialEq)]
pub struct MusicCue {
    pub index: i64,
    pub start_seconds: f64,
    pub end_seconds: f64,
    pub original: String,
    pub translation: String,
}

impl MusicCue {
    /// A real translation differs from the original text; an empty or copied
    /// string is not a translation.
    pub fn is_translated(&self) -> bool {
        let translated = self.translation.trim();
        !translated.is_empty() && translated != self.original.trim()
    }
}

/// Parsed `{"event":"music", ..., "music": {...}}` snapshot from the upstream
/// worker. `valid_until_us` / `playout_us` use the same QPC microsecond clock
/// as caption events.
#[derive(Clone, Debug, PartialEq)]
pub struct MusicState {
    pub title: String,
    pub artist: String,
    pub instrumental: bool,
    pub audio_id: String,
    pub current_index: i64,
    pub cues: Vec<MusicCue>,
    pub position_seconds: f64,
    pub playout_us: i64,
    pub valid_until_us: i64,
}

impl MusicState {
    /// True when at least one cue has a real Chinese translation. Used for the
    /// `translation_available` status field while a snapshot is active.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn is_translated(&self) -> bool {
        self.cues.iter().any(MusicCue::is_translated)
    }

    /// First cue index in the snapshot (cues are sorted ascending).
    pub fn first_cue_index(&self) -> Option<i64> {
        self.cues.iter().map(|c| c.index).min()
    }
}

#[derive(Debug, Deserialize)]
struct RawMusicCue {
    #[serde(default)]
    index: Option<i64>,
    #[serde(default)]
    start_seconds: Option<f64>,
    #[serde(default)]
    end_seconds: Option<f64>,
    #[serde(default)]
    original: Option<String>,
    #[serde(default)]
    translation: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RawMusic {
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    artist: Option<String>,
    #[serde(default)]
    instrumental: Option<bool>,
    #[serde(default)]
    audio_id: Option<String>,
    #[serde(default)]
    current_index: Option<i64>,
    #[serde(default)]
    cues: Option<Vec<RawMusicCue>>,
    #[serde(default)]
    position_seconds: Option<f64>,
    #[serde(default)]
    playout_us: Option<i64>,
    #[serde(default)]
    valid_until_us: Option<i64>,
}

#[derive(Debug, Deserialize)]
struct RawMusicEvent {
    #[serde(rename = "event", alias = "type")]
    kind: String,
    #[serde(default)]
    music: Option<RawMusic>,
}

/// Parse one upstream `music` NDJSON line. `Ok(None)` means the music was
/// cleared (`"music": null`); `Err` means this was not a valid music event.
pub fn parse_music_line(line: &str) -> Result<Option<MusicState>, String> {
    let raw: RawMusicEvent = serde_json::from_str(line).map_err(|e| e.to_string())?;
    if raw.kind != "music" {
        return Err(format!("not a music event: {}", raw.kind));
    }
    let Some(raw_music) = raw.music else {
        return Ok(None);
    };
    let mut cues: Vec<MusicCue> = raw_music
        .cues
        .unwrap_or_default()
        .into_iter()
        .map(|cue| MusicCue {
            index: cue.index.unwrap_or(0),
            start_seconds: cue.start_seconds.unwrap_or(0.0),
            end_seconds: cue.end_seconds.unwrap_or(0.0),
            original: cue.original.unwrap_or_default(),
            translation: cue.translation.unwrap_or_default(),
        })
        .collect();
    cues.sort_by_key(|cue| cue.index);
    Ok(Some(MusicState {
        title: raw_music.title.unwrap_or_default(),
        artist: raw_music.artist.unwrap_or_default(),
        instrumental: raw_music.instrumental.unwrap_or(false),
        audio_id: raw_music.audio_id.unwrap_or_default(),
        current_index: raw_music.current_index.unwrap_or(-1),
        cues,
        position_seconds: raw_music.position_seconds.unwrap_or(0.0),
        playout_us: raw_music.playout_us.unwrap_or(0),
        valid_until_us: raw_music.valid_until_us.unwrap_or(0),
    }))
}

#[derive(Debug, Deserialize)]
struct RawChannel {
    #[serde(default)]
    source_text: Option<String>,
    #[serde(default)]
    translated_text: Option<String>,
    #[serde(default)]
    source_kind: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RawCaption {
    // Upstream NDJSON events are `{"event": "caption", ...}`; `type` is kept as
    // an alias for older mock/recording fixtures.
    #[serde(rename = "type", alias = "event")]
    kind: String,
    #[serde(default)]
    source: Option<String>,
    #[serde(default)]
    translation: Option<String>,
    #[serde(default)]
    channels: Option<Vec<RawChannel>>,
    #[serde(default)]
    valid_until_us: Option<i64>,
    #[serde(default)]
    source_kind: Option<String>,
    #[serde(default)]
    #[allow(dead_code)]
    reason: Option<String>,
}

/// Parse one NDJSON line from the worker. `Ok(None)` means a valid caption
/// clear event; `Err` means the line was not a caption event at all.
pub fn parse_caption_line(line: &str) -> Result<Option<CaptionEvent>, String> {
    let raw: RawCaption = serde_json::from_str(line).map_err(|e| e.to_string())?;
    if raw.kind != "caption" {
        return Err(format!("not a caption event: {}", raw.kind));
    }
    let valid_until_us = raw.valid_until_us.unwrap_or(0);
    let mut source_kind = raw.source_kind.unwrap_or_default().to_ascii_lowercase();

    // Multi-resource captions carry per-channel raw translations. The top-level
    // `translation` is a display fallback that may equal the source, so it is
    // only used when `channels` is absent.
    let raw_channels = raw.channels.as_deref().filter(|c| !c.is_empty());
    let channels: Vec<CaptionChannel> = raw_channels
        .unwrap_or_default()
        .iter()
        .map(|channel| {
            let has_translation = channel
                .translated_text
                .as_deref()
                .is_some_and(|text| !text.trim().is_empty());
            CaptionChannel {
                source: channel.source_text.clone().unwrap_or_default(),
                translation: if has_translation {
                    channel.translated_text.clone().unwrap_or_default()
                } else {
                    String::new()
                },
                has_translation,
                source_kind: channel
                    .source_kind
                    .as_deref()
                    .unwrap_or_default()
                    .trim()
                    .to_ascii_lowercase(),
            }
        })
        .collect();
    let (source, translation, has_translation) = if let Some(channels) = raw_channels {
        let source = channels
            .iter()
            .filter_map(|c| c.source_text.as_deref())
            .filter(|s| !s.trim().is_empty())
            .collect::<Vec<_>>()
            .join("\n");
        let has_translation = channels
            .iter()
            .any(|c| c.translated_text.as_deref().is_some_and(|t| !t.trim().is_empty()));
        let translation = channels
            .iter()
            .map(|c| match c.translated_text.as_deref() {
                Some(t) if !t.trim().is_empty() => t.to_string(),
                _ => c.source_text.clone().unwrap_or_default(),
            })
            .collect::<Vec<_>>()
            .join("\n");
        (source, translation, has_translation)
    } else {
        let source = raw.source.unwrap_or_default();
        let translation = raw.translation.unwrap_or_default();
        let has_translation = !translation.trim().is_empty() && translation.trim() != source.trim();
        (source, translation, has_translation)
    };

    // Upstream `stack_police` publishes two or more simultaneously visible
    // police captions as a single "mixed" caption whose channels are all
    // police. Treat that stack as police so its label and status stay honest;
    // a genuinely mixed stack (for example police + radio) stays "mixed".
    if source_kind == "mixed"
        && raw_channels.is_some_and(|channels| {
            channels.iter().all(|channel| {
                channel
                    .source_kind
                    .as_deref()
                    .is_some_and(|kind| kind.trim().eq_ignore_ascii_case("police"))
            })
        })
    {
        source_kind = "police".to_string();
    }

    if source.trim().is_empty() || valid_until_us <= 0 {
        return Ok(None);
    }
    Ok(Some(CaptionEvent {
        source,
        translation: if has_translation { translation } else { String::new() },
        has_translation,
        valid_until_us,
        source_kind,
        channels,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_header_is_vasr_v2() {
        let frame = encode_frame(FrameKind::Reset, 7, -42, &[]).unwrap();
        assert_eq!(frame.len(), 32);
        assert_eq!(&frame[0..4], &MAGIC.to_le_bytes());
        assert_eq!(&frame[4..8], &2u32.to_le_bytes());
        assert_eq!(u64::from_le_bytes(frame[8..16].try_into().unwrap()), 7);
        assert_eq!(i64::from_le_bytes(frame[16..24].try_into().unwrap()), -42);
        assert_eq!(&frame[24..28], &0u32.to_le_bytes());
    }

    #[test]
    fn only_audio_and_config_carry_payloads() {
        assert!(encode_frame(FrameKind::Config, 1, 0, b"{}").is_ok());
        assert!(encode_frame(FrameKind::Reset, 1, 0, b"x").is_err());
        assert!(encode_frame(FrameKind::Quit, 1, 0, b"x").is_err());
        assert!(encode_frame(FrameKind::Gap, 1, 0, b"x").is_err());
        assert!(encode_frame(FrameKind::Audio, 1, 0, &[1, 2, 3]).is_ok());
    }

    #[test]
    fn format_validation_matches_worker() {
        assert!(AudioFormat { sample_rate: 48000, channels: 2, channel_mask: 3 }.validate().is_ok());
        assert!(AudioFormat { sample_rate: 48000, channels: 2, channel_mask: 7 }.validate().is_err());
        assert!(AudioFormat { sample_rate: 100, channels: 1, channel_mask: 4 }.validate().is_err());
    }

    #[test]
    fn caption_clear_is_none() {
        let line = r#"{"type":"caption","source":"","translation":"","valid_until_us":null,"reason":"reset"}"#;
        assert!(parse_caption_line(line).unwrap().is_none());
    }

    #[test]
    fn raw_channel_translation_beats_fallback() {
        let line = r#"{"type":"caption","source":"Hello","translation":"Hello","channels":[{"source_text":"Hello","translated_text":""}],"valid_until_us":123,"source_kind":"radio"}"#;
        let ev = parse_caption_line(line).unwrap().unwrap();
        assert!(!ev.has_translation);
        assert_eq!(ev.translation, "");
        assert_eq!(ev.label(), "电台");
    }

    #[test]
    fn bilingual_keeps_original_and_translation() {
        let line = r#"{"type":"caption","source":"Hello","translation":"你好","channels":[{"source_text":"Hello","translated_text":"你好"}],"valid_until_us":123,"source_kind":"npc"}"#;
        let ev = parse_caption_line(line).unwrap().unwrap();
        assert!(ev.is_translated());
        assert_eq!(ev.source, "Hello");
        assert_eq!(ev.translation, "你好");
        assert_eq!(ev.label(), "对话");
    }

    #[test]
    fn upstream_event_key_is_accepted() {
        let line = r#"{"event":"caption","epoch":1,"source":"Hello","translation":"你好","channels":[{"source_text":"Hello","translated_text":"你好"}],"valid_until_us":123,"source_kind":"radio"}"#;
        let ev = parse_caption_line(line).unwrap().unwrap();
        assert_eq!(ev.source, "Hello");
        assert_eq!(ev.translation, "你好");
        assert!(ev.is_translated());
        assert_eq!(ev.label(), "电台");
    }

    #[test]
    fn non_caption_event_is_not_a_caption() {
        assert!(parse_caption_line(r#"{"event":"credit","bytes":128}"#).is_err());
        assert!(parse_caption_line(r#"{"event":"ready","channels":["radio"]}"#).is_err());
    }

    #[test]
    fn upstream_clear_event_is_none() {
        let line = r#"{"event":"caption","source":"","translation":"","valid_until_us":null,"reason":"lost","source_kind":"radio"}"#;
        assert!(parse_caption_line(line).unwrap().is_none());
    }

    #[test]
    fn police_caption_has_its_own_label_and_uses_translation_fields() {
        let translated = r#"{"event":"caption","epoch":1,"source":"Police radio check.","translation":"警务电台检查。","channels":[{"source_text":"Police radio check.","translated_text":"警务电台检查。"}],"valid_until_us":123,"source_kind":"police"}"#;
        let ev = parse_caption_line(translated).unwrap().unwrap();
        assert_eq!(ev.source_kind, "police");
        assert_eq!(ev.label(), "警察");
        assert!(ev.is_translated());
        assert_eq!(ev.translation, "警务电台检查。");

        // A copied/empty fallback translation must not be reported as translated.
        let untranslated = r#"{"event":"caption","source":"Police radio check.","translation":"Police radio check.","channels":[{"source_text":"Police radio check.","translated_text":""}],"valid_until_us":456,"source_kind":"police"}"#;
        let ev = parse_caption_line(untranslated).unwrap().unwrap();
        assert_eq!(ev.label(), "警察");
        assert!(!ev.is_translated());
        assert!(!ev.has_translation);
        assert!(ev.translation.is_empty());
        assert_eq!(ev.valid_until_us, 456);
    }

    #[test]
    fn all_police_mixed_stack_is_normalized_to_police() {
        // Upstream `stack_police` sends two or more visible police cues as one
        // top-level "mixed" caption whose channels are all police.
        let line = r#"{"event":"caption","epoch":9,"source":"Police one.\nPolice two.","translation":"第一条警务通报。\n第二条警务通报。","source_kind":"mixed","valid_until_us":888,"channels":[{"channel":"police","source_kind":"police","source_text":"Police one.","translated_text":"第一条警务通报。"},{"channel":"police","source_kind":"police","source_text":"Police two.","translated_text":"第二条警务通报。"}]}"#;
        let ev = parse_caption_line(line).unwrap().unwrap();
        assert_eq!(ev.source_kind, "police");
        assert_eq!(ev.label(), "警察");
        assert_eq!(ev.source, "Police one.\nPolice two.");
        assert_eq!(ev.translation, "第一条警务通报。\n第二条警务通报。");
        assert!(ev.has_translation);
        assert!(ev.is_translated());
        assert_eq!(ev.valid_until_us, 888);
    }

    #[test]
    fn channels_are_parsed_with_their_own_translation_flags() {
        let line = r#"{"event":"caption","source":"Radio host.\nPolice one.","translation":"电台主持。\nPolice one.","source_kind":"mixed","valid_until_us":888,"channels":[{"channel":"radio","source_kind":" Radio ","source_text":"Radio host.","translated_text":"电台主持。"},{"channel":"police","source_kind":"police","source_text":"Police one.","translated_text":"   "}]}"#;
        let ev = parse_caption_line(line).unwrap().unwrap();
        assert_eq!(ev.channels.len(), 2);
        assert_eq!(ev.channels[0].source, "Radio host.");
        assert_eq!(ev.channels[0].translation, "电台主持。");
        assert!(ev.channels[0].has_translation);
        assert_eq!(ev.channels[0].source_kind, "radio");
        assert_eq!(ev.channels[1].source, "Police one.");
        assert_eq!(ev.channels[1].translation, "");
        assert!(!ev.channels[1].has_translation);
        assert_eq!(ev.channels[1].source_kind, "police");
        assert!(ev.has_translation);
        assert!(ev.is_translated());
    }

    #[test]
    fn split_without_channels_clones_one_event_by_top_level_kind() {
        let ev = CaptionEvent {
            source: "Standalone line".into(),
            translation: "".into(),
            has_translation: false,
            valid_until_us: 42,
            source_kind: "police".into(),
            channels: Vec::new(),
        };
        let split = ev.split_by_region();
        assert_eq!(split.len(), 1);
        assert_eq!(split[0].0, RegionKey::Police);
        assert_eq!(split[0].1.source, "Standalone line");
        assert_eq!(split[0].1.source_kind, "police");
        assert!(split[0].1.channels.is_empty());
        assert_eq!(split[0].1.valid_until_us, 42);

        let unknown = CaptionEvent { source_kind: "weird".into(), ..ev };
        assert_eq!(unknown.split_by_region()[0].0, RegionKey::Talk);
        let mixed = CaptionEvent { source_kind: "mixed".into(), ..unknown.clone() };
        assert_eq!(mixed.split_by_region()[0].0, RegionKey::Talk);
    }

    #[test]
    fn split_mixed_radio_police_into_independent_regions() {
        let line = r#"{"event":"caption","source":"Radio host.\nPolice one.","translation":"电台主持。\n警务一。","source_kind":"mixed","valid_until_us":777,"channels":[{"source_kind":"police","source_text":"Police one.","translated_text":"警务一。"},{"source_kind":"radio","source_text":"Radio host.","translated_text":"电台主持。"}]}"#;
        let ev = parse_caption_line(line).unwrap().unwrap();
        let split = ev.split_by_region();
        assert_eq!(split.len(), 2);
        // Canonical region order: Talk before Police.
        assert_eq!(split[0].0, RegionKey::Talk);
        assert_eq!(split[0].1.source, "Radio host.");
        assert_eq!(split[0].1.translation, "电台主持。");
        assert_eq!(split[0].1.source_kind, "radio");
        assert!(split[0].1.has_translation && split[0].1.is_translated());
        assert!(split[0].1.channels.is_empty());
        assert_eq!(split[1].0, RegionKey::Police);
        assert_eq!(split[1].1.source, "Police one.");
        assert_eq!(split[1].1.translation, "警务一。");
        assert_eq!(split[1].1.source_kind, "police");
        assert!(split[1].1.has_translation);
        assert!(split[1].1.channels.is_empty());
        assert_eq!(split[1].1.valid_until_us, 777);
    }

    #[test]
    fn split_merges_same_region_channels_and_joins_lines() {
        // Radio + podcast share Talk: the kinds differ, so the merged event is
        // labelled by the region key ("talk") rather than guessing.
        let line = r#"{"event":"caption","source":"Host.\nGuest.","translation":"主持。\nGuest.","source_kind":"mixed","valid_until_us":321,"channels":[{"source_kind":"podcast","source_text":"Guest.","translated_text":""},{"source_kind":"radio","source_text":"Host.","translated_text":"主持。"},{"source_kind":"radio","source_text":"","translated_text":"空行"}]}"#;
        let ev = parse_caption_line(line).unwrap().unwrap();
        let split = ev.split_by_region();
        assert_eq!(split.len(), 1);
        assert_eq!(split[0].0, RegionKey::Talk);
        let merged = &split[0].1;
        assert_eq!(merged.source, "Guest.\nHost.");
        assert_eq!(merged.translation, "Guest.\n主持。");
        assert!(merged.has_translation);
        assert_eq!(merged.source_kind, "talk");
        assert!(merged.channels.is_empty());

        // Two police channels stay one Police caption with original order and
        // a uniform police kind.
        let stacked = r#"{"event":"caption","source":"One.\nTwo.","translation":"一。\n二。","source_kind":"police","valid_until_us":99,"channels":[{"source_kind":"police","source_text":"One.","translated_text":"一。"},{"source_kind":"police","source_text":"Two.","translated_text":"二。"}]}"#;
        let split = parse_caption_line(stacked).unwrap().unwrap().split_by_region();
        assert_eq!(split.len(), 1);
        assert_eq!(split[0].0, RegionKey::Police);
        assert_eq!(split[0].1.source, "One.\nTwo.");
        assert_eq!(split[0].1.translation, "一。\n二。");
        assert_eq!(split[0].1.source_kind, "police");
    }

    #[test]
    fn split_groups_npc_music_and_skips_empty_source_groups() {
        let line = r#"{"event":"caption","source":"x","translation":"x","source_kind":"mixed","valid_until_us":500,"channels":[{"source_kind":"npc","source_text":"NPC line.","translated_text":""},{"source_kind":"music","source_text":"Lyric line.","translated_text":"歌词。"},{"source_kind":"radio","source_text":"   ","translated_text":"空"}]}"#;
        let split = parse_caption_line(line).unwrap().unwrap().split_by_region();
        assert_eq!(split.len(), 2);
        assert_eq!(split[0].0, RegionKey::Music);
        assert_eq!(split[0].1.source_kind, "music");
        assert_eq!(split[0].1.translation, "歌词。");
        assert_eq!(split[1].0, RegionKey::Npc);
        assert!(!split[1].1.has_translation);
        // Untranslated channels keep their source as a placeholder line.
        assert_eq!(split[1].1.translation, "NPC line.");
        assert!(!split[1].1.is_translated());
        assert_eq!(split[1].1.source_kind, "npc");
    }

    #[test]
    fn mixed_stack_with_a_non_police_channel_stays_mixed() {
        let line = r#"{"event":"caption","source":"Police one.\nRadio host.","translation":"警务通报。\nRadio host.","source_kind":"mixed","valid_until_us":777,"channels":[{"channel":"police","source_kind":"police","source_text":"Police one.","translated_text":"警务通报。"},{"channel":"radio","source_kind":"radio","source_text":"Radio host.","translated_text":""}]}"#;
        let ev = parse_caption_line(line).unwrap().unwrap();
        assert_eq!(ev.source_kind, "mixed");
        assert_eq!(ev.label(), "对话");
        assert_eq!(ev.source, "Police one.\nRadio host.");
        assert_eq!(ev.translation, "警务通报。\nRadio host.");
        assert!(ev.has_translation);

        // Only an explicit `mixed` top-level kind with every channel marked
        // police is normalized; unknown channel kinds keep mixed as well.
        let unknown_channel = r#"{"event":"caption","source":"One.","translation":"一。","source_kind":"mixed","valid_until_us":9,"channels":[{"source_text":"One.","translated_text":"一。"}]}"#;
        let ev = parse_caption_line(unknown_channel).unwrap().unwrap();
        assert_eq!(ev.source_kind, "mixed");
        assert_eq!(ev.label(), "对话");
    }

    #[test]
    fn music_snapshot_is_parsed_and_cues_are_sorted() {
        let line = r#"{"event":"music","epoch":4,"offset_ms":0,"npc_mode":"precision","npc_mode_revision":2,"reason":"update","music":{"title":"Neon Rain","artist":"Veyra FM","instrumental":false,"audio_id":"demo-neon-rain","current_index":1,"cues":[{"index":2,"start_seconds":20.0,"end_seconds":24.0,"original":"Third line","translation":"第三句"},{"index":0,"start_seconds":12.0,"end_seconds":16.0,"original":"First line","translation":"第一句"},{"index":1,"start_seconds":16.0,"end_seconds":20.0,"original":"Second line","translation":"第二句"}],"position_seconds":17.25,"playout_us":123456,"valid_until_us":9876543}}"#;
        let music = parse_music_line(line).unwrap().expect("music snapshot");
        assert_eq!(music.title, "Neon Rain");
        assert_eq!(music.artist, "Veyra FM");
        assert!(!music.instrumental);
        assert_eq!(music.audio_id, "demo-neon-rain");
        assert_eq!(music.current_index, 1);
        assert_eq!(music.cues.iter().map(|c| c.index).collect::<Vec<_>>(), vec![0, 1, 2]);
        assert_eq!(music.cues[0].original, "First line");
        assert_eq!(music.cues[1].translation, "第二句");
        assert_eq!(music.cues[2].end_seconds, 24.0);
        assert_eq!(music.position_seconds, 17.25);
        assert_eq!(music.playout_us, 123_456);
        assert_eq!(music.valid_until_us, 9_876_543);
        assert!(music.is_translated());
        assert_eq!(music.first_cue_index(), Some(0));
    }

    #[test]
    fn music_null_is_a_clear_and_non_music_is_rejected() {
        let line = r#"{"event":"music","epoch":4,"offset_ms":0,"npc_mode":"precision","npc_mode_revision":2,"reason":"reset","music":null}"#;
        assert!(parse_music_line(line).unwrap().is_none());
        assert!(parse_music_line(r#"{"event":"credit","bytes":128}"#).is_err());
        assert!(parse_music_line(r#"{"event":"music","music":"oops"}"#).is_err());
        assert!(parse_music_line(r#"{"event":"music","music":{"cues":"oops"}}"#).is_err());
    }

    #[test]
    fn music_intro_and_untranslated_cues_are_honest() {
        let line = r#"{"event":"music","music":{"title":"Song","artist":"","instrumental":false,"audio_id":"a","current_index":-1,"cues":[{"index":5,"start_seconds":1.0,"end_seconds":2.0,"original":"Hello","translation":""}],"position_seconds":0.0,"playout_us":1,"valid_until_us":2}}"#;
        let music = parse_music_line(line).unwrap().unwrap();
        assert_eq!(music.current_index, -1);
        assert_eq!(music.first_cue_index(), Some(5));
        assert!(!music.is_translated());
        assert!(!music.cues[0].is_translated());
        let copied = MusicCue { index: 0, start_seconds: 0.0, end_seconds: 1.0, original: "Same".into(), translation: "Same".into() };
        assert!(!copied.is_translated(), "translation copied from source is not a real translation");
    }

    #[test]
    fn music_event_without_object_or_fields_uses_defaults() {
        let music = parse_music_line(r#"{"event":"music","music":{}}"#).unwrap().unwrap();
        assert_eq!(music.current_index, -1);
        assert!(music.cues.is_empty());
        assert_eq!(music.valid_until_us, 0);
        assert!(!music.is_translated());
        assert!(parse_music_line(r#"{"event":"music"}"#).unwrap().is_none());
    }
}
