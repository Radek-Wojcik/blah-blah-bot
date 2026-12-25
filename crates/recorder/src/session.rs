//! A recording session: one session clock, one journal, and any number of sources that can
//! be added and removed while recording.
//!
//! Capture itself is behind [`CaptureBackend`]. [`SystemBackend`] talks to the audio
//! system of the platform; [`ToneBackend`] generates sine tones in real time through the same writer and
//! journal, which lets tests, the demo mode and soak runs exercise everything except the
//! audio hardware.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use serde::Serialize;

use crate::capture::{run_track, CaptureContext, SharedState, Source, TrackState, TrackStatus};
pub use crate::capture::{AudioLevels, LEVEL_BARS};
use crate::error::{RecorderError, Result};
use crate::journal::{Entry, Journal, JOURNAL_FILE_NAME};
use crate::push::{PushTrack, TabItem, TabSource};
use crate::source_state::{CaptureStatus, EndReason, SourceMachine, SourcePhase, TransitionError};
use crate::sysutil::{monotonic_hns, unix_ms};
use crate::timeline::{ms_to_samples, segment_samples, SAMPLE_RATE};
use crate::track::TrackWriter;

/// Length of a segment in a real recording, in seconds.
pub const DEFAULT_SEGMENT_SECONDS: u32 = 60;

/// Errors specific to managing sources of a session.
#[derive(Debug, thiserror::Error)]
pub enum SessionError {
    #[error("source `{0}` is already being recorded")]
    SourceAlreadyAdded(String),
    #[error("source `{0}` is not part of this recording")]
    SourceNotFound(String),
    #[error(transparent)]
    Transition(#[from] TransitionError),
    #[error(transparent)]
    Recorder(#[from] RecorderError),
}

/// Minimum normalized dBFS peak counted as active audio signal (`10 / 60`, about `-50 dBFS` on
/// the `-60..=0 dBFS -> 0.0..=1.0` scale returned by [`CaptureContext::take_peak`]).
pub const SIGNAL_THRESHOLD: f32 = 10.0 / 60.0;
/// Default duration of silence on an app source (while another source has signal) before
/// raising a live silence warning, in milliseconds.
pub const SILENCE_WARN_MS: f64 = 35_000.0;

/// What can be recorded.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum SourceSpec {
    /// The default microphone.
    Microphone,
    /// All system playback audio (excluding own process), or a specific playback device.
    System(Option<String>),
    /// One application (with its child processes, plus any disjoint root PIDs).
    Application { pid: u32, extra_pids: Vec<u32> },
    /// A generated sine tone, for tests and demos.
    Tone { hz: u32 },
    /// A browser tab streamed by the extension; `stream` is the stream id it chose.
    BrowserTab { stream: String },
}

impl SourceSpec {
    /// Parse an id as used by the UI: `mic:default`, `system:default` (or `system:<device>`),
    /// `app:<pid>[,<pid>...]`, `tone:<hz>` or `tab:<stream id>`.
    pub fn parse(id: &str) -> Result<Self> {
        let bad = || RecorderError::InvalidArgument(format!("unknown source id `{id}`"));
        let (kind, rest) = id.split_once(':').ok_or_else(bad)?;
        match kind {
            "mic" => Ok(Self::Microphone),
            "system" if !rest.trim().is_empty() => {
                if rest == "default" {
                    Ok(Self::System(None))
                } else {
                    Ok(Self::System(Some(rest.to_string())))
                }
            }
            "app" => {
                let mut parts = rest.split(',');
                let first = parts.next().ok_or_else(bad)?;
                let pid = first.parse().map_err(|_| bad())?;
                let mut extra_pids = Vec::new();
                for p in parts {
                    extra_pids.push(p.parse().map_err(|_| bad())?);
                }
                Ok(Self::Application { pid, extra_pids })
            }
            "tone" => Ok(Self::Tone {
                hz: rest.parse().map_err(|_| bad())?,
            }),
            "tab" if valid_stream_id(rest) => Ok(Self::BrowserTab {
                stream: rest.to_string(),
            }),
            _ => Err(bad()),
        }
    }

    /// The id the UI uses for this source.
    pub fn id(&self) -> String {
        match self {
            Self::Microphone => "mic:default".into(),
            Self::System(None) => "system:default".into(),
            Self::System(Some(dev)) => format!("system:{dev}"),
            Self::Application { pid, extra_pids } => {
                if extra_pids.is_empty() {
                    format!("app:{pid}")
                } else {
                    let mut out = format!("app:{pid}");
                    for ep in extra_pids {
                        out.push(',');
                        out.push_str(&ep.to_string());
                    }
                    out
                }
            }
            Self::Tone { hz } => format!("tone:{hz}"),
            Self::BrowserTab { stream } => format!("tab:{stream}"),
        }
    }

    fn base_track_name(&self) -> String {
        match self {
            Self::Microphone => "mic".into(),
            Self::System(_) => "system".into(),
            Self::Application { pid, .. } => format!("pid-{pid}"),
            Self::Tone { hz } => format!("tone-{hz}"),
            Self::BrowserTab { .. } => "tab".into(),
        }
    }

    fn kind(&self) -> &'static str {
        match self {
            Self::Microphone => "mic",
            Self::System(_) => "system-loopback",
            Self::Application { .. } => "process-loopback",
            Self::Tone { .. } => "tone",
            Self::BrowserTab { .. } => crate::push::TAB_SOURCE_KIND,
        }
    }
}

/// Stream ids of tabs: 1 to 64 letters, digits, `_ - . :`.
fn valid_stream_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b':'))
}

/// Runs the capture loop of one track on the calling thread until `ctx.stop` is set.
pub trait CaptureBackend: Send + Sync + 'static {
    fn run(&self, spec: SourceSpec, track: String, ctx: Arc<CaptureContext>, state: SharedState);
}

fn fail(state: &SharedState, message: &str) {
    if let Ok(mut s) = state.lock() {
        s.status = TrackStatus::Failed;
        s.error = Some(message.to_string());
    }
}

/// Real capture through the audio system of the platform (WASAPI on Windows, PulseAudio or
/// PipeWire on Linux).
pub struct SystemBackend;

impl CaptureBackend for SystemBackend {
    fn run(&self, spec: SourceSpec, track: String, ctx: Arc<CaptureContext>, state: SharedState) {
        let source = match spec {
            SourceSpec::Microphone => Source::Mic(None),
            SourceSpec::System(device) => Source::System(device),
            SourceSpec::Application { pid, .. } => Source::Process { pid, tree: true },
            SourceSpec::Tone { .. } | SourceSpec::BrowserTab { .. } => {
                fail(&state, "this source needs another capture backend");
                return;
            }
        };
        run_track(source, track, ctx, state);
    }
}

/// Synthetic capture: a sine tone paced by the session clock.
pub struct ToneBackend;

impl ToneBackend {
    fn run_inner(
        spec: &SourceSpec,
        track: &str,
        ctx: &Arc<CaptureContext>,
        state: &SharedState,
    ) -> Result<()> {
        let SourceSpec::Tone { hz } = spec else {
            return Err(RecorderError::InvalidArgument(
                "the tone backend only plays tone sources".into(),
            ));
        };
        let offset_ms = ctx.now_ms();
        ctx.journal
            .lock()
            .map_err(|_| RecorderError::LockPoisoned("journal"))?
            .append(&Entry::TrackStart {
                track: track.to_string(),
                source: spec.kind().to_string(),
                pid: None,
                include_tree: None,
                offset_ms,
            })?;
        if let Ok(mut s) = state.lock() {
            s.status = TrackStatus::Running;
            s.offset_ms = offset_ms;
        }
        let mut writer = TrackWriter::new(
            track,
            &ctx.out_dir,
            ctx.journal.clone(),
            offset_ms,
            SAMPLE_RATE,
            ctx.seg_samples,
        )?;
        let step = 2.0 * std::f64::consts::PI * f64::from(*hz) / f64::from(SAMPLE_RATE);
        let mut produced: u64 = 0;
        let mut buf: Vec<i16> = Vec::new();
        while !ctx.stop.load(Ordering::Relaxed) {
            let due = ms_to_samples(ctx.now_ms() - offset_ms, SAMPLE_RATE);
            if due > produced {
                buf.clear();
                for n in produced..due {
                    buf.push((f64::sin(step * n as f64) * 9_000.0) as i16);
                }
                produced = due;
                ctx.note_peak(&buf);
                writer.push(&buf)?;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let total = writer.finish()?;
        ctx.journal
            .lock()
            .map_err(|_| RecorderError::LockPoisoned("journal"))?
            .append(&Entry::TrackEnd {
                track: track.to_string(),
                total_samples: total,
                end_offset_ms: crate::timeline::sample_position_ms(offset_ms, total, SAMPLE_RATE),
            })?;
        if let Ok(mut s) = state.lock() {
            s.stored_samples = total;
            s.status = TrackStatus::Stopped;
        }
        Ok(())
    }
}

impl CaptureBackend for ToneBackend {
    fn run(&self, spec: SourceSpec, track: String, ctx: Arc<CaptureContext>, state: SharedState) {
        if let Err(e) = Self::run_inner(&spec, &track, &ctx, &state) {
            tracing::error!(track = %track, error = %e, "tone track failed");
            fail(&state, &e.to_string());
        }
    }
}

/// Sends browser tabs to a [`TabSource`] and every other source to another backend.
pub struct RoutingBackend {
    other: Arc<dyn CaptureBackend>,
    tabs: Arc<dyn TabSource>,
}

impl RoutingBackend {
    pub fn new(other: Arc<dyn CaptureBackend>, tabs: Arc<dyn TabSource>) -> Self {
        Self { other, tabs }
    }
}

impl CaptureBackend for RoutingBackend {
    fn run(&self, spec: SourceSpec, track: String, ctx: Arc<CaptureContext>, state: SharedState) {
        match spec {
            SourceSpec::BrowserTab { stream } => {
                let result = run_tab_track(self.tabs.as_ref(), &stream, &track, &ctx, &state);
                self.tabs.detach(&stream);
                if let Err(e) = result {
                    tracing::error!(track = %track, error = %e, "tab track failed");
                    fail(&state, &e.to_string());
                }
            }
            other => self.other.run(other, track, ctx, state),
        }
    }
}

/// Thread body of a tab track: reads the stream's frames until the session stops the track
/// or the stream ends.
fn run_tab_track(
    tabs: &dyn TabSource,
    stream: &str,
    track: &str,
    ctx: &Arc<CaptureContext>,
    state: &SharedState,
) -> Result<()> {
    let mut feed = tabs
        .attach(stream)
        .map_err(|e| RecorderError::InvalidArgument(format!("tab stream not available: {e}")))?;
    let offset_ms = ctx.now_ms();
    let mut push = PushTrack::start(
        track,
        &ctx.out_dir,
        ctx.journal.clone(),
        offset_ms,
        ctx.seg_samples,
        ctx.drift_correction,
    )?;
    if let Ok(mut s) = state.lock() {
        s.status = TrackStatus::Running;
        s.offset_ms = offset_ms;
        s.format = Some("pcm16 mono 16 kHz (pushed)".into());
    }
    let mut ended = None;
    let mut last_publish = std::time::Instant::now();
    while !ctx.stop.load(Ordering::Relaxed) {
        match feed.next(Duration::from_millis(100)) {
            TabItem::Frame(frame) => {
                ctx.note_peak(&frame.samples);
                push.push(&frame, ctx.now_ms())?;
            }
            TabItem::Idle => {}
            TabItem::End(reason) => {
                ended = Some(reason);
                break;
            }
        }
        if last_publish.elapsed().as_secs() >= 5 {
            last_publish = std::time::Instant::now();
            let (stats, stored) = (push.tracker_stats().clone(), push.written());
            if let Ok(mut s) = state.lock() {
                s.stats = stats;
                s.stored_samples = stored;
            }
        }
    }
    if let Some(reason) = &ended {
        tracing::info!(track, reason = %reason, "tab stream ended");
    }
    let (stats, pushed) = (push.tracker_stats().clone(), push.stats.clone());
    let total = push.finish(ctx.now_ms())?;
    tracing::info!(
        track,
        frames = pushed.frames,
        missing_frames = pushed.missing_frames,
        stale_frames = pushed.stale_frames,
        "tab track finished"
    );
    if let Ok(mut s) = state.lock() {
        s.stats = stats;
        s.stored_samples = total;
        s.status = TrackStatus::Stopped;
    }
    Ok(())
}

struct ExtraTrack {
    track: String,
    ctx: Arc<CaptureContext>,
    state: SharedState,
    handle: Option<JoinHandle<()>>,
    error_logged: bool,
}

struct ActiveSource {
    spec: SourceSpec,
    label: String,
    track: String,
    ctx: Arc<CaptureContext>,
    state: SharedState,
    handle: Option<JoinHandle<()>>,
    extra: Vec<ExtraTrack>,
    machine: SourceMachine,
    removing: bool,
    level: f32,
    levels: AudioLevels,
    last_signal_ms: Option<f64>,
}

/// Capture threads detached from a removed source so callers can join them without holding a
/// session mutex.
#[must_use = "dropping this without calling join() leaves the detached capture threads unjoined"]
pub struct RemovingSource {
    threads: Vec<(String, SharedState, JoinHandle<()>, bool)>,
}

impl RemovingSource {
    /// Wait for every capture thread of the removed source to finish and record any panic.
    pub fn join(self) {
        for (track, state, handle, is_extra) in self.threads {
            if handle.join().is_err() {
                let msg = if is_extra {
                    tracing::error!(track = %track, "extra capture thread panicked");
                    "extra capture thread panicked"
                } else {
                    tracing::error!(track = %track, "capture thread panicked");
                    "capture thread panicked"
                };
                if let Ok(mut s) = state.lock() {
                    s.status = TrackStatus::Failed;
                    s.error = Some(msg.into());
                }
            }
        }
    }
}

fn effective_track_status(
    state: &SharedState,
    handle: Option<&JoinHandle<()>>,
) -> (TrackStatus, Option<String>) {
    let (status, error) = match state.lock() {
        Ok(s) => (s.status, s.error.clone()),
        Err(_) => (
            TrackStatus::Failed,
            Some("track state lock poisoned".into()),
        ),
    };
    if matches!(status, TrackStatus::Starting | TrackStatus::Running)
        && handle.is_some_and(JoinHandle::is_finished)
    {
        return (TrackStatus::Failed, error);
    }
    (status, error)
}

impl ActiveSource {
    fn observe(&mut self) {
        let (primary_status, _) = effective_track_status(&self.state, self.handle.as_ref());
        let mut any_running = primary_status == TrackStatus::Running;
        let mut any_starting = primary_status == TrackStatus::Starting;
        let mut any_stopped = primary_status == TrackStatus::Stopped;

        for ex in &mut self.extra {
            let (st, err) = effective_track_status(&ex.state, ex.handle.as_ref());
            match st {
                TrackStatus::Running => any_running = true,
                TrackStatus::Starting => any_starting = true,
                TrackStatus::Stopped => any_stopped = true,
                TrackStatus::Failed => {
                    if !ex.error_logged {
                        ex.error_logged = true;
                        tracing::warn!(
                            track = %ex.track,
                            error = %err.as_deref().unwrap_or("capture failed"),
                            "extra process-tree track failed"
                        );
                    }
                }
            }
        }

        let combined = if any_running {
            CaptureStatus::Running
        } else if any_starting {
            CaptureStatus::Starting
        } else if any_stopped {
            CaptureStatus::Stopped
        } else {
            CaptureStatus::Failed
        };
        self.machine.observe(combined);
    }

    fn detach_handles(&mut self) -> RemovingSource {
        self.ctx.stop.store(true, Ordering::Relaxed);
        for ex in &mut self.extra {
            ex.ctx.stop.store(true, Ordering::Relaxed);
        }
        let mut threads = Vec::with_capacity(1 + self.extra.len());
        if let Some(h) = self.handle.take() {
            threads.push((self.track.clone(), self.state.clone(), h, false));
        }
        for ex in &mut self.extra {
            if let Some(h) = ex.handle.take() {
                threads.push((ex.track.clone(), ex.state.clone(), h, true));
            }
        }
        RemovingSource { threads }
    }

    fn stop_and_join(&mut self) {
        self.detach_handles().join();
        self.observe();
    }
}

/// How a source looks from the outside.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct SourceSnapshot {
    pub id: String,
    pub label: String,
    pub track: String,
    pub phase: &'static str,
    /// Start on the session clock.
    pub offset_ms: f64,
    /// Peak level since the previous snapshot, 0 to 1.
    pub level: f32,
    /// Real-time 12-bar audio envelope of this source (`0.0..=1.0`).
    pub levels: AudioLevels,
    /// True when this application source has been silent for too long while another active
    /// source has signal (and System audio is not already active).
    pub silent_warning: bool,
    /// Explanation for an ended or failed source.
    pub detail: Option<String>,
}

/// The whole session at one moment.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct SessionSnapshot {
    pub elapsed_ms: f64,
    pub sources: Vec<SourceSnapshot>,
    /// Combined real-time 12-bar audio envelope across all active sources (`0.0..=1.0`).
    pub levels: AudioLevels,
}

fn phase_name(p: SourcePhase) -> &'static str {
    match p {
        SourcePhase::Starting => "starting",
        SourcePhase::Recording => "recording",
        SourcePhase::Ended(_) => "ended",
        SourcePhase::Failed => "failed",
    }
}

fn end_detail(p: SourcePhase, error: Option<String>) -> Option<String> {
    match p {
        SourcePhase::Ended(EndReason::Removed) => Some("Removed".into()),
        SourcePhase::Ended(EndReason::SessionStopped) => Some("Recording stopped".into()),
        SourcePhase::Ended(EndReason::SourceClosed) => Some("Source closed".into()),
        SourcePhase::Failed => Some(error.unwrap_or_else(|| "Capture failed".into())),
        _ => None,
    }
}

/// Type alias for [`Session`] used by higher layers.
pub type RecordingSession = Session;

/// A recording in progress.
pub struct Session {
    backend: Arc<dyn CaptureBackend>,
    dir: PathBuf,
    journal: Arc<Mutex<Journal>>,
    clock_start_hns: u64,
    base_offset_ms: f64,
    seg_samples: u64,
    started_unix_ms: u64,
    sources: Vec<ActiveSource>,
    used_names: HashSet<String>,
    next_screenshot: u32,
    silence_warn_ms: f64,
    /// `(started_unix_ms, offset_ms)` of a continuation whose marker is not journaled yet.
    pending_continuation: Option<(u64, f64)>,
}

impl Session {
    /// Create the recording folder and journal and start the session clock.
    pub fn start(
        dir: &Path,
        segment_seconds: u32,
        backend: Arc<dyn CaptureBackend>,
    ) -> Result<Self> {
        std::fs::create_dir_all(dir)?;
        let mut journal = Journal::create(&dir.join(JOURNAL_FILE_NAME))?;
        let seg_samples = segment_samples(segment_seconds, SAMPLE_RATE);
        let started_unix_ms = unix_ms();
        journal.append(&Entry::SessionStart {
            started_unix_ms,
            sample_rate: SAMPLE_RATE,
            segment_samples: seg_samples,
            format: "pcm_s16le_mono_16k".into(),
        })?;
        Ok(Self {
            backend,
            dir: dir.to_path_buf(),
            journal: Arc::new(Mutex::new(journal)),
            clock_start_hns: monotonic_hns(),
            base_offset_ms: 0.0,
            seg_samples,
            started_unix_ms,
            sources: Vec::new(),
            used_names: HashSet::new(),
            next_screenshot: 1,
            silence_warn_ms: SILENCE_WARN_MS,
            pending_continuation: None,
        })
    }

    /// Continue recording into an existing meeting folder `dir` starting at `base_offset_ms` on
    /// the meeting timeline. Existing track names are reserved so new tracks never overwrite
    /// earlier segments, and `next_screenshot` starts after earlier screenshots.
    pub fn resume(
        dir: &Path,
        segment_seconds: u32,
        backend: Arc<dyn CaptureBackend>,
        base_offset_ms: f64,
        existing_track_names: impl IntoIterator<Item = String>,
        next_screenshot: u32,
    ) -> Result<Self> {
        std::fs::create_dir_all(dir)?;
        let base_offset_ms = base_offset_ms.max(0.0);
        let journal_path = dir.join(JOURNAL_FILE_NAME);
        let had_journal =
            journal_path.is_file() && std::fs::metadata(&journal_path).is_ok_and(|m| m.len() > 0);
        let mut journal = Journal::create(&journal_path)?;
        let seg_samples = segment_samples(segment_seconds, SAMPLE_RATE);
        let started_unix_ms = unix_ms();
        if !had_journal {
            journal.append(&Entry::SessionStart {
                started_unix_ms,
                sample_rate: SAMPLE_RATE,
                segment_samples: seg_samples,
                format: "pcm_s16le_mono_16k".into(),
            })?;
        }
        // The marker is journaled once the first source runs, so a start that fails leaves no
        // phantom continuation behind.
        Ok(Self {
            backend,
            dir: dir.to_path_buf(),
            journal: Arc::new(Mutex::new(journal)),
            clock_start_hns: monotonic_hns(),
            base_offset_ms,
            seg_samples,
            started_unix_ms,
            sources: Vec::new(),
            used_names: existing_track_names.into_iter().collect(),
            next_screenshot: next_screenshot.max(1),
            silence_warn_ms: SILENCE_WARN_MS,
            pending_continuation: Some((started_unix_ms, base_offset_ms)),
        })
    }

    /// Override the silence warning threshold (used in tests).
    pub fn set_silence_warn_ms(&mut self, ms: f64) {
        self.silence_warn_ms = ms;
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn started_unix_ms(&self) -> u64 {
        self.started_unix_ms
    }

    /// Milliseconds on the session clock.
    pub fn now_ms(&self) -> f64 {
        self.base_offset_ms
            + crate::timeline::hns_to_ms(monotonic_hns().saturating_sub(self.clock_start_hns))
    }

    fn unique_track_name(&mut self, spec: &SourceSpec) -> String {
        let base = spec.base_track_name();
        let mut name = base.clone();
        let mut n = 2;
        while self.used_names.contains(&name) {
            name = format!("{base}-{n}");
            n += 1;
        }
        self.used_names.insert(name.clone());
        name
    }

    /// Start recording a source. Its track starts at the current session time.
    pub fn add_source(
        &mut self,
        spec: SourceSpec,
        label: &str,
    ) -> std::result::Result<String, SessionError> {
        self.refresh();
        if self
            .sources
            .iter()
            .any(|s| s.spec == spec && s.machine.is_active())
        {
            return Err(SessionError::SourceAlreadyAdded(spec.id()));
        }
        let track = self.unique_track_name(&spec);
        let ctx = Arc::new(CaptureContext::new_with_offset(
            self.clock_start_hns,
            self.base_offset_ms,
            self.journal.clone(),
            self.dir.clone(),
            self.seg_samples,
            true,
        ));
        let state: SharedState = Arc::new(Mutex::new(TrackState::default()));
        let backend = self.backend.clone();
        let handle = {
            let (spec, track, ctx, state) =
                (spec.clone(), track.clone(), ctx.clone(), state.clone());
            std::thread::Builder::new()
                .name(format!("capture-{track}"))
                .spawn(move || backend.run(spec, track, ctx, state))
                .map_err(RecorderError::from)?
        };
        let mut extra: Vec<ExtraTrack> = Vec::new();
        if let SourceSpec::Application { ref extra_pids, .. } = spec {
            for &ep in extra_pids {
                let ep_spec = SourceSpec::Application {
                    pid: ep,
                    extra_pids: vec![],
                };
                let ep_track = self.unique_track_name(&ep_spec);
                let ep_ctx = Arc::new(CaptureContext::new_with_offset(
                    self.clock_start_hns,
                    self.base_offset_ms,
                    self.journal.clone(),
                    self.dir.clone(),
                    self.seg_samples,
                    true,
                ));
                let ep_state: SharedState = Arc::new(Mutex::new(TrackState::default()));
                let ep_backend = self.backend.clone();
                let ep_handle = {
                    let (t, c, st) = (ep_track.clone(), ep_ctx.clone(), ep_state.clone());
                    match std::thread::Builder::new()
                        .name(format!("capture-{t}"))
                        .spawn(move || ep_backend.run(ep_spec, t, c, st))
                    {
                        Ok(h) => h,
                        Err(e) => {
                            ctx.stop.store(true, Ordering::Relaxed);
                            for prev in &mut extra {
                                prev.ctx.stop.store(true, Ordering::Relaxed);
                            }
                            let _ = handle.join();
                            for prev in &mut extra {
                                if let Some(h) = prev.handle.take() {
                                    let _ = h.join();
                                }
                            }
                            return Err(RecorderError::from(e).into());
                        }
                    }
                };
                extra.push(ExtraTrack {
                    track: ep_track,
                    ctx: ep_ctx,
                    state: ep_state,
                    handle: Some(ep_handle),
                    error_logged: false,
                });
            }
        }
        if let Some((started_unix_ms, offset_ms)) = self.pending_continuation.take() {
            let appended = self
                .journal
                .lock()
                .map_err(|_| RecorderError::LockPoisoned("journal"))
                .and_then(|mut j| {
                    j.append(&Entry::ContinuationStart {
                        started_unix_ms,
                        offset_ms,
                    })
                });
            if let Err(e) = appended {
                ctx.stop.store(true, Ordering::Relaxed);
                for prev in &mut extra {
                    prev.ctx.stop.store(true, Ordering::Relaxed);
                }
                let _ = handle.join();
                for prev in &mut extra {
                    if let Some(h) = prev.handle.take() {
                        let _ = h.join();
                    }
                }
                return Err(e.into());
            }
        }
        self.sources.push(ActiveSource {
            spec,
            label: label.to_string(),
            track: track.clone(),
            ctx,
            state,
            handle: Some(handle),
            extra,
            machine: SourceMachine::new(),
            removing: false,
            level: 0.0,
            levels: AudioLevels::default(),
            last_signal_ms: None,
        });
        Ok(track)
    }

    /// Request removal of one source and detach its capture threads so the caller can join
    /// them without holding a lock on the session. Call [`RemovingSource::join`] and then
    /// [`Session::refresh`] to observe the final state.
    pub fn begin_remove_source(
        &mut self,
        id: &str,
    ) -> std::result::Result<RemovingSource, SessionError> {
        self.refresh();
        let src = self
            .sources
            .iter_mut()
            .find(|s| s.spec.id() == id && s.machine.is_active() && !s.removing)
            .ok_or_else(|| SessionError::SourceNotFound(id.to_string()))?;
        src.machine.request_remove()?;
        src.removing = true;
        Ok(src.detach_handles())
    }

    /// Stop recording one source; the others continue.
    pub fn remove_source(&mut self, id: &str) -> std::result::Result<(), SessionError> {
        let removing = self.begin_remove_source(id)?;
        removing.join();
        self.refresh();
        Ok(())
    }

    /// Re-read capture thread states into each source's state machine.
    pub fn refresh(&mut self) {
        for s in &mut self.sources {
            s.observe();
        }
    }

    /// Journal a screenshot that was taken at `offset_ms` on the session clock. Returns its
    /// file name relative to the recording folder; the caller has written, or writes, the
    /// image to that name.
    pub fn log_screenshot(&mut self, offset_ms: f64) -> Result<String> {
        let name = crate::screenshot::screenshot_file_name(self.next_screenshot, offset_ms as u64);
        let file = format!("img/{name}");
        self.journal
            .lock()
            .map_err(|_| RecorderError::LockPoisoned("journal"))?
            .append(&Entry::Screenshot {
                file: file.clone(),
                offset_ms,
            })?;
        self.next_screenshot += 1;
        Ok(file)
    }

    /// Journal a screenshot taken now. Returns its file name and offset.
    pub fn next_screenshot(&mut self) -> Result<(String, f64)> {
        let offset_ms = self.now_ms();
        Ok((self.log_screenshot(offset_ms)?, offset_ms))
    }

    /// File name the next screenshot will get for a given offset, without journaling it.
    pub fn peek_screenshot_name(&self, offset_ms: f64) -> String {
        format!(
            "img/{}",
            crate::screenshot::screenshot_file_name(self.next_screenshot, offset_ms as u64)
        )
    }

    /// Current combined 12-bar audio envelope across all active sources (`0.0..=1.0`).
    pub fn levels(&self) -> AudioLevels {
        self.sources.iter().filter(|s| s.machine.is_active()).fold(
            AudioLevels::default(),
            |acc, s| {
                let mut src_levels = s.ctx.levels();
                for ex in &s.extra {
                    src_levels = src_levels.merge(ex.ctx.levels());
                }
                acc.merge(src_levels)
            },
        )
    }

    /// Current state of every source. Reading resets the level meters.
    pub fn snapshot(&mut self) -> SessionSnapshot {
        self.refresh();
        let elapsed_ms = self.now_ms();
        let warn_after_ms = self.silence_warn_ms;
        let has_system_active = self
            .sources
            .iter()
            .any(|s| matches!(s.spec, SourceSpec::System(_)) && s.machine.is_active());

        // First pass: sample each source's level and record the latest signal timestamp.
        let mut raw_snapshots = Vec::with_capacity(self.sources.len());
        let mut combined = AudioLevels::default();
        for s in &mut self.sources {
            let mut peak = s.ctx.take_peak();
            let mut levels = s.ctx.levels();
            for ex in &s.extra {
                peak = peak.max(ex.ctx.take_peak());
                levels = levels.merge(ex.ctx.levels());
            }
            // Fall off smoothly instead of jumping to zero between packets.
            s.level = if peak >= s.level { peak } else { s.level * 0.7 };
            s.levels = levels;
            let (primary_offset, primary_status, error) = s
                .state
                .lock()
                .map(|st| (st.offset_ms, st.status, st.error.clone()))
                .unwrap_or((0.0, TrackStatus::Failed, None));
            let mut offset_ms = if primary_status != TrackStatus::Failed {
                Some(primary_offset)
            } else {
                None
            };
            for ex in &s.extra {
                if let Ok(st) = ex.state.lock() {
                    if st.status != TrackStatus::Failed {
                        offset_ms = Some(offset_ms.map_or(st.offset_ms, |o| o.min(st.offset_ms)));
                    }
                }
            }
            let offset_ms = offset_ms.unwrap_or(primary_offset);
            let phase = s.machine.phase();
            let active = s.machine.is_active();
            if active && (peak >= SIGNAL_THRESHOLD || s.levels.peak >= SIGNAL_THRESHOLD) {
                s.last_signal_ms = Some(elapsed_ms);
            }
            let src_levels = if active {
                combined = combined.merge(s.levels);
                s.levels
            } else {
                AudioLevels::default()
            };
            let has_recent_signal = active
                && s.last_signal_ms
                    .is_some_and(|t| (elapsed_ms - t) < warn_after_ms);
            let is_app = matches!(
                s.spec,
                SourceSpec::Application { .. } | SourceSpec::BrowserTab { .. }
            );
            let silent_for_ms = elapsed_ms - s.last_signal_ms.unwrap_or(offset_ms);
            let is_recording = phase == SourcePhase::Recording;
            raw_snapshots.push((
                SourceSnapshot {
                    id: s.spec.id(),
                    label: s.label.clone(),
                    track: s.track.clone(),
                    phase: phase_name(phase),
                    offset_ms,
                    level: if active { s.level } else { 0.0 },
                    levels: src_levels,
                    silent_warning: false,
                    detail: end_detail(phase, error),
                },
                is_app && is_recording && !has_system_active && silent_for_ms >= warn_after_ms,
                has_recent_signal,
            ));
        }

        // Second pass: raise `silent_warning` on a silent app source only when at least one
        // other active source has recent signal.
        let mut sources = Vec::with_capacity(raw_snapshots.len());
        for i in 0..raw_snapshots.len() {
            let other_has_signal = raw_snapshots
                .iter()
                .enumerate()
                .any(|(j, (_, _, sig))| j != i && *sig);
            let mut snap = raw_snapshots[i].0.clone();
            snap.silent_warning = raw_snapshots[i].1 && other_has_signal;
            sources.push(snap);
        }

        SessionSnapshot {
            elapsed_ms,
            sources,
            levels: combined,
        }
    }

    /// Stop every source, close the journal and return the length of the recording in
    /// milliseconds.
    pub fn stop(mut self) -> Result<f64> {
        for s in &mut self.sources {
            s.machine.request_session_stop();
        }
        for s in &mut self.sources {
            s.stop_and_join();
        }
        let duration_ms = self.now_ms();
        self.journal
            .lock()
            .map_err(|_| RecorderError::LockPoisoned("journal"))?
            .append(&Entry::SessionEnd { duration_ms })?;
        Ok(duration_ms)
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        // Dropped without `stop` (for example on an error path): ask the threads to finish.
        // No `session_end` is written, so the recording stays recoverable.
        for s in &self.sources {
            s.ctx.stop.store(true, Ordering::Relaxed);
            for ex in &s.extra {
                ex.ctx.stop.store(true, Ordering::Relaxed);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recovery::recover;
    use std::thread::sleep;

    #[test]
    fn remove_source_mid_recording_preserves_other_track_and_offsets() {
        let dir = test_tmp::TestDir::new("session-remove-offset");
        let mut session = Session::start(dir.path(), 1, Arc::new(ToneBackend)).unwrap();
        session
            .add_source(SourceSpec::Tone { hz: 440 }, "Tone A")
            .unwrap();
        sleep(Duration::from_millis(250));

        let before_add_ms = session.now_ms();
        session
            .add_source(SourceSpec::Tone { hz: 880 }, "Tone B")
            .unwrap();
        sleep(Duration::from_millis(250));

        let before_remove_ms = session.now_ms();
        session.remove_source("tone:440").unwrap();
        let snap = session.snapshot();
        let snap_a = snap.sources.iter().find(|s| s.id == "tone:440").unwrap();
        let snap_b = snap.sources.iter().find(|s| s.id == "tone:880").unwrap();
        assert_eq!(snap_a.phase, "ended");
        assert_eq!(snap_a.detail.as_deref(), Some("Removed"));
        assert_eq!(snap_b.phase, "recording");
        assert!(
            snap_b.offset_ms >= before_add_ms && snap_b.offset_ms - before_add_ms < 100.0,
            "expected tone:880 offset near {before_add_ms}, got {}",
            snap_b.offset_ms
        );

        sleep(Duration::from_millis(300));
        let duration_ms = session.stop().unwrap();

        let recovered = recover(dir.path()).unwrap();
        assert!(recovered.clean);
        assert_eq!(recovered.tracks.len(), 2);

        let track_a = recovered
            .tracks
            .iter()
            .find(|t| t.name == "tone-440")
            .unwrap();
        let track_b = recovered
            .tracks
            .iter()
            .find(|t| t.name == "tone-880")
            .unwrap();

        assert!(track_a.ended && track_b.ended);
        assert!(track_a.problems.is_empty() && track_b.problems.is_empty());
        assert!(
            track_a.offset_ms < 100.0,
            "initial track should start near 0ms, got {}",
            track_a.offset_ms
        );
        assert!(
            track_b.offset_ms >= before_add_ms && track_b.offset_ms - before_add_ms < 100.0,
            "mid-recording track offset {} vs add time {before_add_ms}",
            track_b.offset_ms
        );
        assert!(
            track_a.end_offset_ms < before_remove_ms + 150.0
                && track_a.end_offset_ms < track_b.end_offset_ms - 150.0,
            "removed track should end early: a_end={}, b_end={}, remove_at={before_remove_ms}",
            track_a.end_offset_ms,
            track_b.end_offset_ms
        );
        assert!(
            track_b.end_offset_ms > duration_ms - 150.0,
            "remaining track should record until stop: b_end={}, duration={duration_ms}",
            track_b.end_offset_ms
        );
    }

    #[test]
    fn begin_remove_source_detaches_thread_and_rejects_duplicate_remove() {
        let dir = test_tmp::TestDir::new("session-detach-remove");
        let mut session = Session::start(dir.path(), 1, Arc::new(ToneBackend)).unwrap();
        session
            .add_source(SourceSpec::Tone { hz: 440 }, "Tone A")
            .unwrap();
        sleep(Duration::from_millis(120));

        let removing = session.begin_remove_source("tone:440").unwrap();
        assert!(matches!(
            session.begin_remove_source("tone:440"),
            Err(SessionError::SourceNotFound(_))
        ));

        removing.join();
        session.refresh();
        let snap = session.snapshot();
        let snap_a = snap.sources.iter().find(|s| s.id == "tone:440").unwrap();
        assert_eq!(snap_a.phase, "ended");
        assert_eq!(snap_a.detail.as_deref(), Some("Removed"));

        session.stop().unwrap();
    }

    #[test]
    fn a_resumed_session_without_a_started_source_leaves_no_continuation_marker() {
        let dir = test_tmp::TestDir::new("session-resume-no-marker");
        let mut first = Session::start(dir.path(), 1, Arc::new(ToneBackend)).unwrap();
        first
            .add_source(SourceSpec::Tone { hz: 440 }, "Tone A")
            .unwrap();
        sleep(Duration::from_millis(100));
        let first_ms = first.stop().unwrap();

        let second = Session::resume(
            dir.path(),
            1,
            Arc::new(ToneBackend),
            first_ms,
            vec!["tone-440".to_string()],
            1,
        )
        .unwrap();
        second.stop().unwrap();
        assert!(recover(dir.path()).unwrap().continuations.is_empty());
    }

    #[test]
    fn resume_appends_tracks_screenshots_and_continuation_marker_with_offset() {
        let dir = test_tmp::TestDir::new("session-resume-continuation");
        let mut first = Session::start(dir.path(), 1, Arc::new(ToneBackend)).unwrap();
        first
            .add_source(SourceSpec::Tone { hz: 440 }, "Tone A")
            .unwrap();
        sleep(Duration::from_millis(200));
        let (shot1, shot1_ms) = first.next_screenshot().unwrap();
        sleep(Duration::from_millis(100));
        let first_duration_ms = first.stop().unwrap();
        assert!(first_duration_ms >= 200.0);

        let after_first = recover(dir.path()).unwrap();
        assert!(after_first.clean);
        assert_eq!(after_first.tracks.len(), 1);
        assert_eq!(after_first.tracks[0].name, "tone-440");
        assert!(after_first.continuations.is_empty());

        let existing_names: Vec<String> =
            after_first.tracks.iter().map(|t| t.name.clone()).collect();
        let next_shot = (after_first.screenshots.len() as u32) + 1;
        let mut second = Session::resume(
            dir.path(),
            1,
            Arc::new(ToneBackend),
            first_duration_ms,
            existing_names,
            next_shot,
        )
        .unwrap();
        second
            .add_source(SourceSpec::Tone { hz: 440 }, "Tone A")
            .unwrap();
        second
            .add_source(SourceSpec::Tone { hz: 880 }, "Tone B")
            .unwrap();
        sleep(Duration::from_millis(200));
        let (shot2, shot2_ms) = second.next_screenshot().unwrap();
        sleep(Duration::from_millis(100));
        let total_duration_ms = second.stop().unwrap();

        assert!(total_duration_ms > first_duration_ms + 150.0);
        assert_ne!(shot1, shot2);
        assert!(shot2_ms >= first_duration_ms);
        assert!(shot1_ms < first_duration_ms);

        let recovered = recover(dir.path()).unwrap();
        assert!(recovered.clean);
        assert_eq!(recovered.continuations.len(), 1);
        assert!((recovered.continuations[0] - first_duration_ms).abs() < 1.0);
        assert_eq!(recovered.tracks.len(), 3);
        let t1 = recovered
            .tracks
            .iter()
            .find(|t| t.name == "tone-440")
            .unwrap();
        let t2 = recovered
            .tracks
            .iter()
            .find(|t| t.name == "tone-440-2")
            .unwrap();
        let t3 = recovered
            .tracks
            .iter()
            .find(|t| t.name == "tone-880")
            .unwrap();
        assert!(t1.offset_ms < 100.0);
        assert!(t2.offset_ms >= first_duration_ms);
        assert!(t3.offset_ms >= first_duration_ms);
        assert!(t1.total_samples > 0);
        assert!(t2.total_samples > 0);
        assert!(t3.total_samples > 0);
        assert_eq!(recovered.screenshots.len(), 2);
        assert_eq!(recovered.screenshots[0].0, shot1);
        assert_eq!(recovered.screenshots[1].0, shot2);
        assert!(recovered.screenshots[1].1 >= first_duration_ms);
    }
}
