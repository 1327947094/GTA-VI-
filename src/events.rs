use crate::protocol::{AudioFormat, CaptionEvent, MusicState};
use serde::Serialize;

#[derive(Clone, Debug)]
pub enum AppEvent {
    WorkerStarting,
    WorkerReady { channels: Vec<String> },
    WorkerResources { loaded: u32, loading: u32, issues: Vec<String> },
    WorkerError(String),
    WorkerExited { detail: String },
    WorkerLog(String),
    Caption(Option<CaptionEvent>),
    /// `Some` is an upstream `music` snapshot; `None` clears the lyrics.
    Music(Option<MusicState>),
    AudioSent {
        #[allow(dead_code)]
        epoch: u64,
        #[allow(dead_code)]
        bytes: usize,
    },
    CaptureStarted { format: AudioFormat, bits: u16, float: bool, device_label: String },
    CaptureError(String),
}

#[derive(Clone, Debug, Serialize, Default)]
pub struct RuntimeStatus {
    pub worker: String,
    pub worker_detail: String,
    pub capture: String,
    pub device: String,
    pub audio_format: String,
    pub resources_loaded: u32,
    pub resources_total: u32,
    pub resources_issues: Vec<String>,
    pub caption_active: bool,
    pub source_kind: Option<String>,
    pub translation_available: bool,
    /// True while a valid music snapshot is active (cleared by `music:null`
    /// or by its `valid_until_us`). Independent from the caption state.
    pub music_active: bool,
    pub music_title: Option<String>,
    pub music_artist: Option<String>,
    pub music_current_index: Option<i64>,
    pub music_cues_count: u32,
    pub packets_sent: u64,
    pub last_error: Option<String>,
}
