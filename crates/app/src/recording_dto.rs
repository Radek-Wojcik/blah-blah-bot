//! IPC payloads for recording control (mirrored in `ui/src/ipc/types.ts`).

use serde::{Deserialize, Serialize};

use crate::cycles::ReportChoice;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceKind {
    Microphone,
    Application,
    /// One browser tab, streamed by the extension.
    BrowserTab,
    /// The whole browser (Chrome): the fallback when single tabs cannot be captured.
    Browser,
    /// All system playback audio (excluding own process).
    System,
}

/// A source that can be recorded.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceInfo {
    pub id: String,
    pub kind: SourceKind,
    pub label: String,
    pub active: bool,
    /// True for recognized meeting applications and browsers.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub meeting_app: bool,
    /// A short explanation shown with the source, for example why the whole browser is on
    /// offer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
    /// The browser tab group of a tab (`Group 1`, ...).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
}

impl SourceInfo {
    pub fn new(id: String, kind: SourceKind, label: String, active: bool) -> Self {
        Self {
            id,
            kind,
            label,
            active,
            meeting_app: false,
            hint: None,
            group: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceStatus {
    Starting,
    Recording,
    Ended,
    Error,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ActiveSource {
    pub id: String,
    pub label: String,
    pub kind: SourceKind,
    pub status: SourceStatus,
    pub offset_ms: f64,
    pub level: f32,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub silent_warning: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RecordingStatus {
    Idle,
    Recording,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordingState {
    pub status: RecordingStatus,
    pub meeting_id: Option<String>,
    pub elapsed_ms: f64,
    pub sources: Vec<ActiveSource>,
    pub screenshot_count: u32,
    #[serde(default)]
    pub continuing: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cycle_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_name: Option<String>,
}

impl RecordingState {
    pub fn idle() -> Self {
        Self {
            status: RecordingStatus::Idle,
            meeting_id: None,
            elapsed_ms: 0.0,
            sources: Vec::new(),
            screenshot_count: 0,
            continuing: false,
            cycle_id: None,
            project_name: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordingLevelsDto {
    pub peak: f32,
    pub rms: f32,
    pub bars: [f32; 12],
    #[serde(default)]
    pub peak_hold: f32,
}

impl Default for RecordingLevelsDto {
    fn default() -> Self {
        Self {
            peak: 0.0,
            rms: 0.0,
            bars: [0.0; 12],
            peak_hold: 0.0,
        }
    }
}

impl From<recorder::AudioLevels> for RecordingLevelsDto {
    fn from(levels: recorder::AudioLevels) -> Self {
        Self {
            peak: levels.peak,
            rms: levels.rms,
            bars: levels.bars,
            peak_hold: levels.peak_hold,
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StartRecordingRequest {
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub source_ids: Vec<String>,
    /// The cycle and report mode of the recording. Required: without it (and without
    /// `use_last_report`) the recording does not start (`report_mode_required`).
    #[serde(default)]
    pub report: Option<ReportChoice>,
    /// For the widget and other quick starts: when `report` is absent, use what the last
    /// recording used (still checked against the cycle).
    #[serde(default)]
    pub use_last_report: bool,
    /// When true, tasks are not created/processed for this recording.
    #[serde(default)]
    pub skip_tasks: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContinueRecordingRequest {
    pub meeting_id: String,
    pub source_ids: Vec<String>,
    /// Must be `true` to safely abort an actively processing job for this meeting.
    #[serde(default)]
    pub abort_processing: bool,
}
