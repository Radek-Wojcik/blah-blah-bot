//! Processing service: settings, the queue supervisor with its background driver, and the
//! views the UI shows (queue, transcript).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use queue::cleanup::AudioRetention;
use queue::gpu::{GpuSampler, Guard, GuardPolicy, NvmlSampler, OnUnavailable};
use queue::runner::{PipelineRunner, RunnerSettings};
use queue::voices::VoiceSettings;
use queue::worker::{self, JobOptions, ModelCacheState, WorkerConfig, WorkerEvent};
use queue::{GateDecision, GpuGate, Next, Stage, StepOutcome, Supervisor, STAGES};
use serde::{Deserialize, Serialize};
use speakers::Thresholds;
use store::{LlmKind, StageStatus, Store};
use tauri::{AppHandle, Emitter, Manager};

use crate::cycles::{PullLedger, RepoCycleSource};
use crate::downloads::{self, DownloadError, DownloadPhase, DownloadProgress, GEMMA_12B_MTP};
use crate::ipc::{IpcError, IpcResult};
use crate::llm::{self, LlmSettings};
use crate::secrets;
use crate::settings::{CycleRepoSetting, Unread};
use crate::setup;

type RepoList = Arc<dyn Fn() -> Vec<CycleRepoSetting> + Send + Sync>;
type MeetingRootFn = Arc<dyn Fn() -> PathBuf + Send + Sync>;

pub const EVENT_QUEUE: &str = "queue-changed";
pub const EVENT_MODELS_PROGRESS: &str = "models-progress";
pub const EVENT_MODELS_CHANGED: &str = "models-changed";
/// Progress of the optional search model of the knowledge base. An event of its own: the setup
/// and the model screens must not treat it as one of their downloads.
pub const EVENT_KNOWLEDGE_MODEL: &str = "knowledge-model-progress";
/// Progress of the processing environment set-up (`prepare_worker_env`).
pub const EVENT_SETUP_PROGRESS: &str = "setup-progress";
/// Progress of a model-file scan (`find_gguf_models`).
pub const EVENT_MODEL_SCAN_PROGRESS: &str = "model-scan-progress";

/// A stage that crashed this many times in a row is marked failed instead of retried.
const MAX_CRASHES: u32 = 3;
/// Pause between attempts while a job waits on a schedule or non-GPU blocker.
const WAIT_POLL: Duration = Duration::from_secs(5);
/// Faster poll interval while a job counts down an idle GPU period, so the counter updates
/// every second.
const GPU_WAIT_POLL: Duration = Duration::from_secs(1);
/// Minimum time between two queue events caused by progress lines.
const EVENT_THROTTLE: Duration = Duration::from_millis(250);
/// Finished or failed queue entries older than this are purged from the queue table.
pub const JOB_RETENTION_MS: i64 = 7 * 24 * 60 * 60 * 1000;
/// Interval between periodic queue-history cleanups.
const DAILY_PURGE_INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);

fn next_driver_poll(counting_down: bool, earliest_schedule_wait: Option<Duration>) -> Duration {
    let base = if counting_down {
        GPU_WAIT_POLL
    } else {
        WAIT_POLL
    };
    earliest_schedule_wait.map_or(base, |w| w.min(base))
}

// ----- settings ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProcessAfter {
    Ask,
    Now,
    Later,
}

/// What happens to the source audio once a meeting was processed successfully.
///
/// `KeepDays` is what older versions stored for "keep for N days". That option no longer
/// exists; the value is still read and counts as `Keep`, so audio that someone asked to keep
/// is never deleted by an upgrade. The next save writes `keep` or `delete`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RetentionMode {
    Keep,
    Delete,
    KeepDays,
}

/// The global "keep audio after processing" setting. Stored as `audioRetention.mode`; the
/// `days` field older versions wrote next to it is ignored.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RetentionSetting {
    pub mode: RetentionMode,
}

impl Default for RetentionSetting {
    fn default() -> Self {
        // Deleting the audio once processing succeeded is the default; the owner chose this.
        Self {
            mode: RetentionMode::Delete,
        }
    }
}

impl From<RetentionSetting> for AudioRetention {
    fn from(r: RetentionSetting) -> Self {
        match r.mode {
            RetentionMode::Delete => Self::Delete,
            RetentionMode::Keep | RetentionMode::KeepDays => Self::Keep,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ProcessingSettings {
    pub process_after_recording: ProcessAfter,
    pub audio_retention: RetentionSetting,
    pub gpu_idle_seconds: u64,
    pub gpu_max_util_percent: u32,
    pub uv_path: String,
    pub worker_dir: String,
    pub llama_server_path: String,
    pub models_dir: String,
    /// Optional path to a local vision GGUF file or folder.
    pub vision_model_path: String,
    /// Skip screenshot vision analysis during processing.
    pub skip_screenshot_analysis: bool,
    /// Voice matching: a match at or above this similarity names a voice automatically.
    pub voice_accept: f32,
    /// A match at or above this similarity is offered as a suggestion.
    pub voice_suggest: f32,
    /// An automatic match must beat the runner-up by this much.
    pub voice_margin: f32,
    /// Sample clips of voices nobody confirmed are deleted after this many days.
    pub clip_max_days: u32,
    /// Language-model backend of the extraction stages.
    pub llm: LlmSettings,
    /// Describe the screenshots of a meeting with the vision model. Off: the stage is skipped
    /// and the report is made without screenshot descriptions.
    pub describe_screenshots: bool,
    /// The user chose to go without reports: no language model is needed.
    pub skip_reports: bool,
    /// The first-run setup was completed. Changed only by `set_first_run_done`: a settings
    /// save keeps the stored value.
    pub first_run_done: bool,
    /// The one-time notice about a legacy Roaming `worker-venv` folder was dismissed.
    /// Changed only by `dismiss_legacy_venv_notice`: a settings save keeps the stored value.
    pub legacy_venv_notice_dismissed: bool,
    /// The user cancelled the automatic download of the draft model; it is not started again.
    /// Changed only by the draft download methods: a settings save keeps the stored value.
    pub draft_download_declined: bool,
    /// Filled when reading; ignored when saving.
    #[serde(skip_deserializing)]
    pub hf_token_set: bool,
}

impl Default for ProcessingSettings {
    fn default() -> Self {
        let policy = GuardPolicy::default();
        let voice = VoiceSettings::default();
        Self {
            process_after_recording: ProcessAfter::Ask,
            audio_retention: RetentionSetting::default(),
            gpu_idle_seconds: policy.idle_ms / 1000,
            gpu_max_util_percent: policy.max_util_percent,
            uv_path: String::new(),
            worker_dir: String::new(),
            llama_server_path: String::new(),
            models_dir: String::new(),
            vision_model_path: String::new(),
            skip_screenshot_analysis: false,
            voice_accept: voice.thresholds.accept,
            voice_suggest: voice.thresholds.suggest,
            voice_margin: voice.thresholds.margin,
            clip_max_days: voice.clip_max_days,
            llm: LlmSettings::default(),
            describe_screenshots: true,
            skip_reports: false,
            first_run_done: false,
            legacy_venv_notice_dismissed: false,
            draft_download_declined: false,
            hf_token_set: false,
        }
    }
}

impl ProcessingSettings {
    /// A missing file yields the defaults. One that cannot be understood is kept aside, one
    /// that cannot be read is not saved over; in both cases the audio is kept: the default of
    /// deleting it must not replace a choice that was lost.
    pub fn load(path: &Path) -> Self {
        match crate::settings::read_settings_file(path) {
            Ok(found) => return found.unwrap_or_default(),
            Err(Unread::Invalid(bytes)) => crate::settings::preserve_unreadable(path, &bytes),
            Err(Unread::Unavailable) => {}
        }
        Self {
            audio_retention: RetentionSetting {
                mode: RetentionMode::Keep,
            },
            ..Self::default()
        }
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        crate::settings::refuse_unavailable(path)?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_string_pretty(self).map_err(std::io::Error::other)?;
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, json)?;
        std::fs::rename(&tmp, path)
    }

    pub fn voice_settings(&self) -> VoiceSettings {
        VoiceSettings {
            thresholds: Thresholds {
                accept: self.voice_accept,
                suggest: self.voice_suggest,
                margin: self.voice_margin,
            },
            clip_max_days: self.clip_max_days,
            ..VoiceSettings::default()
        }
    }

    pub fn voice_settings_with_threshold(&self, speaker_threshold: f32) -> VoiceSettings {
        let mut voice = self.voice_settings();
        let accept = speaker_threshold.clamp(
            crate::settings::MIN_SPEAKER_RECOGNITION_THRESHOLD,
            crate::settings::MAX_SPEAKER_RECOGNITION_THRESHOLD,
        );
        voice.thresholds.accept = accept;
        voice.thresholds.suggest = voice.thresholds.suggest.min(accept);
        voice
    }

    fn guard_policy(&self) -> GuardPolicy {
        GuardPolicy {
            idle_ms: self.gpu_idle_seconds * 1000,
            max_util_percent: self.gpu_max_util_percent,
            on_unavailable: OnUnavailable::Block,
            ..GuardPolicy::default()
        }
    }
}

fn non_empty(s: &str) -> Option<PathBuf> {
    let t = s.trim();
    (!t.is_empty()).then(|| PathBuf::from(t))
}

/// The worker folder: the setting, then (development builds only) `BBB_WORKER_DIR`, then
/// `worker/` in the resource folder of the installation or next to the executable, and
/// (development builds only) in a parent folder of the executable. A release build looks
/// nowhere else, so a folder planted in a parent directory or in the environment is never run.
fn find_worker_dir(configured: &str, resource_dir: Option<&Path>) -> PathBuf {
    let env_override = std::env::var_os("BBB_WORKER_DIR");
    let exe_path = std::env::current_exe().ok();
    find_worker_dir_in(
        configured,
        resource_dir,
        env_override.as_deref(),
        exe_path.as_deref(),
        cfg!(debug_assertions),
    )
}

fn find_worker_dir_in(
    configured: &str,
    resource_dir: Option<&Path>,
    env_override: Option<&std::ffi::OsStr>,
    exe_path: Option<&Path>,
    is_debug: bool,
) -> PathBuf {
    if let Some(p) = non_empty(configured) {
        return p;
    }
    if is_debug {
        if let Some(p) = env_override.and_then(|v| non_empty(&v.to_string_lossy())) {
            return p;
        }
    }
    let is_worker = |d: &Path| d.join("pyproject.toml").is_file();
    if let Some(dir) = resource_dir {
        let candidate = dir.join("worker");
        if is_worker(&candidate) {
            return candidate;
        }
    }
    if let Some(exe) = exe_path {
        let reach = if is_debug { usize::MAX } else { 1 };
        for dir in exe.ancestors().skip(1).take(reach) {
            let candidate = dir.join("worker");
            if is_worker(&candidate) {
                return candidate;
            }
        }
    }
    PathBuf::from("worker")
}

/// The Python environment of the worker: `BBB_WORKER_ENV_DIR` (`shared`) when it is set to a folder
/// (a shared environment, used by the end-to-end tests so that none of them installs its own
/// copy), otherwise `worker-venv` in Local AppData.
/// The application builds its own environment from `uv`-managed CPython; a shared one is left
/// as it is.
fn managed_python_from(shared: Option<std::ffi::OsString>) -> bool {
    shared
        .and_then(|p| non_empty(&p.to_string_lossy()))
        .is_none()
}

fn env_dir_from(local_data_dir: &Path, shared: Option<std::ffi::OsString>) -> PathBuf {
    shared
        .and_then(|p| non_empty(&p.to_string_lossy()))
        .unwrap_or_else(|| local_data_dir.join("worker-venv"))
}

/// Dedicated `uv` cache folder under Local AppData (never `%TEMP%`).
fn uv_cache_dir_for(local_data_dir: &Path) -> PathBuf {
    local_data_dir.join("uv-cache")
}

/// Dedicated `uv` managed Python installation folder under Local AppData (never `%TEMP%`).
pub(crate) fn uv_python_dir_for(local_data_dir: &Path) -> PathBuf {
    local_data_dir.join("uv-python")
}

// ----- GPU gate with live settings -----------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QueueGpuOverrideDto {
    pub gpu_max_util_percent: u32,
    pub gpu_idle_seconds: u32,
}

/// The GPU gate, rebuilt when the thresholds in the settings or queue override change.
struct SettingsGate {
    settings: Arc<Mutex<ProcessingSettings>>,
    gpu_override: Arc<Mutex<Option<QueueGpuOverrideDto>>>,
    inner: Mutex<(NvmlSampler, Guard)>,
}

impl GpuGate for SettingsGate {
    fn check(&self, stage: Stage) -> GateDecision {
        let mut policy = match self.settings.lock() {
            Ok(s) => s.guard_policy(),
            Err(_) => return GateDecision::Wait("settings are unavailable".into()),
        };
        if let Ok(ovr) = self.gpu_override.lock() {
            if let Some(cfg) = *ovr {
                policy.max_util_percent = cfg.gpu_max_util_percent;
                policy.idle_ms = u64::from(cfg.gpu_idle_seconds) * 1000;
            }
        }
        let Ok(mut inner) = self.inner.lock() else {
            return GateDecision::Wait("internal error in the GPU guard".into());
        };
        if *inner.1.policy() != policy {
            inner.1 = Guard::new(policy);
        }
        let sample = inner.0.sample();
        inner.1.evaluate(sample.as_ref(), stage)
    }
}

// ----- views ----------------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StageView {
    pub stage: Stage,
    pub status: StageStatus,
    pub attempts: u32,
    pub error: Option<String>,
    /// Why a stage that is `done` did nothing (for example "the meeting has no cycle").
    pub note: Option<String>,
    pub fraction: Option<f64>,
    pub message: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum JobState {
    Queued,
    Waiting,
    Running,
    Paused,
    Failed,
    Done,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct JobView {
    pub meeting_id: String,
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_name: Option<String>,
    pub state: JobState,
    pub progress: f32,
    pub waiting_reason: Option<String>,
    /// 1-based position in the serial processing queue for active unscheduled jobs (1 = head).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub queue_position: Option<u32>,
    pub scheduled_unix_ms: Option<i64>,
    pub eta_seconds: Option<u64>,
    pub finished_unix_ms: Option<i64>,
    pub stages: Vec<StageView>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct QueueState {
    pub jobs: Vec<JobView>,
    pub gpu_override: Option<QueueGpuOverrideDto>,
}

pub type QueueView = QueueState;

#[derive(Debug, Clone)]
struct Live {
    stage: Stage,
    fraction: f64,
    message: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelStatus {
    pub key: String,
    pub label: String,
    pub cached: bool,
    pub status: ModelCacheState,
    pub gated: bool,
    pub size_mb: Option<u64>,
    /// A background download of this model is running (only set for the draft model, which
    /// starts by itself and so may be running before a screen is opened).
    pub downloading: bool,
}

const MODEL_INFO: [(&str, &str, bool); 3] = [
    (
        "whisper-turbo",
        "Whisper large-v3-turbo (speech recognition)",
        false,
    ),
    ("diarization", "pyannote community-1 (speakers)", true),
    ("vision", "Qwen3-VL 8B (screenshot description)", false),
];

/// The key of the small draft model that speeds up the default language model. The application
/// downloads it itself; the worker's model registry does not know it.
const DRAFT_KEY: &str = "gemma-mtp";
const DRAFT_LABEL: &str = "Faster summaries for Gemma 4 12B (optional, 444 MB, 12 GB GPU)";
/// The last progress message of a successful draft download.
const DRAFT_FINISHED: &str = "Finished";

/// Whether the draft model should be fetched without being asked for: reports are written by the
/// managed backend with the default model, and the user has not cancelled it before.
pub(crate) fn draft_wanted(s: &ProcessingSettings) -> bool {
    let model = Path::new(s.llm.managed.model_path.trim());
    !s.draft_download_declined
        && !s.skip_reports
        && s.llm.default_kind == LlmKind::Managed
        && model.file_name().is_some_and(|n| {
            n.to_string_lossy()
                .eq_ignore_ascii_case(crate::downloads::GEMMA_12B_Q4_K_M.file_name)
        })
        && model.is_file()
}

/// The free memory the worker asks for before it starts with the draft (`DRAFT_MIN_FREE_MIB` in
/// `worker/src/bbb_worker/llama.py`). A card with less than this in total never gets there.
const DRAFT_MIN_TOTAL_MIB: u64 = 10_300;

/// Whether the GPU is large enough to ever use the draft. An unknown size counts as too small.
fn gpu_can_use_draft(total_mib: Option<u64>) -> bool {
    total_mib.is_some_and(|total| total >= DRAFT_MIN_TOTAL_MIB)
}

/// Where the draft model is kept: with the other pinned downloads.
fn draft_model_path(local_data_dir: &Path) -> PathBuf {
    local_data_dir
        .join("downloads")
        .join(GEMMA_12B_MTP.file_name)
}

/// Whether a complete draft model is at `path`. The digest was checked when it was downloaded.
fn draft_present(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() == GEMMA_12B_MTP.size)
}

/// The pinned download of the draft model.
fn fetch_draft(
    download_dir: &Path,
    cancel: &Arc<AtomicBool>,
    on_progress: &mut dyn FnMut(DownloadProgress),
) -> Result<(), DownloadError> {
    downloads::download_pin(&GEMMA_12B_MTP, download_dir, cancel, on_progress).map(|_| ())
}

/// The state of the draft model download. One lock guards starting, cancelling and finishing.
#[derive(Default)]
struct DraftDownload {
    /// The cancel flag of the running download; `None` while none runs.
    running: Option<Arc<AtomicBool>>,
    /// The last download failed; it is not started by itself again before the next start.
    failed: bool,
}

/// Marks the draft download as over when dropped, also after a panic. The flag tells its own
/// run from a later one, which it must leave alone.
struct DraftRunning(Arc<Processing>, Arc<AtomicBool>);

impl Drop for DraftRunning {
    fn drop(&mut self) {
        let mut draft = self.0.draft.lock().unwrap_or_else(PoisonError::into_inner);
        if draft
            .running
            .as_ref()
            .is_some_and(|c| Arc::ptr_eq(c, &self.1))
        {
            draft.running = None;
        }
    }
}

/// The optional model of the knowledge base. It is not in `MODEL_INFO`: no processing step
/// needs it, the setup never asks for it and it is downloaded only from the knowledge screen.
const SEARCH_KEY: &str = "search";
/// Size of the files the worker fetches for it.
const SEARCH_SIZE_MB: u64 = 348;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchModelStatus {
    /// `None` while it cannot be checked (no processing environment yet).
    pub status: Option<ModelCacheState>,
    pub downloading: bool,
    pub size_mb: u64,
}

/// Fetches the search model. Never changes the environment: it is optional, so it must not
/// start an update that meeting processing would have to wait for.
fn fetch_search_model(
    cfg: &WorkerConfig,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(f64),
) -> Result<bool, queue::RunError> {
    // Released at once: the download takes its own use of the environment, and holding two
    // would block for good behind a waiting update.
    drop(worker::require_current_environment(cfg).map_err(|e| {
        tracing::info!(error = %e.message, "search model download not started");
        queue::RunError::new("update the environment first")
    })?);
    worker::ensure_models_cancellable(cfg, &[SEARCH_KEY], cancel, |ev| {
        if let WorkerEvent::Progress { fraction, .. } = ev {
            progress(*fraction);
        }
    })
}

/// Marks the search model download as over when dropped, also after a panic. The flag tells its
/// own run from a later one, which it must leave alone.
struct SearchDownloadRunning(Arc<Processing>, Arc<AtomicBool>);

impl Drop for SearchDownloadRunning {
    fn drop(&mut self) {
        let mut running = self
            .0
            .search_download
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if running.as_ref().is_some_and(|r| Arc::ptr_eq(r, &self.1)) {
            *running = None;
        }
    }
}

// ----- service --------------------------------------------------------------------------------

/// Clears a "busy" flag when dropped, so a panic in a background thread (or a failed thread
/// spawn) cannot leave a setup task stuck in the busy state until the application restarts.
pub(crate) struct BusyGuard {
    flag: Arc<AtomicBool>,
    /// Model keys published while the flag is set; cleared together with it.
    keys: Option<Arc<Mutex<Vec<String>>>>,
}

impl BusyGuard {
    /// Takes over a flag that the caller has already set.
    pub(crate) fn new(flag: &Arc<AtomicBool>) -> Self {
        Self {
            flag: flag.clone(),
            keys: None,
        }
    }

    fn with_keys(flag: &Arc<AtomicBool>, keys: &Arc<Mutex<Vec<String>>>) -> Self {
        Self {
            flag: flag.clone(),
            keys: Some(keys.clone()),
        }
    }
}

impl Drop for BusyGuard {
    fn drop(&mut self) {
        // Take the key list first and clear the flag and the keys under it, so a download
        // started meanwhile (which publishes its keys under the same lock) is never wiped.
        match &self.keys {
            Some(keys) => {
                let mut k = keys.lock().unwrap_or_else(|e| e.into_inner());
                self.flag.store(false, Ordering::SeqCst);
                k.clear();
            }
            None => self.flag.store(false, Ordering::SeqCst),
        }
    }
}

/// Clears the active media import cancellation slot when dropped, even on panic.
pub(crate) struct ImportCancelGuard {
    slot: Arc<Mutex<Option<Arc<AtomicBool>>>>,
    flag: Arc<AtomicBool>,
}

impl Drop for ImportCancelGuard {
    fn drop(&mut self) {
        let mut guard = self.slot.lock().unwrap_or_else(|e| e.into_inner());
        if guard.as_ref().is_some_and(|f| Arc::ptr_eq(f, &self.flag)) {
            *guard = None;
        }
    }
}

/// Side-effect hooks invoked by [`Processing`] (UI event emission and post-reduce actions).
/// Abstracted behind a trait so unit tests can construct [`Processing`] without a Tauri runtime.
pub trait ProcessingHooks: Send + Sync {
    fn emit_queue(&self, state: &QueueState);
    fn emit_models_progress(&self, payload: serde_json::Value);
    fn emit_models_changed(&self);
    fn emit_setup_progress(&self, payload: serde_json::Value);
    fn emit_model_scan_progress(&self, payload: serde_json::Value);
    fn on_reduce_completed(&self, meeting_id: &str);
    fn speaker_recognition_threshold(&self) -> f32;
    fn emit_knowledge_model(&self, _payload: serde_json::Value) {}
}

struct TauriProcessingHooks(AppHandle);

impl ProcessingHooks for TauriProcessingHooks {
    fn emit_queue(&self, state: &QueueState) {
        if let Err(e) = self.0.emit(EVENT_QUEUE, state) {
            tracing::warn!(error = %e, "could not emit the queue state");
        }
    }

    fn emit_models_progress(&self, payload: serde_json::Value) {
        let _ = self.0.emit(EVENT_MODELS_PROGRESS, payload);
    }

    fn emit_models_changed(&self) {
        let _ = self.0.emit(EVENT_MODELS_CHANGED, ());
    }

    fn emit_knowledge_model(&self, payload: serde_json::Value) {
        let _ = self.0.emit(EVENT_KNOWLEDGE_MODEL, payload);
    }

    fn emit_setup_progress(&self, payload: serde_json::Value) {
        let _ = self.0.emit(EVENT_SETUP_PROGRESS, payload);
    }

    fn emit_model_scan_progress(&self, payload: serde_json::Value) {
        let _ = self.0.emit(EVENT_MODEL_SCAN_PROGRESS, payload);
    }

    fn on_reduce_completed(&self, meeting_id: &str) {
        if let Some(state) = self.0.try_state::<crate::state::AppState>() {
            if let Err(e) = crate::briefing::auto_close_covered_topics(&state, meeting_id) {
                tracing::warn!(
                    meeting = %meeting_id,
                    error = %e,
                    "automatic topic closing failed"
                );
            }
            if let Err(e) = self.0.emit(crate::cycle_commands::EVENT_CYCLES, ()) {
                tracing::warn!(error = %e, "could not emit the projects change");
            }
            state.publishing().draft_completed(meeting_id);
            if let Err(e) = crate::local_export::auto_export_if_enabled(&state, meeting_id) {
                tracing::warn!(
                    meeting = %meeting_id,
                    error = %e,
                    "automatic local markdown export failed"
                );
            }
        }
    }

    fn speaker_recognition_threshold(&self) -> f32 {
        self.0
            .try_state::<crate::state::AppState>()
            .and_then(|s| s.settings().ok())
            .map(|s| s.speaker_recognition_threshold)
            .unwrap_or(crate::settings::DEFAULT_SPEAKER_RECOGNITION_THRESHOLD)
    }
}

#[cfg(test)]
struct NoopProcessingHooks;

#[cfg(test)]
impl ProcessingHooks for NoopProcessingHooks {
    fn emit_queue(&self, _state: &QueueState) {}
    fn emit_models_progress(&self, _payload: serde_json::Value) {}
    fn emit_models_changed(&self) {}
    fn emit_setup_progress(&self, _payload: serde_json::Value) {}
    fn emit_model_scan_progress(&self, _payload: serde_json::Value) {}
    fn on_reduce_completed(&self, _meeting_id: &str) {}
    fn speaker_recognition_threshold(&self) -> f32 {
        crate::settings::DEFAULT_SPEAKER_RECOGNITION_THRESHOLD
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TranscriptState {
    Missing,
    /// The file exists but is not JSON or has no segments.
    Invalid,
    Ok,
}

struct ReprocessProbe {
    /// Segment files the store knows about.
    total: usize,
    /// How many of them are still on disk.
    present: usize,
    transcript: TranscriptState,
}

impl ReprocessProbe {
    fn all_audio(&self) -> bool {
        self.total > 0 && self.present == self.total
    }
}

fn probe_reprocess_inputs(meeting_dir: &Path, segment_files: &[String]) -> ReprocessProbe {
    let files: Vec<&String> = segment_files.iter().filter(|f| !f.is_empty()).collect();
    let present = files
        .iter()
        .filter(|f| meeting_dir.join(f.as_str()).is_file())
        .count();
    let path = meeting_dir.join("work").join("transcript.json");
    let transcript = if !path.is_file() {
        TranscriptState::Missing
    } else {
        let usable = std::fs::read(&path)
            .ok()
            .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
            .and_then(|v| {
                v.get("segments")
                    .and_then(|s| s.as_array())
                    .map(|a| !a.is_empty())
            })
            .unwrap_or(false);
        if usable {
            TranscriptState::Ok
        } else {
            TranscriptState::Invalid
        }
    };
    ReprocessProbe {
        total: files.len(),
        present,
        transcript,
    }
}

pub struct Processing {
    hooks: Arc<dyn ProcessingHooks>,
    store: Arc<Mutex<Store>>,
    supervisor: Arc<Supervisor>,
    settings: Arc<Mutex<ProcessingSettings>>,
    gpu_override: Arc<Mutex<Option<QueueGpuOverrideDto>>>,
    had_active_jobs: AtomicBool,
    driver_wake: Arc<(Mutex<bool>, Condvar)>,
    settings_path: PathBuf,
    roaming_data_dir: PathBuf,
    local_data_dir: PathBuf,
    env_dir: PathBuf,
    uv_cache_dir: PathBuf,
    /// `false` with a shared environment (`BBB_WORKER_ENV_DIR`).
    managed_python: bool,
    /// The last model check that worked, shown while the environment is being updated.
    model_states: Mutex<HashMap<String, ModelCacheState>>,
    /// The folder the installer puts its resources in (the bundled `uv` and `worker/`).
    resource_dir: Option<PathBuf>,
    live: Arc<Mutex<HashMap<String, Live>>>,
    /// Which attempt of which job already pulled its cycle repository.
    pulls: PullLedger,
    meeting_root: MeetingRootFn,
    cycle_repos: RepoList,
    last_event: Mutex<Instant>,
    /// The last queue state sent to the UI, as JSON; unchanged states are not sent again.
    last_queue_json: Mutex<String>,
    driver_running: Arc<AtomicBool>,
    purge_thread_started: AtomicBool,
    models_busy: Arc<AtomicBool>,
    /// Keys of the models being downloaded while `models_busy` is set.
    models_active: Arc<Mutex<Vec<String>>>,
    models_cancel: Arc<AtomicBool>,
    /// Active media import cancellation flag, if an import is running.
    import_cancel: Arc<Mutex<Option<Arc<AtomicBool>>>>,
    /// The processing environment is being created (`prepare_worker_env`).
    env_busy: Arc<AtomicBool>,
    env_cancel: Arc<AtomicBool>,
    llama_busy: Arc<AtomicBool>,
    llama_cancel: Arc<AtomicBool>,
    llm_busy: Arc<AtomicBool>,
    llm_cancel: Arc<AtomicBool>,
    /// The draft model is fetched apart from `models_busy`: it starts by itself and must never
    /// hold back a job, a readiness check or another download.
    draft: Mutex<DraftDownload>,
    /// The cancel flag of a running download of the search model; its own, so that it never
    /// makes the setup wait for the models a meeting needs.
    search_download: Mutex<Option<Arc<AtomicBool>>>,
    scan_cancel: Arc<Mutex<Option<Arc<AtomicBool>>>>,
}

impl Processing {
    /// `meeting_root` is asked before every stage, so a changed recordings folder applies.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        app: AppHandle,
        store: Arc<Mutex<Store>>,
        roaming_data_dir: &Path,
        local_data_dir: &Path,
        config_dir: &Path,
        meeting_root: impl Fn() -> PathBuf + Send + Sync + 'static,
        cycle_repos: impl Fn() -> Vec<CycleRepoSetting> + Send + Sync + 'static,
        speaker_threshold: impl Fn() -> f32 + Send + Sync + 'static,
    ) -> Arc<Self> {
        let resource_dir = app.path().resource_dir().ok();
        tauri::Listener::listen(&app, crate::cycle_commands::EVENT_CYCLES, |_| {
            crate::cycles::invalidate_cycle_names_cache();
        });
        Self::new_with_hooks(
            Arc::new(TauriProcessingHooks(app)),
            store,
            roaming_data_dir,
            local_data_dir,
            config_dir,
            resource_dir,
            meeting_root,
            cycle_repos,
            speaker_threshold,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn new_with_hooks(
        hooks: Arc<dyn ProcessingHooks>,
        store: Arc<Mutex<Store>>,
        roaming_data_dir: &Path,
        local_data_dir: &Path,
        config_dir: &Path,
        resource_dir: Option<PathBuf>,
        meeting_root: impl Fn() -> PathBuf + Send + Sync + 'static,
        cycle_repos: impl Fn() -> Vec<CycleRepoSetting> + Send + Sync + 'static,
        speaker_threshold: impl Fn() -> f32 + Send + Sync + 'static,
    ) -> Arc<Self> {
        let settings_path = config_dir.join("processing.json");
        let settings = Arc::new(Mutex::new(ProcessingSettings::load(&settings_path)));
        let gpu_override: Arc<Mutex<Option<QueueGpuOverrideDto>>> = Arc::default();
        let shared_env = std::env::var_os("BBB_WORKER_ENV_DIR");
        let managed_python = managed_python_from(shared_env.clone());
        let env_dir = env_dir_from(local_data_dir, shared_env);
        let uv_cache_dir = uv_cache_dir_for(local_data_dir);
        let live: Arc<Mutex<HashMap<String, Live>>> = Arc::default();
        let meeting_root: MeetingRootFn = Arc::new(meeting_root);
        let cycle_repos: RepoList = Arc::new(cycle_repos);

        let runner_settings = {
            let settings = settings.clone();
            let env_dir = env_dir.clone();
            let uv_cache_dir = uv_cache_dir.clone();
            let uv_python_dir = uv_python_dir_for(local_data_dir);
            let resource_dir = resource_dir.clone();
            let meeting_root = meeting_root.clone();
            let llama_draft = draft_model_path(local_data_dir);
            move || {
                let s = settings.lock().map(|s| s.clone()).unwrap_or_default();
                RunnerSettings {
                    // The key is chosen by the runner from the options the stage runs with.
                    worker: WorkerConfig {
                        llama_draft: Some(llama_draft.clone()),
                        ..worker_config(
                            &s,
                            &env_dir,
                            &uv_cache_dir,
                            &uv_python_dir,
                            managed_python,
                            resource_dir.as_deref(),
                            None,
                        )
                    },
                    meeting_root: meeting_root(),
                    retention: s.audio_retention.into(),
                    reports_wanted: !s.skip_reports,
                    voice: s.voice_settings_with_threshold(speaker_threshold()),
                }
            }
        };

        // The runner reports progress through the service, which exists only afterwards.
        let progress_target: Arc<Mutex<Option<std::sync::Weak<Processing>>>> = Arc::default();
        let source_repos = cycle_repos.clone();
        let runner = PipelineRunner::new(store.clone(), runner_settings, {
            let target = progress_target.clone();
            let live = live.clone();
            move |meeting_id, stage, fraction, message| {
                let proc_ref = target.lock().ok().and_then(|t| t.as_ref()?.upgrade());
                if let Some(p) = &proc_ref {
                    if !p.supervisor.is_stage_active(meeting_id) {
                        return;
                    }
                }
                if let Ok(mut l) = live.lock() {
                    l.insert(
                        meeting_id.to_string(),
                        Live {
                            stage,
                            fraction,
                            message: message.to_string(),
                        },
                    );
                }
                if let Some(p) = proc_ref {
                    p.emit_queue_throttled();
                }
            }
        })
        .with_cycle_source(Arc::new(RepoCycleSource::new(move || source_repos())))
        .with_key_resolver(|options| llm::key_for(options, secrets::get));

        let gate = SettingsGate {
            settings: settings.clone(),
            gpu_override: gpu_override.clone(),
            inner: Mutex::new((
                NvmlSampler::new(),
                Guard::new(
                    settings
                        .lock()
                        .map(|s| s.guard_policy())
                        .unwrap_or_default(),
                ),
            )),
        };
        let supervisor = Arc::new(Supervisor::new(
            store.clone(),
            Arc::new(AppStageRunner {
                inner: runner,
                settings: settings.clone(),
            }),
            Arc::new(gate),
            MAX_CRASHES,
        ));

        let this = Arc::new(Self {
            hooks,
            store,
            supervisor,
            settings,
            gpu_override,
            had_active_jobs: AtomicBool::new(false),
            driver_wake: Arc::new((Mutex::new(false), Condvar::new())),
            settings_path,
            roaming_data_dir: roaming_data_dir.to_path_buf(),
            local_data_dir: local_data_dir.to_path_buf(),
            env_dir,
            uv_cache_dir,
            managed_python,
            model_states: Mutex::default(),
            resource_dir,
            live,
            pulls: PullLedger::default(),
            meeting_root,
            cycle_repos,
            last_event: Mutex::new(
                Instant::now()
                    .checked_sub(EVENT_THROTTLE)
                    .unwrap_or_else(Instant::now),
            ),
            last_queue_json: Mutex::new(String::new()),
            driver_running: Arc::default(),
            purge_thread_started: AtomicBool::new(false),
            models_busy: Arc::default(),
            models_active: Arc::default(),
            models_cancel: Arc::default(),
            import_cancel: Arc::default(),
            env_busy: Arc::default(),
            env_cancel: Arc::default(),
            llama_busy: Arc::default(),
            llama_cancel: Arc::default(),
            llm_busy: Arc::default(),
            llm_cancel: Arc::default(),
            draft: Mutex::default(),
            search_download: Mutex::default(),
            scan_cancel: Arc::default(),
        });
        if let Ok(mut t) = progress_target.lock() {
            *t = Some(Arc::downgrade(&this));
        }
        {
            let weak = Arc::downgrade(&this);
            this.supervisor.set_listener(move |_| {
                if let Some(p) = weak.upgrade() {
                    p.emit_queue();
                }
            });
        }
        this
    }

    #[cfg(test)]
    pub fn new_for_test(
        store: Arc<Mutex<Store>>,
        dir: &Path,
        runner: Arc<dyn queue::StageRunner>,
        gate: Arc<dyn GpuGate>,
    ) -> Arc<Self> {
        Self::new_for_test_with_repos(store, dir, runner, gate, Arc::new(Vec::new))
    }

    #[cfg(test)]
    pub fn new_for_test_with_repos(
        store: Arc<Mutex<Store>>,
        dir: &Path,
        runner: Arc<dyn queue::StageRunner>,
        gate: Arc<dyn GpuGate>,
        cycle_repos: RepoList,
    ) -> Arc<Self> {
        let hooks = Arc::new(NoopProcessingHooks);
        Self::new_for_test_with_hooks(hooks, store, dir, runner, gate, cycle_repos)
    }

    #[cfg(test)]
    fn new_for_test_with_hooks(
        hooks: Arc<dyn ProcessingHooks>,
        store: Arc<Mutex<Store>>,
        dir: &Path,
        runner: Arc<dyn queue::StageRunner>,
        gate: Arc<dyn GpuGate>,
        cycle_repos: RepoList,
    ) -> Arc<Self> {
        let settings_path = dir.join("processing.json");
        let settings = Arc::new(Mutex::new(ProcessingSettings::default()));
        let gpu_override: Arc<Mutex<Option<QueueGpuOverrideDto>>> = Arc::default();
        let supervisor = Arc::new(Supervisor::new(store.clone(), runner, gate, MAX_CRASHES));
        let root_buf = dir.to_path_buf();
        let this = Arc::new(Self {
            hooks,
            store,
            supervisor,
            settings,
            gpu_override,
            had_active_jobs: AtomicBool::new(false),
            driver_wake: Arc::new((Mutex::new(false), Condvar::new())),
            settings_path,
            roaming_data_dir: dir.join("roaming"),
            local_data_dir: dir.join("local"),
            env_dir: dir.join("local").join("worker-venv"),
            uv_cache_dir: dir.join("local").join("uv-cache"),
            managed_python: false,
            model_states: Mutex::default(),
            resource_dir: None,
            live: Arc::default(),
            pulls: PullLedger::default(),
            meeting_root: Arc::new(move || root_buf.clone()),
            cycle_repos,
            last_event: Mutex::new(
                Instant::now()
                    .checked_sub(EVENT_THROTTLE)
                    .unwrap_or_else(Instant::now),
            ),
            last_queue_json: Mutex::new(String::new()),
            driver_running: Arc::default(),
            purge_thread_started: AtomicBool::new(false),
            models_busy: Arc::default(),
            models_active: Arc::default(),
            models_cancel: Arc::default(),
            import_cancel: Arc::default(),
            env_busy: Arc::default(),
            env_cancel: Arc::default(),
            llama_busy: Arc::default(),
            llama_cancel: Arc::default(),
            llm_busy: Arc::default(),
            llm_cancel: Arc::default(),
            draft: Mutex::default(),
            search_download: Mutex::default(),
            scan_cancel: Arc::default(),
        });
        let weak = Arc::downgrade(&this);
        this.supervisor.set_listener(move |_| {
            if let Some(p) = weak.upgrade() {
                p.emit_queue();
            }
        });
        this
    }

    // ----- settings

    pub fn settings(&self) -> IpcResult<ProcessingSettings> {
        let mut s = self
            .settings
            .lock()
            .map_err(|_| IpcError::new("internal", "settings lock poisoned"))?
            .clone();
        s.hf_token_set = secrets::get(secrets::HF_TOKEN).is_some();
        // A key is stored for one host: the flags tell whether there is one for the
        // address in the settings now.
        let key_set = |kind| {
            s.llm
                .key_entry(kind)
                .is_some_and(|entry| secrets::get(&entry).is_some())
        };
        let (cloud_set, external_set) = (key_set(LlmKind::Cloud), key_set(LlmKind::External));
        s.llm.cloud_key_set = cloud_set;
        s.llm.external_key_set = external_set;
        s.llm.external_host_is_remote = s.llm.external_default_is_remote();
        Ok(s)
    }

    #[cfg(test)]
    pub fn save_settings(&self, new: ProcessingSettings) -> IpcResult<()> {
        self.save_settings_with_threshold(new, self.hooks.speaker_recognition_threshold())
    }

    pub fn save_settings_with_threshold(
        &self,
        new: ProcessingSettings,
        speaker_threshold: f32,
    ) -> IpcResult<()> {
        let mut current = self
            .settings
            .lock()
            .map_err(|_| IpcError::new("internal", "settings lock poisoned"))?;
        self.commit_settings(&mut current, new, speaker_threshold)
    }

    /// Reads the stored settings, applies `change` and saves the result while holding the
    /// settings lock, so concurrent updates cannot overwrite each other (no lost update).
    /// Like `save_settings`, it keeps the stored `first_run_done` and
    /// `legacy_venv_notice_dismissed`: those change only through their own methods.
    pub(crate) fn modify_settings(
        &self,
        change: impl FnOnce(&mut ProcessingSettings),
    ) -> IpcResult<()> {
        let mut current = self
            .settings
            .lock()
            .map_err(|_| IpcError::new("internal", "settings lock poisoned"))?;
        let mut next = current.clone();
        change(&mut next);
        self.commit_settings(
            &mut current,
            next,
            self.hooks.speaker_recognition_threshold(),
        )
    }

    fn commit_settings(
        &self,
        current: &mut ProcessingSettings,
        mut new: ProcessingSettings,
        speaker_threshold: f32,
    ) -> IpcResult<()> {
        if new.gpu_max_util_percent == 0 || new.gpu_max_util_percent > 100 {
            return Err(IpcError::new(
                "invalid",
                "the GPU utilization limit must be between 1 and 100",
            ));
        }
        new.llm.validate()?;
        let external_key_stored = new
            .llm
            .key_entry(LlmKind::External)
            .is_some_and(|entry| secrets::get(&entry).is_some());
        new.llm.check_external_key_transport(external_key_stored)?;
        let mut thresholds = new.voice_settings().thresholds;
        let accept = speaker_threshold.clamp(
            crate::settings::MIN_SPEAKER_RECOGNITION_THRESHOLD,
            crate::settings::MAX_SPEAKER_RECOGNITION_THRESHOLD,
        );
        let suggest_unchanged = (new.voice_suggest - current.voice_suggest).abs() < f32::EPSILON;
        thresholds.accept = if suggest_unchanged && new.voice_suggest > accept {
            // Do not block unrelated saves/setup steps when speaker_recognition_threshold was
            // lowered in Preferences below an existing voice_suggest.
            new.voice_suggest.clamp(0.0, 1.0)
        } else {
            accept
        };
        if !thresholds.is_valid() {
            return Err(IpcError::new(
                "invalid",
                "voice thresholds must satisfy 0 <= suggest <= auto-confirm threshold <= 1 and margin >= 0",
            ));
        }
        // A path that is run or read later is checked when it changes (an executable is never
        // taken on trust), and the setup flag is not the settings screen's to change.
        setup::validate_settings_paths(&new, current)
            .map_err(|p| IpcError::new(p.code, p.message))?;
        new.first_run_done = current.first_run_done;
        new.legacy_venv_notice_dismissed = current.legacy_venv_notice_dismissed;
        new.draft_download_declined = current.draft_download_declined;
        new.save(&self.settings_path)?;
        *current = new;
        Ok(())
    }

    /// Delete sample clips of confirmed meetings and of meetings past the clip limit.
    pub fn sweep_clips(&self, meeting_root: &Path, speaker_threshold: f32) {
        let days = self.settings.lock().map(|s| s.clip_max_days).unwrap_or(30);
        let Ok(store) = self.store.lock() else {
            return;
        };
        match queue::voices::sweep_clips(
            &store,
            meeting_root,
            days,
            queue::now_ms(),
            speaker_threshold,
        ) {
            Ok(0) => {}
            Ok(n) => tracing::info!(meetings = n, "deleted voice sample clips"),
            Err(e) => tracing::warn!(error = %e, "clip sweep failed"),
        }
    }

    pub(crate) fn worker_config(&self) -> WorkerConfig {
        let s = self.settings.lock().map(|s| s.clone()).unwrap_or_default();
        WorkerConfig {
            llama_draft: Some(draft_model_path(&self.local_data_dir)),
            ..worker_config(
                &s,
                &self.env_dir,
                &self.uv_cache_dir,
                &uv_python_dir_for(&self.local_data_dir),
                self.managed_python,
                self.resource_dir.as_deref(),
                None,
            )
        }
    }

    /// The settings as stored (without the flags filled in by [`Processing::settings`]).
    pub(crate) fn settings_snapshot(&self) -> ProcessingSettings {
        self.settings.lock().map(|s| s.clone()).unwrap_or_default()
    }

    pub(crate) fn roaming_data_dir(&self) -> &Path {
        &self.roaming_data_dir
    }

    pub(crate) fn local_data_dir(&self) -> &Path {
        &self.local_data_dir
    }

    pub(crate) fn env_dir(&self) -> &Path {
        &self.env_dir
    }

    pub(crate) fn uv_cache_dir(&self) -> &Path {
        &self.uv_cache_dir
    }

    pub(crate) fn uv_python_dir(&self) -> PathBuf {
        uv_python_dir_for(&self.local_data_dir)
    }

    pub(crate) fn resource_dir(&self) -> Option<&Path> {
        self.resource_dir.as_deref()
    }

    pub(crate) fn models_active_keys(&self) -> Vec<String> {
        self.models_active
            .lock()
            .map(|k| k.clone())
            .unwrap_or_default()
    }

    pub(crate) fn models_busy(&self) -> bool {
        self.models_busy.load(Ordering::SeqCst)
    }

    pub(crate) fn env_busy(&self) -> &Arc<AtomicBool> {
        &self.env_busy
    }

    pub(crate) fn env_cancel(&self) -> &Arc<AtomicBool> {
        &self.env_cancel
    }

    pub(crate) fn llama_busy(&self) -> &Arc<AtomicBool> {
        &self.llama_busy
    }

    pub(crate) fn llama_cancel(&self) -> &Arc<AtomicBool> {
        &self.llama_cancel
    }

    pub(crate) fn llm_busy(&self) -> &Arc<AtomicBool> {
        &self.llm_busy
    }

    pub(crate) fn llm_cancel(&self) -> &Arc<AtomicBool> {
        &self.llm_cancel
    }

    pub(crate) fn begin_model_scan(&self) -> Arc<AtomicBool> {
        let token = Arc::new(AtomicBool::new(false));
        if let Ok(mut slot) = self.scan_cancel.lock() {
            if let Some(prev) = slot.replace(token.clone()) {
                prev.store(true, Ordering::SeqCst);
            }
        }
        token
    }

    pub(crate) fn finish_model_scan(&self, token: &Arc<AtomicBool>) {
        if let Ok(mut slot) = self.scan_cancel.lock() {
            if slot.as_ref().is_some_and(|cur| Arc::ptr_eq(cur, token)) {
                *slot = None;
            }
        }
    }

    pub(crate) fn cancel_model_scan(&self) {
        if let Ok(slot) = self.scan_cancel.lock() {
            if let Some(flag) = slot.as_ref() {
                flag.store(true, Ordering::SeqCst);
            }
        }
    }

    pub(crate) fn cancel_setup_tasks(&self) {
        self.env_cancel.store(true, Ordering::SeqCst);
        self.llama_cancel.store(true, Ordering::SeqCst);
        self.llm_cancel.store(true, Ordering::SeqCst);
        self.models_cancel.store(true, Ordering::SeqCst);
        self.cancel_model_scan();
    }

    pub(crate) fn downloads_dir(&self) -> PathBuf {
        self.local_data_dir.join("downloads")
    }

    pub(crate) fn llama_server_dir(&self) -> PathBuf {
        self.local_data_dir
            .join("llama-server")
            .join(crate::downloads::LLAMA_SERVER_RELEASE)
    }

    pub(crate) fn set_llama_server_path(&self, path: &Path) -> IpcResult<()> {
        let value = path.to_string_lossy().into_owned();
        self.modify_settings(|s| s.llama_server_path = value)
    }

    pub(crate) fn emit_setup_event(&self, event: setup::SetupProgressEvent) {
        if let Ok(payload) = serde_json::to_value(event) {
            self.hooks.emit_setup_progress(payload);
        }
    }

    pub(crate) fn emit_model_scan_progress(&self, event: &setup::ModelScanProgress) {
        if let Ok(payload) = serde_json::to_value(event) {
            self.hooks.emit_model_scan_progress(payload);
        }
    }

    /// Records that the first-run setup was completed (or is to be run again).
    pub fn set_first_run_done(&self, done: bool) -> IpcResult<()> {
        let mut guard = self.settings.lock().map_err(poisoned)?;
        let mut next = guard.clone();
        next.first_run_done = done;
        next.save(&self.settings_path)?;
        *guard = next;
        Ok(())
    }

    /// Marks the one-time notice about a legacy Roaming `worker-venv` folder as dismissed.
    pub fn dismiss_legacy_venv_notice(&self) -> IpcResult<()> {
        let mut guard = self.settings.lock().map_err(poisoned)?;
        let mut next = guard.clone();
        next.legacy_venv_notice_dismissed = true;
        next.save(&self.settings_path)?;
        *guard = next;
        Ok(())
    }

    fn set_draft_declined(&self, declined: bool) -> IpcResult<()> {
        let mut guard = self.settings.lock().map_err(poisoned)?;
        let mut next = guard.clone();
        next.draft_download_declined = declined;
        next.save(&self.settings_path)?;
        *guard = next;
        Ok(())
    }

    /// The language-model settings, for choosing a backend and the cloud dialog.
    pub fn llm_settings(&self) -> IpcResult<LlmSettings> {
        Ok(self.settings.lock().map_err(poisoned)?.llm.clone())
    }

    // ----- queue

    fn wake_driver(self: &Arc<Self>) {
        if let Ok(mut notified) = self.driver_wake.0.lock() {
            *notified = true;
            self.driver_wake.1.notify_all();
        }
        self.kick();
    }

    fn wait_driver_poll(&self, timeout: Duration) {
        let Ok(mut guard) = self.driver_wake.0.lock() else {
            std::thread::sleep(timeout);
            return;
        };
        if *guard {
            *guard = false;
            return;
        }
        if let Ok((mut g, _)) = self.driver_wake.1.wait_timeout(guard, timeout) {
            *g = false;
        }
    }

    /// Resume jobs interrupted by a crash or exit, purge expired queue entries, and start the
    /// daily cleanup schedule. Call once at start.
    pub fn resume_interrupted(self: &Arc<Self>) {
        self.purge_expired_jobs();
        self.start_daily_purge();
        match self.supervisor.recover() {
            Ok(v) if !v.is_empty() => {
                tracing::warn!(count = v.len(), "resuming interrupted processing");
                self.kick();
            }
            Ok(_) => {
                if self.has_runnable() {
                    self.kick();
                }
            }
            Err(e) => tracing::error!(error = %e, "could not recover the queue"),
        }
    }

    /// Remove finished or failed job rows older than 7 days from the queue table (meetings,
    /// recording files, and drafts are never touched). Returns the number of rows removed.
    pub fn purge_expired_jobs(&self) -> usize {
        self.purge_expired_jobs_at(queue::now_ms())
    }

    /// Same as [`Self::purge_expired_jobs`], using an explicit timestamp for deterministic tests.
    pub fn purge_expired_jobs_at(&self, now_ms: i64) -> usize {
        let cutoff = now_ms.saturating_sub(JOB_RETENTION_MS);
        let deleted = match self.store.lock() {
            Ok(store) => match store.purge_expired_jobs(cutoff) {
                Ok(n) => n,
                Err(e) => {
                    tracing::error!(error = %e, "could not purge expired queue jobs");
                    return 0;
                }
            },
            Err(_) => return 0,
        };
        if deleted > 0 {
            tracing::info!(count = deleted, "purged expired queue jobs");
            self.emit_queue();
        }
        deleted
    }

    /// Start the once-a-day cleanup thread if it is not already running.
    fn start_daily_purge(self: &Arc<Self>) {
        if self.purge_thread_started.swap(true, Ordering::SeqCst) {
            return;
        }
        let weak = Arc::downgrade(self);
        if let Err(e) = std::thread::Builder::new()
            .name("queue-purge".into())
            .spawn(move || Self::daily_purge_loop(weak, DAILY_PURGE_INTERVAL, queue::now_ms))
        {
            tracing::error!(error = %e, "could not start the daily queue purge thread");
            self.purge_thread_started.store(false, Ordering::SeqCst);
        }
    }

    fn daily_purge_loop(weak: std::sync::Weak<Self>, interval: Duration, clock: impl Fn() -> i64) {
        loop {
            std::thread::sleep(interval);
            let Some(this) = weak.upgrade() else {
                break;
            };
            this.purge_expired_jobs_at(clock());
        }
    }

    pub fn process(self: &Arc<Self>, meeting_id: &str, options: JobOptions) -> IpcResult<()> {
        self.process_scheduled(meeting_id, options, None)
    }

    /// [`Processing::process`] with a start time, stored before the driver is woken so that
    /// a job meant for later does not start at once.
    fn process_scheduled(
        self: &Arc<Self>,
        meeting_id: &str,
        mut options: JobOptions,
        scheduled_unix_ms: Option<i64>,
    ) -> IpcResult<()> {
        let llm_settings = self.llm_settings()?;
        let (state, meeting_dir_rel, segment_files, needs_reprocess) = {
            let store = self.store.lock().map_err(poisoned)?;
            let details = store
                .get_meeting(meeting_id)?
                .ok_or_else(|| IpcError::new("not_found", "meeting not found"))?;
            apply_project_prefs_to_job_options(&store, meeting_id, &llm_settings, &mut options)?;
            let needs_reprocess = store.meeting_needs_reprocess(meeting_id).unwrap_or(false);
            let segs: Vec<String> = details.segments.into_iter().map(|s| s.file).collect();
            (
                details.meeting.state,
                details.meeting.dir,
                segs,
                needs_reprocess,
            )
        };
        if !matches!(
            state,
            store::MeetingState::Stopped | store::MeetingState::Recovered
        ) {
            return Err(IpcError::new(
                "invalid_state",
                "only a finished recording can be processed",
            ));
        }
        let mut options = options;
        options.skip_vision = should_skip_vision(&self.settings_snapshot());
        let json = serde_json::to_string(&options).unwrap_or_else(|_| "{}".into());
        // File-system and settings reads happen before the store lock is taken.
        let meeting_dir = (self.meeting_root)().join(&meeting_dir_rel);
        let probe = probe_reprocess_inputs(&meeting_dir, &segment_files);
        // When (re)processing a meeting that already has results:
        // - All source audio on disk, or a continuation was recorded: replace the completed job so
        //   the full pipeline runs on the audio (a continuation needs the part-1 audio too, or the
        //   new transcript would lose the first part, so that case is refused).
        // - Audio gone or only partly there, but a usable `work/transcript.json`: keep the audio
        //   stages done and re-run vision/extract/reduce on the kept transcript.
        let mut reprocessed_from_transcript = false;
        if needs_reprocess && probe.transcript != TranscriptState::Missing && !probe.all_audio() {
            return Err(IpcError::new(
                "audio_incomplete",
                "The audio of the earlier recording is no longer on disk, so the meeting cannot be \
                 transcribed again together with the continuation",
            ));
        }
        if !needs_reprocess
            && probe.transcript == TranscriptState::Invalid
            && probe.present == 0
            && probe.total > 0
        {
            return Err(IpcError::new(
                "transcript_invalid",
                "The saved transcript is damaged and the audio was deleted, so the meeting cannot be processed again",
            ));
        }
        let keep_transcript =
            !needs_reprocess && probe.transcript == TranscriptState::Ok && !probe.all_audio();
        {
            let store = self.store.lock().map_err(poisoned)?;
            match store.get_job(meeting_id)? {
                Some(existing) => {
                    let all_done = existing
                        .stages
                        .iter()
                        .all(|s| s.status == StageStatus::Done);
                    if all_done {
                        if keep_transcript {
                            let now = queue::now_ms();
                            store.set_job_options(meeting_id, &json, now)?;
                            store.set_job_dismissed(meeting_id, false)?;
                            store.set_job_paused(meeting_id, false, now)?;
                            for st in [Stage::Vision, Stage::Extract, Stage::Reduce] {
                                store.set_stage_status(
                                    meeting_id,
                                    st.as_str(),
                                    StageStatus::Pending,
                                    None,
                                    now,
                                )?;
                            }
                            reprocessed_from_transcript = true;
                        } else {
                            store.delete_job(meeting_id)?;
                        }
                    }
                }
                None if keep_transcript && probe.present == 0 => {
                    // The job row was purged and the audio deleted: rebuild a job whose audio
                    // stages are already done so only the report stages run.
                    let names: Vec<&str> = STAGES.iter().map(|s| s.as_str()).collect();
                    let now = queue::now_ms();
                    if store.create_job(meeting_id, &names, &json, now)? {
                        for st in [
                            Stage::Asr,
                            Stage::Diarize,
                            Stage::Merge,
                            Stage::SpeakerId,
                            Stage::Clips,
                            Stage::AudioCleanup,
                        ] {
                            store.mark_stage_skipped(
                                meeting_id,
                                st.as_str(),
                                "kept from the previous run (audio deleted)",
                                now,
                            )?;
                        }
                    }
                    reprocessed_from_transcript = true;
                }
                None => {}
            }
        }
        let created = if reprocessed_from_transcript {
            false
        } else {
            self.supervisor
                .enqueue(meeting_id, &json)
                .map_err(|e| IpcError::new("internal", e.to_string()))?
        };
        if !created && !reprocessed_from_transcript {
            let never_started = {
                let store = self.store.lock().map_err(poisoned)?;
                let never = store
                    .get_job(meeting_id)?
                    .is_some_and(|j| j.stages.iter().all(|s| s.attempts == 0));
                if never {
                    store.set_job_options(meeting_id, &json, queue::now_ms())?;
                    store.set_job_dismissed(meeting_id, false)?;
                }
                never
            };
            if !never_started {
                // One lock for the whole update: nothing can see the job half refreshed.
                let skip = should_skip_vision(&self.settings_snapshot());
                let store = self.store.lock().map_err(poisoned)?;
                apply_llm_to_job(&store, meeting_id, &options)?;
                set_skip_vision(&store, meeting_id, skip)?;
                store.set_job_dismissed(meeting_id, false)?;
            }
            // If a previous auto-process attempt persisted a failed job, reset failed stages so
            // manual "Process now" can run it.
            self.supervisor
                .retry(meeting_id)
                .map_err(|e| IpcError::new("internal", e.to_string()))?;
        }
        if scheduled_unix_ms.is_some() {
            self.supervisor
                .set_schedule(meeting_id, scheduled_unix_ms)
                .map_err(|e| IpcError::new("internal", e.to_string()))?;
        }
        self.had_active_jobs.store(true, Ordering::SeqCst);
        self.emit_queue();
        self.wake_driver();
        Ok(())
    }

    /// Persist an automatic-processing failure as a failed job in the store so it remains visible
    /// in Queue and Meetings even when all windows are hidden or closed at stop time.
    /// Does nothing if a job already exists for the meeting (e.g. manually enqueued).
    fn record_auto_process_failure(&self, meeting_id: &str, options: &JobOptions, message: &str) {
        let json = serde_json::to_string(options).unwrap_or_else(|_| "{}".into());
        let names: Vec<&str> = queue::STAGES.iter().map(|s| s.as_str()).collect();
        let now = queue::now_ms();
        let persisted = match self.store.lock() {
            Ok(store) => {
                if store.get_meeting(meeting_id).ok().flatten().is_none()
                    || store.get_job(meeting_id).ok().flatten().is_some()
                {
                    false
                } else {
                    match store.create_job(meeting_id, &names, &json, now) {
                        Ok(true) => store
                            .set_stage_status(
                                meeting_id,
                                queue::STAGES[0].as_str(),
                                StageStatus::Failed,
                                Some(message),
                                now,
                            )
                            .is_ok(),
                        _ => false,
                    }
                }
            }
            Err(_) => false,
        };
        if persisted {
            self.emit_queue();
        }
    }

    /// Decide how the processing queue must change before a continuation recording starts into
    /// `meeting_id`. Read-only: nothing is removed or aborted here, so a recording that fails
    /// to start leaves the queue untouched. Call [`Processing::commit_continuation`] once the
    /// recording is running.
    /// - Queued (not started) or failed and stopped: the job is dropped on commit.
    /// - Actively processing: returns `processing_active` unless `abort_processing` is true.
    /// - Already processed: results stay visible until reprocessed.
    pub fn prepare_for_continuation(
        &self,
        meeting_root: &Path,
        meeting_id: &str,
        abort_processing: bool,
    ) -> IpcResult<crate::recording::ContinuationAction> {
        use crate::recording::ContinuationAction;

        // One snapshot under one lock: the decision below never mixes two reads.
        let (job, results_dir) = {
            let store = self.store.lock().map_err(poisoned)?;
            let job = store.get_job(meeting_id)?;
            let dir = store
                .get_meeting(meeting_id)?
                .map(|d| meeting_root.join(d.meeting.dir));
            (job, dir)
        };
        let Some(job) = job else {
            // A draft or transcript may exist on disk even when the job was purged.
            let has_results = results_dir.is_some_and(|d| {
                d.join("work").join("draft.json").is_file()
                    || d.join("work").join("transcript.json").is_file()
            });
            return Ok(if has_results {
                ContinuationAction::AlreadyProcessed
            } else {
                ContinuationAction::None
            });
        };
        if job.stages.iter().all(|s| s.status == StageStatus::Pending) {
            return Ok(ContinuationAction::RemovedQueued);
        }
        if job.stages.iter().all(|s| s.status == StageStatus::Done) {
            return Ok(ContinuationAction::AlreadyProcessed);
        }
        let any_failed = job.stages.iter().any(|s| s.status == StageStatus::Failed);
        let any_running = job.stages.iter().any(|s| s.status == StageStatus::Running);
        if any_failed && !any_running {
            // A stopped failed job: removed so the meeting is processed cleanly afterwards.
            return Ok(ContinuationAction::RemovedQueued);
        }
        // Actively processing (running or mid-pipeline between stages).
        if !abort_processing {
            return Err(IpcError::new(
                "processing_active",
                "Stop processing and continue recording?",
            ));
        }
        Ok(ContinuationAction::AbortedProcessing)
    }

    /// Apply the queue change planned by [`Processing::prepare_for_continuation`] after the
    /// continuation recording has started. Aborting waits for a running stage to exit and
    /// holds the supervisor's run lock, so no stage can start while the job is removed.
    pub fn commit_continuation(
        &self,
        meeting_id: &str,
        action: crate::recording::ContinuationAction,
    ) -> IpcResult<()> {
        use crate::recording::ContinuationAction;

        // Mark the meeting for reprocessing now, not only at stop: after a crash during the
        // continuation the combined audio must still be processable (a published draft is
        // read-only otherwise).
        {
            let store = self.store.lock().map_err(poisoned)?;
            if action == ContinuationAction::AlreadyProcessed
                || crate::draft_commands::ensure_draft_unlocked(&store, meeting_id).is_err()
            {
                store.set_meeting_needs_reprocess(meeting_id, true)?;
            }
        }
        if matches!(
            action,
            ContinuationAction::RemovedQueued | ContinuationAction::AbortedProcessing
        ) {
            self.supervisor
                .abort_job(meeting_id)
                .map_err(|e| IpcError::new("internal", e.to_string()))?;
            self.emit_queue();
        }
        Ok(())
    }

    /// Post-stop handling when a continuation recording stops.
    pub fn finish_continuation_stop<F, R>(
        self: &Arc<Self>,
        meeting_id: &str,
        action: crate::recording::ContinuationAction,
        key_present: F,
        check_ready: R,
    ) -> IpcResult<bool>
    where
        F: Fn(&str) -> bool,
        R: FnOnce(&JobOptions) -> IpcResult<()>,
    {
        use crate::recording::ContinuationAction;

        match action {
            ContinuationAction::AlreadyProcessed => {
                let settings_snap = self.settings_snapshot();
                {
                    let store = self.store.lock().map_err(poisoned)?;
                    store.set_meeting_needs_reprocess(meeting_id, true)?;
                    if settings_snap.process_after_recording == ProcessAfter::Now {
                        // Drop the old finished job only; a job that is not fully done (for
                        // example one started by hand meanwhile) must not be touched.
                        let finished = store.get_job(meeting_id)?.is_some_and(|j| {
                            j.stages.iter().all(|s| s.status == StageStatus::Done)
                        });
                        if finished {
                            store.delete_job(meeting_id)?;
                        }
                    }
                }
                if settings_snap.process_after_recording == ProcessAfter::Now {
                    self.auto_process_after_stop_inner(meeting_id, false, key_present, check_ready)
                } else {
                    self.emit_queue();
                    Ok(false)
                }
            }
            ContinuationAction::AbortedProcessing | ContinuationAction::RemovedQueued => {
                // The abort started at the beginning of the continuation may still be running,
                // or may have failed; repeating it is safe and makes sure the old job is gone
                // before the combined recording is enqueued.
                self.supervisor
                    .abort_job(meeting_id)
                    .map_err(|e| IpcError::new("internal", e.to_string()))?;
                // Earlier results (a draft on disk) lock the meeting against processing
                // unless it is marked for reprocessing.
                {
                    let store = self.store.lock().map_err(poisoned)?;
                    if crate::draft_commands::ensure_draft_unlocked(&store, meeting_id).is_err() {
                        store.set_meeting_needs_reprocess(meeting_id, true)?;
                    }
                }
                // After an aborted run, reprocess the combined recording from scratch.
                let force_now = action == ContinuationAction::AbortedProcessing;
                self.auto_process_after_stop_inner(meeting_id, force_now, key_present, check_ready)
            }
            ContinuationAction::None => {
                self.auto_process_after_stop_inner(meeting_id, false, key_present, check_ready)
            }
        }
    }

    /// Automatically enqueue a stopped recording when `process_after_recording == ProcessAfter::Now`.
    ///
    /// Idempotent: if a job already exists for `meeting_id`, returns `Ok(false)` without modifying
    /// it. When automatic processing applies (setting is `Now` and the finished recording belongs
    /// to a project) but cannot start, persists a failed job in the store so the error stays
    /// visible in Queue/Meetings even if all windows are hidden, and returns `Err(e)`.
    pub fn auto_process_after_stop<F, R>(
        self: &Arc<Self>,
        meeting_id: &str,
        key_present: F,
        check_ready: R,
    ) -> IpcResult<bool>
    where
        F: Fn(&str) -> bool,
        R: FnOnce(&JobOptions) -> IpcResult<()>,
    {
        self.auto_process_after_stop_inner(meeting_id, false, key_present, check_ready)
    }

    fn auto_process_after_stop_inner<F, R>(
        self: &Arc<Self>,
        meeting_id: &str,
        force_now: bool,
        key_present: F,
        check_ready: R,
    ) -> IpcResult<bool>
    where
        F: Fn(&str) -> bool,
        R: FnOnce(&JobOptions) -> IpcResult<()>,
    {
        let settings_snap = self.settings_snapshot();
        if !force_now && settings_snap.process_after_recording != ProcessAfter::Now {
            return Ok(false);
        }
        let llm_settings = &settings_snap.llm;
        let mut job = JobOptions {
            skip_vision: should_skip_vision(&settings_snap),
            ..JobOptions::default()
        };
        let plan_err = {
            let store = self.store.lock().map_err(poisoned)?;
            if store.get_job(meeting_id)?.is_some() {
                return Ok(false);
            }
            let has_project = store
                .get_report_settings(meeting_id)?
                .and_then(|r| r.cycle_id)
                .is_some_and(|c| !c.trim().is_empty());
            if !has_project {
                tracing::info!(
                    meeting = %meeting_id,
                    "skipping automatic processing: recording has no project"
                );
                return Ok(false);
            }
            let details = store
                .get_meeting(meeting_id)?
                .ok_or_else(|| IpcError::new("not_found", "meeting not found"))?;
            if !matches!(
                details.meeting.state,
                store::MeetingState::Stopped | store::MeetingState::Recovered
            ) {
                return Err(IpcError::new(
                    "invalid_state",
                    "only a finished recording can be processed",
                ));
            }
            let mut first_err: Option<IpcError> = None;
            let needs_reprocess = store.meeting_needs_reprocess(meeting_id).unwrap_or(false);
            if !needs_reprocess {
                if let Err(e) = crate::draft_commands::ensure_draft_unlocked(&store, meeting_id) {
                    first_err = Some(e);
                }
            }
            if first_err.is_none() {
                match llm::choose_llm(&store, meeting_id, llm_settings, None, &key_present) {
                    Ok(chosen) => job.llm = chosen,
                    Err(e) => first_err = Some(e),
                }
            }
            // Apply project preferences even if LLM selection failed (e.g. missing API key) so a
            // persisted failed job still carries project-derived options.
            if let Err(e) =
                apply_project_prefs_to_job_options(&store, meeting_id, llm_settings, &mut job)
            {
                if first_err.is_none() {
                    first_err = Some(e);
                }
            }
            first_err
        };
        if let Some(err) = plan_err {
            self.record_auto_process_failure(meeting_id, &job, &err.message);
            return Err(err);
        }
        if let Err(err) = check_ready(&job) {
            // If a manual Process succeeded while readiness was being checked, do not report a
            // false failure or overwrite the existing job.
            if self
                .store
                .lock()
                .map_err(poisoned)?
                .get_job(meeting_id)?
                .is_some()
            {
                return Ok(false);
            }
            self.record_auto_process_failure(meeting_id, &job, &err.message);
            return Err(err);
        }
        let json = serde_json::to_string(&job).unwrap_or_else(|_| "{}".into());
        let names: Vec<&str> = queue::STAGES.iter().map(|s| s.as_str()).collect();
        let created = {
            let store = self.store.lock().map_err(poisoned)?;
            if store.get_job(meeting_id)?.is_some() {
                return Ok(false);
            }
            store
                .create_job(meeting_id, &names, &json, queue::now_ms())
                .map_err(|e| IpcError::new("internal", e.to_string()))?
        };
        if !created {
            return Ok(false);
        }
        self.had_active_jobs.store(true, Ordering::SeqCst);
        self.emit_queue();
        self.wake_driver();
        Ok(true)
    }

    /// Queue a freshly imported meeting. A backend that cannot be used (no cloud key, no
    /// confirmation) is recorded as a failed job, as after a recording: going on without it
    /// would skip the report and delete the imported audio.
    pub fn enqueue_imported<F>(
        self: &Arc<Self>,
        meeting_id: &str,
        mut options: JobOptions,
        process_now: bool,
        key_present: F,
    ) -> IpcResult<()>
    where
        F: Fn(&str) -> bool,
    {
        let llm_settings = self.llm_settings()?;
        let refused = {
            let store = self.store.lock().map_err(poisoned)?;
            let refused =
                match llm::choose_llm(&store, meeting_id, &llm_settings, None, &key_present) {
                    Ok(chosen) => {
                        options.llm = chosen;
                        None
                    }
                    Err(e) => Some(e),
                };
            apply_project_prefs_to_job_options(&store, meeting_id, &llm_settings, &mut options)?;
            refused
        };
        if let Some(err) = refused {
            self.record_auto_process_failure(meeting_id, &options, &err.message);
            return Ok(());
        }
        if process_now {
            self.process(meeting_id, options)
        } else {
            self.enqueue_only(meeting_id, options)
        }
    }

    /// Enqueue a processing job without immediately kicking the background driver.
    pub fn enqueue_only(&self, meeting_id: &str, mut options: JobOptions) -> IpcResult<()> {
        let llm_settings = self.llm_settings()?;
        let state = {
            let store = self.store.lock().map_err(poisoned)?;
            let details = store
                .get_meeting(meeting_id)?
                .ok_or_else(|| IpcError::new("not_found", "meeting not found"))?;
            apply_project_prefs_to_job_options(&store, meeting_id, &llm_settings, &mut options)?;
            details.meeting.state
        };
        if !matches!(
            state,
            store::MeetingState::Stopped | store::MeetingState::Recovered
        ) {
            return Err(IpcError::new(
                "invalid_state",
                "only a finished recording can be processed",
            ));
        }
        options.skip_vision = should_skip_vision(&self.settings_snapshot());
        let json = serde_json::to_string(&options).unwrap_or_else(|_| "{}".into());
        let created = self
            .supervisor
            .enqueue(meeting_id, &json)
            .map_err(|e| IpcError::new("internal", e.to_string()))?;
        if !created {
            self.apply_llm_to_existing_job(meeting_id, &options)?;
            let store = self.store.lock().map_err(poisoned)?;
            store.set_job_dismissed(meeting_id, false)?;
        }
        self.had_active_jobs.store(true, Ordering::SeqCst);
        self.emit_queue();
        Ok(())
    }

    pub fn set_gpu_override(
        self: &Arc<Self>,
        override_cfg: Option<QueueGpuOverrideDto>,
    ) -> IpcResult<QueueState> {
        if let Some(cfg) = &override_cfg {
            if cfg.gpu_max_util_percent == 0 || cfg.gpu_max_util_percent > 100 {
                return Err(IpcError::new(
                    "invalid",
                    "the GPU utilization limit must be between 1 and 100",
                ));
            }
        }
        *self.gpu_override.lock().map_err(poisoned)? = override_cfg;
        if self.has_runnable() {
            self.had_active_jobs.store(true, Ordering::SeqCst);
        }
        self.emit_queue();
        if override_cfg.is_some() && self.has_runnable() {
            self.wake_driver();
        }
        self.queue_state()
    }

    /// Force a job to the front of the queue. A meeting without a job first gets one planned
    /// like "Process" (see [`Processing::ensure_job_exists`]).
    pub fn force_process_with<F, R>(
        self: &Arc<Self>,
        meeting_id: &str,
        key_present: F,
        check_ready: R,
    ) -> IpcResult<JobView>
    where
        F: Fn(&str) -> bool,
        R: FnOnce(&JobOptions) -> IpcResult<()>,
    {
        self.ensure_job_exists(meeting_id, None, key_present, check_ready)?;
        self.supervisor
            .resume_job(meeting_id)
            .map_err(|e| IpcError::new("internal", e.to_string()))?;
        self.supervisor
            .set_schedule(meeting_id, None)
            .map_err(|e| IpcError::new("internal", e.to_string()))?;
        self.supervisor.force_and_preempt(meeting_id);
        self.had_active_jobs.store(true, Ordering::SeqCst);
        self.emit_queue();
        self.wake_driver();
        self.job_view(meeting_id)
    }

    #[cfg(test)]
    pub fn force_process(self: &Arc<Self>, meeting_id: &str) -> IpcResult<JobView> {
        self.force_process_with(meeting_id, |_| false, |_| Ok(()))
    }

    /// Register a new active media import and return its cancellation flag and RAII guard.
    pub(crate) fn begin_import(&self) -> (Arc<AtomicBool>, ImportCancelGuard) {
        let flag = Arc::new(AtomicBool::new(false));
        let mut slot = self.import_cancel.lock().unwrap_or_else(|e| e.into_inner());
        *slot = Some(flag.clone());
        let guard = ImportCancelGuard {
            slot: self.import_cancel.clone(),
            flag: flag.clone(),
        };
        (flag, guard)
    }

    /// Cancel the currently running media import, if any. Returns `true` if an active import was
    /// signalled.
    pub fn cancel_import(&self) -> bool {
        let slot = self.import_cancel.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(flag) = slot.as_ref() {
            flag.store(true, Ordering::SeqCst);
            true
        } else {
            false
        }
    }

    /// Set or clear the start time of a job. A meeting without a job first gets one planned
    /// like "Process" (see [`Processing::ensure_job_exists`]).
    pub fn schedule_job_with<F, R>(
        self: &Arc<Self>,
        meeting_id: &str,
        scheduled_unix_ms: Option<i64>,
        key_present: F,
        check_ready: R,
    ) -> IpcResult<JobView>
    where
        F: Fn(&str) -> bool,
        R: FnOnce(&JobOptions) -> IpcResult<()>,
    {
        self.ensure_job_exists(meeting_id, scheduled_unix_ms, key_present, check_ready)?;
        self.supervisor
            .set_schedule(meeting_id, scheduled_unix_ms)
            .map_err(|e| IpcError::new("internal", e.to_string()))?;
        self.had_active_jobs.store(true, Ordering::SeqCst);
        self.emit_queue();
        self.wake_driver();
        self.job_view(meeting_id)
    }

    #[cfg(test)]
    pub fn schedule_job(
        self: &Arc<Self>,
        meeting_id: &str,
        scheduled_unix_ms: Option<i64>,
    ) -> IpcResult<JobView> {
        self.schedule_job_with(meeting_id, scheduled_unix_ms, |_| false, |_| Ok(()))
    }

    /// Creates the job of a meeting that has none, with everything "Process" decides: the
    /// language-model backend, the project preferences, the readiness check and the
    /// screenshot setting. A job without a backend would skip the report and then count the
    /// audio as expendable.
    fn ensure_job_exists<F, R>(
        self: &Arc<Self>,
        meeting_id: &str,
        scheduled_unix_ms: Option<i64>,
        key_present: F,
        check_ready: R,
    ) -> IpcResult<()>
    where
        F: Fn(&str) -> bool,
        R: FnOnce(&JobOptions) -> IpcResult<()>,
    {
        let llm_settings = self.llm_settings()?;
        let mut options = JobOptions::default();
        {
            let store = self.store.lock().map_err(poisoned)?;
            if store.get_job(meeting_id)?.is_some() {
                return Ok(());
            }
            let details = store
                .get_meeting(meeting_id)?
                .ok_or_else(|| IpcError::new("not_found", "meeting not found"))?;
            if !matches!(
                details.meeting.state,
                store::MeetingState::Stopped | store::MeetingState::Recovered
            ) {
                return Err(IpcError::new(
                    "invalid_state",
                    "only a finished recording can be processed",
                ));
            }
            options.llm = llm::choose_llm(&store, meeting_id, &llm_settings, None, &key_present)?;
            apply_project_prefs_to_job_options(&store, meeting_id, &llm_settings, &mut options)?;
        }
        check_ready(&options)?;
        self.process_scheduled(meeting_id, options, scheduled_unix_ms)
    }

    pub fn job_view(&self, meeting_id: &str) -> IpcResult<JobView> {
        let q = self.queue_state()?;
        q.jobs
            .into_iter()
            .find(|j| j.meeting_id == meeting_id)
            .ok_or_else(|| IpcError::new("not_found", "job not found"))
    }

    /// A job that exists keeps its options, except for a backend chosen now.
    fn apply_llm_to_existing_job(&self, meeting_id: &str, options: &JobOptions) -> IpcResult<()> {
        let store = self.store.lock().map_err(poisoned)?;
        apply_llm_to_job(&store, meeting_id, options)
    }

    /// Before the briefing (`extract`) of a meeting, bring a cloned cycle repository up to
    /// date: once per job and attempt of the stage, however often the queue looks at the job
    /// while it waits for the GPU. Runs outside the store lock; a failed pull, a conflict or
    /// uncommitted cycle edits only mean the local state is used.
    fn prepare_step(&self, meeting_id: &str) {
        let (job, cycle) = {
            let Ok(store) = self.store.lock() else {
                return;
            };
            (
                store.get_job(meeting_id).ok().flatten(),
                store
                    .get_report_settings(meeting_id)
                    .ok()
                    .flatten()
                    .and_then(|s| s.cycle_id),
            )
        };
        let Some(job) = job else {
            return;
        };
        if matches!(
            queue::next_step(&job),
            Next::Run {
                stage: Stage::Vision
            }
        ) && self
            .settings
            .lock()
            .map(|s| should_skip_vision(&s))
            .unwrap_or(false)
        {
            if let Ok(store) = self.store.lock() {
                let _ = store.mark_stage_skipped(
                    meeting_id,
                    Stage::Vision.as_str(),
                    "screenshot analysis disabled in settings",
                    queue::now_ms(),
                );
            }
            return;
        }
        let briefing = matches!(
            queue::next_step(&job),
            Next::Run {
                stage: Stage::Extract
            }
        );
        if let (true, Some(cycle)) = (briefing, cycle) {
            let attempt = job
                .stages
                .iter()
                .find(|s| s.stage == Stage::Extract.as_str())
                .map_or(0, |s| s.attempts);
            crate::cycles::pull_for_briefing(
                &self.pulls,
                &(self.cycle_repos)(),
                meeting_id,
                attempt,
                &cycle,
            );
        }
    }

    /// Re-plan LLM/project preferences, verify setup readiness, refresh `skip_vision`, and reset
    /// failed stages so a failed job (including one persisted by automatic post-stop processing)
    /// can run with complete, up-to-date options.
    pub fn retry_with<F, R>(
        self: &Arc<Self>,
        meeting_id: &str,
        key_present: F,
        check_ready: R,
    ) -> IpcResult<()>
    where
        F: Fn(&str) -> bool,
        R: FnOnce(&JobOptions) -> IpcResult<()>,
    {
        let settings_snap = self.settings_snapshot();
        let llm_settings = &settings_snap.llm;
        let options = {
            let store = self.store.lock().map_err(poisoned)?;
            let job = store
                .get_job(meeting_id)?
                .ok_or_else(|| IpcError::new("not_found", "job not found"))?;
            crate::draft_commands::ensure_draft_unlocked(&store, meeting_id)?;
            let mut options = JobOptions::from_json(&job.options);
            let has_started = job.stages.iter().any(|s| s.attempts > 0);
            let kind = options.llm.as_ref().map(|l| l.kind);
            if options.llm_explicit {
                // What the user chose for this job, also when no stage has started yet.
                let requested = kind.map_or(LlmRequested::NoDraft, LlmRequested::Backend);
                plan_job_llm(
                    &store,
                    meeting_id,
                    llm_settings,
                    requested,
                    &key_present,
                    &mut options,
                )?;
            } else {
                let requested = kind.filter(|_| has_started);
                options.llm =
                    llm::choose_llm(&store, meeting_id, llm_settings, requested, &key_present)?;
                apply_project_prefs_to_job_options(&store, meeting_id, llm_settings, &mut options)?;
            }
            options.skip_vision = should_skip_vision(&settings_snap);
            options
        };
        check_ready(&options)?;
        let json = serde_json::to_string(&options).unwrap_or_else(|_| "{}".into());
        {
            let store = self.store.lock().map_err(poisoned)?;
            store.set_job_options(meeting_id, &json, queue::now_ms())?;
            store.set_job_dismissed(meeting_id, false)?;
        }
        self.supervisor
            .retry(meeting_id)
            .map_err(|e| IpcError::new("not_found", e.to_string()))?;
        self.had_active_jobs.store(true, Ordering::SeqCst);
        self.emit_queue();
        self.wake_driver();
        Ok(())
    }

    pub fn cancel(self: &Arc<Self>, meeting_id: &str) -> IpcResult<()> {
        self.supervisor
            .abort_job(meeting_id)
            .map_err(|e| IpcError::new("internal", e.to_string()))?;
        if let Ok(mut live) = self.live.lock() {
            live.remove(meeting_id);
        }
        if self.has_runnable() {
            self.wake_driver();
        } else {
            self.reset_gpu_override_on_idle();
        }
        self.emit_queue();
        Ok(())
    }

    /// Pause a running, waiting, or queued job so it leaves the active queue (allowing the next
    /// queued item to proceed) while keeping all already-finished stages intact.
    pub fn pause(self: &Arc<Self>, meeting_id: &str) -> IpcResult<JobView> {
        match self.supervisor.pause_job(meeting_id) {
            Ok(true) => {}
            Ok(false) => {
                return Err(IpcError::new(
                    "invalid_state",
                    "only an active job can be paused",
                ));
            }
            Err(queue::QueueError::NoJob(_)) => {
                return Err(IpcError::new("not_found", "job not found"));
            }
            Err(e) => return Err(IpcError::new("internal", e.to_string())),
        }
        if let Ok(mut live) = self.live.lock() {
            live.remove(meeting_id);
        }
        if self.has_runnable() {
            self.wake_driver();
        } else {
            self.reset_gpu_override_on_idle();
        }
        self.emit_queue();
        self.job_view(meeting_id)
    }

    /// Resume a paused job so it re-enters the active queue from its first unfinished stage.
    pub fn resume(self: &Arc<Self>, meeting_id: &str) -> IpcResult<JobView> {
        match self.supervisor.resume_job(meeting_id) {
            Ok(true) => {}
            Ok(false) => {
                return Err(IpcError::new(
                    "invalid_state",
                    "only a paused job can be resumed",
                ));
            }
            Err(queue::QueueError::NoJob(_)) => {
                return Err(IpcError::new("not_found", "job not found"));
            }
            Err(e) => return Err(IpcError::new("internal", e.to_string())),
        }
        self.had_active_jobs.store(true, Ordering::SeqCst);
        self.emit_queue();
        self.wake_driver();
        self.job_view(meeting_id)
    }

    /// Hide a finished or failed job from the queue list without deleting the meeting,
    /// recording files, draft, or published data.
    pub fn dismiss(&self, meeting_id: &str) -> IpcResult<()> {
        let store = self.store.lock().map_err(poisoned)?;
        let Some(job) = store.get_job(meeting_id)? else {
            return Ok(());
        };
        if job.stages.iter().any(|s| s.status == StageStatus::Running) {
            return Err(IpcError::new(
                "busy",
                "a running job cannot be removed from the list",
            ));
        }
        if !matches!(queue::next_step(&job), Next::Finished | Next::Failed { .. }) {
            return Err(IpcError::new(
                "invalid_state",
                "only finished or failed jobs can be removed from the list",
            ));
        }
        store.set_job_dismissed(meeting_id, true)?;
        drop(store);
        self.emit_queue();
        Ok(())
    }

    fn reset_gpu_override_on_idle(&self) {
        self.had_active_jobs.store(false, Ordering::SeqCst);
        if let Ok(mut ovr) = self.gpu_override.lock() {
            *ovr = None;
        }
    }

    /// Start the background driver unless it is already running. It works through every
    /// runnable job, waits while the GPU is busy and stops when nothing is left to do.
    fn kick(self: &Arc<Self>) {
        if self.driver_running.swap(true, Ordering::SeqCst) {
            return;
        }
        let this = self.clone();
        let spawned = std::thread::Builder::new()
            .name("queue-driver".into())
            .spawn(move || {
                // A panic must not leave the flag set: no driver would ever start again.
                let outcome =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| this.drive()));
                this.driver_running.store(false, Ordering::SeqCst);
                if outcome.is_err() {
                    tracing::error!("the queue driver stopped after a panic");
                    this.emit_queue();
                    return;
                }
                // A job added while the driver was finishing must not be left behind.
                if this.has_runnable() {
                    this.kick();
                }
            });
        if let Err(e) = spawned {
            tracing::error!(error = %e, "could not start the queue driver");
            self.driver_running.store(false, Ordering::SeqCst);
        }
    }

    /// Shared queue ordering used by both `drive()` and `queue_state()`: forced jobs jump to
    /// the front (most recently forced first) while preserving FIFO order for non-forced jobs.
    fn order_job_ids(&self, mut ids: Vec<String>) -> Vec<String> {
        ids.sort_by_key(|id| std::cmp::Reverse(self.supervisor.force_priority(id)));
        ids
    }

    fn runnable_ids(&self) -> Vec<String> {
        let Ok(store) = self.store.lock() else {
            return Vec::new();
        };
        let ids: Vec<String> =
            store
                .list_job_ids()
                .unwrap_or_default()
                .into_iter()
                .filter(|id| {
                    store.get_job(id).ok().flatten().is_some_and(|j| {
                        !j.paused && matches!(queue::next_step(&j), Next::Run { .. })
                    })
                })
                .collect();
        self.order_job_ids(ids)
    }

    fn has_runnable(&self) -> bool {
        !self.runnable_ids().is_empty()
    }

    fn has_scheduled_or_running(&self) -> bool {
        let Ok(store) = self.store.lock() else {
            return false;
        };
        let now = queue::now_ms();
        store
            .list_job_ids()
            .unwrap_or_default()
            .into_iter()
            .filter_map(|id| store.get_job(&id).ok().flatten())
            .any(|j| {
                !j.paused
                    && matches!(queue::next_step(&j), Next::Run { .. })
                    && (j.stages.iter().any(|s| s.status == StageStatus::Running)
                        || j.scheduled_unix_ms.is_some_and(|ts| ts > now))
            })
    }

    /// Runs a single serial pass over `ids`: only the head (first non-scheduled runnable job
    /// that can step) runs or evaluates the idle-GPU gate; later jobs wait in order. An
    /// erroring or already-finished job is skipped so it cannot permanently block later jobs.
    fn drive_once(&self, ids: &[String]) -> (bool, bool, Option<Duration>) {
        let mut progressed = false;
        let mut counting_down = false;
        let mut earliest_schedule_wait: Option<Duration> = None;
        let mut head_id: Option<String> = None;
        for id in ids {
            self.prepare_step(id);
            let outcome = self.supervisor.step(id);
            if let Ok(mut l) = self.live.lock() {
                l.remove(id);
            }
            match outcome {
                Ok(StepOutcome::Scheduled {
                    scheduled_unix_ms, ..
                }) => {
                    let remain_ms = (scheduled_unix_ms - queue::now_ms()).max(0) as u64;
                    let wait = Duration::from_millis(remain_ms).min(WAIT_POLL);
                    earliest_schedule_wait = Some(match earliest_schedule_wait {
                        Some(cur) => cur.min(wait),
                        None => wait,
                    });
                    continue;
                }
                Ok(StepOutcome::Ran { stage }) => {
                    head_id = Some(id.clone());
                    progressed = true;
                    // The draft is complete: what the cycle publishes by itself goes now.
                    if matches!(stage, Stage::Reduce) {
                        self.hooks.on_reduce_completed(id);
                    }
                    break;
                }
                Ok(StepOutcome::Failed { stage, error }) => {
                    head_id = Some(id.clone());
                    // The text can quote meeting content (an invalid answer of the model, a
                    // traceback): the log keeps its size only; the job row has the text.
                    tracing::error!(
                        meeting = %id,
                        stage = stage.as_str(),
                        error_chars = error.chars().count(),
                        "stage failed"
                    );
                    progressed = true;
                    break;
                }
                Ok(StepOutcome::Preempted { .. }) | Ok(StepOutcome::Paused { .. }) => {
                    // Interrupted cleanly by a newly forced job or pause request: re-loop at once
                    // so the next eligible job starts immediately without waiting for the poll interval.
                    progressed = true;
                    break;
                }
                Ok(StepOutcome::Waiting { ref reason, .. }) if reason == "Aborted" => {
                    // Cancelled by the user: re-loop at once so the next queued job starts
                    // immediately without waiting for the poll interval.
                    progressed = true;
                    break;
                }
                Ok(StepOutcome::Waiting { countdown, .. }) => {
                    head_id = Some(id.clone());
                    // Only the idle countdown changes every second; other waits poll slowly.
                    counting_down |= countdown;
                    break;
                }
                Ok(_) => {
                    // Already finished / nothing runnable for this job: continue to the next job.
                    continue;
                }
                Err(e) => {
                    // Do not let a failing head job permanently block later jobs in the queue.
                    tracing::error!(meeting = %id, error = %e, "queue step failed; skipping to next job");
                    continue;
                }
            }
        }
        for id in ids {
            if head_id.as_deref() != Some(id.as_str()) {
                self.supervisor.clear_waiting(id);
            }
        }
        (progressed, counting_down, earliest_schedule_wait)
    }

    fn drive(&self) {
        let mut wake_lock: Option<recorder::SystemWakeLock> = None;
        loop {
            let ids = self.runnable_ids();
            if ids.is_empty() {
                self.reset_gpu_override_on_idle();
                break;
            }
            self.had_active_jobs.store(true, Ordering::SeqCst);
            if wake_lock.is_none() {
                wake_lock = Some(recorder::SystemWakeLock::acquire());
            }
            let (progressed, counting_down, earliest_schedule_wait) = self.drive_once(&ids);
            if !self.has_runnable() {
                self.reset_gpu_override_on_idle();
            }
            self.emit_queue_if_changed();
            if !progressed {
                if !self.has_scheduled_or_running() {
                    wake_lock = None;
                }
                let wait = next_driver_poll(counting_down, earliest_schedule_wait);
                self.wait_driver_poll(wait);
            }
        }
        drop(wake_lock);
        self.emit_queue();
    }

    // ----- views

    pub fn queue_state(&self) -> IpcResult<QueueState> {
        let store = self.store.lock().map_err(poisoned)?;
        let live = self.live.lock().map_err(poisoned)?.clone();
        let now = queue::now_ms();
        let mut jobs: Vec<(Option<String>, JobView)> = Vec::new();
        let mut active_pos: u32 = 0;
        let ordered_ids = self.order_job_ids(store.list_job_ids()?);
        for id in ordered_ids {
            let Some(job) = store.get_job(&id)? else {
                continue;
            };
            if job.dismissed {
                continue;
            }
            let meeting_details = store.get_meeting(&id)?;
            let duration_ms = meeting_details.as_ref().and_then(|d| d.meeting.duration_ms);
            let title = meeting_details
                .map(|d| d.meeting.title)
                .unwrap_or_else(|| id.clone());
            let cycle_id = store
                .get_report_settings(&id)
                .ok()
                .flatten()
                .and_then(|r| r.cycle_id)
                .map(|c| c.trim().to_string())
                .filter(|c| !c.is_empty())
                .or_else(|| {
                    store
                        .get_publication(&id)
                        .ok()
                        .flatten()
                        .map(|p| p.cycle_id.trim().to_string())
                        .filter(|c| !c.is_empty())
                });
            let live_now = live.get(&id);
            let waiting_reason = self.supervisor.waiting_reason(&id);
            let is_future_scheduled =
                job.scheduled_unix_ms.is_some_and(|ts| ts > now) && !self.supervisor.is_forced(&id);
            let mut queue_position: Option<u32> = None;
            let state = match queue::next_step(&job) {
                Next::Finished => JobState::Done,
                Next::Failed { .. } => JobState::Failed,
                Next::Run { stage } => {
                    if job.paused {
                        JobState::Paused
                    } else {
                        let running = job
                            .stages
                            .iter()
                            .any(|s| s.stage == stage.as_str() && s.status == StageStatus::Running);
                        if !is_future_scheduled {
                            active_pos += 1;
                            queue_position = Some(active_pos);
                        }
                        if running {
                            JobState::Running
                        } else if queue_position == Some(1) && waiting_reason.is_some() {
                            JobState::Waiting
                        } else {
                            JobState::Queued
                        }
                    }
                }
            };
            let stages: Vec<StageView> = STAGES
                .iter()
                .map(|st| {
                    let row = job.stages.iter().find(|s| s.stage == st.as_str());
                    let l = live_now.filter(|l| l.stage == *st);
                    StageView {
                        stage: *st,
                        status: row.map_or(StageStatus::Pending, |r| r.status),
                        attempts: row.map_or(0, |r| r.attempts),
                        error: row.and_then(|r| r.error.clone()),
                        note: row.and_then(|r| r.note.clone()),
                        fraction: l.map(|l| l.fraction),
                        message: l.map(|l| l.message.clone()),
                    }
                })
                .collect();
            let live_pair = live_now.map(|l| (l.stage, l.fraction as f32));
            let progress = queue::progress_with_live(&job, live_pair);
            let eta_seconds = estimate_eta_seconds(&job, state, progress, duration_ms, now);
            let finished_unix_ms = if state == JobState::Done {
                job.stages
                    .iter()
                    .filter_map(|s| s.finished_unix_ms)
                    .max()
                    .or(Some(job.updated_unix_ms))
            } else {
                None
            };
            jobs.push((
                cycle_id,
                JobView {
                    meeting_id: id,
                    title,
                    project_name: None,
                    state,
                    progress,
                    waiting_reason: if state == JobState::Waiting {
                        waiting_reason
                    } else {
                        None
                    },
                    queue_position,
                    scheduled_unix_ms: job.scheduled_unix_ms,
                    eta_seconds,
                    finished_unix_ms,
                    stages,
                },
            ));
        }
        drop(store);
        let cycle_names: HashMap<String, String> = if jobs.iter().any(|(cid, _)| cid.is_some()) {
            crate::cycles::cycle_names_cached(&(self.cycle_repos)())
        } else {
            HashMap::new()
        };
        let jobs: Vec<JobView> = jobs
            .into_iter()
            .map(|(cycle_id, mut view)| {
                view.project_name =
                    cycle_id.map(|cid| cycle_names.get(&cid).cloned().unwrap_or(cid));
                view
            })
            .collect();
        let has_active = jobs.iter().any(|j| {
            matches!(
                j.state,
                JobState::Queued | JobState::Waiting | JobState::Running
            )
        });
        if has_active {
            self.had_active_jobs.store(true, Ordering::SeqCst);
        } else if self.had_active_jobs.swap(false, Ordering::SeqCst) {
            if let Ok(mut ovr) = self.gpu_override.lock() {
                *ovr = None;
            }
        }
        let gpu_override = *self.gpu_override.lock().map_err(poisoned)?;
        Ok(QueueState { jobs, gpu_override })
    }

    /// Job state of one meeting, for the meeting list (includes jobs dismissed from the queue view).
    pub fn job_states(&self) -> HashMap<String, JobState> {
        let Ok(store) = self.store.lock() else {
            return HashMap::new();
        };
        let now = queue::now_ms();
        let mut states = HashMap::new();
        let mut active_pos: u32 = 0;
        let Ok(ids) = store.list_job_ids() else {
            return states;
        };
        for id in self.order_job_ids(ids) {
            let Ok(Some(job)) = store.get_job(&id) else {
                continue;
            };
            let waiting_reason = self.supervisor.waiting_reason(&id);
            let is_future_scheduled =
                job.scheduled_unix_ms.is_some_and(|ts| ts > now) && !self.supervisor.is_forced(&id);
            let state = match queue::next_step(&job) {
                Next::Finished => JobState::Done,
                Next::Failed { .. } => JobState::Failed,
                Next::Run { stage } => {
                    if job.paused {
                        JobState::Paused
                    } else {
                        let running = job
                            .stages
                            .iter()
                            .any(|s| s.stage == stage.as_str() && s.status == StageStatus::Running);
                        let mut queue_position = None;
                        if !is_future_scheduled {
                            active_pos += 1;
                            queue_position = Some(active_pos);
                        }
                        if running {
                            JobState::Running
                        } else if queue_position == Some(1) && waiting_reason.is_some() {
                            JobState::Waiting
                        } else {
                            JobState::Queued
                        }
                    }
                }
            };
            states.insert(id, state);
        }
        states
    }

    fn emit_queue(&self) {
        if let Ok(state) = self.queue_state() {
            if let Ok(json) = serde_json::to_string(&state) {
                if let Ok(mut last) = self.last_queue_json.lock() {
                    *last = json;
                }
            }
            self.hooks.emit_queue(&state);
        }
    }

    /// Send the queue state only when it differs from the last one sent. The driver calls this
    /// on every pass; a waiting job changes the state each second, so the counter still moves.
    fn emit_queue_if_changed(&self) {
        let Ok(state) = self.queue_state() else {
            return;
        };
        let Ok(json) = serde_json::to_string(&state) else {
            return;
        };
        let unchanged = self.last_queue_json.lock().is_ok_and(|last| *last == json);
        if unchanged {
            return;
        }
        if let Ok(mut last) = self.last_queue_json.lock() {
            *last = json;
        }
        self.hooks.emit_queue(&state);
    }

    fn emit_queue_throttled(&self) {
        let Ok(mut last) = self.last_event.lock() else {
            return;
        };
        if last.elapsed() >= EVENT_THROTTLE {
            *last = Instant::now();
            drop(last);
            self.emit_queue();
        }
    }

    // ----- models

    pub fn model_status(&self) -> IpcResult<Vec<ModelStatus>> {
        let cfg = self.worker_config();
        let (probe, updating) = queue::environment::settled(
            || queue::environment::env_updating(&self.env_dir),
            || worker::model_cache_status(&cfg).ok(),
        );
        let mut last = self
            .model_states
            .lock()
            .map_err(|_| IpcError::new("internal", "model state lock poisoned"))?;
        let states = model_states_of(probe, updating, &mut last);
        // Nothing known yet: no list at all rather than a guess of "missing" or "downloaded".
        let mut list = states.map_or_else(Vec::new, |s| build_model_statuses(&s));
        // The draft does not depend on the processing environment, so it is always listed.
        list.push(self.draft_status());
        Ok(list)
    }

    fn draft_status(&self) -> ModelStatus {
        let cached = draft_present(&draft_model_path(&self.local_data_dir));
        ModelStatus {
            key: DRAFT_KEY.into(),
            label: DRAFT_LABEL.into(),
            cached,
            status: if cached {
                ModelCacheState::Ready
            } else {
                ModelCacheState::Missing
            },
            gated: false,
            size_mb: None,
            downloading: self.draft.lock().is_ok_and(|draft| draft.running.is_some()),
        }
    }

    pub fn download_models(self: &Arc<Self>, keys: Vec<String>) -> IpcResult<()> {
        if keys.iter().any(|k| k == DRAFT_KEY) {
            if keys.iter().any(|k| k != DRAFT_KEY) {
                return Err(IpcError::new(
                    "invalid",
                    "the speed-up model is downloaded on its own",
                ));
            }
            return self.start_draft_download(true, fetch_draft);
        }
        if keys
            .iter()
            .any(|k| !MODEL_INFO.iter().any(|(m, _, _)| m == k))
        {
            return Err(IpcError::new("invalid", "unknown model"));
        }
        if keys.is_empty() {
            return Err(IpcError::new("invalid", "no model was selected"));
        }
        // Hold the key list while the flag is set, so a status probe that sees the flag also
        // sees the keys.
        let mut active = self
            .models_active
            .lock()
            .map_err(|_| IpcError::new("internal", "model state lock poisoned"))?;
        if self.models_busy.swap(true, Ordering::SeqCst) {
            return Err(IpcError::new("busy", "a download is already running"));
        }
        *active = keys.clone();
        drop(active);
        // Created after the lock is released, so dropping it can never deadlock on it.
        let busy_guard = BusyGuard::with_keys(&self.models_busy, &self.models_active);
        let cancel = self.models_cancel.clone();
        cancel.store(false, Ordering::SeqCst);
        let this = self.clone();
        let (what, what_cap) = if keys.iter().all(|k| k == "vision") {
            ("the screenshot model", "The screenshot model")
        } else {
            ("speech models", "Speech models")
        };
        let spawned = std::thread::Builder::new()
            .name("model-download".into())
            .spawn(move || {
                let started = Instant::now();
                this.emit_setup_event(setup::SetupProgressEvent {
                    task: setup::SetupTask::SpeechModels,
                    phase: setup::SetupPhase::Started,
                    downloaded_bytes: None,
                    total_bytes: None,
                    elapsed_secs: 0,
                    message: format!("Downloading {what}"),
                    ..Default::default()
                });
                let mut cfg = this.worker_config();
                cfg.hf_token = secrets::get(secrets::HF_TOKEN);
                let refs: Vec<&str> = keys.iter().map(String::as_str).collect();
                let mut last_progress_emit: Option<Instant> = None;
                const MODEL_PROGRESS_THROTTLE: Duration = Duration::from_millis(150);
                let result = worker::ensure_environment_cancellable(&cfg, &cancel).and_then(|ok| {
                    if !ok {
                        return Ok(false);
                    }
                    worker::ensure_models_cancellable(&cfg, &refs, &cancel, |ev| {
                        if let WorkerEvent::Progress {
                            fraction, message, ..
                        } = ev
                        {
                            let now = Instant::now();
                            let should_emit = *fraction >= 1.0
                                || last_progress_emit.is_none_or(|prev| {
                                    now.duration_since(prev) >= MODEL_PROGRESS_THROTTLE
                                });
                            if !should_emit {
                                return;
                            }
                            last_progress_emit = Some(now);
                            this.hooks.emit_models_progress(serde_json::json!({
                                "key": refs.first().copied().unwrap_or(""),
                                "fraction": fraction,
                                "message": message,
                            }));
                            this.emit_setup_event(setup::SetupProgressEvent {
                                task: setup::SetupTask::SpeechModels,
                                phase: setup::SetupPhase::Progress,
                                downloaded_bytes: None,
                                total_bytes: None,
                                elapsed_secs: started.elapsed().as_secs(),
                                message: message.to_string(),
                                ..Default::default()
                            });
                        }
                    })
                });
                // Clear busy BEFORE emitting the terminal event so an immediate Retry is not refused.
                drop(busy_guard);
                match result {
                    Ok(true) => {
                        this.emit_setup_event(setup::SetupProgressEvent {
                            task: setup::SetupTask::SpeechModels,
                            phase: setup::SetupPhase::Done,
                            downloaded_bytes: None,
                            total_bytes: None,
                            elapsed_secs: started.elapsed().as_secs(),
                            message: format!("{what_cap} ready"),
                            ..Default::default()
                        });
                    }
                    Ok(false) => {
                        this.emit_setup_event(setup::SetupProgressEvent {
                            task: setup::SetupTask::SpeechModels,
                            phase: setup::SetupPhase::Cancelled,
                            downloaded_bytes: None,
                            total_bytes: None,
                            elapsed_secs: started.elapsed().as_secs(),
                            message: format!(
                                "Download of {what} was cancelled; you can resume later"
                            ),
                            ..Default::default()
                        });
                    }
                    Err(e) => {
                        tracing::error!(error = %e.message, "model download failed");
                        this.hooks.emit_models_progress(serde_json::json!({
                            "key": refs.first().copied().unwrap_or(""),
                            "fraction": 0.0,
                            "message": format!("Failed: {}", e.message),
                        }));
                        this.emit_setup_event(setup::SetupProgressEvent {
                            task: setup::SetupTask::SpeechModels,
                            phase: setup::SetupPhase::Failed,
                            downloaded_bytes: None,
                            total_bytes: None,
                            elapsed_secs: started.elapsed().as_secs(),
                            message: e.message,
                            ..Default::default()
                        });
                    }
                }
                this.hooks.emit_models_changed();
            });
        if spawned.is_err() {
            return Err(IpcError::new("internal", "could not start the download"));
        }
        Ok(())
    }

    // ----- search model of the knowledge base

    pub fn search_model_status(&self) -> SearchModelStatus {
        let cfg = self.worker_config();
        self.search_model_status_from(|| {
            worker::model_cache_status(&cfg).ok().and_then(|states| {
                states
                    .into_iter()
                    .find_map(|(key, state)| (key == SEARCH_KEY).then_some(state))
            })
        })
    }

    fn search_model_status_from(
        &self,
        query: impl FnOnce() -> Option<ModelCacheState>,
    ) -> SearchModelStatus {
        let downloading = self.search_download.lock().is_ok_and(|d| d.is_some());
        SearchModelStatus {
            // The view asks again at every progress event, and each query starts a process.
            status: if downloading { None } else { query() },
            downloading,
            size_mb: SEARCH_SIZE_MB,
        }
    }

    /// Downloads the search model. Runs only when the user asks for it.
    pub fn download_search_model(self: &Arc<Self>) -> IpcResult<()> {
        let cfg = self.worker_config();
        self.start_search_download(move |cancel, progress| {
            fetch_search_model(&cfg, cancel, progress)
        })
    }

    pub fn cancel_search_model_download(&self) -> IpcResult<()> {
        if let Some(cancel) = self.search_download.lock().map_err(poisoned)?.as_ref() {
            cancel.store(true, Ordering::SeqCst);
        }
        Ok(())
    }

    fn start_search_download<F>(self: &Arc<Self>, fetch: F) -> IpcResult<()>
    where
        F: FnOnce(&AtomicBool, &mut dyn FnMut(f64)) -> Result<bool, queue::RunError>
            + Send
            + 'static,
    {
        let cancel = Arc::new(AtomicBool::new(false));
        {
            let mut running = self.search_download.lock().map_err(poisoned)?;
            if running.is_some() {
                return Err(IpcError::new("busy", "a download is already running"));
            }
            *running = Some(cancel.clone());
        }
        let this = self.clone();
        let busy = SearchDownloadRunning(self.clone(), cancel.clone());
        let spawned = std::thread::Builder::new()
            .name("search-model-download".into())
            .spawn(move || {
                let event = |state: &str, fraction: f64, message: &str| {
                    this.hooks.emit_knowledge_model(serde_json::json!({
                        "state": state,
                        "fraction": fraction,
                        "message": message,
                    }));
                };
                event("running", 0.0, "");
                let mut last: Option<Instant> = None;
                let result = fetch(&cancel, &mut |fraction| {
                    if last.is_none_or(|prev| prev.elapsed() >= Duration::from_millis(200)) {
                        last = Some(Instant::now());
                        event("running", fraction, "");
                    }
                });
                // Over before the last event, so an immediate retry is not refused.
                drop(busy);
                match result {
                    Ok(true) => event("done", 1.0, ""),
                    Ok(false) => event("cancelled", 0.0, ""),
                    Err(e) => {
                        tracing::warn!(error = %e.message, "search model download failed");
                        event("failed", 0.0, &e.message);
                    }
                }
            });
        // A thread that did not start has dropped its closure, and with it the guard.
        if spawned.is_err() {
            return Err(IpcError::new("internal", "could not start the download"));
        }
        Ok(())
    }

    // ----- draft model

    /// Fetches the draft model in the background when the default language model is in use, the
    /// GPU is large enough and the file is not there yet. Needs no processing environment.
    pub(crate) fn auto_download_draft(self: &Arc<Self>) {
        if !draft_wanted(&self.settings_snapshot())
            || draft_present(&draft_model_path(&self.local_data_dir))
            || !gpu_can_use_draft(NvmlSampler::new().sample().map(|s| s.total_mib))
        {
            return;
        }
        if let Err(e) = self.start_draft_download(false, fetch_draft) {
            tracing::debug!(error = %e.message, "draft model download not started");
        }
    }

    /// The user's cancel: stops a running draft download and does not start it by itself again.
    pub fn cancel_draft_download(&self) -> IpcResult<()> {
        let draft = self.draft.lock().map_err(poisoned)?;
        let Some(cancel) = &draft.running else {
            return Ok(());
        };
        cancel.store(true, Ordering::SeqCst);
        self.set_draft_declined(true)
    }

    /// Starts `fetch` on its own thread. `manual` is a click: it undoes an earlier cancel or
    /// failure, both of which keep an automatic start from doing anything.
    fn start_draft_download<F>(self: &Arc<Self>, manual: bool, fetch: F) -> IpcResult<()>
    where
        F: FnOnce(
                &Path,
                &Arc<AtomicBool>,
                &mut dyn FnMut(DownloadProgress),
            ) -> Result<(), DownloadError>
            + Send
            + 'static,
    {
        let cancel = Arc::new(AtomicBool::new(false));
        {
            // Held across the settings change, so a cancel comes either before or after it.
            let mut draft = self.draft.lock().map_err(poisoned)?;
            if draft.running.is_some() {
                return Err(IpcError::new("busy", "a download is already running"));
            }
            if manual {
                self.set_draft_declined(false)?;
            } else if draft.failed || self.settings_snapshot().draft_download_declined {
                return Ok(());
            }
            draft.failed = false;
            draft.running = Some(cancel.clone());
        }
        let running = DraftRunning(self.clone(), cancel.clone());
        std::thread::Builder::new()
            .name("draft-download".into())
            .spawn(move || {
                let this = running.0.clone();
                this.run_draft_download(running, &cancel, fetch);
            })
            .map(|_| ())
            .map_err(|_| IpcError::new("internal", "could not start the download"))
    }

    fn run_draft_download<F>(&self, running: DraftRunning, cancel: &Arc<AtomicBool>, fetch: F)
    where
        F: FnOnce(
            &Path,
            &Arc<AtomicBool>,
            &mut dyn FnMut(DownloadProgress),
        ) -> Result<(), DownloadError>,
    {
        let progress = |fraction: f64, message: &str| {
            self.hooks.emit_models_progress(serde_json::json!({
                "key": DRAFT_KEY,
                "fraction": fraction,
                "message": message,
            }));
        };
        progress(0.0, "Starting");
        let mut last_emit: Option<Instant> = None;
        let result = fetch(&self.downloads_dir(), cancel, &mut |p: DownloadProgress| {
            let verifying = p.phase == DownloadPhase::Verifying;
            if !verifying
                && last_emit.is_some_and(|prev| prev.elapsed() < Duration::from_millis(200))
            {
                return;
            }
            last_emit = Some(Instant::now());
            let fraction = p.downloaded_bytes as f64 / GEMMA_12B_MTP.size as f64;
            progress(
                fraction,
                if verifying {
                    "Verifying"
                } else {
                    "Downloading"
                },
            );
        });
        // Over before the last event, so an immediate Retry is not refused. The lock is held
        // until that event is out, so no new run can report before it. The event concerns the
        // draft alone: `models-changed` would also clear the bars of other downloads.
        let mut draft = self.draft.lock().unwrap_or_else(PoisonError::into_inner);
        draft.failed = matches!(result, Err(DownloadError::Failed(_)));
        draft.running = None;
        match result {
            Ok(()) => progress(1.0, DRAFT_FINISHED),
            Err(DownloadError::Cancelled) => progress(0.0, "Cancelled."),
            Err(DownloadError::Failed(message)) => {
                tracing::warn!(error = %message, "draft model download failed");
                progress(0.0, &format!("Failed: {message}"));
            }
        }
        // Unlock first: dropping `running` takes the lock again.
        drop(draft);
        drop(running);
    }
}

/// The model states to show for a status check (`probe` is `None` when it could not run). While
/// the environment is updated that says nothing about the models: the last known states are
/// kept, and without any the answer is `None` (unknown).
fn model_states_of(
    probe: Option<Vec<(String, ModelCacheState)>>,
    updating: bool,
    last: &mut HashMap<String, ModelCacheState>,
) -> Option<HashMap<String, ModelCacheState>> {
    match probe {
        Some(v) => {
            *last = v.into_iter().collect();
            Some(last.clone())
        }
        None if updating => (!last.is_empty()).then(|| last.clone()),
        // Without an environment nothing can be checked yet: report missing.
        None => Some(HashMap::new()),
    }
}

fn build_model_statuses(states: &HashMap<String, ModelCacheState>) -> Vec<ModelStatus> {
    MODEL_INFO
        .iter()
        .map(|(key, label, gated)| {
            let status = states
                .get(*key)
                .copied()
                .unwrap_or(ModelCacheState::Missing);
            ModelStatus {
                key: (*key).into(),
                label: (*label).into(),
                cached: status == ModelCacheState::Ready,
                status,
                gated: *gated,
                size_mb: None,
                downloading: false,
            }
        })
        .collect()
}

/// Estimate remaining seconds for an active/queued/waiting job based on `progress_with_live`
/// and elapsed stage execution time, falling back to a reasonable initial estimate.
pub fn estimate_eta_seconds(
    job: &store::JobRow,
    state: JobState,
    progress: f32,
    meeting_duration_ms: Option<i64>,
    now_ms: i64,
) -> Option<u64> {
    if matches!(state, JobState::Done | JobState::Failed | JobState::Paused) || progress >= 1.0 {
        return None;
    }
    let remaining = (1.0 - progress.clamp(0.0, 1.0)).max(0.0);
    if remaining <= 0.0 {
        return None;
    }
    let baseline_total_secs = match meeting_duration_ms {
        Some(ms) if ms > 0 => ((ms as f32 / 1000.0) * 0.25).clamp(30.0, 3600.0),
        _ => 120.0,
    };
    let baseline_remaining = baseline_total_secs * remaining;

    let mut elapsed_ms: i64 = 0;
    for row in &job.stages {
        if row.status == StageStatus::Done && row.note.is_some() {
            continue;
        }
        match (row.status, row.started_unix_ms, row.finished_unix_ms) {
            (StageStatus::Done, Some(start), Some(end)) if end > start => {
                elapsed_ms += end - start;
            }
            (StageStatus::Running, Some(start), _) if now_ms > start => {
                elapsed_ms += now_ms - start;
            }
            _ => {}
        }
    }

    let est_secs = if progress > 0.03 && elapsed_ms >= 500 {
        let elapsed_secs = elapsed_ms as f32 / 1000.0;
        let rate_remaining = elapsed_secs * (remaining / progress);
        let blend = ((progress - 0.03) / 0.22).clamp(0.0, 1.0);
        baseline_remaining * (1.0 - blend) + rate_remaining * blend
    } else {
        baseline_remaining
    };
    Some(est_secs.ceil().max(1.0) as u64)
}

/// What the caller of "Process" asked of the language model.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LlmRequested {
    /// Nothing: the default of the settings or of the project.
    Default,
    /// This backend, whatever the project is set to.
    Backend(LlmKind),
    /// No draft, whatever the settings and the project say.
    NoDraft,
}

/// Puts the backend of a job into its options and records it in the store. A request of the
/// user stays with the job; "no draft" also forgets the recorded backend and the cloud
/// confirmation of the meeting.
pub fn plan_job_llm(
    store: &Store,
    meeting_id: &str,
    llm_settings: &LlmSettings,
    requested: LlmRequested,
    key_present: &dyn Fn(&str) -> bool,
    options: &mut JobOptions,
) -> IpcResult<()> {
    options.llm_explicit = requested != LlmRequested::Default;
    options.llm = match requested {
        LlmRequested::NoDraft => {
            store.clear_llm_choice(meeting_id)?;
            None
        }
        LlmRequested::Default => {
            llm::choose_llm(store, meeting_id, llm_settings, None, key_present)?
        }
        LlmRequested::Backend(kind) => {
            llm::choose_llm(store, meeting_id, llm_settings, Some(kind), key_present)?
        }
    };
    apply_project_prefs_to_job_options(store, meeting_id, llm_settings, options)
}

/// Apply `ProjectPrefs.llm_kind_override` and `llm_model_override` to `JobOptions` when building
/// options for a meeting of `cycle_id`. Options the user chose ([`JobOptions::llm_explicit`])
/// are left as they are.
pub fn apply_project_prefs_to_job_options(
    store: &Store,
    meeting_id: &str,
    llm_settings: &LlmSettings,
    options: &mut JobOptions,
) -> IpcResult<()> {
    if options.llm_explicit {
        return Ok(());
    }
    let Some(cycle_id) = store
        .get_report_settings(meeting_id)?
        .and_then(|r| r.cycle_id)
    else {
        return Ok(());
    };
    let prefs = store.get_project_prefs(&cycle_id)?;
    let kind_ovr = prefs
        .llm_kind_override
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let model_ovr = prefs
        .llm_model_override
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if kind_ovr.is_none() && model_ovr.is_none() {
        return Ok(());
    }

    if let Some(k) = kind_ovr {
        let kind = llm::parse_kind(k)?;
        let need_replace = options.llm.as_ref().is_none_or(|l| l.kind != kind);
        if need_replace {
            let built =
                llm_settings
                    .options_for(kind)
                    .unwrap_or_else(|_| queue::worker::LlmOptions {
                        kind,
                        model_path: (kind == LlmKind::Managed)
                            .then(|| llm_settings.managed.model_path.trim().to_string())
                            .filter(|s| !s.is_empty()),
                        ctx: (kind == LlmKind::Managed).then_some(llm_settings.managed.ctx),
                        base_url: match kind {
                            LlmKind::Managed => None,
                            LlmKind::External => {
                                Some(llm_settings.external.base_url.trim().to_string())
                                    .filter(|s| !s.is_empty())
                            }
                            LlmKind::Cloud => Some(llm_settings.cloud.base_url.trim().to_string())
                                .filter(|s| !s.is_empty()),
                        },
                        model: match kind {
                            LlmKind::Managed => None,
                            LlmKind::External => {
                                Some(llm_settings.external.model.trim().to_string())
                                    .filter(|s| !s.is_empty())
                            }
                            LlmKind::Cloud => Some(llm_settings.cloud.model.trim().to_string())
                                .filter(|s| !s.is_empty()),
                        },
                        cloud_confirmed: false,
                    });
            options.llm = Some(built);
        }
    }

    if let Some(m) = model_ovr {
        if options.llm.is_none() {
            let kind = llm_settings.default_kind;
            options.llm = Some(llm_settings.options_for(kind).unwrap_or_else(|_| {
                queue::worker::LlmOptions {
                    kind,
                    model_path: None,
                    ctx: (kind == LlmKind::Managed).then_some(llm_settings.managed.ctx),
                    base_url: (kind == LlmKind::External)
                        .then(|| llm_settings.external.base_url.trim().to_string())
                        .filter(|s| !s.is_empty()),
                    model: None,
                    cloud_confirmed: false,
                }
            }));
        }
        if let Some(llm_opts) = options.llm.as_mut() {
            if llm_opts.kind == LlmKind::Managed {
                llm_opts.model_path = Some(m.to_string());
                llm_opts.model = Some(m.to_string());
            } else {
                llm_opts.model = Some(m.to_string());
            }
        }
    }
    Ok(())
}

/// Gives an existing job the backend chosen now: the job's options keep everything else, and
/// the stages that were skipped for lack of a backend (or failed) run again. Does nothing
/// without a chosen backend, unless "no draft" was chosen. `busy` while one of the two stages is running.
fn apply_llm_to_job(store: &Store, meeting_id: &str, options: &JobOptions) -> IpcResult<()> {
    if options.llm.is_none() && !options.llm_explicit {
        return Ok(());
    }
    let Some(job) = store.get_job(meeting_id)? else {
        return Ok(());
    };
    let llm_stages = [Stage::Extract, Stage::Reduce];
    let row = |st: Stage| job.stages.iter().find(|r| r.stage == st.as_str());
    if llm_stages
        .iter()
        .any(|st| row(*st).is_some_and(|r| r.status == StageStatus::Running))
    {
        return Err(IpcError::new(
            "busy",
            "the report is being extracted; wait for it to finish",
        ));
    }
    let mut current = JobOptions::from_json(&job.options);
    current.llm = options.llm.clone();
    current.llm_explicit = options.llm_explicit;
    store.set_job_options(
        meeting_id,
        &serde_json::to_string(&current).unwrap_or_else(|_| "{}".into()),
        queue::now_ms(),
    )?;
    for st in llm_stages {
        let again = row(st).is_some_and(|r| {
            r.status == StageStatus::Failed || (r.status == StageStatus::Done && r.note.is_some())
        });
        if again {
            store.set_stage_status(
                meeting_id,
                st.as_str(),
                StageStatus::Pending,
                None,
                queue::now_ms(),
            )?;
        }
    }
    Ok(())
}

fn should_skip_vision(s: &ProcessingSettings) -> bool {
    !s.describe_screenshots || s.skip_screenshot_analysis
}

/// Stores `skip_vision` in the options of the job of a meeting, when it differs. Does nothing
/// for a meeting without a job.
fn set_skip_vision(store: &Store, meeting_id: &str, skip: bool) -> IpcResult<()> {
    let Some(job) = store.get_job(meeting_id)? else {
        return Ok(());
    };
    let mut options = JobOptions::from_json(&job.options);
    if options.skip_vision != skip {
        options.skip_vision = skip;
        store.set_job_options(
            meeting_id,
            &serde_json::to_string(&options).unwrap_or_else(|_| "{}".into()),
            queue::now_ms(),
        )?;
    }
    Ok(())
}

struct AppStageRunner {
    inner: PipelineRunner,
    settings: Arc<Mutex<ProcessingSettings>>,
}

fn vision_dir_override(path_str: &str) -> Option<PathBuf> {
    let trimmed = path_str.trim();
    if trimmed.is_empty() {
        return None;
    }
    let p = Path::new(trimmed);
    if p.is_dir() {
        Some(p.to_path_buf())
    } else if p.is_file() || p.extension().is_some() {
        p.parent().map(Path::to_path_buf)
    } else {
        Some(p.to_path_buf())
    }
}

impl AppStageRunner {
    /// Runs the stage; `cancel` is handed to the pipeline runner, so a preempt or an abort
    /// reaches the worker process.
    fn run_stage(
        &self,
        meeting_id: &str,
        stage: Stage,
        cancel: Option<&std::sync::atomic::AtomicBool>,
    ) -> Result<(), queue::RunError> {
        use queue::StageRunner as _;
        let go = || match cancel {
            Some(c) => self.inner.run_cancellable(meeting_id, stage, c),
            None => self.inner.run(meeting_id, stage),
        };
        if stage == Stage::Vision {
            let (skip, vision_path) = self
                .settings
                .lock()
                .map(|s| (should_skip_vision(&s), s.vision_model_path.clone()))
                .unwrap_or((false, String::new()));
            if skip {
                return Ok(());
            }
            if let Some(dir) = vision_dir_override(&vision_path) {
                struct EnvGuard(Option<std::ffi::OsString>);
                impl Drop for EnvGuard {
                    fn drop(&mut self) {
                        match &self.0 {
                            Some(prev) => std::env::set_var("BBB_VISION_DIR", prev),
                            None => std::env::remove_var("BBB_VISION_DIR"),
                        }
                    }
                }
                let prev = std::env::var_os("BBB_VISION_DIR");
                std::env::set_var("BBB_VISION_DIR", &dir);
                let _guard = EnvGuard(prev);
                return go();
            }
        }
        go()
    }
}

impl queue::StageRunner for AppStageRunner {
    fn run(&self, meeting_id: &str, stage: Stage) -> Result<(), queue::RunError> {
        self.run_stage(meeting_id, stage, None)
    }

    fn run_cancellable(
        &self,
        meeting_id: &str,
        stage: Stage,
        cancel: &std::sync::atomic::AtomicBool,
    ) -> Result<(), queue::RunError> {
        self.run_stage(meeting_id, stage, Some(cancel))
    }
}

fn poisoned<T>(_: std::sync::PoisonError<T>) -> IpcError {
    IpcError::new("internal", "lock poisoned")
}

fn worker_config(
    s: &ProcessingSettings,
    env_dir: &Path,
    uv_cache_dir: &Path,
    uv_python_dir: &Path,
    managed_python: bool,
    resource_dir: Option<&Path>,
    llm_api_key: Option<worker::Secret>,
) -> WorkerConfig {
    let path_var = std::env::var_os("PATH");
    WorkerConfig {
        // The setting, the bundled uv, then the PATH (absolute folders only). When none of them
        // gives a usable program the path stays empty, so starting it fails; a program that
        // did not pass the check is never run. The readiness check refuses the job before that.
        uv: setup::resolve_uv(&s.uv_path, resource_dir, path_var.as_deref()).unwrap_or_default(),
        worker_dir: find_worker_dir(&s.worker_dir, resource_dir),
        env_dir: env_dir.to_path_buf(),
        uv_cache_dir: Some(uv_cache_dir.to_path_buf()),
        uv_python_dir: Some(uv_python_dir.to_path_buf()),
        managed_python,
        models_dir: non_empty(&s.models_dir),
        llama_server: setup::resolve_llama(&s.llama_server_path, &setup::DetectEnv::from_process())
            .path(),
        // Set by the callers, which know the data folder.
        llama_draft: None,
        hf_token: secrets::get(secrets::HF_TOKEN),
        // The reference estimate for a 10-hour meeting is below 4 hours; stop after 6.
        step_timeout: Duration::from_secs(6 * 3600),
        // Only for the extraction stages of a job with an external or cloud model; the worker
        // hands it to those processes through their environment and to no other.
        llm_api_key,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_worker_environment_is_per_data_folder_unless_a_shared_one_is_given() {
        let data = Path::new("D:/data");
        assert_eq!(env_dir_from(data, None), data.join("worker-venv"));
        assert!(managed_python_from(None));
        assert!(managed_python_from(Some("  ".into())));
        assert!(!managed_python_from(Some("D:/shared/venv".into())));
        assert_eq!(
            env_dir_from(data, Some("".into())),
            data.join("worker-venv")
        );
        assert_eq!(
            env_dir_from(data, Some("  ".into())),
            data.join("worker-venv")
        );
        assert_eq!(
            env_dir_from(data, Some("D:/shared/venv".into())),
            PathBuf::from("D:/shared/venv")
        );
    }

    #[test]
    fn defaults_delete_the_audio_after_processing_and_ask_after_recording() {
        let s = ProcessingSettings::default();
        assert_eq!(s.process_after_recording, ProcessAfter::Ask);
        assert_eq!(s.audio_retention.mode, RetentionMode::Delete);
        assert_eq!(
            AudioRetention::from(s.audio_retention),
            AudioRetention::Delete
        );
    }

    #[test]
    fn an_unreadable_settings_file_is_kept_and_so_is_the_audio() {
        let dir = test_tmp::TestDir::new("proc-settings-unreadable");
        let path = dir.path().join("processing.json");
        assert_eq!(
            ProcessingSettings::load(&path).audio_retention.mode,
            RetentionMode::Delete
        );
        std::fs::write(&path, "{broken").unwrap();
        assert_eq!(
            ProcessingSettings::load(&path).audio_retention.mode,
            RetentionMode::Keep
        );
        let kept = dir.path().join("processing.json.unreadable");
        assert_eq!(std::fs::read_to_string(kept).unwrap(), "{broken");
    }

    #[test]
    fn a_settings_file_that_could_not_be_read_keeps_the_audio_and_is_not_overwritten() {
        let dir = test_tmp::TestDir::new("proc-settings-unavailable");
        let path = dir.path().join("processing.json");
        std::fs::create_dir_all(&path).unwrap();
        let loaded = ProcessingSettings::load(&path);
        assert_eq!(loaded.audio_retention.mode, RetentionMode::Keep);

        std::fs::remove_dir(&path).unwrap();
        std::fs::write(&path, "{}").unwrap();
        assert!(loaded.save(&path).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{}");
    }

    #[test]
    fn settings_use_the_camel_case_contract() {
        let json = serde_json::to_value(ProcessingSettings::default()).unwrap();
        assert_eq!(json["processAfterRecording"], "ask");
        assert_eq!(json["audioRetention"]["mode"], "delete");
        assert_eq!(json["visionModelPath"], "");
        assert_eq!(json["skipScreenshotAnalysis"], false);
        assert!(json.get("gpuIdleSeconds").is_some());
        let parsed: ProcessingSettings = serde_json::from_str(
            r#"{"audioRetention":{"mode":"keepDays","days":3},"visionModelPath":"C:/models/qwen-vl.gguf","skipScreenshotAnalysis":true,"hfTokenSet":true}"#,
        )
        .unwrap();
        // The retired "keep for N days" choice is read as "keep".
        assert_eq!(
            AudioRetention::from(parsed.audio_retention),
            AudioRetention::Keep
        );
        assert_eq!(parsed.vision_model_path, "C:/models/qwen-vl.gguf");
        assert!(parsed.skip_screenshot_analysis);
        // The stored flag is never read back from a saved file.
        assert!(!parsed.hf_token_set);
    }

    #[test]
    fn stored_audio_retention_settings_stay_readable() {
        let parse = |json: &str| -> AudioRetention {
            serde_json::from_str::<ProcessingSettings>(json)
                .unwrap()
                .audio_retention
                .into()
        };
        // Files written before the setting existed, or with the old shape, still load.
        assert_eq!(parse("{}"), AudioRetention::Delete);
        assert_eq!(
            parse(r#"{"audioRetention":{"mode":"delete","days":30}}"#),
            AudioRetention::Delete
        );
        assert_eq!(
            parse(r#"{"audioRetention":{"mode":"keep","days":7}}"#),
            AudioRetention::Keep
        );
        assert_eq!(parse(r#"{"audioRetention":{}}"#), AudioRetention::Delete);
        // The new shape has no `days`.
        let json = serde_json::to_value(ProcessingSettings::default()).unwrap();
        assert!(json["audioRetention"].get("days").is_none());
    }

    #[test]
    fn guard_policy_follows_the_settings() {
        let s = ProcessingSettings {
            gpu_idle_seconds: 3,
            gpu_max_util_percent: 60,
            ..ProcessingSettings::default()
        };
        let p = s.guard_policy();
        assert_eq!(p.idle_ms, 3000);
        assert_eq!(p.max_util_percent, 60);
    }

    #[test]
    fn explicit_worker_dir_wins() {
        assert_eq!(find_worker_dir("D:/w", None), PathBuf::from("D:/w"));
    }

    fn job_store() -> Store {
        let s = Store::open_in_memory().unwrap();
        s.create_meeting(&store::Meeting {
            id: "m1".into(),
            title: "t".into(),
            started_unix_ms: 1,
            duration_ms: None,
            state: store::MeetingState::Stopped,
            dir: "m1".into(),
        })
        .unwrap();
        let names: Vec<&str> = STAGES.iter().map(|s| s.as_str()).collect();
        s.create_job(
            "m1",
            &names,
            &serde_json::to_string(&JobOptions::default()).unwrap(),
            1,
        )
        .unwrap();
        s
    }

    fn external() -> JobOptions {
        JobOptions {
            llm: Some(queue::worker::LlmOptions {
                kind: LlmKind::External,
                model_path: None,
                ctx: None,
                base_url: Some("http://127.0.0.1:11434/v1".into()),
                model: Some("gemma".into()),
                cloud_confirmed: false,
            }),
            ..JobOptions::default()
        }
    }

    fn stage(s: &Store, st: Stage) -> store::StageRow {
        s.get_job("m1")
            .unwrap()
            .unwrap()
            .stages
            .into_iter()
            .find(|r| r.stage == st.as_str())
            .unwrap()
    }

    #[test]
    fn a_backend_chosen_later_reruns_the_skipped_stages_and_keeps_the_other_options() {
        let s = job_store();
        s.mark_stage_skipped("m1", "extract", "no language model backend was chosen", 5)
            .unwrap();
        s.mark_stage_skipped("m1", "reduce", "no language model backend was chosen", 5)
            .unwrap();
        s.set_stage_status("m1", "asr", StageStatus::Done, None, 5)
            .unwrap();
        // A call without a backend changes nothing.
        apply_llm_to_job(&s, "m1", &JobOptions::default()).unwrap();
        assert!(stage(&s, Stage::Extract).note.is_some());

        let mut chosen = external();
        chosen.language = "pl".into();
        apply_llm_to_job(&s, "m1", &chosen).unwrap();
        let job = s.get_job("m1").unwrap().unwrap();
        let stored = JobOptions::from_json(&job.options);
        assert_eq!(stored.llm.as_ref().unwrap().kind, LlmKind::External);
        // Only the backend is taken over; the language of the first call stays.
        assert_eq!(stored.language, "auto");
        for st in [Stage::Extract, Stage::Reduce] {
            let r = stage(&s, st);
            assert_eq!((r.status, r.note), (StageStatus::Pending, None));
        }
        assert_eq!(stage(&s, Stage::Asr).status, StageStatus::Done);
    }

    #[test]
    fn a_failed_extraction_runs_again_but_a_real_one_is_left_alone_and_a_running_one_blocks() {
        let s = job_store();
        s.set_stage_status("m1", "extract", StageStatus::Failed, Some("boom"), 5)
            .unwrap();
        s.set_stage_status("m1", "reduce", StageStatus::Done, None, 5)
            .unwrap();
        apply_llm_to_job(&s, "m1", &external()).unwrap();
        assert_eq!(stage(&s, Stage::Extract).status, StageStatus::Pending);
        // `reduce` really ran (no skip note): not repeated.
        assert_eq!(stage(&s, Stage::Reduce).status, StageStatus::Done);

        s.set_stage_status("m1", "extract", StageStatus::Running, None, 6)
            .unwrap();
        let e = apply_llm_to_job(&s, "m1", &external()).unwrap_err();
        assert_eq!(e.code, "busy");
        // A meeting without a job is not an error here.
        apply_llm_to_job(&s, "nope", &external()).unwrap();
    }

    #[test]
    fn the_screenshot_setting_reaches_a_job_that_exists_and_keeps_its_other_options() {
        let s = job_store();
        let options = JobOptions {
            language: "pl".into(),
            ..JobOptions::default()
        };
        s.set_job_options("m1", &serde_json::to_string(&options).unwrap(), 2)
            .unwrap();
        let stored = |s: &Store| JobOptions::from_json(&s.get_job("m1").unwrap().unwrap().options);
        assert!(!stored(&s).skip_vision);
        set_skip_vision(&s, "m1", true).unwrap();
        let after = stored(&s);
        assert!(after.skip_vision);
        assert_eq!(after.language, "pl");
        set_skip_vision(&s, "m1", false).unwrap();
        assert!(!stored(&s).skip_vision);
        // A meeting without a job is not an error.
        set_skip_vision(&s, "nope", true).unwrap();
    }

    #[test]
    fn screenshot_analysis_is_on_by_default_and_the_setup_flag_is_not_part_of_a_save() {
        let s = ProcessingSettings::default();
        assert!(s.describe_screenshots);
        assert!(!s.skip_reports && !s.first_run_done);
        let json = serde_json::to_string(&s).unwrap().to_lowercase();
        assert!(!json.contains("token") || json.contains("hftokenset"));
    }

    #[test]
    fn the_worker_folder_comes_from_the_installation_resources_when_it_has_one() {
        let dir = tempfile::Builder::new()
            .prefix("bbb-processing-worker-")
            .tempdir()
            .unwrap();
        let worker = dir.path().join("worker");
        std::fs::create_dir_all(&worker).unwrap();
        std::fs::write(worker.join("pyproject.toml"), "").unwrap();
        // The setting wins; without it the installation's folder is found (the development
        // override and the folders around the executable come after it).
        assert_eq!(
            find_worker_dir("D:/w", Some(dir.path())),
            PathBuf::from("D:/w")
        );
        if std::env::var_os("BBB_WORKER_DIR").is_none() {
            assert_eq!(find_worker_dir("", Some(dir.path())), worker);
        }
    }

    #[test]
    fn the_stage_list_has_the_extraction_stages_and_their_skip_note() {
        let json = serde_json::to_value(StageView {
            stage: Stage::Extract,
            status: StageStatus::Done,
            attempts: 0,
            error: None,
            note: Some("the meeting has no cycle".into()),
            fraction: None,
            message: None,
        })
        .unwrap();
        assert_eq!(json["stage"], "extract");
        assert_eq!(json["note"], "the meeting has no cycle");
        assert!(STAGES.contains(&Stage::Reduce));
    }

    #[test]
    fn llm_settings_travel_with_the_processing_settings_and_old_files_load() {
        let old: ProcessingSettings =
            serde_json::from_str(r#"{"processAfterRecording":"now","gpuIdleSeconds":9}"#).unwrap();
        assert_eq!(old.llm, LlmSettings::default());
        assert_eq!(old.process_after_recording, ProcessAfter::Now);
        let new: ProcessingSettings = serde_json::from_str(
            r#"{"llm":{"defaultKind":"external","external":{"baseUrl":"http://h:1/v1","model":"m"}}}"#,
        )
        .unwrap();
        assert_eq!(new.llm.default_kind, LlmKind::External);
        assert_eq!(new.llm.external.model, "m");
        assert_eq!(new.llm.managed.ctx, 16384);
        let json = serde_json::to_string(&new).unwrap();
        // No key material is ever part of the settings.
        assert!(!json.to_lowercase().contains("apikey"));
    }

    /// A finished meeting of a project, without a job.
    fn unprocessed_meeting_store() -> Arc<Mutex<Store>> {
        let s = job_store();
        s.delete_job("m1").unwrap();
        s.set_report_settings(
            "m1",
            &store::ReportSettings {
                cycle_id: Some("NOMAD".into()),
                ..Default::default()
            },
        )
        .unwrap();
        Arc::new(Mutex::new(s))
    }

    fn external_backend(proc: &Processing) {
        proc.modify_settings(|s| {
            s.llm.default_kind = LlmKind::External;
            s.llm.external.base_url = "http://127.0.0.1:9/v1".into();
            s.llm.external.model = "m".into();
        })
        .unwrap();
    }

    fn job_options(store: &Mutex<Store>) -> JobOptions {
        let job = store.lock().unwrap().get_job("m1").unwrap().unwrap();
        JobOptions::from_json(&job.options)
    }

    #[test]
    fn scheduling_or_forcing_a_meeting_without_a_job_plans_the_report_like_process() {
        for force in [false, true] {
            let dir = test_tmp::TestDir::new("proc-plan-new-job");
            let store = unprocessed_meeting_store();
            let proc = Processing::new_for_test(
                store.clone(),
                dir.path(),
                Arc::new(FastRunner),
                Arc::new(AlwaysBusyGate),
            );
            external_backend(&proc);
            proc.modify_settings(|s| s.describe_screenshots = false)
                .unwrap();
            if force {
                proc.force_process("m1").unwrap();
            } else {
                let at = queue::now_ms() + 3_600_000;
                let view = proc.schedule_job("m1", Some(at)).unwrap();
                assert_eq!(view.scheduled_unix_ms, Some(at));
                assert!(view.stages.iter().all(|s| s.attempts == 0));
            }
            let options = job_options(&store);
            assert_eq!(options.llm.map(|l| l.kind), Some(LlmKind::External));
            assert!(options.skip_vision);
        }
    }

    #[test]
    fn a_refused_plan_creates_no_job_for_force_or_schedule() {
        let dir = test_tmp::TestDir::new("proc-plan-refused");
        let store = unprocessed_meeting_store();
        let proc = Processing::new_for_test(
            store.clone(),
            dir.path(),
            Arc::new(FastRunner),
            Arc::new(AlwaysBusyGate),
        );
        external_backend(&proc);
        let not_ready = |_: &JobOptions| Err(IpcError::new("setup_llm", "not ready"));
        let err = proc
            .force_process_with("m1", |_| false, not_ready)
            .unwrap_err();
        assert_eq!(err.code, "setup_llm");
        let err = proc
            .schedule_job_with("m1", None, |_| false, not_ready)
            .unwrap_err();
        assert_eq!(err.code, "setup_llm");
        assert!(store.lock().unwrap().get_job("m1").unwrap().is_none());
    }

    #[test]
    fn an_import_whose_backend_cannot_be_used_fails_instead_of_skipping_the_report() {
        for process_now in [false, true] {
            let dir = test_tmp::TestDir::new("proc-import-refused");
            let store = unprocessed_meeting_store();
            let proc = Processing::new_for_test(
                store.clone(),
                dir.path(),
                Arc::new(FastRunner),
                Arc::new(AlwaysBusyGate),
            );
            // Saving refuses such a value; a settings file edited by hand can hold it.
            {
                let mut s = proc.settings.lock().unwrap();
                s.llm.default_kind = LlmKind::External;
                s.llm.external.base_url = "not an address".into();
                s.llm.external.model = "m".into();
            }
            proc.enqueue_imported("m1", JobOptions::default(), process_now, |_| false)
                .unwrap();
            let view = proc.job_view("m1").unwrap();
            assert_eq!(view.state, JobState::Failed);
            assert!(view.stages[0]
                .error
                .as_deref()
                .unwrap()
                .contains("external"));
            assert!(view.stages.iter().all(|s| s.note.is_none()));
        }
    }

    struct FastRunner;
    impl queue::StageRunner for FastRunner {
        fn run(&self, _meeting_id: &str, _stage: Stage) -> Result<(), queue::RunError> {
            Ok(())
        }
    }

    struct AlwaysBusyGate;
    impl GpuGate for AlwaysBusyGate {
        fn check(&self, _stage: Stage) -> GateDecision {
            GateDecision::Wait("GPU busy".into())
        }
    }

    #[test]
    fn gpu_override_auto_resets_when_queue_becomes_idle_and_schedule_force_work() {
        let dir = test_tmp::TestDir::new("proc-queue-ctrl");
        let store = Arc::new(Mutex::new(job_store()));
        let proc = Processing::new_for_test(
            store.clone(),
            dir.path(),
            Arc::new(FastRunner),
            Arc::new(AlwaysBusyGate),
        );

        let ovr = QueueGpuOverrideDto {
            gpu_max_util_percent: 95,
            gpu_idle_seconds: 1,
        };
        let q = proc.set_gpu_override(Some(ovr)).unwrap();
        assert_eq!(q.gpu_override, Some(ovr));
        assert_eq!(q.jobs.len(), 1);
        assert!(q.jobs[0].eta_seconds.is_some());

        // Schedule the job into the future and verify scheduled_unix_ms is surfaced.
        let future = queue::now_ms() + 600_000;
        let scheduled = proc.schedule_job("m1", Some(future)).unwrap();
        assert_eq!(scheduled.scheduled_unix_ms, Some(future));

        // Force process clears the schedule, bypasses the AlwaysBusyGate, and drives to Done.
        let forced = proc.force_process("m1").unwrap();
        assert_eq!(forced.scheduled_unix_ms, None);

        // Wait for the fast background driver to finish the job and drop back to idle.
        for _ in 0..100 {
            let q_now = proc.queue_state().unwrap();
            if q_now.jobs[0].state == JobState::Done && !proc.driver_running.load(Ordering::SeqCst)
            {
                assert_eq!(q_now.jobs[0].progress, 1.0);
                assert_eq!(q_now.jobs[0].eta_seconds, None);
                assert_eq!(
                    q_now.gpu_override, None,
                    "gpu_override must auto-reset when zero active/waiting/scheduled jobs remain"
                );
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("queue driver did not finish forced job in time");
    }

    #[test]
    fn force_process_interrupts_running_job_runs_forced_first_and_resumes_interrupted() {
        struct AllowGate;
        impl GpuGate for AllowGate {
            fn check(&self, _stage: Stage) -> GateDecision {
                GateDecision::Go
            }
        }
        type EventLog = Arc<Mutex<Vec<(String, Stage, &'static str)>>>;
        struct PreemptableRunner {
            m1_diarize_started: Arc<AtomicBool>,
            allow_m1_diarize: Arc<AtomicBool>,
            events: EventLog,
        }
        impl queue::StageRunner for PreemptableRunner {
            fn run(&self, _meeting_id: &str, _stage: Stage) -> Result<(), queue::RunError> {
                Ok(())
            }
            fn run_cancellable(
                &self,
                meeting_id: &str,
                stage: Stage,
                cancel: &AtomicBool,
            ) -> Result<(), queue::RunError> {
                self.events
                    .lock()
                    .unwrap()
                    .push((meeting_id.to_string(), stage, "start"));
                if meeting_id == "m1"
                    && stage == Stage::Diarize
                    && !self.allow_m1_diarize.load(Ordering::SeqCst)
                {
                    self.m1_diarize_started.store(true, Ordering::SeqCst);
                    while !cancel.load(Ordering::SeqCst) {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    self.events
                        .lock()
                        .unwrap()
                        .push((meeting_id.to_string(), stage, "cancelled"));
                    return Err(queue::RunError::cancelled());
                }
                self.events
                    .lock()
                    .unwrap()
                    .push((meeting_id.to_string(), stage, "done"));
                Ok(())
            }
        }

        let dir = test_tmp::TestDir::new("proc-force-preempt");
        let store = job_store();
        store
            .create_meeting(&store::Meeting {
                id: "m2".into(),
                title: "Second".into(),
                started_unix_ms: 2,
                duration_ms: Some(60_000),
                state: store::MeetingState::Stopped,
                dir: "m2".into(),
            })
            .unwrap();
        let stage_names: Vec<&str> = STAGES.iter().map(|s| s.as_str()).collect();
        store.create_job("m2", &stage_names, "{}", 2).unwrap();
        let store = Arc::new(Mutex::new(store));

        let m1_diarize_started = Arc::new(AtomicBool::new(false));
        let allow_m1_diarize = Arc::new(AtomicBool::new(false));
        let events = Arc::new(Mutex::new(Vec::new()));
        let runner = Arc::new(PreemptableRunner {
            m1_diarize_started: m1_diarize_started.clone(),
            allow_m1_diarize: allow_m1_diarize.clone(),
            events: events.clone(),
        });
        let proc = Processing::new_for_test(store, dir.path(), runner, Arc::new(AllowGate));

        // Start driving m1 (Asr finishes, Diarize blocks).
        proc.kick();
        for _ in 0..200 {
            if m1_diarize_started.load(Ordering::SeqCst) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            m1_diarize_started.load(Ordering::SeqCst),
            "m1 did not reach Diarize"
        );

        // Allow m1's resumed Diarize to succeed once m2 finishes, then force-process m2.
        allow_m1_diarize.store(true, Ordering::SeqCst);
        proc.force_process("m2").unwrap();

        // Wait until both m2 and m1 reach Done.
        for _ in 0..300 {
            let q = proc.queue_state().unwrap();
            let done_count = q.jobs.iter().filter(|j| j.state == JobState::Done).count();
            if done_count == 2 {
                let log = events.lock().unwrap();
                let cancel_pos = log
                    .iter()
                    .position(|e| e.0 == "m1" && e.1 == Stage::Diarize && e.2 == "cancelled")
                    .expect("m1 Diarize should have been cancelled");
                let m2_start_pos = log
                    .iter()
                    .position(|e| e.0 == "m2" && e.1 == Stage::Asr && e.2 == "start")
                    .expect("m2 should have started");
                let m1_resume_pos = log
                    .iter()
                    .position(|e| e.0 == "m1" && e.1 == Stage::Diarize && e.2 == "done")
                    .expect("m1 Diarize should have resumed and completed");
                assert!(
                    cancel_pos < m2_start_pos && m2_start_pos < m1_resume_pos,
                    "expected m1 cancel -> m2 run -> m1 resume, got: {log:?}"
                );
                // m1's Asr must have run only once (prior progress preserved).
                let m1_asr_runs = log
                    .iter()
                    .filter(|e| e.0 == "m1" && e.1 == Stage::Asr && e.2 == "done")
                    .count();
                assert_eq!(m1_asr_runs, 1);
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("queue driver did not finish m2 and resumed m1 in time");
    }

    #[test]
    fn a_cancel_pressed_before_the_import_starts_working_reaches_the_import() {
        let dir = test_tmp::TestDir::new("proc-import-cancel");
        let proc = Processing::new_for_test(
            Arc::new(Mutex::new(job_store())),
            dir.path(),
            Arc::new(FastRunner),
            Arc::new(AlwaysBusyGate),
        );
        // Nothing registered yet: Cancel has nothing to stop.
        assert!(!proc.cancel_import());
        // The import registers first and prepares afterwards, so Cancel finds it at once.
        let (flag, guard) = proc.begin_import();
        assert!(proc.cancel_import());
        assert!(flag.load(Ordering::SeqCst));
        drop(guard);
        assert!(!proc.cancel_import());
    }

    #[test]
    fn app_stage_runner_hands_the_cancel_flag_to_the_worker_process() {
        let python = ["python3", "python"].into_iter().find(|p| {
            std::process::Command::new(p)
                .arg("--version")
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .is_ok_and(|s| s.success())
        });
        let Some(python) = python else {
            eprintln!("skipped: no Python interpreter found");
            return;
        };
        let dir = test_tmp::TestDir::new("proc-app-runner-cancel");
        let script = dir.path().join("slow_worker.py");
        let marker = dir.path().join("m1").join("work").join("started");
        std::fs::write(
            &script,
            "import pathlib, sys, time; pathlib.Path(sys.argv[1]).write_text('x'); time.sleep(30)",
        )
        .unwrap();
        std::fs::create_dir_all(dir.path().join("m1").join("work")).unwrap();

        let store = Arc::new(Mutex::new(job_store()));
        let root = dir.path().to_path_buf();
        let cfg = WorkerConfig {
            uv: "uv-is-not-used".into(),
            worker_dir: "worker".into(),
            env_dir: "env".into(),
            uv_cache_dir: None,
            uv_python_dir: None,
            managed_python: false,
            models_dir: None,
            llama_server: None,
            llama_draft: None,
            hf_token: None,
            step_timeout: Duration::from_secs(60),
            llm_api_key: None,
        };
        let inner = PipelineRunner::new(
            store,
            move || RunnerSettings {
                worker: cfg.clone(),
                meeting_root: root.clone(),
                retention: AudioRetention::Keep,
                reports_wanted: true,
                voice: Default::default(),
            },
            |_, _, _, _| {},
        )
        .with_launcher(queue::worker::Launcher {
            program: python.into(),
            args: vec![script.into(), marker.clone().into()],
        });
        let runner = Arc::new(AppStageRunner {
            inner,
            settings: Arc::new(Mutex::new(ProcessingSettings::default())),
        });

        let cancel = Arc::new(AtomicBool::new(false));
        let handle = {
            let runner = runner.clone();
            let cancel = cancel.clone();
            std::thread::spawn(move || {
                queue::StageRunner::run_cancellable(&*runner, "m1", Stage::Asr, &cancel)
            })
        };
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        while !marker.exists() {
            if handle.is_finished() {
                panic!(
                    "the runner ended before the worker started: {:?}",
                    handle.join()
                );
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the fake worker did not start"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        let cancelled_at = std::time::Instant::now();
        cancel.store(true, Ordering::SeqCst);
        let err = handle.join().unwrap().unwrap_err();
        assert!(err.cancelled, "an interrupted stage must report cancelled");
        assert!(
            cancelled_at.elapsed() < Duration::from_secs(10),
            "the worker was not interrupted: {:?}",
            cancelled_at.elapsed()
        );
    }

    /// A meeting of a project set to `kind`, with every backend configured.
    fn meeting_of_a_project_set_to(kind: &str) -> (Arc<Mutex<Store>>, LlmSettings) {
        let store = unprocessed_meeting_store();
        store
            .lock()
            .unwrap()
            .set_project_prefs(&store::ProjectPrefs {
                cycle_id: "NOMAD".into(),
                llm_kind_override: Some(kind.into()),
                llm_model_override: Some("project-model".into()),
                ..Default::default()
            })
            .unwrap();
        let mut settings = LlmSettings::default();
        settings.managed.model_path = "gemma.gguf".into();
        settings.external.base_url = "http://192.0.2.1:9/v1".into();
        settings.external.model = "m".into();
        settings.cloud.base_url = "https://api.example.com/v1".into();
        settings.cloud.model = "gpt-test".into();
        (store, settings)
    }

    fn processing_with(
        store: Arc<Mutex<Store>>,
        root: &Path,
        llm: &LlmSettings,
    ) -> Arc<Processing> {
        let proc =
            Processing::new_for_test(store, root, Arc::new(FastRunner), Arc::new(AlwaysBusyGate));
        proc.settings.lock().unwrap().llm = llm.clone();
        proc
    }

    #[test]
    fn an_explicit_local_model_never_goes_to_the_external_server_of_a_project() {
        let dir = test_tmp::TestDir::new("proc-explicit-managed");
        let (store, settings) = meeting_of_a_project_set_to("external");
        let proc = processing_with(store.clone(), dir.path(), &settings);
        let mut job = JobOptions::default();
        plan_job_llm(
            &store.lock().unwrap(),
            "m1",
            &settings,
            LlmRequested::Backend(LlmKind::Managed),
            &|_| false,
            &mut job,
        )
        .unwrap();
        proc.process("m1", job).unwrap();
        let chosen = |store: &Mutex<Store>| {
            let llm = job_options(store).llm.unwrap();
            assert_eq!(llm.kind, LlmKind::Managed);
            assert_eq!(llm.model_path.as_deref(), Some("gemma.gguf"));
            assert_eq!(llm.base_url, None);
        };
        chosen(&store);
        // A retry of a job that never started keeps the choice.
        proc.retry_with("m1", |_| false, |_| Ok(())).unwrap();
        chosen(&store);
    }

    #[test]
    fn no_draft_on_a_confirmed_cloud_project_sends_nothing_anywhere() {
        for job_exists in [false, true] {
            let dir = test_tmp::TestDir::new("proc-no-draft");
            let (store, settings) = meeting_of_a_project_set_to("cloud");
            let proc = processing_with(store.clone(), dir.path(), &settings);
            llm::confirm_cloud(&store.lock().unwrap(), &settings, "m1", 7).unwrap();
            if job_exists {
                proc.enqueue_only("m1", JobOptions::default()).unwrap();
                assert!(job_options(&store).llm.is_some());
            }
            let mut job = JobOptions::default();
            plan_job_llm(
                &store.lock().unwrap(),
                "m1",
                &settings,
                LlmRequested::NoDraft,
                &|_| true,
                &mut job,
            )
            .unwrap();
            assert_eq!(job.llm, None);
            proc.process("m1", job).unwrap();
            assert_eq!(job_options(&store).llm, None, "existing: {job_exists}");
            proc.retry_with("m1", |_| true, |_| Ok(())).unwrap();
            assert_eq!(job_options(&store).llm, None, "retry: {job_exists}");
            assert_eq!(store.lock().unwrap().get_llm_choice("m1").unwrap(), None);
        }
    }

    #[test]
    fn project_prefs_override_llm_kind_and_model_on_job_options() {
        let s = job_store();
        s.set_report_settings(
            "m1",
            &store::ReportSettings {
                cycle_id: Some("NOMAD".into()),
                ..Default::default()
            },
        )
        .unwrap();
        s.set_project_prefs(&store::ProjectPrefs {
            cycle_id: "NOMAD".into(),
            local_save_enabled: false,
            local_save_dir: String::new(),
            llm_kind_override: Some("external".into()),
            llm_model_override: Some("qwen3:14b".into()),
            audio_retention: None,
        })
        .unwrap();

        let mut llm_settings = LlmSettings::default();
        llm_settings.external.base_url = "http://127.0.0.1:11434/v1".into();
        llm_settings.external.model = "default-model".into();

        let mut opts = JobOptions::default();
        apply_project_prefs_to_job_options(&s, "m1", &llm_settings, &mut opts).unwrap();
        let chosen = opts.llm.unwrap();
        assert_eq!(chosen.kind, LlmKind::External);
        assert_eq!(chosen.model.as_deref(), Some("qwen3:14b"));
    }

    #[test]
    fn eta_decreases_as_live_progress_advances() {
        let s = job_store();
        s.set_stage_status("m1", "asr", StageStatus::Running, None, 1_000)
            .unwrap();
        let job = s.get_job("m1").unwrap().unwrap();
        let p0 = queue::progress_with_live(&job, Some((Stage::Asr, 0.0)));
        let p1 = queue::progress_with_live(&job, Some((Stage::Asr, 0.9)));
        assert!(p1 > p0);
        let eta0 =
            estimate_eta_seconds(&job, JobState::Running, p0, Some(600_000), 11_000).unwrap();
        let eta1 =
            estimate_eta_seconds(&job, JobState::Running, p1, Some(600_000), 11_000).unwrap();
        assert!(eta1 < eta0);
        assert_eq!(
            estimate_eta_seconds(&job, JobState::Done, 1.0, Some(600_000), 11_000),
            None
        );
    }

    #[test]
    fn vision_settings_persist_and_skip_screenshot_analysis_skips_vision_stage() {
        let dir = test_tmp::TestDir::new("proc-vision");
        let store = Arc::new(Mutex::new(job_store()));
        {
            let s = store.lock().unwrap();
            for st in [
                Stage::Asr,
                Stage::Diarize,
                Stage::Merge,
                Stage::SpeakerId,
                Stage::Clips,
            ] {
                s.set_stage_status("m1", st.as_str(), StageStatus::Done, None, 1)
                    .unwrap();
            }
        }
        let proc = Processing::new_for_test(
            store.clone(),
            dir.path(),
            Arc::new(FastRunner),
            Arc::new(AlwaysBusyGate),
        );
        let mut s = proc.settings().unwrap();
        s.vision_model_path = dir
            .path()
            .join("qwen-vl.gguf")
            .to_string_lossy()
            .into_owned();
        s.skip_screenshot_analysis = true;
        proc.save_settings(s).unwrap();

        let reloaded = ProcessingSettings::load(&dir.path().join("processing.json"));
        assert!(reloaded.skip_screenshot_analysis);
        assert!(reloaded.vision_model_path.ends_with("qwen-vl.gguf"));
        assert_eq!(
            vision_dir_override(&reloaded.vision_model_path).as_deref(),
            Some(dir.path())
        );

        proc.prepare_step("m1");
        let job = store.lock().unwrap().get_job("m1").unwrap().unwrap();
        let vision_row = job.stages.iter().find(|r| r.stage == "vision").unwrap();
        assert_eq!(vision_row.status, StageStatus::Done);
        assert!(vision_row.note.is_some());
    }

    #[test]
    fn save_settings_validates_voice_suggest_against_active_speaker_threshold() {
        let dir = test_tmp::TestDir::new("proc-voice-threshold");
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let proc = Processing::new_for_test(
            Arc::clone(&store),
            dir.path(),
            Arc::new(FastRunner),
            Arc::new(AlwaysBusyGate),
        );
        let mut s = proc.settings().unwrap();
        // Default voice_accept is 0.75, but raising speaker_threshold to 0.90 allows suggest = 0.80.
        s.voice_suggest = 0.80;
        assert!(proc.save_settings_with_threshold(s.clone(), 0.75).is_err());
        assert!(proc.save_settings_with_threshold(s.clone(), 0.90).is_ok());

        // Suggest above active speaker_threshold is still rejected.
        s.voice_suggest = 0.95;
        assert!(proc.save_settings_with_threshold(s, 0.90).is_err());

        // Lowering speaker_threshold below an existing voice_suggest does not block unrelated saves,
        // but changing voice_suggest above the lowered threshold is rejected.
        let mut s2 = proc.settings().unwrap();
        s2.skip_screenshot_analysis = true;
        assert!(proc.save_settings_with_threshold(s2.clone(), 0.50).is_ok());
        s2.voice_suggest = 0.55;
        assert!(proc.save_settings_with_threshold(s2, 0.50).is_err());
    }

    #[test]
    fn find_worker_dir_release_prefers_resource_dir_and_ignores_env_and_parents() {
        let dir = test_tmp::TestDir::new("proc-worker-release");
        let res = dir.path().join("res");
        let res_worker = res.join("worker");
        std::fs::create_dir_all(&res_worker).unwrap();
        std::fs::write(res_worker.join("pyproject.toml"), "").unwrap();

        let parent_worker = dir.path().join("worker");
        std::fs::create_dir_all(&parent_worker).unwrap();
        std::fs::write(parent_worker.join("pyproject.toml"), "").unwrap();
        let nested_exe = dir.path().join("sub").join("deep").join("app.exe");
        std::fs::create_dir_all(nested_exe.parent().unwrap()).unwrap();
        let env_dir = std::ffi::OsStr::new("D:/env-worker");

        // Release ignores BBB_WORKER_DIR and picks resource_dir/worker.
        assert_eq!(
            find_worker_dir_in("", Some(&res), Some(env_dir), Some(&nested_exe), false),
            res_worker
        );
        // Release without resource_dir ignores parent-folder search and BBB_WORKER_DIR.
        assert_eq!(
            find_worker_dir_in("", None, Some(env_dir), Some(&nested_exe), false),
            PathBuf::from("worker")
        );
        // Release still checks worker/ directly next to the executable.
        let sibling_worker = nested_exe.parent().unwrap().join("worker");
        std::fs::create_dir_all(&sibling_worker).unwrap();
        std::fs::write(sibling_worker.join("pyproject.toml"), "").unwrap();
        assert_eq!(
            find_worker_dir_in("", None, Some(env_dir), Some(&nested_exe), false),
            sibling_worker
        );
    }

    #[test]
    fn a_model_check_during_an_update_guesses_nothing() {
        let mut last = HashMap::new();
        assert_eq!(model_states_of(None, true, &mut last), None);
        let checked = vec![("whisper-turbo".to_string(), ModelCacheState::Ready)];
        model_states_of(Some(checked), false, &mut last);
        let kept = model_states_of(None, true, &mut last).unwrap();
        assert_eq!(kept.len(), 1);
        assert!(model_states_of(None, false, &mut last).unwrap().is_empty());
    }

    #[test]
    fn build_model_statuses_maps_ready_older_and_missing_states() {
        let mut states = HashMap::new();
        states.insert("whisper-turbo".to_string(), ModelCacheState::Ready);
        states.insert("vision".to_string(), ModelCacheState::Older);

        let list = build_model_statuses(&states);
        assert_eq!(list.len(), 3);
        let by_key: HashMap<_, _> = list.iter().map(|m| (m.key.as_str(), m)).collect();
        assert!(!by_key.contains_key("whisper-large-v3"));
        assert_eq!(by_key["whisper-turbo"].status, ModelCacheState::Ready);
        assert!(by_key["whisper-turbo"].cached);
        assert_eq!(by_key["vision"].status, ModelCacheState::Older);
        assert!(!by_key["vision"].cached);
        assert_eq!(by_key["diarization"].status, ModelCacheState::Missing);
        assert!(!by_key["diarization"].cached);

        // Empty map (e.g. when the worker is unavailable) marks every model missing.
        let fallback = build_model_statuses(&HashMap::new());
        assert_eq!(fallback.len(), MODEL_INFO.len());
        assert!(fallback
            .iter()
            .all(|m| m.status == ModelCacheState::Missing && !m.cached));
    }

    #[test]
    fn the_search_model_is_left_out_of_setup_and_blocks_no_meeting() {
        let states = HashMap::from([(SEARCH_KEY.to_string(), ModelCacheState::Missing)]);
        assert!(build_model_statuses(&states)
            .iter()
            .all(|m| m.key != SEARCH_KEY));

        let dir = tempfile::tempdir().unwrap();
        let proc = draft_test_service(dir.path());
        assert!(proc.download_models(vec![SEARCH_KEY.into()]).is_err());

        let (release, wait) = std::sync::mpsc::channel::<()>();
        proc.start_search_download(move |_, _| {
            let _ = wait.recv_timeout(Duration::from_secs(10));
            Ok(true)
        })
        .unwrap();
        // The flags the setup reads to decide whether a meeting can be processed stay clear.
        assert!(!proc.models_busy());
        assert!(proc.models_active_keys().is_empty());
        let status = proc.search_model_status_from(|| panic!("no process during a download"));
        assert!(status.downloading && status.status.is_none());
        let again = proc.start_search_download(|_, _| Ok(true));
        assert_eq!(again.unwrap_err().code, "busy");

        release.send(()).unwrap();
        for _ in 0..500 {
            if proc.search_download.lock().unwrap().is_none() {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("the download did not finish");
    }

    #[test]
    fn a_failed_search_model_thread_does_not_stay_busy() {
        let dir = tempfile::tempdir().unwrap();
        let proc = draft_test_service(dir.path());
        proc.start_search_download(|_, _| panic!("the download crashed"))
            .unwrap();
        for _ in 0..500 {
            if proc.search_download.lock().unwrap().is_none() {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("the download stays busy");
    }

    #[test]
    fn the_search_model_download_never_updates_the_environment() {
        let dir = test_tmp::TestDir::new("proc-search-env");
        let proc = draft_test_service(dir.path());
        let mut cfg = proc.worker_config();
        cfg.env_dir = dir.path().join("env");
        cfg.worker_dir = dir.path().to_path_buf();
        cfg.managed_python = false;
        std::fs::create_dir_all(cfg.env_dir.join("Scripts")).unwrap();
        std::fs::write(cfg.env_dir.join("pyvenv.cfg"), "home = x").unwrap();
        std::fs::write(cfg.env_dir.join("Scripts/python.exe"), "x").unwrap();
        // An outdated environment: the check fails, anything else would succeed.
        let log = dir.path().join("calls.txt");
        #[cfg(windows)]
        {
            cfg.uv = dir.path().join("uv.cmd");
            let script = format!(
                "@echo off\r\necho %*>>\"{}\"\r\n\
                 echo %* | findstr /C:--check >nul && exit /b 1\r\nexit /b 0\r\n",
                log.display()
            );
            std::fs::write(&cfg.uv, script).unwrap();
        }
        #[cfg(not(windows))]
        {
            use std::os::unix::fs::PermissionsExt;
            cfg.uv = dir.path().join("uv.sh");
            let script = format!(
                "#!/bin/sh\necho \"$@\" >> '{}'\ncase \"$*\" in *--check*) exit 1;; esac\n",
                log.display()
            );
            std::fs::write(&cfg.uv, script).unwrap();
            std::fs::set_permissions(&cfg.uv, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let error = fetch_search_model(&cfg, &AtomicBool::new(false), &mut |_| {}).unwrap_err();
        assert_eq!(error.message, "update the environment first");
        let calls = std::fs::read_to_string(log).unwrap();
        assert_eq!(calls.lines().count(), 1, "{calls}");
        assert!(calls.contains("--check"), "{calls}");
    }

    #[test]
    fn the_draft_is_wanted_only_for_the_default_managed_model() {
        let dir = test_tmp::TestDir::new("proc-draft-wanted");
        let gemma = dir.path().join("gemma-4-12b-it-q4_k_m.GGUF");
        let other = dir.path().join("qwen3-14b.gguf");
        std::fs::write(&gemma, b"GGUF").unwrap();
        std::fs::write(&other, b"GGUF").unwrap();
        let mut wanted = ProcessingSettings::default();
        wanted.llm.default_kind = LlmKind::Managed;
        wanted.llm.managed.model_path = gemma.to_string_lossy().into_owned();
        assert!(draft_wanted(&wanted));

        let changed = |change: &dyn Fn(&mut ProcessingSettings)| {
            let mut s = wanted.clone();
            change(&mut s);
            draft_wanted(&s)
        };
        assert!(!changed(&|s| s.draft_download_declined = true));
        assert!(!changed(&|s| s.skip_reports = true));
        assert!(!changed(&|s| s.llm.default_kind = LlmKind::External));
        assert!(!changed(&|s| s.llm.managed.model_path.clear()));
        assert!(!changed(&|s| {
            s.llm.managed.model_path = other.to_string_lossy().into_owned();
        }));
        std::fs::remove_file(&gemma).unwrap();
        assert!(!draft_wanted(&wanted));
    }

    #[test]
    fn the_draft_is_not_fetched_for_a_gpu_that_can_never_use_it() {
        assert!(!gpu_can_use_draft(None));
        assert!(!gpu_can_use_draft(Some(8_192)));
        assert!(!gpu_can_use_draft(Some(10_240)));
        assert!(gpu_can_use_draft(Some(DRAFT_MIN_TOTAL_MIB)));
        assert!(gpu_can_use_draft(Some(12_288)));
    }

    fn draft_test_service(dir: &Path) -> Arc<Processing> {
        Processing::new_for_test(
            Arc::new(Mutex::new(Store::open_in_memory().unwrap())),
            dir,
            Arc::new(FastRunner),
            Arc::new(AlwaysBusyGate),
        )
    }

    /// Stands in for the download: runs until it is cancelled.
    fn until_cancelled(
        _: &Path,
        cancel: &Arc<AtomicBool>,
        _: &mut dyn FnMut(DownloadProgress),
    ) -> Result<(), DownloadError> {
        for _ in 0..1000 {
            if cancel.load(Ordering::SeqCst) {
                return Err(DownloadError::Cancelled);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        Ok(())
    }

    fn failing(
        _: &Path,
        _: &Arc<AtomicBool>,
        _: &mut dyn FnMut(DownloadProgress),
    ) -> Result<(), DownloadError> {
        Err(DownloadError::Failed("offline".into()))
    }

    fn draft_running(proc: &Processing) -> bool {
        proc.draft.lock().unwrap().running.is_some()
    }

    fn wait_for_the_draft(proc: &Processing) {
        for _ in 0..1000 {
            if !draft_running(proc) {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("the draft download did not end");
    }

    #[test]
    fn a_cancel_right_after_the_start_counts_and_is_remembered() {
        let dir = test_tmp::TestDir::new("proc-draft-cancel");
        let proc = draft_test_service(dir.path());
        proc.start_draft_download(true, until_cancelled).unwrap();
        // No wait: the thread may not have run yet.
        proc.cancel_draft_download().unwrap();
        assert!(proc.settings_snapshot().draft_download_declined);
        wait_for_the_draft(&proc);
        // Neither a settings save nor an automatic start brings it back.
        proc.save_settings(ProcessingSettings::default()).unwrap();
        assert!(proc.settings_snapshot().draft_download_declined);
        proc.start_draft_download(false, until_cancelled).unwrap();
        assert!(!draft_running(&proc));
        // A click does.
        proc.start_draft_download(true, until_cancelled).unwrap();
        assert!(!proc.settings_snapshot().draft_download_declined);
        proc.cancel_draft_download().unwrap();
        wait_for_the_draft(&proc);
    }

    #[test]
    fn a_draft_download_stays_apart_from_the_other_setup_downloads() {
        let dir = test_tmp::TestDir::new("proc-draft-apart");
        let proc = draft_test_service(dir.path());
        proc.start_draft_download(true, until_cancelled).unwrap();
        assert!(!proc.models_busy());
        assert!(proc.draft_status().downloading);
        let again = proc.download_models(vec![DRAFT_KEY.into()]).unwrap_err();
        assert_eq!(again.code, "busy");
        let mixed = proc
            .download_models(vec!["whisper-turbo".into(), DRAFT_KEY.into()])
            .unwrap_err();
        assert_eq!(mixed.code, "invalid");
        assert!(!proc.models_busy());

        proc.cancel_setup_tasks();
        let stopped = proc
            .draft
            .lock()
            .unwrap()
            .running
            .as_ref()
            .is_some_and(|c| c.load(Ordering::SeqCst));
        assert!(!stopped);
        proc.cancel_draft_download().unwrap();
        wait_for_the_draft(&proc);
        assert!(!proc.draft_status().downloading);
    }

    #[test]
    fn a_failed_draft_download_is_not_started_by_itself_again() {
        let dir = test_tmp::TestDir::new("proc-draft-failed");
        let proc = draft_test_service(dir.path());
        proc.start_draft_download(false, failing).unwrap();
        wait_for_the_draft(&proc);
        proc.start_draft_download(false, until_cancelled).unwrap();
        assert!(!draft_running(&proc));
        assert!(!proc.settings_snapshot().draft_download_declined);
    }

    /// Reports whether the draft lock was held while the last event of a download went out.
    struct LastEventProbe {
        proc: std::sync::OnceLock<std::sync::Weak<Processing>>,
        locked: Mutex<std::sync::mpsc::Sender<bool>>,
    }

    impl ProcessingHooks for LastEventProbe {
        fn emit_queue(&self, _: &QueueState) {}
        fn emit_models_progress(&self, payload: serde_json::Value) {
            if !payload["message"]
                .as_str()
                .is_some_and(|m| m.starts_with("Failed"))
            {
                return;
            }
            let proc = self.proc.get().and_then(std::sync::Weak::upgrade).unwrap();
            let locked = proc.draft.try_lock().is_err();
            self.locked.lock().unwrap().send(locked).unwrap();
        }
        fn emit_models_changed(&self) {}
        fn emit_setup_progress(&self, _: serde_json::Value) {}
        fn emit_model_scan_progress(&self, _: serde_json::Value) {}
        fn on_reduce_completed(&self, _: &str) {}
        fn speaker_recognition_threshold(&self) -> f32 {
            crate::settings::DEFAULT_SPEAKER_RECOGNITION_THRESHOLD
        }
    }

    #[test]
    fn no_new_draft_download_can_report_before_the_last_event_of_the_old_one() {
        let dir = test_tmp::TestDir::new("proc-draft-last-event");
        let (locked, answers) = std::sync::mpsc::channel();
        let probe = Arc::new(LastEventProbe {
            proc: std::sync::OnceLock::new(),
            locked: Mutex::new(locked),
        });
        let proc = Processing::new_for_test_with_hooks(
            probe.clone(),
            Arc::new(Mutex::new(Store::open_in_memory().unwrap())),
            dir.path(),
            Arc::new(FastRunner),
            Arc::new(AlwaysBusyGate),
            Arc::new(Vec::new),
        );
        probe.proc.set(Arc::downgrade(&proc)).unwrap();

        proc.start_draft_download(true, failing).unwrap();

        assert!(answers.recv_timeout(Duration::from_secs(5)).unwrap());
        wait_for_the_draft(&proc);
    }

    #[test]
    fn the_draft_counts_as_downloaded_only_when_complete() {
        let dir = test_tmp::TestDir::new("proc-draft-status");
        let proc = draft_test_service(dir.path());
        assert!(!proc.draft_status().cached);
        let path = draft_model_path(&proc.local_data_dir);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"GGUF").unwrap();
        assert!(!proc.draft_status().cached);
        assert_eq!(proc.draft_status().status, ModelCacheState::Missing);
        assert_eq!(
            proc.worker_config().llama_draft.as_deref(),
            Some(path.as_path())
        );
    }

    #[test]
    fn cancelling_without_a_draft_download_declines_nothing() {
        let dir = test_tmp::TestDir::new("proc-draft-idle");
        let proc = draft_test_service(dir.path());
        proc.cancel_draft_download().unwrap();
        assert!(!proc.settings_snapshot().draft_download_declined);
        // Nothing is wanted yet, so nothing starts.
        proc.auto_download_draft();
        assert!(!draft_running(&proc));
    }

    #[test]
    fn driver_poll_uses_one_second_only_while_counting_down_an_idle_gpu() {
        assert_eq!(next_driver_poll(true, None), Duration::from_secs(1));
        assert_eq!(next_driver_poll(false, None), Duration::from_secs(5));
        assert_eq!(
            next_driver_poll(true, Some(Duration::from_millis(400))),
            Duration::from_millis(400)
        );
        assert_eq!(
            next_driver_poll(true, Some(Duration::from_secs(4))),
            Duration::from_secs(1)
        );
        assert_eq!(
            next_driver_poll(false, Some(Duration::from_secs(3))),
            Duration::from_secs(3)
        );
    }

    #[test]
    fn find_worker_dir_debug_honours_env_override_and_parent_search() {
        let dir = test_tmp::TestDir::new("proc-worker-debug");
        let parent_worker = dir.path().join("worker");
        std::fs::create_dir_all(&parent_worker).unwrap();
        std::fs::write(parent_worker.join("pyproject.toml"), "").unwrap();
        let nested_exe = dir.path().join("sub").join("deep").join("app.exe");
        std::fs::create_dir_all(nested_exe.parent().unwrap()).unwrap();

        let env_dir = std::ffi::OsStr::new("D:/env-worker");
        assert_eq!(
            find_worker_dir_in("", None, Some(env_dir), Some(&nested_exe), true),
            PathBuf::from("D:/env-worker")
        );
        assert_eq!(
            find_worker_dir_in("", None, None, Some(&nested_exe), true),
            parent_worker
        );
    }

    #[test]
    fn worker_config_uses_bundled_uv_and_local_uv_cache() {
        let dir = test_tmp::TestDir::new("proc-bundled-uv");
        let res = dir.path().join("resources");
        let bin = res.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let uv_name = if cfg!(windows) { "uv.exe" } else { "uv" };
        let bundled_uv = bin.join(uv_name);
        std::fs::write(&bundled_uv, b"MZ fake").unwrap();

        let local = dir.path().join("local");
        let env_dir = env_dir_from(&local, None);
        let cache_dir = uv_cache_dir_for(&local);

        let cfg = worker_config(
            &ProcessingSettings::default(),
            &env_dir,
            &cache_dir,
            &uv_python_dir_for(&local),
            true,
            Some(&res),
            None,
        );
        assert_eq!(cfg.uv, bundled_uv);
        assert_eq!(cfg.env_dir, local.join("worker-venv"));
        assert_eq!(cfg.uv_cache_dir.as_deref(), Some(cache_dir.as_path()));
        assert_eq!(
            cfg.uv_python_dir.as_deref(),
            Some(local.join("uv-python").as_path())
        );
    }

    #[test]
    fn uv_cache_dir_lives_under_local_app_data() {
        let local = Path::new("C:/Users/test/AppData/Local/BlahBlahBot");
        assert_eq!(uv_cache_dir_for(local), local.join("uv-cache"));
    }

    #[test]
    fn finished_job_reports_finished_unix_ms_from_latest_stage() {
        let dir = test_tmp::TestDir::new("proc-finished-ts");
        let store = Arc::new(Mutex::new(job_store()));
        {
            let s = store.lock().unwrap();
            for (idx, st) in STAGES.iter().enumerate() {
                s.set_stage_status(
                    "m1",
                    st.as_str(),
                    StageStatus::Done,
                    None,
                    1_700_000_000_000 + (idx as i64) * 1_000,
                )
                .unwrap();
            }
        }
        let proc = Processing::new_for_test(
            store,
            dir.path(),
            Arc::new(FastRunner),
            Arc::new(AlwaysBusyGate),
        );
        let q = proc.queue_state().unwrap();
        assert_eq!(q.jobs.len(), 1);
        assert_eq!(q.jobs[0].state, JobState::Done);
        assert_eq!(
            q.jobs[0].finished_unix_ms,
            Some(1_700_000_000_000 + ((STAGES.len() - 1) as i64) * 1_000)
        );
    }

    #[test]
    fn busy_guard_clears_the_flag_on_drop_and_after_a_panic() {
        let flag = Arc::new(AtomicBool::new(true));
        drop(BusyGuard::new(&flag));
        assert!(!flag.load(Ordering::SeqCst));

        flag.store(true, Ordering::SeqCst);
        let moved = BusyGuard::new(&flag);
        let joined = std::thread::spawn(move || {
            let _guard = moved;
            panic!("simulated failure in a setup thread");
        })
        .join();
        assert!(joined.is_err());
        assert!(
            !flag.load(Ordering::SeqCst),
            "a panic must not leave the task busy"
        );
    }

    #[test]
    fn modify_settings_does_not_lose_concurrent_updates() {
        let dir = test_tmp::TestDir::new("proc-modify-settings");
        let store = Arc::new(Mutex::new(job_store()));
        let proc = Arc::new(Processing::new_for_test(
            store,
            dir.path(),
            Arc::new(FastRunner),
            Arc::new(AlwaysBusyGate),
        ));
        let threads: Vec<_> = (0..8)
            .map(|_| {
                let p = proc.clone();
                std::thread::spawn(move || {
                    p.modify_settings(|s| s.clip_max_days += 1).expect("modify");
                })
            })
            .collect();
        for t in threads {
            t.join().expect("thread");
        }
        let base = ProcessingSettings::default().clip_max_days;
        assert_eq!(proc.settings_snapshot().clip_max_days, base + 8);
    }

    #[test]
    fn busy_guard_with_keys_clears_flag_and_keys_together_even_after_a_panic() {
        let flag = Arc::new(AtomicBool::new(true));
        let keys = Arc::new(Mutex::new(vec!["whisper-turbo".to_string()]));
        drop(BusyGuard::with_keys(&flag, &keys));
        assert!(!flag.load(Ordering::SeqCst));
        assert!(keys.lock().unwrap().is_empty());

        flag.store(true, Ordering::SeqCst);
        *keys.lock().unwrap() = vec!["vision".to_string()];
        let guard = BusyGuard::with_keys(&flag, &keys);
        let joined = std::thread::spawn(move || {
            let _guard = guard;
            panic!("simulated failure in the download thread");
        })
        .join();
        assert!(joined.is_err());
        assert!(!flag.load(Ordering::SeqCst));
        assert!(keys.lock().unwrap().is_empty());
    }

    #[test]
    fn serial_queue_evaluates_idle_gate_only_on_head_and_reports_positions() {
        struct CountingCountdownGate(std::sync::atomic::AtomicUsize);
        impl GpuGate for CountingCountdownGate {
            fn check(&self, _stage: Stage) -> GateDecision {
                self.0.fetch_add(1, Ordering::SeqCst);
                GateDecision::Countdown("Waiting for the GPU to stay idle (4 of 5 s)".into())
            }
        }

        let dir = test_tmp::TestDir::new("proc-serial-gate");
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        {
            let s = store.lock().unwrap();
            for (id, ts) in [("m1", 100), ("m2", 200)] {
                s.create_meeting(&store::Meeting {
                    id: id.into(),
                    title: format!("Meeting {id}"),
                    started_unix_ms: ts,
                    duration_ms: None,
                    state: store::MeetingState::Stopped,
                    dir: id.into(),
                })
                .unwrap();
            }
        }
        let gate = Arc::new(CountingCountdownGate(std::sync::atomic::AtomicUsize::new(
            0,
        )));
        let proc = Processing::new_for_test(
            store.clone(),
            dir.path(),
            Arc::new(FastRunner),
            gate.clone(),
        );
        proc.supervisor.enqueue("m1", "{}").unwrap();
        proc.supervisor.enqueue("m2", "{}").unwrap();

        // Run one serial pass via drive_once(): only the head (m1) is stepped against the GPU gate.
        let ids = proc.runnable_ids();
        assert_eq!(ids, vec!["m1".to_string(), "m2".to_string()]);
        let (progressed, counting_down, _) = proc.drive_once(&ids);
        assert!(!progressed);
        assert!(counting_down);
        assert_eq!(gate.0.load(Ordering::SeqCst), 1);

        let qs = proc.queue_state().unwrap();
        let j1 = qs.jobs.iter().find(|j| j.meeting_id == "m1").unwrap();
        let j2 = qs.jobs.iter().find(|j| j.meeting_id == "m2").unwrap();
        assert_eq!(j1.queue_position, Some(1));
        assert_eq!(j1.state, JobState::Waiting);
        assert_eq!(
            j1.waiting_reason.as_deref(),
            Some("Waiting for the GPU to stay idle (4 of 5 s)")
        );
        assert_eq!(j2.queue_position, Some(2));
        assert_eq!(j2.state, JobState::Queued);
        assert_eq!(j2.waiting_reason, None);
    }

    #[test]
    fn forced_job_leads_queue_state_and_reports_waiting_reason() {
        struct CountingCountdownGate(std::sync::atomic::AtomicUsize);
        impl GpuGate for CountingCountdownGate {
            fn check(&self, _stage: Stage) -> GateDecision {
                self.0.fetch_add(1, Ordering::SeqCst);
                GateDecision::Countdown("Waiting for the GPU to stay idle (3 of 5 s)".into())
            }
        }
        struct FastRunner;
        impl queue::StageRunner for FastRunner {
            fn run(&self, _meeting_id: &str, _stage: Stage) -> Result<(), queue::RunError> {
                Ok(())
            }
        }

        let dir = test_tmp::TestDir::new("proc-forced-head");
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        {
            let s = store.lock().unwrap();
            for (id, ts) in [("m1", 100), ("m2", 200)] {
                s.create_meeting(&store::Meeting {
                    id: id.into(),
                    title: format!("Meeting {id}"),
                    started_unix_ms: ts,
                    duration_ms: None,
                    state: store::MeetingState::Stopped,
                    dir: id.into(),
                })
                .unwrap();
            }
        }
        let gate = Arc::new(CountingCountdownGate(std::sync::atomic::AtomicUsize::new(
            0,
        )));
        let proc = Processing::new_for_test(store, dir.path(), Arc::new(FastRunner), gate.clone());
        proc.supervisor.enqueue("m1", "{}").unwrap();
        proc.supervisor.enqueue("m2", "{}").unwrap();

        // Initially m1 is head and waits on the GPU gate.
        let ids = proc.runnable_ids();
        assert_eq!(ids, vec!["m1".to_string(), "m2".to_string()]);
        let (progressed, counting_down, _) = proc.drive_once(&ids);
        assert!(!progressed);
        assert!(counting_down);
        assert_eq!(gate.0.load(Ordering::SeqCst), 1);

        let qs_before = proc.queue_state().unwrap();
        let j1_before = qs_before
            .jobs
            .iter()
            .find(|j| j.meeting_id == "m1")
            .unwrap();
        let j2_before = qs_before
            .jobs
            .iter()
            .find(|j| j.meeting_id == "m2")
            .unwrap();
        assert_eq!(j1_before.queue_position, Some(1));
        assert_eq!(j1_before.state, JobState::Waiting);
        assert_eq!(
            j1_before.waiting_reason.as_deref(),
            Some("Waiting for the GPU to stay idle (3 of 5 s)")
        );
        assert_eq!(j2_before.queue_position, Some(2));
        assert_eq!(j2_before.state, JobState::Queued);
        assert_eq!(j2_before.waiting_reason, None);

        // Forcing m2 moves m2 to position 1 in both runnable_ids() and queue_state(),
        // and demotes m1 to position 2 (Queued, no waiting_reason).
        proc.supervisor.force_job("m2");
        let ids = proc.runnable_ids();
        assert_eq!(ids, vec!["m2".to_string(), "m1".to_string()]);

        let qs = proc.queue_state().unwrap();
        let j2 = qs.jobs.iter().find(|j| j.meeting_id == "m2").unwrap();
        let j1 = qs.jobs.iter().find(|j| j.meeting_id == "m1").unwrap();
        assert_eq!(j2.queue_position, Some(1));
        assert_eq!(j1.queue_position, Some(2));
        assert_eq!(j1.state, JobState::Queued);
        assert_eq!(j1.waiting_reason, None);

        // Driving once after force_job("m2") executes m2 (bypassing the GPU gate) rather than
        // stalling behind m1.
        let (progressed_after, counting_down_after, _) = proc.drive_once(&ids);
        assert!(progressed_after);
        assert!(!counting_down_after);
        assert_eq!(gate.0.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn drive_once_skips_non_runnable_head_and_runs_next_job() {
        struct RecordingRunner(Mutex<Vec<(String, Stage)>>);
        impl queue::StageRunner for RecordingRunner {
            fn run(&self, meeting_id: &str, stage: Stage) -> Result<(), queue::RunError> {
                self.0.lock().unwrap().push((meeting_id.to_string(), stage));
                Ok(())
            }
        }
        struct AlwaysGoGate;
        impl GpuGate for AlwaysGoGate {
            fn check(&self, _stage: Stage) -> GateDecision {
                GateDecision::Go
            }
        }

        let dir = test_tmp::TestDir::new("proc-skip-head");
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        {
            let s = store.lock().unwrap();
            s.create_meeting(&store::Meeting {
                id: "m2".into(),
                title: "Meeting m2".into(),
                started_unix_ms: 200,
                duration_ms: None,
                state: store::MeetingState::Stopped,
                dir: "m2".into(),
            })
            .unwrap();
        }
        let runner = Arc::new(RecordingRunner(Mutex::new(Vec::new())));
        let proc =
            Processing::new_for_test(store, dir.path(), runner.clone(), Arc::new(AlwaysGoGate));
        proc.supervisor.enqueue("m2", "{}").unwrap();

        // Pass a missing/non-runnable head id ahead of m2; drive_once must not block m2.
        let ids = vec!["missing-head".to_string(), "m2".to_string()];
        let (progressed, _, _) = proc.drive_once(&ids);
        assert!(progressed);
        let calls = runner.0.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "m2");
    }

    #[test]
    fn serial_queue_completes_head_job_before_starting_second_job() {
        struct RecordingRunner(Mutex<Vec<(String, Stage)>>);
        impl queue::StageRunner for RecordingRunner {
            fn run(&self, meeting_id: &str, stage: Stage) -> Result<(), queue::RunError> {
                self.0.lock().unwrap().push((meeting_id.to_string(), stage));
                Ok(())
            }
        }
        struct AlwaysGoGate;
        impl GpuGate for AlwaysGoGate {
            fn check(&self, _stage: Stage) -> GateDecision {
                GateDecision::Go
            }
        }

        let dir = test_tmp::TestDir::new("proc-serial-order");
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        {
            let s = store.lock().unwrap();
            for (id, ts) in [("m1", 100), ("m2", 200)] {
                s.create_meeting(&store::Meeting {
                    id: id.into(),
                    title: format!("Meeting {id}"),
                    started_unix_ms: ts,
                    duration_ms: None,
                    state: store::MeetingState::Stopped,
                    dir: id.into(),
                })
                .unwrap();
            }
        }
        let runner = Arc::new(RecordingRunner(Mutex::new(Vec::new())));
        let proc =
            Processing::new_for_test(store, dir.path(), runner.clone(), Arc::new(AlwaysGoGate));
        proc.supervisor.enqueue("m1", "{}").unwrap();
        proc.supervisor.enqueue("m2", "{}").unwrap();

        proc.drive();

        let calls = runner.0.lock().unwrap();
        let last_m1 = calls.iter().rposition(|(id, _)| id == "m1").unwrap();
        let first_m2 = calls.iter().position(|(id, _)| id == "m2").unwrap();
        assert!(
            last_m1 < first_m2,
            "m1 must finish all stages before m2 starts; order was: {:?}",
            *calls
        );
    }

    #[test]
    fn auto_process_enqueues_after_recorder_stop_when_setting_is_now() {
        use crate::recording::Recorder;
        use crate::recording_dto::StartRecordingRequest;
        use recorder::session::ToneBackend;

        let dir = test_tmp::TestDir::new("auto-process-now");
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let recorder = Recorder::new(store.clone(), Arc::new(ToneBackend), true);
        let proc = Arc::new(Processing::new_for_test(
            store.clone(),
            dir.path(),
            Arc::new(FastRunner),
            Arc::new(AlwaysBusyGate),
        ));
        proc.modify_settings(|s| s.process_after_recording = ProcessAfter::Now)
            .unwrap();

        let report = store::ReportSettings {
            cycle_id: Some("NOMAD".into()),
            report_mode: Some("fixed".into()),
            report_template: None,
            meeting_type: None,
            output_language: None,
            detail_level: None,
        };
        let req = StartRecordingRequest {
            title: Some("Auto test".into()),
            source_ids: vec!["tone:220".into()],
            report: None,
            use_last_report: false,
            skip_tasks: false,
        };
        recorder.start(dir.path(), req, report).unwrap();
        let meeting_id = recorder.stop().unwrap();

        let enqueued = proc
            .auto_process_after_stop(&meeting_id, |_| false, |_| Ok(()))
            .expect("auto enqueue should succeed");
        assert!(enqueued);

        let q = proc.queue_state().unwrap();
        assert_eq!(q.jobs.len(), 1);
        assert_eq!(q.jobs[0].meeting_id, meeting_id);
        assert!(
            matches!(q.jobs[0].state, JobState::Queued | JobState::Waiting),
            "job must be queued (or waiting for the idle gate)"
        );
    }

    #[test]
    fn a_continuation_changes_the_queue_only_on_commit_and_unlocks_a_published_draft() {
        use crate::recording::{ContinuationAction, Recorder};
        use crate::recording_dto::StartRecordingRequest;
        use recorder::session::ToneBackend;

        let dir = test_tmp::TestDir::new("continuation-prepare-commit");
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let recorder = Recorder::new(store.clone(), Arc::new(ToneBackend), true);
        let proc = Arc::new(Processing::new_for_test(
            store.clone(),
            dir.path(),
            Arc::new(FastRunner),
            Arc::new(AlwaysBusyGate),
        ));
        proc.modify_settings(|s| s.process_after_recording = ProcessAfter::Now)
            .unwrap();
        let req = StartRecordingRequest {
            title: Some("Base".into()),
            source_ids: vec!["tone:220".into()],
            report: None,
            use_last_report: false,
            skip_tasks: false,
        };
        let report = store::ReportSettings {
            cycle_id: Some("NOMAD".into()),
            ..store::ReportSettings::default()
        };
        recorder.start(dir.path(), req, report).unwrap();
        let id = recorder.stop().unwrap();

        // A failed job whose draft was published: the meeting is locked until reprocessing.
        {
            let s = store.lock().unwrap();
            let names: Vec<&str> = queue::STAGES.iter().map(|x| x.as_str()).collect();
            s.create_job(&id, &names, "{}", 1).unwrap();
            s.set_stage_status(&id, names[0], StageStatus::Failed, Some("boom"), 2)
                .unwrap();
            s.enqueue_op(
                &store::NewOp {
                    meeting_id: id.clone(),
                    target: store::OutboxTarget::Issues,
                    kind: store::OutboxKind::CreateIssue,
                    op_key: "issue:i1".into(),
                    payload: "{}".into(),
                    after_op_key: None,
                },
                3,
            )
            .unwrap();
            s.claim_next_op(4, &[]).unwrap().unwrap();
            assert!(crate::draft_commands::ensure_draft_unlocked(&s, &id).is_err());
        }

        let action = proc
            .prepare_for_continuation(dir.path(), &id, false)
            .unwrap();
        assert_eq!(action, ContinuationAction::RemovedQueued);
        // Planning alone must not touch the job: the recording may still fail to start.
        assert!(store.lock().unwrap().get_job(&id).unwrap().is_some());
        proc.commit_continuation(&id, action).unwrap();
        assert!(store.lock().unwrap().get_job(&id).unwrap().is_none());

        let _ = proc.finish_continuation_stop(&id, action, |_| false, |_| Ok(()));
        // (the result is not the point here: the planning may fail without a model key)
        assert!(
            store.lock().unwrap().meeting_needs_reprocess(&id).unwrap(),
            "a published draft must be unlocked for the reprocessing after a continuation"
        );
    }

    #[test]
    fn a_running_job_needs_confirmation_and_is_left_alone_until_commit() {
        use crate::recording::{ContinuationAction, Recorder};
        use crate::recording_dto::StartRecordingRequest;
        use recorder::session::ToneBackend;

        let dir = test_tmp::TestDir::new("continuation-running-job");
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let recorder = Recorder::new(store.clone(), Arc::new(ToneBackend), true);
        let proc = Arc::new(Processing::new_for_test(
            store.clone(),
            dir.path(),
            Arc::new(FastRunner),
            Arc::new(AlwaysBusyGate),
        ));
        let req = StartRecordingRequest {
            title: Some("Base".into()),
            source_ids: vec!["tone:220".into()],
            report: None,
            use_last_report: false,
            skip_tasks: false,
        };
        recorder
            .start(dir.path(), req, store::ReportSettings::default())
            .unwrap();
        let id = recorder.stop().unwrap();
        {
            let s = store.lock().unwrap();
            let names: Vec<&str> = queue::STAGES.iter().map(|x| x.as_str()).collect();
            s.create_job(&id, &names, "{}", 1).unwrap();
            s.set_stage_status(&id, names[0], StageStatus::Running, None, 2)
                .unwrap();
        }
        let err = proc
            .prepare_for_continuation(dir.path(), &id, false)
            .unwrap_err();
        assert_eq!(err.code, "processing_active");
        let action = proc
            .prepare_for_continuation(dir.path(), &id, true)
            .unwrap();
        assert_eq!(action, ContinuationAction::AbortedProcessing);
        assert!(store.lock().unwrap().get_job(&id).unwrap().is_some());
        proc.commit_continuation(&id, action).unwrap();
        assert!(store.lock().unwrap().get_job(&id).unwrap().is_none());
    }

    /// A stopped meeting with a one-stage-running job.
    fn meeting_with_running_job(
        name: &str,
    ) -> (
        test_tmp::TestDir,
        Arc<Mutex<Store>>,
        Arc<Processing>,
        String,
    ) {
        use crate::recording::Recorder;
        use crate::recording_dto::StartRecordingRequest;
        use recorder::session::ToneBackend;

        let dir = test_tmp::TestDir::new(name);
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let recorder = Recorder::new(store.clone(), Arc::new(ToneBackend), true);
        let proc = Processing::new_for_test(
            store.clone(),
            dir.path(),
            Arc::new(FastRunner),
            Arc::new(AlwaysBusyGate),
        );
        proc.modify_settings(|s| s.process_after_recording = ProcessAfter::Now)
            .unwrap();
        let req = StartRecordingRequest {
            title: Some("Base".into()),
            source_ids: vec!["tone:220".into()],
            report: None,
            use_last_report: false,
            skip_tasks: false,
        };
        let report = store::ReportSettings {
            cycle_id: Some("NOMAD".into()),
            ..store::ReportSettings::default()
        };
        recorder.start(dir.path(), req, report).unwrap();
        let id = recorder.stop().unwrap();
        {
            let s = store.lock().unwrap();
            let names: Vec<&str> = queue::STAGES.iter().map(|x| x.as_str()).collect();
            s.create_job(&id, &names, "{}", 1).unwrap();
            s.set_stage_status(&id, names[0], StageStatus::Running, None, 2)
                .unwrap();
        }
        (dir, store, proc, id)
    }

    #[test]
    fn stopping_before_the_abort_finished_still_drops_the_old_job() {
        use crate::recording::ContinuationAction;
        let (_dir, store, proc, id) = meeting_with_running_job("continuation-stop-early");
        // `commit_continuation` never ran (or failed): the stop must still clear the old job.
        let _ = proc.finish_continuation_stop(
            &id,
            ContinuationAction::AbortedProcessing,
            |_| false,
            |_| Ok(()),
        );
        let job = store.lock().unwrap().get_job(&id).unwrap();
        assert!(
            job.is_none_or(|j| j.stages[0].status != StageStatus::Running),
            "the interrupted job must not survive the stop"
        );
    }

    #[test]
    fn committing_a_continuation_of_a_processed_meeting_marks_it_for_reprocessing_at_once() {
        use crate::recording::ContinuationAction;
        let (_dir, store, proc, id) = meeting_with_running_job("continuation-commit-flag");
        assert!(!store.lock().unwrap().meeting_needs_reprocess(&id).unwrap());
        proc.commit_continuation(&id, ContinuationAction::AlreadyProcessed)
            .unwrap();
        assert!(store.lock().unwrap().meeting_needs_reprocess(&id).unwrap());
    }

    #[test]
    fn auto_process_skips_when_setting_is_ask_or_later_or_meeting_has_no_project() {
        use crate::recording::Recorder;
        use crate::recording_dto::StartRecordingRequest;
        use recorder::session::ToneBackend;

        let dir = test_tmp::TestDir::new("auto-process-skip");
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let recorder = Recorder::new(store.clone(), Arc::new(ToneBackend), true);
        let proc = Arc::new(Processing::new_for_test(
            store.clone(),
            dir.path(),
            Arc::new(FastRunner),
            Arc::new(AlwaysBusyGate),
        ));

        let req_with = StartRecordingRequest {
            title: Some("With project".into()),
            source_ids: vec!["tone:220".into()],
            report: None,
            use_last_report: false,
            skip_tasks: false,
        };
        recorder
            .start(
                dir.path(),
                req_with,
                store::ReportSettings {
                    cycle_id: Some("NOMAD".into()),
                    report_mode: Some("fixed".into()),
                    report_template: None,
                    meeting_type: None,
                    output_language: None,
                    detail_level: None,
                },
            )
            .unwrap();
        let with_project = recorder.stop().unwrap();

        // Default is Ask: must not enqueue.
        assert!(!proc
            .auto_process_after_stop(&with_project, |_| false, |_| Ok(()))
            .unwrap());
        assert!(proc.queue_state().unwrap().jobs.is_empty());

        // Later: must not enqueue.
        proc.modify_settings(|s| s.process_after_recording = ProcessAfter::Later)
            .unwrap();
        assert!(!proc
            .auto_process_after_stop(&with_project, |_| false, |_| Ok(()))
            .unwrap());
        assert!(proc.queue_state().unwrap().jobs.is_empty());

        // Now, but recording has NO project: must not enqueue wrongly.
        proc.modify_settings(|s| s.process_after_recording = ProcessAfter::Now)
            .unwrap();
        {
            let s = store.lock().unwrap();
            s.create_meeting(&store::Meeting {
                id: "m-no-project".into(),
                title: "No project".into(),
                started_unix_ms: 2,
                duration_ms: Some(1_000),
                state: store::MeetingState::Stopped,
                dir: "m-no-project".into(),
            })
            .unwrap();
        }
        assert!(!proc
            .auto_process_after_stop("m-no-project", |_| false, |_| Ok(()))
            .unwrap());
        assert!(proc.queue_state().unwrap().jobs.is_empty());
    }

    #[test]
    fn auto_process_surfaces_readiness_and_state_errors_instead_of_swallowing() {
        let dir = test_tmp::TestDir::new("auto-process-errors");
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        {
            let s = store.lock().unwrap();
            s.create_meeting(&store::Meeting {
                id: "m-err".into(),
                title: "Err test".into(),
                started_unix_ms: 1,
                duration_ms: Some(1_000),
                state: store::MeetingState::Stopped,
                dir: "m-err".into(),
            })
            .unwrap();
            s.set_report_settings(
                "m-err",
                &store::ReportSettings {
                    cycle_id: Some("NOMAD".into()),
                    report_mode: Some("fixed".into()),
                    report_template: None,
                    meeting_type: None,
                    output_language: None,
                    detail_level: None,
                },
            )
            .unwrap();
        }
        let proc = Arc::new(Processing::new_for_test(
            store.clone(),
            dir.path(),
            Arc::new(FastRunner),
            Arc::new(AlwaysBusyGate),
        ));
        proc.modify_settings(|s| s.process_after_recording = ProcessAfter::Now)
            .unwrap();

        // Setup readiness error is returned visibly AND persisted as a failed job so it stays
        // visible in Queue/Meetings even when all windows are hidden.
        let err = proc
            .auto_process_after_stop(
                "m-err",
                |_| false,
                |_| {
                    Err(IpcError::new(
                        "setup_worker_env",
                        "Worker environment is missing.",
                    ))
                },
            )
            .unwrap_err();
        assert_eq!(err.code, "setup_worker_env");
        let q = proc.queue_state().unwrap();
        assert_eq!(q.jobs.len(), 1);
        assert_eq!(q.jobs[0].meeting_id, "m-err");
        assert_eq!(q.jobs[0].state, JobState::Failed);
        assert_eq!(
            q.jobs[0].stages[0].error.as_deref(),
            Some("Worker environment is missing.")
        );

        // Manual process afterwards clears the persisted failure and queues the job.
        proc.process("m-err", JobOptions::default()).unwrap();
        let q = proc.queue_state().unwrap();
        assert!(
            matches!(q.jobs[0].state, JobState::Queued | JobState::Waiting),
            "job must be queued (or waiting for the idle gate)"
        );

        // Invalid meeting state (e.g. still Recording) is surfaced visibly without creating a job.
        {
            let s = store.lock().unwrap();
            s.create_meeting(&store::Meeting {
                id: "m-still-rec".into(),
                title: "Still recording".into(),
                started_unix_ms: 2,
                duration_ms: None,
                state: store::MeetingState::Recording,
                dir: "m-still-rec".into(),
            })
            .unwrap();
            s.set_report_settings(
                "m-still-rec",
                &store::ReportSettings {
                    cycle_id: Some("NOMAD".into()),
                    report_mode: Some("fixed".into()),
                    report_template: None,
                    meeting_type: None,
                    output_language: None,
                    detail_level: None,
                },
            )
            .unwrap();
        }
        let err = proc
            .auto_process_after_stop("m-still-rec", |_| false, |_| Ok(()))
            .unwrap_err();
        assert_eq!(err.code, "invalid_state");
        assert!(!proc
            .queue_state()
            .unwrap()
            .jobs
            .iter()
            .any(|j| j.meeting_id == "m-still-rec"));
    }

    #[test]
    fn auto_process_sets_skip_vision_before_readiness_and_failure_persistence() {
        let dir = test_tmp::TestDir::new("auto-process-skip-vision");
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        {
            let s = store.lock().unwrap();
            s.create_meeting(&store::Meeting {
                id: "m-vis".into(),
                title: "Vision off".into(),
                started_unix_ms: 1,
                duration_ms: Some(1_000),
                state: store::MeetingState::Stopped,
                dir: "m-vis".into(),
            })
            .unwrap();
            s.set_report_settings(
                "m-vis",
                &store::ReportSettings {
                    cycle_id: Some("NOMAD".into()),
                    report_mode: Some("fixed".into()),
                    report_template: None,
                    meeting_type: None,
                    output_language: None,
                    detail_level: None,
                },
            )
            .unwrap();
        }
        let proc = Arc::new(Processing::new_for_test(
            store.clone(),
            dir.path(),
            Arc::new(FastRunner),
            Arc::new(AlwaysBusyGate),
        ));
        proc.modify_settings(|s| {
            s.process_after_recording = ProcessAfter::Now;
            s.skip_screenshot_analysis = true;
        })
        .unwrap();

        let mut seen_skip_vision = None;
        let err = proc
            .auto_process_after_stop(
                "m-vis",
                |_| false,
                |job| {
                    seen_skip_vision = Some(job.skip_vision);
                    Err(IpcError::new(
                        "setup_worker_env",
                        "Worker environment is missing.",
                    ))
                },
            )
            .unwrap_err();
        assert_eq!(err.code, "setup_worker_env");
        assert_eq!(
            seen_skip_vision,
            Some(true),
            "check_ready must see skip_vision = true when screenshot analysis is disabled"
        );
        let stored_opts = {
            let s = store.lock().unwrap();
            let row = s.get_job("m-vis").unwrap().expect("failed job persisted");
            JobOptions::from_json(&row.options)
        };
        assert!(
            stored_opts.skip_vision,
            "persisted failed job must carry skip_vision = true"
        );
    }

    #[test]
    fn auto_process_plan_failure_persists_project_prefs_and_retry_replans_and_checks_readiness() {
        let dir = test_tmp::TestDir::new("auto-process-plan-retry");
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        {
            let s = store.lock().unwrap();
            s.create_meeting(&store::Meeting {
                id: "m-plan".into(),
                title: "Plan fail".into(),
                started_unix_ms: 1,
                duration_ms: Some(1_000),
                state: store::MeetingState::Stopped,
                dir: "m-plan".into(),
            })
            .unwrap();
            s.set_report_settings(
                "m-plan",
                &store::ReportSettings {
                    cycle_id: Some("NOMAD".into()),
                    report_mode: Some("fixed".into()),
                    report_template: None,
                    meeting_type: None,
                    output_language: None,
                    detail_level: None,
                },
            )
            .unwrap();
            s.set_project_prefs(&store::ProjectPrefs {
                cycle_id: "NOMAD".into(),
                local_save_enabled: false,
                local_save_dir: String::new(),
                llm_kind_override: Some("external".into()),
                llm_model_override: Some("qwen-local".into()),
                audio_retention: None,
            })
            .unwrap();
        }
        let proc = Arc::new(Processing::new_for_test(
            store.clone(),
            dir.path(),
            Arc::new(FastRunner),
            Arc::new(AlwaysBusyGate),
        ));
        proc.modify_settings(|s| {
            s.process_after_recording = ProcessAfter::Now;
            s.skip_screenshot_analysis = true;
            s.llm.cloud.base_url = "https://api.example.com/v1".into();
            s.llm.cloud.model = "gpt-test".into();
            s.llm.external.base_url = "http://127.0.0.1:11434/v1".into();
            s.llm.external.model = "default-ext".into();
        })
        .unwrap();
        // Force Cloud default in memory to simulate choose_llm failing (cloud_key_missing)
        // before apply_project_prefs_to_job_options runs.
        proc.settings.lock().unwrap().llm.default_kind = LlmKind::Cloud;

        // Missing cloud API key causes choose_llm to fail during planning.
        let err = proc
            .auto_process_after_stop("m-plan", |_| false, |_| Ok(()))
            .unwrap_err();
        assert_eq!(err.code, "cloud_key_missing");

        // Persisted failed job still carries skip_vision and project-derived LLM prefs.
        let stored_opts = {
            let s = store.lock().unwrap();
            let row = s.get_job("m-plan").unwrap().expect("failed job persisted");
            JobOptions::from_json(&row.options)
        };
        assert!(stored_opts.skip_vision);
        let llm_after_fail = stored_opts.llm.expect("project prefs llm persisted");
        assert_eq!(llm_after_fail.kind, LlmKind::External);
        assert_eq!(llm_after_fail.model.as_deref(), Some("qwen-local"));

        // Retry while cloud key is still missing refuses before queueing.
        let retry_err = proc
            .retry_with("m-plan", |_| false, |_| Ok(()))
            .unwrap_err();
        assert_eq!(retry_err.code, "cloud_key_missing");
        assert_eq!(proc.queue_state().unwrap().jobs[0].state, JobState::Failed);

        // User switches default to external; retry checks readiness and refuses if not ready.
        proc.modify_settings(|s| {
            s.llm.default_kind = LlmKind::External;
        })
        .unwrap();
        let ready_err = proc
            .retry_with(
                "m-plan",
                |_| false,
                |_| Err(IpcError::new("setup_worker_env", "Worker env missing.")),
            )
            .unwrap_err();
        assert_eq!(ready_err.code, "setup_worker_env");
        assert_eq!(proc.queue_state().unwrap().jobs[0].state, JobState::Failed);

        // Once ready, retry succeeds, updates options with project prefs, and queues the job.
        let mut ready_seen_model = None;
        proc.retry_with(
            "m-plan",
            |_| false,
            |opts| {
                ready_seen_model = opts.llm.as_ref().and_then(|l| l.model.clone());
                Ok(())
            },
        )
        .expect("retry should succeed once ready");
        assert_eq!(ready_seen_model.as_deref(), Some("qwen-local"));
        assert!(
            matches!(
                proc.queue_state().unwrap().jobs[0].state,
                JobState::Queued | JobState::Waiting
            ),
            "job must be queued (or waiting for the idle gate)"
        );
    }

    #[test]
    fn dismiss_hides_finished_and_failed_jobs_persists_across_restart_and_keeps_meeting() {
        struct NoopGate;
        impl GpuGate for NoopGate {
            fn check(&self, _stage: Stage) -> GateDecision {
                GateDecision::Go
            }
        }
        struct NoopRunner;
        impl queue::StageRunner for NoopRunner {
            fn run(&self, _meeting_id: &str, _stage: Stage) -> Result<(), queue::RunError> {
                Ok(())
            }
        }

        let dir = test_tmp::TestDir::new("proc-dismiss-job");
        let db_path = dir.path().join("store.db");
        let stage_names: Vec<&str> = STAGES.iter().map(|s| s.as_str()).collect();
        {
            let store = Arc::new(Mutex::new(Store::open(&db_path).unwrap()));
            {
                let s = store.lock().unwrap();
                for (id, ts) in [
                    ("m-done", 100),
                    ("m-failed", 200),
                    ("m-running", 300),
                    ("m-queued", 400),
                ] {
                    s.create_meeting(&store::Meeting {
                        id: id.into(),
                        title: format!("Meeting {id}"),
                        started_unix_ms: ts,
                        duration_ms: None,
                        state: store::MeetingState::Stopped,
                        dir: id.into(),
                    })
                    .unwrap();
                    s.create_job(id, &stage_names, "{}", ts).unwrap();
                }
                for st in &stage_names {
                    s.set_stage_status("m-done", st, StageStatus::Done, None, 150)
                        .unwrap();
                }
                s.set_stage_status(
                    "m-failed",
                    stage_names[0],
                    StageStatus::Failed,
                    Some("worker error"),
                    250,
                )
                .unwrap();
                s.set_stage_status("m-running", stage_names[0], StageStatus::Running, None, 350)
                    .unwrap();
            }

            let proc = Processing::new_for_test(
                store.clone(),
                dir.path(),
                Arc::new(NoopRunner),
                Arc::new(NoopGate),
            );

            // Finished job can be dismissed: disappears from queue_state, meeting and job_states stay intact.
            proc.dismiss("m-done").unwrap();
            let q = proc.queue_state().unwrap();
            assert!(!q.jobs.iter().any(|j| j.meeting_id == "m-done"));
            assert_eq!(proc.job_states().get("m-done"), Some(&JobState::Done));
            assert!(store
                .lock()
                .unwrap()
                .get_meeting("m-done")
                .unwrap()
                .is_some());

            // Failed job can be dismissed.
            proc.dismiss("m-failed").unwrap();
            let q = proc.queue_state().unwrap();
            assert!(!q.jobs.iter().any(|j| j.meeting_id == "m-failed"));
            assert!(store
                .lock()
                .unwrap()
                .get_meeting("m-failed")
                .unwrap()
                .is_some());

            // Running job cannot be dismissed.
            let running_err = proc.dismiss("m-running").unwrap_err();
            assert_eq!(running_err.code, "busy");
            assert!(proc
                .queue_state()
                .unwrap()
                .jobs
                .iter()
                .any(|j| j.meeting_id == "m-running"));

            // Queued job cannot be dismissed.
            let queued_err = proc.dismiss("m-queued").unwrap_err();
            assert_eq!(queued_err.code, "invalid_state");
            assert!(proc
                .queue_state()
                .unwrap()
                .jobs
                .iter()
                .any(|j| j.meeting_id == "m-queued"));
        }

        // Reopen the database to verify dismissed entries stay hidden after restart.
        let reopened_store = Arc::new(Mutex::new(Store::open(&db_path).unwrap()));
        let reopened_proc = Processing::new_for_test(
            reopened_store.clone(),
            dir.path(),
            Arc::new(NoopRunner),
            Arc::new(NoopGate),
        );
        let q = reopened_proc.queue_state().unwrap();
        assert!(!q.jobs.iter().any(|j| j.meeting_id == "m-done"));
        assert!(!q.jobs.iter().any(|j| j.meeting_id == "m-failed"));
        assert!(q.jobs.iter().any(|j| j.meeting_id == "m-running"));
        assert!(q.jobs.iter().any(|j| j.meeting_id == "m-queued"));
        assert!(reopened_store
            .lock()
            .unwrap()
            .get_meeting("m-done")
            .unwrap()
            .is_some());
        assert!(reopened_store
            .lock()
            .unwrap()
            .get_meeting("m-failed")
            .unwrap()
            .is_some());
    }

    #[test]
    fn manual_process_on_already_queued_job_without_failed_stages() {
        let dir = test_tmp::TestDir::new("proc-requeue-no-failed");
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let stage_names: Vec<&str> = STAGES.iter().map(|s| s.as_str()).collect();
        {
            let s = store.lock().unwrap();
            s.create_meeting(&store::Meeting {
                id: "m1".into(),
                title: "Queued meeting".into(),
                started_unix_ms: 100,
                duration_ms: Some(1_000),
                state: store::MeetingState::Stopped,
                dir: "m1".into(),
            })
            .unwrap();
            s.create_job("m1", &stage_names, "{}", 100).unwrap();
        }
        let proc = Processing::new_for_test(
            store.clone(),
            dir.path(),
            Arc::new(FastRunner),
            Arc::new(AlwaysBusyGate),
        );
        let opts = JobOptions {
            language: "pl".into(),
            ..Default::default()
        };
        proc.process("m1", opts).unwrap();

        let job = store.lock().unwrap().get_job("m1").unwrap().unwrap();
        assert!(!job.dismissed);
        assert!(job.stages.iter().all(|s| s.status == StageStatus::Pending));
        assert_eq!(JobOptions::from_json(&job.options).language, "pl");
    }

    #[test]
    fn retrying_or_rerunning_dismissed_job_clears_dismissed() {
        let dir = test_tmp::TestDir::new("proc-undismiss");
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let stage_names: Vec<&str> = STAGES.iter().map(|s| s.as_str()).collect();
        {
            let s = store.lock().unwrap();
            for id in ["m-failed", "m-done"] {
                s.create_meeting(&store::Meeting {
                    id: id.into(),
                    title: id.into(),
                    started_unix_ms: 100,
                    duration_ms: Some(1_000),
                    state: store::MeetingState::Stopped,
                    dir: id.into(),
                })
                .unwrap();
                s.create_job(id, &stage_names, "{}", 100).unwrap();
            }
            s.set_stage_status("m-failed", stage_names[0], StageStatus::Running, None, 150)
                .unwrap();
            s.set_stage_status(
                "m-failed",
                stage_names[0],
                StageStatus::Failed,
                Some("boom"),
                200,
            )
            .unwrap();
            for st in &stage_names {
                // Transition through Running so attempts >= 1 and process() takes the !never_started branch.
                s.set_stage_status("m-done", st, StageStatus::Running, None, 150)
                    .unwrap();
                s.set_stage_status("m-done", st, StageStatus::Done, None, 200)
                    .unwrap();
            }
        }
        let proc = Processing::new_for_test(
            store.clone(),
            dir.path(),
            Arc::new(FastRunner),
            Arc::new(AlwaysBusyGate),
        );
        proc.dismiss("m-failed").unwrap();
        proc.dismiss("m-done").unwrap();
        assert!(!proc
            .queue_state()
            .unwrap()
            .jobs
            .iter()
            .any(|j| j.meeting_id == "m-failed" || j.meeting_id == "m-done"));

        proc.retry_with("m-failed", |_| false, |_| Ok(())).unwrap();
        proc.process("m-done", JobOptions::default()).unwrap();

        let q = proc.queue_state().unwrap();
        assert!(q.jobs.iter().any(|j| j.meeting_id == "m-failed"));
        assert!(q.jobs.iter().any(|j| j.meeting_id == "m-done"));
        assert!(
            !store
                .lock()
                .unwrap()
                .get_job("m-failed")
                .unwrap()
                .unwrap()
                .dismissed
        );
        assert!(
            !store
                .lock()
                .unwrap()
                .get_job("m-done")
                .unwrap()
                .unwrap()
                .dismissed
        );
    }

    #[test]
    fn speaker_threshold_overrides_voice_accept_and_clamps_suggest() {
        let ps = ProcessingSettings {
            voice_accept: 0.75,
            voice_suggest: 0.65,
            ..ProcessingSettings::default()
        };

        let overridden = ps.voice_settings_with_threshold(0.88);
        assert_eq!(overridden.thresholds.accept, 0.88);
        assert_eq!(overridden.thresholds.suggest, 0.65);

        // When speaker_threshold is lowered below voice_suggest, suggest is clamped to accept.
        let clamped = ps.voice_settings_with_threshold(0.55);
        assert_eq!(clamped.thresholds.accept, 0.55);
        assert_eq!(clamped.thresholds.suggest, 0.55);
    }

    #[test]
    fn purge_expired_jobs_at_respects_seven_day_cutoff_and_preserves_meeting_files_and_draft() {
        const DAY_MS: i64 = 24 * 60 * 60 * 1000;
        let day0 = 100 * DAY_MS;

        let dir = test_tmp::TestDir::new("proc-purge-expired");
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let stage_names: Vec<&str> = STAGES.iter().map(|s| s.as_str()).collect();

        // Create meeting folders with recording audio and draft files on disk.
        let done_dir = dir.path().join("m-done");
        std::fs::create_dir_all(&done_dir).unwrap();
        let rec_file = done_dir.join("mic.wav");
        let draft_file = done_dir.join("draft.json");
        std::fs::write(&rec_file, b"audio-bytes").unwrap();
        std::fs::write(&draft_file, b"{\"summary\":\"kept\"}").unwrap();

        {
            let s = store.lock().unwrap();
            for id in ["m-done", "m-failed", "m-queued"] {
                s.create_meeting(&store::Meeting {
                    id: id.into(),
                    title: id.into(),
                    started_unix_ms: day0,
                    duration_ms: Some(1_000),
                    state: store::MeetingState::Stopped,
                    dir: id.into(),
                })
                .unwrap();
                s.create_job(id, &stage_names, "{}", day0).unwrap();
            }
            for st in &stage_names {
                s.set_stage_status("m-done", st, StageStatus::Done, None, day0)
                    .unwrap();
            }
            s.set_stage_status(
                "m-failed",
                stage_names[0],
                StageStatus::Failed,
                Some("boom"),
                day0,
            )
            .unwrap();
        }

        let proc = Processing::new_for_test(
            store.clone(),
            dir.path(),
            Arc::new(FastRunner),
            Arc::new(AlwaysBusyGate),
        );

        // Day 6: nothing is purged yet.
        assert_eq!(proc.purge_expired_jobs_at(day0 + 6 * DAY_MS), 0);
        let q6 = proc.queue_state().unwrap();
        assert!(q6.jobs.iter().any(|j| j.meeting_id == "m-done"));
        assert!(q6.jobs.iter().any(|j| j.meeting_id == "m-failed"));
        assert!(q6.jobs.iter().any(|j| j.meeting_id == "m-queued"));

        // Day 7 + 1 ms: finished and failed jobs are removed from queue_state and store;
        // queued job, meeting rows, recording files, and draft remain untouched.
        assert_eq!(proc.purge_expired_jobs_at(day0 + JOB_RETENTION_MS + 1), 2);
        let q7 = proc.queue_state().unwrap();
        assert!(!q7.jobs.iter().any(|j| j.meeting_id == "m-done"));
        assert!(!q7.jobs.iter().any(|j| j.meeting_id == "m-failed"));
        assert!(q7.jobs.iter().any(|j| j.meeting_id == "m-queued"));

        let s = store.lock().unwrap();
        assert!(s.get_job("m-done").unwrap().is_none());
        assert!(s.get_job("m-failed").unwrap().is_none());
        assert!(s.get_meeting("m-done").unwrap().is_some());
        assert!(s.get_meeting("m-failed").unwrap().is_some());
        assert!(rec_file.is_file());
        assert!(draft_file.is_file());
    }

    #[test]
    fn daily_purge_loop_runs_with_fake_clock_and_stops_when_dropped() {
        use std::sync::atomic::AtomicI64;

        const DAY_MS: i64 = 24 * 60 * 60 * 1000;
        let day0 = 100 * DAY_MS;

        let dir = test_tmp::TestDir::new("proc-daily-purge-loop");
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let stage_names: Vec<&str> = STAGES.iter().map(|s| s.as_str()).collect();
        {
            let s = store.lock().unwrap();
            s.create_meeting(&store::Meeting {
                id: "m-exp".into(),
                title: "Expiring".into(),
                started_unix_ms: day0,
                duration_ms: None,
                state: store::MeetingState::Stopped,
                dir: "m-exp".into(),
            })
            .unwrap();
            s.create_job("m-exp", &stage_names, "{}", day0).unwrap();
            for st in &stage_names {
                s.set_stage_status("m-exp", st, StageStatus::Done, None, day0)
                    .unwrap();
            }
        }

        let proc = Processing::new_for_test(
            store.clone(),
            dir.path(),
            Arc::new(FastRunner),
            Arc::new(AlwaysBusyGate),
        );
        let fake_now = Arc::new(AtomicI64::new(day0 + 6 * DAY_MS));
        let weak = Arc::downgrade(&proc);
        let clock_ref = fake_now.clone();
        let handle = std::thread::spawn(move || {
            Processing::daily_purge_loop(weak, Duration::from_millis(10), move || {
                clock_ref.load(Ordering::SeqCst)
            });
        });

        // At day 6 the job must remain.
        std::thread::sleep(Duration::from_millis(35));
        assert!(store.lock().unwrap().get_job("m-exp").unwrap().is_some());

        // Advance the fake clock past 7 days: the next tick purges the job row.
        fake_now.store(day0 + 8 * DAY_MS, Ordering::SeqCst);
        let mut purged = false;
        for _ in 0..50 {
            if store.lock().unwrap().get_job("m-exp").unwrap().is_none() {
                purged = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            purged,
            "daily_purge_loop should purge once fake clock passes 7 days"
        );
        assert!(store
            .lock()
            .unwrap()
            .get_meeting("m-exp")
            .unwrap()
            .is_some());

        // Dropping Processing causes the loop to exit cleanly.
        drop(proc);
        handle.join().unwrap();
    }

    #[test]
    fn scheduled_job_starts_immediately_after_busy_queue_frees_up_even_when_time_passed() {
        struct AllowGate;
        impl GpuGate for AllowGate {
            fn check(&self, _stage: Stage) -> GateDecision {
                GateDecision::Go
            }
        }
        struct BlockingFirstRunner {
            m1_entered: Arc<AtomicBool>,
            release_m1: Arc<AtomicBool>,
        }
        impl queue::StageRunner for BlockingFirstRunner {
            fn run(&self, meeting_id: &str, stage: Stage) -> Result<(), queue::RunError> {
                if meeting_id == "m1" && stage == Stage::Asr {
                    self.m1_entered.store(true, Ordering::SeqCst);
                    while !self.release_m1.load(Ordering::SeqCst) {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                }
                Ok(())
            }
        }

        let dir = test_tmp::TestDir::new("bug12-past-schedule");
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        {
            let s = store.lock().unwrap();
            for id in ["m1", "m2"] {
                s.create_meeting(&store::Meeting {
                    id: id.into(),
                    title: id.into(),
                    started_unix_ms: 1,
                    duration_ms: None,
                    state: store::MeetingState::Stopped,
                    dir: id.into(),
                })
                .unwrap();
            }
        }
        let m1_entered = Arc::new(AtomicBool::new(false));
        let release_m1 = Arc::new(AtomicBool::new(false));
        let proc = Processing::new_for_test(
            store.clone(),
            dir.path(),
            Arc::new(BlockingFirstRunner {
                m1_entered: m1_entered.clone(),
                release_m1: release_m1.clone(),
            }),
            Arc::new(AllowGate),
        );

        // Start m1 processing, wait until it is actively running.
        proc.process("m1", JobOptions::default()).unwrap();
        for _ in 0..200 {
            if m1_entered.load(Ordering::SeqCst) {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(m1_entered.load(Ordering::SeqCst));

        // Schedule m2 for a time that will pass while m1 is still running.
        let soon = queue::now_ms() + 30;
        proc.schedule_job("m2", Some(soon)).unwrap();
        std::thread::sleep(Duration::from_millis(50));

        // Now m2's scheduled time is in the past; let m1 finish.
        release_m1.store(true, Ordering::SeqCst);

        // Both m1 and m2 should finish promptly (m2 must not stay stuck).
        for _ in 0..200 {
            let q = proc.queue_state().unwrap();
            let all_done = q.jobs.len() == 2 && q.jobs.iter().all(|j| j.state == JobState::Done);
            if all_done {
                let m2 = q.jobs.iter().find(|j| j.meeting_id == "m2").unwrap();
                assert_eq!(m2.scheduled_unix_ms, None);
                return;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        panic!(
            "scheduled job m2 did not start after m1 finished: {:?}",
            proc.queue_state().unwrap().jobs
        );
    }

    #[test]
    fn queue_state_includes_project_name_from_meeting_cycle() {
        let dir = test_tmp::TestDir::new("f3-project-name");
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        {
            let s = store.lock().unwrap();
            s.create_meeting(&store::Meeting {
                id: "m1".into(),
                title: "Standup".into(),
                started_unix_ms: 1,
                duration_ms: None,
                state: store::MeetingState::Stopped,
                dir: "m1".into(),
            })
            .unwrap();
            s.set_report_settings(
                "m1",
                &store::ReportSettings {
                    cycle_id: Some("NOMAD".into()),
                    ..store::ReportSettings::default()
                },
            )
            .unwrap();
        }
        let proc = Processing::new_for_test(
            store,
            dir.path(),
            Arc::new(FastRunner),
            Arc::new(AlwaysBusyGate),
        );
        proc.enqueue_only("m1", JobOptions::default()).unwrap();
        let q = proc.queue_state().unwrap();
        assert_eq!(q.jobs.len(), 1);
        assert_eq!(q.jobs[0].project_name.as_deref(), Some("NOMAD"));
    }

    #[test]
    fn pause_leaves_active_queue_so_next_item_proceeds_and_resume_keeps_finished_stages() {
        struct AllowGate;
        impl GpuGate for AllowGate {
            fn check(&self, _stage: Stage) -> GateDecision {
                GateDecision::Go
            }
        }
        struct PauseRunner {
            m1_diarize_entered: Arc<AtomicBool>,
            block_m1_diarize: Arc<AtomicBool>,
            calls: Arc<Mutex<Vec<(String, Stage)>>>,
        }
        impl queue::StageRunner for PauseRunner {
            fn run(&self, meeting_id: &str, stage: Stage) -> Result<(), queue::RunError> {
                self.calls
                    .lock()
                    .unwrap()
                    .push((meeting_id.to_string(), stage));
                Ok(())
            }
            fn run_cancellable(
                &self,
                meeting_id: &str,
                stage: Stage,
                cancel: &AtomicBool,
            ) -> Result<(), queue::RunError> {
                self.calls
                    .lock()
                    .unwrap()
                    .push((meeting_id.to_string(), stage));
                if meeting_id == "m1"
                    && stage == Stage::Diarize
                    && self.block_m1_diarize.load(Ordering::SeqCst)
                {
                    self.m1_diarize_entered.store(true, Ordering::SeqCst);
                    while !cancel.load(Ordering::SeqCst) {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    return Err(queue::RunError::cancelled());
                }
                Ok(())
            }
        }

        let dir = test_tmp::TestDir::new("f9-pause-resume");
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        {
            let s = store.lock().unwrap();
            for id in ["m1", "m2"] {
                s.create_meeting(&store::Meeting {
                    id: id.into(),
                    title: id.into(),
                    started_unix_ms: 1,
                    duration_ms: None,
                    state: store::MeetingState::Stopped,
                    dir: id.into(),
                })
                .unwrap();
            }
        }
        let m1_diarize_entered = Arc::new(AtomicBool::new(false));
        let block_m1_diarize = Arc::new(AtomicBool::new(true));
        let calls = Arc::new(Mutex::new(Vec::new()));
        let proc = Processing::new_for_test(
            store,
            dir.path(),
            Arc::new(PauseRunner {
                m1_diarize_entered: m1_diarize_entered.clone(),
                block_m1_diarize: block_m1_diarize.clone(),
                calls: calls.clone(),
            }),
            Arc::new(AllowGate),
        );

        proc.enqueue_only("m1", JobOptions::default()).unwrap();
        proc.enqueue_only("m2", JobOptions::default()).unwrap();
        proc.process("m1", JobOptions::default()).unwrap();

        for _ in 0..200 {
            if m1_diarize_entered.load(Ordering::SeqCst) {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(m1_diarize_entered.load(Ordering::SeqCst));

        // Pausing m1 stops Diarize cleanly, keeps Asr Done, and lets m2 run to completion.
        let paused = proc.pause("m1").unwrap();
        assert_eq!(paused.state, JobState::Paused);
        assert_eq!(paused.queue_position, None);
        assert_eq!(paused.stages[0].status, StageStatus::Done);
        assert_eq!(paused.stages[1].status, StageStatus::Pending);

        for _ in 0..200 {
            let q = proc.queue_state().unwrap();
            let m2 = q.jobs.iter().find(|j| j.meeting_id == "m2").unwrap();
            if m2.state == JobState::Done {
                break;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        let q = proc.queue_state().unwrap();
        assert_eq!(
            q.jobs.iter().find(|j| j.meeting_id == "m2").unwrap().state,
            JobState::Done
        );
        assert_eq!(
            q.jobs.iter().find(|j| j.meeting_id == "m1").unwrap().state,
            JobState::Paused
        );

        // Resume m1: finishes without redoing Asr.
        block_m1_diarize.store(false, Ordering::SeqCst);
        let resumed = proc.resume("m1").unwrap();
        assert_ne!(resumed.state, JobState::Paused);
        for _ in 0..200 {
            let q = proc.queue_state().unwrap();
            let m1 = q.jobs.iter().find(|j| j.meeting_id == "m1").unwrap();
            if m1.state == JobState::Done {
                let asr_runs = calls
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|(id, st)| id == "m1" && *st == Stage::Asr)
                    .count();
                assert_eq!(asr_runs, 1, "Asr must not be redone after resume");
                return;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        panic!("resumed job m1 did not finish in time");
    }

    #[test]
    fn cancel_aborts_running_job_and_removes_it_from_queue() {
        struct AllowGate;
        impl GpuGate for AllowGate {
            fn check(&self, _stage: Stage) -> GateDecision {
                GateDecision::Go
            }
        }
        struct WaitForCancelRunner {
            entered: Arc<AtomicBool>,
        }
        impl queue::StageRunner for WaitForCancelRunner {
            fn run(&self, _meeting_id: &str, _stage: Stage) -> Result<(), queue::RunError> {
                Ok(())
            }
            fn run_cancellable(
                &self,
                _meeting_id: &str,
                _stage: Stage,
                cancel: &AtomicBool,
            ) -> Result<(), queue::RunError> {
                self.entered.store(true, Ordering::SeqCst);
                while !cancel.load(Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(queue::RunError::cancelled())
            }
        }

        let dir = test_tmp::TestDir::new("f9-cancel-running");
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        store
            .lock()
            .unwrap()
            .create_meeting(&store::Meeting {
                id: "m1".into(),
                title: "Running meeting".into(),
                started_unix_ms: 1,
                duration_ms: None,
                state: store::MeetingState::Stopped,
                dir: "m1".into(),
            })
            .unwrap();
        let entered = Arc::new(AtomicBool::new(false));
        let proc = Processing::new_for_test(
            store,
            dir.path(),
            Arc::new(WaitForCancelRunner {
                entered: entered.clone(),
            }),
            Arc::new(AllowGate),
        );
        proc.process("m1", JobOptions::default()).unwrap();
        for _ in 0..200 {
            if entered.load(Ordering::SeqCst) {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(entered.load(Ordering::SeqCst));

        proc.cancel("m1").unwrap();
        let q = proc.queue_state().unwrap();
        assert!(q.jobs.is_empty());
    }

    #[test]
    fn cancel_running_job_wakes_driver_so_queued_job_starts_immediately() {
        struct AllowGate;
        impl GpuGate for AllowGate {
            fn check(&self, _stage: Stage) -> GateDecision {
                GateDecision::Go
            }
        }
        struct BlockM1Runner {
            m1_entered: Arc<AtomicBool>,
        }
        impl queue::StageRunner for BlockM1Runner {
            fn run(&self, _meeting_id: &str, _stage: Stage) -> Result<(), queue::RunError> {
                Ok(())
            }
            fn run_cancellable(
                &self,
                meeting_id: &str,
                _stage: Stage,
                cancel: &AtomicBool,
            ) -> Result<(), queue::RunError> {
                if meeting_id == "m1" {
                    self.m1_entered.store(true, Ordering::SeqCst);
                    while !cancel.load(Ordering::SeqCst) {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    return Err(queue::RunError::cancelled());
                }
                Ok(())
            }
        }

        let dir = test_tmp::TestDir::new("w5b-cancel-starts-m2");
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        {
            let s = store.lock().unwrap();
            for id in ["m1", "m2"] {
                s.create_meeting(&store::Meeting {
                    id: id.into(),
                    title: id.into(),
                    started_unix_ms: 1,
                    duration_ms: None,
                    state: store::MeetingState::Stopped,
                    dir: id.into(),
                })
                .unwrap();
            }
        }
        let m1_entered = Arc::new(AtomicBool::new(false));
        let proc = Processing::new_for_test(
            store,
            dir.path(),
            Arc::new(BlockM1Runner {
                m1_entered: m1_entered.clone(),
            }),
            Arc::new(AllowGate),
        );
        proc.enqueue_only("m1", JobOptions::default()).unwrap();
        proc.enqueue_only("m2", JobOptions::default()).unwrap();
        proc.process("m1", JobOptions::default()).unwrap();

        for _ in 0..200 {
            if m1_entered.load(Ordering::SeqCst) {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(m1_entered.load(Ordering::SeqCst));

        let t0 = Instant::now();
        proc.cancel("m1").unwrap();
        // m2 must start immediately (well under WAIT_POLL = 5s) and finish.
        for _ in 0..200 {
            let q = proc.queue_state().unwrap();
            if q.jobs.len() == 1
                && q.jobs[0].meeting_id == "m2"
                && q.jobs[0].state == JobState::Done
            {
                assert!(
                    t0.elapsed() < Duration::from_secs(3),
                    "m2 took too long after m1 cancel: {:?}",
                    t0.elapsed()
                );
                return;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        panic!("queued job m2 did not finish after cancelling running m1");
    }

    #[test]
    fn resume_after_restart_with_only_paused_job_kicks_driver_and_finishes() {
        struct AllowGate;
        impl GpuGate for AllowGate {
            fn check(&self, _stage: Stage) -> GateDecision {
                GateDecision::Go
            }
        }
        struct OkRunner;
        impl queue::StageRunner for OkRunner {
            fn run(&self, _meeting_id: &str, _stage: Stage) -> Result<(), queue::RunError> {
                Ok(())
            }
        }

        let dir = test_tmp::TestDir::new("w5b-recover-paused-resume");
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        {
            let s = store.lock().unwrap();
            s.create_meeting(&store::Meeting {
                id: "m1".into(),
                title: "Paused before restart".into(),
                started_unix_ms: 1,
                duration_ms: None,
                state: store::MeetingState::Stopped,
                dir: "m1".into(),
            })
            .unwrap();
            let names: Vec<&str> = queue::STAGES.iter().map(|st| st.as_str()).collect();
            s.create_job("m1", &names, "{}", 10).unwrap();
            s.set_job_paused("m1", true, 20).unwrap();
        }
        let proc =
            Processing::new_for_test(store, dir.path(), Arc::new(OkRunner), Arc::new(AllowGate));
        // Simulate app restart with only a paused job in the DB: recover does not start it.
        proc.resume_interrupted();
        std::thread::sleep(Duration::from_millis(40));
        assert_eq!(proc.job_view("m1").unwrap().state, JobState::Paused);

        // Resuming starts the driver and completes the job.
        proc.resume("m1").unwrap();
        for _ in 0..200 {
            if proc.job_view("m1").unwrap().state == JobState::Done {
                return;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        panic!("resumed job after restart did not finish");
    }

    #[test]
    fn scheduled_job_waits_for_busy_queue_then_runs_each_stage_once() {
        struct AllowGate;
        impl GpuGate for AllowGate {
            fn check(&self, _stage: Stage) -> GateDecision {
                GateDecision::Go
            }
        }
        struct SerialCheckRunner {
            m1_entered: Arc<AtomicBool>,
            release_m1: Arc<AtomicBool>,
            m1_active: Arc<AtomicBool>,
            overlap_detected: Arc<AtomicBool>,
            m2_stages: Arc<Mutex<Vec<Stage>>>,
        }
        impl queue::StageRunner for SerialCheckRunner {
            fn run(&self, meeting_id: &str, stage: Stage) -> Result<(), queue::RunError> {
                if meeting_id == "m1" {
                    self.m1_active.store(true, Ordering::SeqCst);
                    self.m1_entered.store(true, Ordering::SeqCst);
                    while !self.release_m1.load(Ordering::SeqCst) {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    self.m1_active.store(false, Ordering::SeqCst);
                } else if meeting_id == "m2" {
                    if self.m1_active.load(Ordering::SeqCst) {
                        self.overlap_detected.store(true, Ordering::SeqCst);
                    }
                    self.m2_stages.lock().unwrap().push(stage);
                }
                Ok(())
            }
        }

        let dir = test_tmp::TestDir::new("w5b-scheduled-after-busy");
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        {
            let s = store.lock().unwrap();
            for id in ["m1", "m2"] {
                s.create_meeting(&store::Meeting {
                    id: id.into(),
                    title: id.into(),
                    started_unix_ms: 1,
                    duration_ms: None,
                    state: store::MeetingState::Stopped,
                    dir: id.into(),
                })
                .unwrap();
            }
        }
        let m1_entered = Arc::new(AtomicBool::new(false));
        let release_m1 = Arc::new(AtomicBool::new(false));
        let m1_active = Arc::new(AtomicBool::new(false));
        let overlap_detected = Arc::new(AtomicBool::new(false));
        let m2_stages = Arc::new(Mutex::new(Vec::new()));
        let proc = Processing::new_for_test(
            store,
            dir.path(),
            Arc::new(SerialCheckRunner {
                m1_entered: m1_entered.clone(),
                release_m1: release_m1.clone(),
                m1_active: m1_active.clone(),
                overlap_detected: overlap_detected.clone(),
                m2_stages: m2_stages.clone(),
            }),
            Arc::new(AllowGate),
        );
        proc.enqueue_only("m1", JobOptions::default()).unwrap();
        proc.enqueue_only("m2", JobOptions::default()).unwrap();
        // Schedule m2 40ms in the future while m1 starts immediately.
        proc.schedule_job("m2", Some(queue::now_ms() + 40)).unwrap();
        proc.process("m1", JobOptions::default()).unwrap();

        for _ in 0..200 {
            if m1_entered.load(Ordering::SeqCst) {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(m1_entered.load(Ordering::SeqCst));
        // Wait past m2's scheduled timestamp while m1 is still running: m2 must not start.
        std::thread::sleep(Duration::from_millis(80));
        assert!(
            m2_stages.lock().unwrap().is_empty(),
            "m2 must not start while m1 is running"
        );

        release_m1.store(true, Ordering::SeqCst);
        for _ in 0..200 {
            let q = proc.queue_state().unwrap();
            let done = q.jobs.iter().all(|j| j.state == JobState::Done);
            if done && q.jobs.len() == 2 {
                assert!(!overlap_detected.load(Ordering::SeqCst));
                let ran = m2_stages.lock().unwrap().clone();
                // Each non-skipped stage runs at most once (no duplicate stage execution).
                let unique: std::collections::HashSet<Stage> = ran.iter().copied().collect();
                assert_eq!(
                    ran.len(),
                    unique.len(),
                    "each m2 stage must run at most once: {ran:?}"
                );
                assert!(!ran.is_empty());
                return;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        panic!("m1 and scheduled m2 did not both finish");
    }

    #[test]
    fn pause_scheduled_force_paused_cancel_paused_and_reject_pause_on_terminal() {
        struct AllowGate;
        impl GpuGate for AllowGate {
            fn check(&self, _stage: Stage) -> GateDecision {
                GateDecision::Go
            }
        }
        struct FailOnM4Runner;
        impl queue::StageRunner for FailOnM4Runner {
            fn run(&self, meeting_id: &str, stage: Stage) -> Result<(), queue::RunError> {
                if meeting_id == "m_fail" && stage == Stage::Asr {
                    return Err(queue::RunError::new("boom"));
                }
                Ok(())
            }
        }

        let dir = test_tmp::TestDir::new("w5b-pause-edge-cases");
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        {
            let s = store.lock().unwrap();
            for id in ["m_sched", "m_force", "m_done", "m_fail"] {
                s.create_meeting(&store::Meeting {
                    id: id.into(),
                    title: id.into(),
                    started_unix_ms: 1,
                    duration_ms: None,
                    state: store::MeetingState::Stopped,
                    dir: id.into(),
                })
                .unwrap();
            }
        }
        let proc = Processing::new_for_test(
            store,
            dir.path(),
            Arc::new(FailOnM4Runner),
            Arc::new(AllowGate),
        );

        // 1. Pause on scheduled job, then cancel on paused job.
        proc.enqueue_only("m_sched", JobOptions::default()).unwrap();
        proc.schedule_job("m_sched", Some(queue::now_ms() + 3_600_000))
            .unwrap();
        let paused_sched = proc.pause("m_sched").unwrap();
        assert_eq!(paused_sched.state, JobState::Paused);
        proc.cancel("m_sched").unwrap();
        assert!(proc.job_view("m_sched").is_err());

        // 2. force_process on a paused job resumes and finishes it.
        proc.enqueue_only("m_force", JobOptions::default()).unwrap();
        assert_eq!(proc.pause("m_force").unwrap().state, JobState::Paused);
        proc.force_process("m_force").unwrap();
        for _ in 0..200 {
            if proc.job_view("m_force").unwrap().state == JobState::Done {
                break;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        assert_eq!(proc.job_view("m_force").unwrap().state, JobState::Done);

        // 3. Pause on Done job returns invalid_state; resume on Done returns invalid_state;
        //    resume on missing returns not_found.
        let pause_done = proc.pause("m_force").unwrap_err();
        assert_eq!(pause_done.code, "invalid_state");
        let resume_done = proc.resume("m_force").unwrap_err();
        assert_eq!(resume_done.code, "invalid_state");
        let resume_missing = proc.resume("no_such_job").unwrap_err();
        assert_eq!(resume_missing.code, "not_found");

        // 4. Pause on Failed job returns invalid_state.
        proc.process("m_fail", JobOptions::default()).unwrap();
        for _ in 0..200 {
            if proc.job_view("m_fail").unwrap().state == JobState::Failed {
                break;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        assert_eq!(proc.job_view("m_fail").unwrap().state, JobState::Failed);
        let pause_failed = proc.pause("m_fail").unwrap_err();
        assert_eq!(pause_failed.code, "invalid_state");
    }

    #[test]
    fn queue_state_maps_cycle_id_to_project_name_with_trim_and_fallback() {
        struct AllowGate;
        impl GpuGate for AllowGate {
            fn check(&self, _stage: Stage) -> GateDecision {
                GateDecision::Go
            }
        }
        struct OkRunner;
        impl queue::StageRunner for OkRunner {
            fn run(&self, _meeting_id: &str, _stage: Stage) -> Result<(), queue::RunError> {
                Ok(())
            }
        }

        let dir = test_tmp::TestDir::new("w5b-project-name-map");
        let repo_dir = dir.join("repo");
        std::fs::create_dir_all(repo_dir.join("cycles/NOMAD")).unwrap();
        std::fs::write(
            repo_dir.join("cycles/NOMAD/cycle.yaml"),
            "id: NOMAD\nname: Nomad Team\n",
        )
        .unwrap();
        let repo_setting = CycleRepoSetting {
            id: "r1".into(),
            path: repo_dir.to_string_lossy().into_owned(),
            remote: None,
            kind: crate::settings::RepoKind::Local,
            github_repo: None,
            github_api: None,
        };

        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        {
            let s = store.lock().unwrap();
            for (id, cycle) in [
                ("m_known", Some("  NOMAD  ")),
                ("m_unknown", Some("UNKNOWN-CYCLE")),
                ("m_blank", Some("   ")),
                ("m_none", None),
            ] {
                s.create_meeting(&store::Meeting {
                    id: id.into(),
                    title: id.into(),
                    started_unix_ms: 1,
                    duration_ms: None,
                    state: store::MeetingState::Stopped,
                    dir: id.into(),
                })
                .unwrap();
                s.set_report_settings(
                    id,
                    &store::ReportSettings {
                        cycle_id: cycle.map(str::to_string),
                        ..Default::default()
                    },
                )
                .unwrap();
            }
        }
        let proc = Processing::new_for_test_with_repos(
            store,
            dir.path(),
            Arc::new(OkRunner),
            Arc::new(AllowGate),
            Arc::new(move || vec![repo_setting.clone()]),
        );
        for id in ["m_known", "m_unknown", "m_blank", "m_none"] {
            proc.enqueue_only(id, JobOptions::default()).unwrap();
        }
        let q = proc.queue_state().unwrap();
        let name_of = |id: &str| {
            q.jobs
                .iter()
                .find(|j| j.meeting_id == id)
                .unwrap()
                .project_name
                .clone()
        };
        assert_eq!(name_of("m_known").as_deref(), Some("Nomad Team"));
        assert_eq!(name_of("m_unknown").as_deref(), Some("UNKNOWN-CYCLE"));
        assert_eq!(name_of("m_blank"), None);
        assert_eq!(name_of("m_none"), None);
    }

    const GOOD_TRANSCRIPT: &str = r#"{"version":1,"segments":[{"id":0,"track":"mic","start_ms":0,"end_ms":900,"text":"Hi"}]}"#;

    struct ReprocessRig {
        dir: test_tmp::TestDir,
        store: Arc<Mutex<Store>>,
        proc: Arc<Processing>,
    }

    /// A stopped meeting `id` with two mic segments and, optionally, a finished job.
    /// `audio` is how many of the two segment files exist on disk; `transcript` is the content of
    /// `work/transcript.json` when it should exist.
    fn reprocess_rig(
        id: &str,
        audio: usize,
        transcript: Option<&str>,
        done_job: bool,
        gate: Arc<dyn GpuGate>,
    ) -> ReprocessRig {
        let dir = test_tmp::TestDir::new("proc-reprocess");
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let stage_names: Vec<&str> = STAGES.iter().map(|s| s.as_str()).collect();
        let mdir = dir.path().join(id);
        std::fs::create_dir_all(mdir.join("mic")).unwrap();
        for (i, f) in ["mic/000000.wav", "mic/000001.wav"].iter().enumerate() {
            if i < audio {
                std::fs::write(mdir.join(f), b"RIFF").unwrap();
            }
        }
        if let Some(t) = transcript {
            std::fs::create_dir_all(mdir.join("work")).unwrap();
            std::fs::write(mdir.join("work").join("transcript.json"), t).unwrap();
        }
        {
            let s = store.lock().unwrap();
            s.create_meeting(&store::Meeting {
                id: id.into(),
                title: id.into(),
                started_unix_ms: 100,
                duration_ms: Some(1_000),
                state: store::MeetingState::Stopped,
                dir: id.into(),
            })
            .unwrap();
            for (n, f) in ["mic/000000.wav", "mic/000001.wav"].iter().enumerate() {
                s.add_segment(
                    id,
                    &store::Segment {
                        track: "mic".into(),
                        segment: n as u32,
                        file: (*f).into(),
                        offset_ms: 0.0,
                        samples: 16_000,
                    },
                )
                .unwrap();
            }
            if done_job {
                s.create_job(id, &stage_names, "{}", 100).unwrap();
                for st in &stage_names {
                    s.set_stage_status(id, st, StageStatus::Running, None, 150)
                        .unwrap();
                    s.set_stage_status(id, st, StageStatus::Done, None, 200)
                        .unwrap();
                }
            }
        }
        let proc = Processing::new_for_test(store.clone(), dir.path(), Arc::new(FastRunner), gate);
        ReprocessRig { dir, store, proc }
    }

    fn stage_statuses(rig: &ReprocessRig, id: &str) -> Vec<(String, StageStatus)> {
        let job = rig.store.lock().unwrap().get_job(id).unwrap().unwrap();
        job.stages
            .into_iter()
            .map(|s| (s.stage, s.status))
            .collect()
    }

    fn assert_only_report_stages_pending(rig: &ReprocessRig, id: &str) {
        for (st, status) in stage_statuses(rig, id) {
            let expected = if matches!(st.as_str(), "vision" | "extract" | "reduce") {
                StageStatus::Pending
            } else {
                StageStatus::Done
            };
            assert_eq!(status, expected, "unexpected status for stage {st}");
        }
    }

    #[test]
    fn reprocess_with_all_audio_on_disk_runs_the_full_pipeline() {
        let rig = reprocess_rig(
            "m",
            2,
            Some(GOOD_TRANSCRIPT),
            true,
            Arc::new(AlwaysBusyGate),
        );
        rig.proc.process("m", JobOptions::default()).unwrap();
        assert!(stage_statuses(&rig, "m")
            .iter()
            .all(|(_, s)| *s == StageStatus::Pending));
        let _ = &rig.dir;
    }

    #[test]
    fn reprocess_with_audio_deleted_keeps_the_transcript_and_reruns_report_stages() {
        let rig = reprocess_rig(
            "m",
            0,
            Some(GOOD_TRANSCRIPT),
            true,
            Arc::new(AlwaysBusyGate),
        );
        {
            let s = rig.store.lock().unwrap();
            s.set_job_dismissed("m", true).unwrap();
            s.set_job_paused("m", true, 300).unwrap();
        }
        let opts = JobOptions {
            language: "pl".into(),
            ..JobOptions::default()
        };
        rig.proc.process("m", opts).unwrap();
        assert_only_report_stages_pending(&rig, "m");
        let job = rig.store.lock().unwrap().get_job("m").unwrap().unwrap();
        assert!(!job.dismissed);
        assert!(!job.paused);
        assert_ne!(job.options, "{}");
        assert!(job.options.contains("\"pl\""), "options: {}", job.options);
    }

    #[test]
    fn reprocess_with_partly_missing_audio_keeps_the_transcript() {
        let rig = reprocess_rig(
            "m",
            1,
            Some(GOOD_TRANSCRIPT),
            true,
            Arc::new(AlwaysBusyGate),
        );
        rig.proc.process("m", JobOptions::default()).unwrap();
        assert_only_report_stages_pending(&rig, "m");
        let kept = std::fs::read_to_string(
            rig.dir
                .path()
                .join("m")
                .join("work")
                .join("transcript.json"),
        )
        .unwrap();
        assert_eq!(kept, GOOD_TRANSCRIPT);
    }

    #[test]
    fn reprocess_without_transcript_and_audio_takes_the_full_path() {
        let rig = reprocess_rig("m", 0, None, true, Arc::new(AlwaysBusyGate));
        rig.proc.process("m", JobOptions::default()).unwrap();
        assert!(stage_statuses(&rig, "m")
            .iter()
            .all(|(_, s)| *s == StageStatus::Pending));
    }

    #[test]
    fn reprocess_with_empty_transcript_segments_does_not_use_the_partial_path() {
        let rig = reprocess_rig(
            "m",
            1,
            Some(r#"{"segments":[]}"#),
            true,
            Arc::new(AlwaysBusyGate),
        );
        rig.proc.process("m", JobOptions::default()).unwrap();
        assert!(stage_statuses(&rig, "m")
            .iter()
            .all(|(_, s)| *s == StageStatus::Pending));
        // Corrupt transcript and no audio at all: refuse instead of failing deep in the worker.
        let rig = reprocess_rig("m", 0, Some("{bad"), true, Arc::new(AlwaysBusyGate));
        let err = rig.proc.process("m", JobOptions::default()).unwrap_err();
        assert_eq!(err.code, "transcript_invalid");
        assert!(stage_statuses(&rig, "m")
            .iter()
            .all(|(_, s)| *s == StageStatus::Done));
    }

    #[test]
    fn reprocess_after_continuation_with_audio_deleted_is_refused_and_changes_nothing() {
        let rig = reprocess_rig(
            "m",
            1,
            Some(GOOD_TRANSCRIPT),
            true,
            Arc::new(AlwaysBusyGate),
        );
        rig.store
            .lock()
            .unwrap()
            .set_meeting_needs_reprocess("m", true)
            .unwrap();
        let err = rig.proc.process("m", JobOptions::default()).unwrap_err();
        assert_eq!(err.code, "audio_incomplete");
        assert!(stage_statuses(&rig, "m")
            .iter()
            .all(|(_, s)| *s == StageStatus::Done));
        // With every segment present the full re-run is allowed.
        let rig = reprocess_rig(
            "m",
            2,
            Some(GOOD_TRANSCRIPT),
            true,
            Arc::new(AlwaysBusyGate),
        );
        rig.store
            .lock()
            .unwrap()
            .set_meeting_needs_reprocess("m", true)
            .unwrap();
        rig.proc.process("m", JobOptions::default()).unwrap();
        assert!(stage_statuses(&rig, "m")
            .iter()
            .all(|(_, s)| *s == StageStatus::Pending));
    }

    #[test]
    fn reprocess_without_job_after_purge_and_audio_deletion_builds_a_report_only_job() {
        let rig = reprocess_rig(
            "m",
            0,
            Some(GOOD_TRANSCRIPT),
            false,
            Arc::new(AlwaysBusyGate),
        );
        assert!(rig.store.lock().unwrap().get_job("m").unwrap().is_none());
        rig.proc.process("m", JobOptions::default()).unwrap();
        assert_only_report_stages_pending(&rig, "m");
    }

    #[test]
    fn partial_reprocess_job_runs_to_done_without_audio_stages() {
        struct AllowGate;
        impl GpuGate for AllowGate {
            fn check(&self, _stage: Stage) -> GateDecision {
                GateDecision::Go
            }
        }
        struct RecordingRunner(Arc<Mutex<Vec<Stage>>>);
        impl queue::StageRunner for RecordingRunner {
            fn run(&self, _meeting_id: &str, stage: Stage) -> Result<(), queue::RunError> {
                self.0.lock().unwrap().push(stage);
                Ok(())
            }
        }
        let rig = reprocess_rig("m", 0, Some(GOOD_TRANSCRIPT), false, Arc::new(AllowGate));
        let ran: Arc<Mutex<Vec<Stage>>> = Arc::default();
        let proc = Processing::new_for_test(
            rig.store.clone(),
            rig.dir.path(),
            Arc::new(RecordingRunner(ran.clone())),
            Arc::new(AllowGate),
        );
        proc.process("m", JobOptions::default()).unwrap();
        for _ in 0..200 {
            let q = proc.queue_state().unwrap();
            if q.jobs.iter().any(|j| j.state == JobState::Done)
                && !proc.driver_running.load(Ordering::SeqCst)
            {
                let ran = ran.lock().unwrap().clone();
                assert!(!ran.is_empty());
                for st in &ran {
                    assert!(
                        matches!(st, Stage::Vision | Stage::Extract | Stage::Reduce),
                        "stage {st:?} must not be re-run"
                    );
                }
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("partial reprocess job did not reach Done");
    }

    #[test]
    fn queue_state_caches_cycle_names_and_avoids_git_per_call() {
        struct AllowGate;
        impl GpuGate for AllowGate {
            fn check(&self, _stage: Stage) -> GateDecision {
                GateDecision::Go
            }
        }
        struct OkRunner;
        impl queue::StageRunner for OkRunner {
            fn run(&self, _meeting_id: &str, _stage: Stage) -> Result<(), queue::RunError> {
                Ok(())
            }
        }

        let _cache_guard = crate::cycles::cycle_names_test_lock();
        let dir = test_tmp::TestDir::new("bug45-queue-state-cache");
        let repo_dir = dir.join("repo");
        let repo = cycle_store::Repo::init_local(&repo_dir).unwrap();
        let cycle = cycle_store::Cycle::new("NOMAD", "Nomad Team");
        repo.create_cycle(&cycle).unwrap();
        // Configure a remote so `cycles::list_cycles()` would have called `Repo::state()` -> git.
        let repo_setting = CycleRepoSetting {
            id: "r1".into(),
            path: repo_dir.to_string_lossy().into_owned(),
            remote: Some("https://example.invalid/nomad.git".into()),
            kind: crate::settings::RepoKind::Clone,
            github_repo: None,
            github_api: None,
        };

        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        {
            let s = store.lock().unwrap();
            s.create_meeting(&store::Meeting {
                id: "m1".into(),
                title: "Standup".into(),
                started_unix_ms: 1,
                duration_ms: None,
                state: store::MeetingState::Stopped,
                dir: "m1".into(),
            })
            .unwrap();
            s.set_report_settings(
                "m1",
                &store::ReportSettings {
                    cycle_id: Some("NOMAD".into()),
                    ..Default::default()
                },
            )
            .unwrap();
        }

        let proc = Processing::new_for_test_with_repos(
            store,
            dir.path(),
            Arc::new(OkRunner),
            Arc::new(AllowGate),
            Arc::new(move || vec![repo_setting.clone()]),
        );
        proc.enqueue_only("m1", JobOptions::default()).unwrap();
        // `enqueue_only` triggers an initial `emit_queue()`, so invalidate right before measuring.
        crate::cycles::invalidate_cycle_names_cache();

        let misses_before = crate::cycles::cycle_names_miss_count();
        let first = proc.queue_state().unwrap();
        assert_eq!(first.jobs[0].project_name.as_deref(), Some("Nomad Team"));
        let misses_after_first = crate::cycles::cycle_names_miss_count();
        assert!(
            misses_after_first > misses_before,
            "first queue_state should populate the cycle_names cache"
        );

        // Repeated calls (simulating 250ms ticks) must hit the cache with zero reloads/git spawns.
        for _ in 0..25 {
            let q = proc.queue_state().unwrap();
            assert_eq!(q.jobs[0].project_name.as_deref(), Some("Nomad Team"));
        }
        // The cache slot is process-global: a parallel test that mutates a cycle may evict it
        // once or twice, so allow a few scans, but never one per call.
        let extra_scans = crate::cycles::cycle_names_miss_count() - misses_after_first;
        assert!(
            extra_scans <= 3,
            "repeated queue_state calls must reuse cached cycle names, got {extra_scans} rescans in 25 calls"
        );

        // After a cycle rename + invalidation (as triggered by `cycles-changed`), the new name appears.
        // Rename through the real mutation path so its invalidation is what is tested.
        let mut renamed = crate::cycles::CycleDto::from(&repo.load_cycle("NOMAD").unwrap());
        renamed.name = "Nomad Renamed".into();
        let sync_store = Store::open_in_memory().unwrap();
        let saved = crate::cycles::save_cycle(
            &[CycleRepoSetting {
                id: "r1".into(),
                path: repo_dir.to_string_lossy().into_owned(),
                remote: Some("https://example.invalid/nomad.git".into()),
                kind: crate::settings::RepoKind::Clone,
                github_repo: None,
                github_api: None,
            }],
            &sync_store,
            renamed,
        )
        .unwrap();
        assert!(saved.saved, "{:?}", saved.issues);

        let refreshed = proc.queue_state().unwrap();
        assert_eq!(
            refreshed.jobs[0].project_name.as_deref(),
            Some("Nomad Renamed")
        );
    }
}
