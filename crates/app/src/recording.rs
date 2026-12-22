//! Recording control: starts and stops sessions, keeps the database in step with the
//! journal and answers what the widget shows.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};

use recorder::recovery::{recover, RecoveredMeeting};
use recorder::session::{CaptureBackend, Session, SessionError, SessionSnapshot, SourceSpec};
use recorder::source_list::AppKind;
use store::{Meeting, MeetingState, ReportSettings, Screenshot, Segment, Store, Track};

use crate::ipc::{IpcError, IpcResult};
use crate::recording_dto::{
    ActiveSource, RecordingLevelsDto, RecordingState, RecordingStatus, SourceInfo, SourceKind,
    SourceStatus, StartRecordingRequest,
};

/// Seconds in one audio segment of a real recording.
const SEGMENT_SECONDS: u32 = recorder::session::DEFAULT_SEGMENT_SECONDS;

/// Days since 1970-01-01 to (year, month, day), proleptic Gregorian calendar.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// `YYYYMMDD-HHMMSS` (UTC), used as the meeting id and folder name.
pub fn meeting_id(unix_ms: u64) -> String {
    let secs = (unix_ms / 1000) as i64;
    let (y, m, d) = civil_from_days(secs.div_euclid(86_400));
    let t = secs.rem_euclid(86_400);
    format!(
        "{y:04}{m:02}{d:02}-{:02}{:02}{:02}",
        t / 3600,
        t % 3600 / 60,
        t % 60
    )
}

/// Default title: `Meeting YYYY-MM-DD HH:MM` (UTC).
pub fn default_title(unix_ms: u64) -> String {
    let id = meeting_id(unix_ms);
    format!(
        "Meeting {}-{}-{} {}:{}",
        &id[0..4],
        &id[4..6],
        &id[6..8],
        &id[9..11],
        &id[11..13]
    )
}

/// Write what the journal says about a meeting into the database.
pub fn persist(
    store: &Store,
    meeting_id: &str,
    m: &RecoveredMeeting,
    state: MeetingState,
) -> store::Result<()> {
    let existing_tracks_with_audio: std::collections::HashSet<String> = store
        .get_meeting(meeting_id)?
        .map(|d| {
            d.tracks
                .into_iter()
                .filter(|t| t.total_samples.unwrap_or(0) > 0)
                .map(|t| t.name)
                .collect()
        })
        .unwrap_or_default();
    for t in &m.tracks {
        // Keep metadata of earlier tracks whose raw audio was already cleaned up after processing.
        if t.total_samples == 0 && existing_tracks_with_audio.contains(&t.name) {
            continue;
        }
        store.upsert_track(
            meeting_id,
            &Track {
                name: t.name.clone(),
                source: t.source.clone(),
                pid: t.pid,
                offset_ms: t.offset_ms,
                ended: t.ended,
                end_offset_ms: Some(t.end_offset_ms),
                total_samples: Some(t.total_samples),
            },
        )?;
        for s in &t.segments {
            store.add_segment(
                meeting_id,
                &Segment {
                    track: t.name.clone(),
                    segment: s.segment,
                    file: s.file.clone(),
                    offset_ms: s.offset_ms,
                    samples: s.samples,
                },
            )?;
        }
    }
    for (file, offset_ms) in &m.screenshots {
        store.add_screenshot(
            meeting_id,
            &Screenshot {
                file: file.clone(),
                offset_ms: *offset_ms,
            },
        )?;
    }
    for &offset_ms in &m.continuations {
        // The journal keeps only the offset; the meeting start plus the offset is the best
        // estimate of the wall-clock start. An existing row (written when the continuation
        // began) wins because the insert ignores duplicates.
        store.add_continuation(
            meeting_id,
            offset_ms,
            (m.started_unix_ms as f64 + offset_ms).round() as i64,
        )?;
    }
    store.set_meeting_state(meeting_id, state, Some(m.duration_ms.round() as i64))
}

/// Sequence number of a screenshot file such as `img/0007-00-01-02.png`.
fn screenshot_seq(file: &str) -> Option<u32> {
    let name = file.rsplit('/').next().unwrap_or(file);
    let digits: String = name.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok()
}

fn session_error(e: SessionError) -> IpcError {
    match e {
        SessionError::SourceAlreadyAdded(id) => {
            IpcError::new("source_already_added", format!("{id} is already recorded"))
        }
        SessionError::SourceNotFound(id) => IpcError::new(
            "source_not_found",
            format!("{id} is not part of this recording"),
        ),
        SessionError::Transition(e) => IpcError::new("source_not_found", e.to_string()),
        SessionError::Recorder(e) => IpcError::new("io", e.to_string()),
    }
}

/// Queue state of a meeting at the moment a continuation recording started, used to choose
/// how post-stop processing behaves once the continuation finishes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContinuationAction {
    /// Meeting had no active or completed processing job.
    None,
    /// Meeting was queued (not started yet) and was removed from the queue during continuation.
    RemovedQueued,
    /// Meeting was actively processing and the user confirmed aborting it; reprocess on stop.
    AbortedProcessing,
    /// Meeting was already processed; keep results visible and mark `needs_reprocess` on stop.
    AlreadyProcessed,
}

struct Active {
    session: Session,
    meeting_id: String,
    cycle_id: Option<String>,
    project_name: Option<String>,
    screenshots: u32,
    continuing: Option<ContinuationAction>,
    last: RecordingState,
}

/// Owns the one recording the application can have at a time.
pub struct Recorder {
    store: Arc<Mutex<Store>>,
    backend: Arc<dyn CaptureBackend>,
    demo: bool,
    active: Mutex<Option<Active>>,
    /// Number of `remove_source` calls currently joining detached capture threads outside `active`.
    removing_inflight: (Mutex<usize>, Condvar),
}

struct RemovalInflightGuard<'a>(&'a (Mutex<usize>, Condvar));

impl Drop for RemovalInflightGuard<'_> {
    fn drop(&mut self) {
        let (lock, cvar) = self.0;
        let mut count = lock.lock().unwrap_or_else(|e| e.into_inner());
        *count = count.saturating_sub(1);
        if *count == 0 {
            cvar.notify_all();
        }
    }
}

fn to_dto(
    meeting_id: &str,
    cycle_id: Option<&str>,
    project_name: Option<&str>,
    screenshots: u32,
    continuing: bool,
    snap: SessionSnapshot,
) -> RecordingState {
    RecordingState {
        status: RecordingStatus::Recording,
        meeting_id: Some(meeting_id.to_string()),
        elapsed_ms: snap.elapsed_ms,
        screenshot_count: screenshots,
        continuing,
        cycle_id: cycle_id.map(ToOwned::to_owned),
        project_name: project_name.map(ToOwned::to_owned),
        sources: snap
            .sources
            .into_iter()
            .map(|s| ActiveSource {
                kind: if s.id.starts_with("mic:") {
                    SourceKind::Microphone
                } else if s.id.starts_with("system:") {
                    SourceKind::System
                } else if s.id.starts_with("tab:") {
                    SourceKind::BrowserTab
                } else {
                    SourceKind::Application
                },
                status: match s.phase {
                    "starting" => SourceStatus::Starting,
                    "recording" => SourceStatus::Recording,
                    "ended" => SourceStatus::Ended,
                    _ => SourceStatus::Error,
                },
                id: s.id,
                label: s.label,
                offset_ms: s.offset_ms,
                level: s.level,
                silent_warning: s.silent_warning,
                detail: s.detail,
            })
            .collect(),
    }
}

impl Recorder {
    pub fn new(store: Arc<Mutex<Store>>, backend: Arc<dyn CaptureBackend>, demo: bool) -> Self {
        Self {
            store,
            backend,
            demo,
            active: Mutex::new(None),
            removing_inflight: (Mutex::new(0), Condvar::new()),
        }
    }

    fn begin_removal_inflight(&self) -> RemovalInflightGuard<'_> {
        let (lock, _) = &self.removing_inflight;
        let mut count = lock.lock().unwrap_or_else(|e| e.into_inner());
        *count += 1;
        RemovalInflightGuard(&self.removing_inflight)
    }

    fn wait_for_removals_inflight(&self) {
        let (lock, cvar) = &self.removing_inflight;
        let mut count = lock.lock().unwrap_or_else(|e| e.into_inner());
        while *count > 0 {
            count = cvar.wait(count).unwrap_or_else(|e| e.into_inner());
        }
    }

    fn lock_active(&self) -> IpcResult<std::sync::MutexGuard<'_, Option<Active>>> {
        self.active
            .lock()
            .map_err(|_| IpcError::new("internal", "recorder lock poisoned"))
    }

    fn with_store<T>(&self, f: impl FnOnce(&Store) -> store::Result<T>) -> IpcResult<T> {
        let g = self
            .store
            .lock()
            .map_err(|_| IpcError::new("internal", "store lock poisoned"))?;
        Ok(f(&g)?)
    }

    /// Sources that can be recorded now: the microphone, the applications with an audio
    /// session and Chrome as a whole. The tabs of the extension are added by the caller.
    pub fn list_sources(&self) -> IpcResult<Vec<SourceInfo>> {
        if self.demo {
            let tone = |hz: u32, label: &str, kind, active, meeting_app| {
                let mut info = SourceInfo::new(format!("tone:{hz}"), kind, label.into(), active);
                info.meeting_app = meeting_app;
                info
            };
            return Ok(vec![
                tone(
                    220,
                    "Microphone (demo tone)",
                    SourceKind::Microphone,
                    true,
                    false,
                ),
                tone(
                    440,
                    "Discord (demo tone)",
                    SourceKind::Application,
                    true,
                    true,
                ),
                tone(
                    660,
                    "Teams (demo tone)",
                    SourceKind::Application,
                    false,
                    true,
                ),
                tone(880, "Chrome (demo tone)", SourceKind::Browser, true, true),
                tone(
                    330,
                    "System audio (everything you hear)",
                    SourceKind::System,
                    true,
                    false,
                ),
            ]);
        }
        let mut out = vec![SourceInfo::new(
            "mic:default".into(),
            SourceKind::Microphone,
            "Microphone (default)".into(),
            true,
        )];
        let apps =
            recorder::source_list::list_apps().map_err(|e| IpcError::new("io", e.to_string()))?;
        for app in apps {
            let id = if app.extra_pids.is_empty() {
                format!("app:{}", app.pid)
            } else {
                let mut s = format!("app:{}", app.pid);
                for ep in &app.extra_pids {
                    s.push(',');
                    s.push_str(&ep.to_string());
                }
                s
            };
            let mut info = SourceInfo::new(
                id,
                match app.kind {
                    AppKind::Chrome => SourceKind::Browser,
                    AppKind::Application => SourceKind::Application,
                },
                app.label,
                app.active,
            );
            info.meeting_app = app.meeting_app;
            out.push(info);
        }
        out.push(SourceInfo::new(
            "system:default".into(),
            SourceKind::System,
            "System audio (everything you hear)".into(),
            true,
        ));
        Ok(out)
    }

    /// Starts a recording. `report` is the validated cycle and report mode; it is written to
    /// the meeting right after the meeting is created.
    #[cfg(test)]
    pub fn start(
        &self,
        root: &Path,
        req: StartRecordingRequest,
        report: ReportSettings,
    ) -> IpcResult<()> {
        self.start_with_project_name(root, req, report, None)
    }

    /// Starts a recording with a pre-resolved display project name.
    pub fn start_with_project_name(
        &self,
        root: &Path,
        req: StartRecordingRequest,
        report: ReportSettings,
        project_name: Option<String>,
    ) -> IpcResult<()> {
        let mut guard = self.lock_active()?;
        if guard.is_some() {
            return Err(IpcError::new(
                "already_recording",
                "A recording is already running",
            ));
        }
        let mut specs = Vec::new();
        for id in &req.source_ids {
            let spec = SourceSpec::parse(id)
                .map_err(|e| IpcError::new("source_not_found", e.to_string()))?;
            specs.push(spec);
        }
        if specs.is_empty() {
            return Err(IpcError::new(
                "source_not_found",
                "Choose at least one source",
            ));
        }
        // A tab chosen in the picker is waiting in the extension: it joins through the bridge
        // once the recording runs, so it is not added here.
        specs.retain(|s| !matches!(s, SourceSpec::BrowserTab { .. }));
        let labels = self.list_sources().unwrap_or_default();
        let label_of = |id: &str| {
            labels
                .iter()
                .find(|s| s.id == id)
                .map_or_else(|| id.to_string(), |s| s.label.clone())
        };

        let started = recorder::sysutil::unix_ms();
        let id = meeting_id(started);
        let dir: PathBuf = root.join(&id);
        let mut session = Session::start(&dir, SEGMENT_SECONDS, self.backend.clone())
            .map_err(|e| IpcError::new("io", e.to_string()))?;
        let user_title = req.title.filter(|t| !t.trim().is_empty());
        let title_edited = user_title.is_some();
        let title = user_title.unwrap_or_else(|| default_title(started));
        let skip_tasks = req.skip_tasks;
        self.with_store(|s| {
            s.create_meeting(&Meeting {
                id: id.clone(),
                title,
                started_unix_ms: started as i64,
                duration_ms: None,
                state: MeetingState::Recording,
                dir: id.clone(),
            })?;
            if title_edited {
                s.set_meeting_title_edited(&id, true)?;
            }
            if skip_tasks {
                s.set_meeting_skip_tasks(&id, true)?;
            }
            s.set_report_settings(&id, &report).map(|_| ())
        })?;
        for spec in specs {
            let label = label_of(&spec.id());
            session.add_source(spec, &label).map_err(session_error)?;
        }
        let cycle_id = report
            .cycle_id
            .as_deref()
            .map(str::trim)
            .filter(|c| !c.is_empty())
            .map(ToOwned::to_owned);
        tracing::info!(meeting = %id, sources = req.source_ids.len(), "recording started");
        *guard = Some(Active {
            session,
            meeting_id: id,
            cycle_id,
            project_name,
            screenshots: 0,
            continuing: None,
            last: RecordingState::idle(),
        });
        Ok(())
    }

    /// Validate that `meeting_id` is eligible to be continued: not already recording, exists,
    /// has a recording (at least one track), belongs to a project, and is the newest meeting in
    /// that project.
    pub fn validate_continuation(&self, meeting_id: &str) -> IpcResult<()> {
        if self.is_recording() {
            return Err(IpcError::new(
                "already_recording",
                "A recording is already running",
            ));
        }
        self.validate_continuation_meeting(meeting_id)
    }

    /// The meeting-level part of [`Recorder::validate_continuation`]; safe to call while the
    /// caller holds the `active` lock.
    fn validate_continuation_meeting(&self, meeting_id: &str) -> IpcResult<()> {
        let (details, cycle_id, latest_id, is_published) = self.with_store(|s| {
            let details = s.get_meeting(meeting_id)?;
            let publication = s.get_publication(meeting_id)?;
            let cycle_id = s
                .get_report_settings(meeting_id)?
                .and_then(|r| r.cycle_id)
                .filter(|c| !c.trim().is_empty())
                .or_else(|| {
                    publication
                        .as_ref()
                        .map(|p| p.cycle_id.clone())
                        .filter(|c| !c.trim().is_empty())
                });
            let latest_id = match cycle_id.as_deref() {
                Some(cid) => s.latest_meeting_in_cycle(cid)?,
                None => None,
            };
            let is_published = publication
                .as_ref()
                .and_then(|p| p.report_url.as_ref())
                .is_some()
                || publishers::flow::is_locked(s, meeting_id)?;
            Ok((details, cycle_id, latest_id, is_published))
        })?;
        let details = details.ok_or_else(|| IpcError::new("not_found", "Meeting not found"))?;
        if details.meeting.state == MeetingState::Recording {
            return Err(IpcError::new(
                "already_recording",
                "This meeting is currently being recorded",
            ));
        }
        if details.meeting.state == MeetingState::Recoverable {
            return Err(IpcError::new(
                "needs_recovery",
                "Recover this interrupted recording before continuing it",
            ));
        }
        if is_published {
            return Err(IpcError::new(
                "already_published",
                "Cannot continue recording after the meeting has been published",
            ));
        }
        if details.tracks.is_empty() {
            return Err(IpcError::new(
                "no_recording",
                "This meeting has no recording to continue",
            ));
        }
        let Some(_cid) = cycle_id else {
            return Err(IpcError::new(
                "no_project",
                "Only meetings belonging to a project can be continued",
            ));
        };
        if latest_id.as_deref() != Some(meeting_id) {
            return Err(IpcError::new(
                "not_latest",
                "Only the newest meeting in a project can be continued",
            ));
        }
        Ok(())
    }

    /// Continue recording into an existing meeting (the newest meeting of its project).
    #[cfg(test)]
    pub fn continue_meeting(
        &self,
        root: &Path,
        meeting_id: &str,
        source_ids: Vec<String>,
        action: ContinuationAction,
    ) -> IpcResult<()> {
        self.continue_meeting_with_project_name(root, meeting_id, source_ids, action, None)
    }

    /// Continue recording into an existing meeting with a pre-resolved display project name.
    pub fn continue_meeting_with_project_name(
        &self,
        root: &Path,
        meeting_id: &str,
        source_ids: Vec<String>,
        action: ContinuationAction,
        project_name: Option<String>,
    ) -> IpcResult<()> {
        let mut guard = self.lock_active()?;
        if guard.is_some() {
            return Err(IpcError::new(
                "already_recording",
                "A recording is already running",
            ));
        }
        // Validate under the lock so nothing can start a recording between check and start.
        self.validate_continuation_meeting(meeting_id)?;
        let mut specs = Vec::new();
        for id in &source_ids {
            let spec = SourceSpec::parse(id)
                .map_err(|e| IpcError::new("source_not_found", e.to_string()))?;
            specs.push(spec);
        }
        specs.retain(|s| !matches!(s, SourceSpec::BrowserTab { .. }));
        if specs.is_empty() {
            return Err(IpcError::new(
                "source_not_found",
                "Choose at least one source",
            ));
        }
        let labels = self.list_sources().unwrap_or_default();
        let label_of = |id: &str| {
            labels
                .iter()
                .find(|s| s.id == id)
                .map_or_else(|| id.to_string(), |s| s.label.clone())
        };

        let details = self
            .with_store(|s| s.get_meeting(meeting_id))?
            .ok_or_else(|| IpcError::new("not_found", "Meeting not found"))?;
        let base_offset_ms = details
            .meeting
            .duration_ms
            .filter(|&d| d > 0)
            .map(|d| d as f64)
            .unwrap_or_else(|| {
                details
                    .tracks
                    .iter()
                    .filter_map(|t| t.end_offset_ms)
                    .fold(0.0_f64, f64::max)
            });
        let mut existing_names: Vec<String> =
            details.tracks.iter().map(|t| t.name.clone()).collect();
        // A track of an earlier, failed start exists only in the journal: reserve its name too,
        // or the retry would write over its segments.
        if let Ok(journaled) = recover(&root.join(&details.meeting.dir)) {
            for t in journaled.tracks {
                if !existing_names.contains(&t.name) {
                    existing_names.push(t.name);
                }
            }
        }
        let last_shot_seq = details
            .screenshots
            .iter()
            .filter_map(|s| screenshot_seq(&s.file))
            .max()
            .unwrap_or(0);
        let existing_shots = details.screenshots.len() as u32;
        let dir = root.join(&details.meeting.dir);
        let mut session = Session::resume(
            &dir,
            SEGMENT_SECONDS,
            self.backend.clone(),
            base_offset_ms,
            existing_names,
            last_shot_seq.max(existing_shots) + 1,
        )
        .map_err(|e| IpcError::new("io", e.to_string()))?;
        // Start the sources first: a failure here must leave the meeting untouched.
        for spec in specs {
            let label = label_of(&spec.id());
            if let Err(e) = session.add_source(spec, &label) {
                let _ = session.stop();
                return Err(session_error(e));
            }
        }
        let started = recorder::sysutil::unix_ms();
        if let Err(e) = self.with_store(|s| {
            s.add_continuation(meeting_id, base_offset_ms, started as i64)?;
            s.set_meeting_state(
                meeting_id,
                MeetingState::Recording,
                details.meeting.duration_ms,
            )
        }) {
            let _ = session.stop();
            return Err(e);
        }
        tracing::info!(
            meeting = %meeting_id,
            base_offset_ms,
            sources = source_ids.len(),
            "continuation recording started"
        );
        let cycle_id = self
            .with_store(|s| {
                let from_report = match s.get_report_settings(meeting_id) {
                    Ok(r) => r.and_then(|r| r.cycle_id),
                    Err(e) => {
                        tracing::warn!(
                            meeting = %meeting_id,
                            error = %e,
                            "could not read report settings for continuation"
                        );
                        None
                    }
                }
                .map(|c| c.trim().to_string())
                .filter(|c| !c.is_empty());
                Ok(from_report.or_else(|| {
                    s.get_publication(meeting_id)
                        .ok()
                        .flatten()
                        .map(|p| p.cycle_id.trim().to_string())
                        .filter(|c| !c.is_empty())
                }))
            })
            .ok()
            .flatten();
        *guard = Some(Active {
            session,
            meeting_id: meeting_id.to_string(),
            cycle_id,
            project_name,
            screenshots: existing_shots,
            continuing: Some(action),
            last: RecordingState::idle(),
        });
        Ok(())
    }

    #[allow(dead_code)]
    pub fn stop(&self) -> IpcResult<String> {
        self.stop_with_continuation().map(|(id, _)| id)
    }

    pub fn stop_with_continuation(&self) -> IpcResult<(String, Option<ContinuationAction>)> {
        let active = self
            .lock_active()?
            .take()
            .ok_or_else(|| IpcError::new("not_recording", "Not recording"))?;
        self.wait_for_removals_inflight();
        let dir = active.session.dir().to_path_buf();
        active
            .session
            .stop()
            .map_err(|e| IpcError::new("io", e.to_string()))?;
        let recovered = recover(&dir).map_err(|e| IpcError::new("io", e.to_string()))?;
        self.with_store(|s| persist(s, &active.meeting_id, &recovered, MeetingState::Stopped))?;
        tracing::info!(
            meeting = %active.meeting_id,
            continuing = active.continuing.is_some(),
            "recording stopped"
        );
        Ok((active.meeting_id, active.continuing))
    }

    pub fn add_source(&self, id: &str) -> IpcResult<()> {
        let spec =
            SourceSpec::parse(id).map_err(|e| IpcError::new("source_not_found", e.to_string()))?;
        let label = self
            .list_sources()?
            .into_iter()
            .find(|s| s.id == id)
            .map_or_else(|| id.to_string(), |s| s.label);
        let mut guard = self.lock_active()?;
        let a = guard
            .as_mut()
            .ok_or_else(|| IpcError::new("not_recording", "Not recording"))?;
        a.session
            .add_source(spec, &label)
            .map(|_| ())
            .map_err(session_error)
    }

    /// Record a browser tab the extension streams. Returns the track name.
    pub fn add_tab(&self, stream_id: &str, label: &str) -> IpcResult<String> {
        let spec = SourceSpec::parse(&format!("tab:{stream_id}"))
            .map_err(|e| IpcError::new("source_not_found", e.to_string()))?;
        let mut guard = self.lock_active()?;
        let a = guard
            .as_mut()
            .ok_or_else(|| IpcError::new("not_recording", "Not recording"))?;
        a.session.add_source(spec, label).map_err(session_error)
    }

    /// Id of the meeting being recorded.
    pub fn meeting_id(&self) -> Option<String> {
        let g = self.active.lock().ok()?;
        g.as_ref().map(|a| a.meeting_id.clone())
    }

    pub fn remove_source(&self, id: &str) -> IpcResult<()> {
        let (removing, _inflight) = {
            let mut guard = self.lock_active()?;
            let a = guard
                .as_mut()
                .ok_or_else(|| IpcError::new("not_recording", "Not recording"))?;
            let removing = a.session.begin_remove_source(id).map_err(session_error)?;
            let inflight = self.begin_removal_inflight();
            (removing, inflight)
        };
        removing.join();
        let mut guard = self.lock_active()?;
        if let Some(a) = guard.as_mut() {
            a.session.refresh();
        }
        Ok(())
    }

    /// Current time on the session clock, if a recording is running.
    pub fn now_ms(&self) -> Option<f64> {
        let g = self.active.lock().ok()?;
        g.as_ref().map(|a| a.session.now_ms())
    }

    /// Save a cropped screenshot taken at `offset_ms`: the image is written first, then
    /// the journal entry, so the journal never points at a missing file.
    pub fn save_screenshot(
        &self,
        frame: &recorder::screenshot::Frame,
        offset_ms: f64,
    ) -> IpcResult<String> {
        let mut guard = self.lock_active()?;
        let a = guard
            .as_mut()
            .ok_or_else(|| IpcError::new("not_recording", "Not recording"))?;
        let file = a.session.peek_screenshot_name(offset_ms);
        std::fs::create_dir_all(a.session.dir().join("img"))?;
        recorder::screenshot::write_png(frame, &a.session.dir().join(&file))
            .map_err(|e| IpcError::new("io", e.to_string()))?;
        let logged = a
            .session
            .log_screenshot(offset_ms)
            .map_err(|e| IpcError::new("io", e.to_string()))?;
        a.screenshots += 1;
        Ok(logged)
    }

    /// Current 12-bar live audio levels while a recording session is active.
    pub fn levels(&self) -> Option<RecordingLevelsDto> {
        let guard = self.active.lock().ok()?;
        let a = guard.as_ref()?;
        Some(a.session.levels().into())
    }

    /// Set the display project name for the currently active recording, only if `meeting_id`
    /// still matches the active session.
    #[cfg(test)]
    pub fn set_project_name(&self, meeting_id: &str, project_name: Option<String>) {
        if let Ok(mut guard) = self.active.lock() {
            if let Some(a) = guard.as_mut() {
                if a.meeting_id == meeting_id {
                    a.project_name = project_name.clone();
                    a.last.project_name = project_name;
                }
            }
        }
    }

    /// State for the widget. Reads and resets the level meters, so call it from one place.
    pub fn tick(&self) -> Option<RecordingState> {
        let mut guard = self.active.lock().ok()?;
        let a = guard.as_mut()?;
        let state = to_dto(
            &a.meeting_id,
            a.cycle_id.as_deref(),
            a.project_name.as_deref(),
            a.screenshots,
            a.continuing.is_some(),
            a.session.snapshot(),
        );
        a.last = state.clone();
        Some(state)
    }

    /// The last state computed by [`Recorder::tick`], or idle.
    pub fn current(&self) -> RecordingState {
        self.active
            .lock()
            .ok()
            .and_then(|g| g.as_ref().map(|a| a.last.clone()))
            .filter(|s| s.status == RecordingStatus::Recording)
            .unwrap_or_else(RecordingState::idle)
    }

    pub fn is_recording(&self) -> bool {
        self.active.lock().map(|g| g.is_some()).unwrap_or(false)
    }

    /// Rebuild a meeting that was interrupted from its journal.
    pub fn recover_meeting(&self, root: &Path, id: &str) -> IpcResult<()> {
        let dir = root.join(id);
        let recovered = recover(&dir).map_err(|e| IpcError::new("io", e.to_string()))?;
        self.with_store(|s| persist(s, id, &recovered, MeetingState::Recovered))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn meeting_id_formats_utc() {
        // 2026-11-13 14:25:01 UTC
        let ms = 1_794_579_901_000;
        assert_eq!(meeting_id(ms), "20261113-142501");
        assert_eq!(default_title(ms), "Meeting 2026-11-13 14:25");
    }

    #[test]
    fn meeting_id_handles_epoch_and_leap_day() {
        assert_eq!(meeting_id(0), "19700101-000000");
        // 2024-02-29 23:59:59 UTC
        assert_eq!(meeting_id(1_709_251_199_000), "20240229-235959");
    }

    #[test]
    fn a_started_recording_carries_its_cycle_and_report_settings() {
        use recorder::session::ToneBackend;
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let recorder = Recorder::new(store.clone(), Arc::new(ToneBackend), true);
        let root = test_tmp::TestDir::new("recording");
        let report = ReportSettings {
            cycle_id: Some("NOMAD".into()),
            report_mode: Some("by-type".into()),
            report_template: None,
            meeting_type: Some("budget".into()),
            output_language: Some("pl".into()),
            detail_level: Some("detailed".into()),
        };
        let req = StartRecordingRequest {
            title: None,
            source_ids: vec!["tone:220".into()],
            report: None,
            use_last_report: false,
            skip_tasks: false,
        };
        recorder.start(root.path(), req, report.clone()).unwrap();
        let id = recorder.stop().unwrap();
        let guard = store.lock().unwrap();
        assert_eq!(guard.get_report_settings(&id).unwrap(), Some(report));
    }

    #[test]
    fn detail_level_override_persists_across_restart_mid_recording() {
        use recorder::session::ToneBackend;
        let root = test_tmp::TestDir::new("recording-detail-restart");
        let db_path = root.path().join("bbb.sqlite");
        let meeting_id = {
            let store = Arc::new(Mutex::new(Store::open(&db_path).unwrap()));
            let recorder = Recorder::new(store.clone(), Arc::new(ToneBackend), true);
            let report = ReportSettings {
                cycle_id: Some("NOMAD".into()),
                report_mode: Some("auto".into()),
                detail_level: Some("short".into()),
                ..ReportSettings::default()
            };
            let req = StartRecordingRequest {
                title: Some("Mid-restart meeting".into()),
                source_ids: vec!["tone:220".into()],
                report: None,
                use_last_report: false,
                skip_tasks: false,
            };
            recorder.start(root.path(), req, report).unwrap();
            let id = recorder
                .tick()
                .and_then(|s| s.meeting_id)
                .expect("recording active");
            // The override is written when the recording starts, so it is already on disk
            // here. Stop cleanly (joins the capture threads) so no WAV handle outlives the
            // temp dir, then drop the store as a restart would.
            recorder.stop().unwrap();
            id
        };

        let reopened = Store::open(&db_path).unwrap();
        let stored = reopened
            .get_report_settings(&meeting_id)
            .unwrap()
            .expect("meeting row survived restart");
        assert_eq!(stored.detail_level.as_deref(), Some("short"));
        assert_eq!(stored.cycle_id.as_deref(), Some("NOMAD"));
        // Last report remembered for subsequent sessions must not carry the one-off override.
        let last = crate::cycles::last_report_of(&stored).expect("last report");
        let next = crate::cycles::resolve_choice(None, true, Some(&last)).unwrap();
        assert_eq!(next.detail_level, None);
    }

    #[test]
    fn a_tab_added_while_recording_is_stored_as_its_own_track() {
        use recorder::push::ToneTabSource;
        use recorder::session::{RoutingBackend, ToneBackend};
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let backend = Arc::new(RoutingBackend::new(
            Arc::new(ToneBackend),
            Arc::new(ToneTabSource {
                hz: 660,
                end_after: None,
            }),
        ));
        let recorder = Recorder::new(store.clone(), backend, true);
        let root = test_tmp::TestDir::new("app-tab");
        // Not recording: a tab is refused.
        assert_eq!(
            recorder.add_tab("t1", "Tab: example.org").unwrap_err().code,
            "not_recording"
        );
        let req = StartRecordingRequest {
            title: None,
            source_ids: vec!["tone:220".into()],
            report: None,
            use_last_report: false,
            skip_tasks: false,
        };
        recorder
            .start(root.path(), req, ReportSettings::default())
            .unwrap();
        assert!(recorder.meeting_id().is_some());
        assert_eq!(recorder.add_tab("t1", "Tab: example.org").unwrap(), "tab");
        assert_eq!(
            recorder.add_tab("t1", "Tab: example.org").unwrap_err().code,
            "source_already_added"
        );
        std::thread::sleep(std::time::Duration::from_millis(600));
        let state = recorder.tick().unwrap();
        let tab = state.sources.iter().find(|s| s.id == "tab:t1").unwrap();
        assert_eq!(tab.label, "Tab: example.org");
        let id = recorder.stop().unwrap();
        assert!(recorder.meeting_id().is_none());
        let guard = store.lock().unwrap();
        let details = guard.get_meeting(&id).unwrap().unwrap();
        let track = details.tracks.iter().find(|t| t.name == "tab").unwrap();
        assert_eq!(track.source, "browser-tab");
        assert!(track.ended);
        assert!(track.total_samples.unwrap_or(0) > 16_000 * 4 / 10);
    }

    #[test]
    fn levels_returns_12_bars_while_recording_and_none_when_idle() {
        use recorder::session::ToneBackend;
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let recorder = Recorder::new(store, Arc::new(ToneBackend), true);
        assert_eq!(recorder.levels(), None);
        let root = test_tmp::TestDir::new("recording-levels");
        let req = StartRecordingRequest {
            title: None,
            source_ids: vec!["tone:440".into()],
            report: None,
            use_last_report: false,
            skip_tasks: false,
        };
        recorder
            .start(root.path(), req, ReportSettings::default())
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(120));
        let levels = recorder.levels().expect("levels while active");
        assert_eq!(levels.bars.len(), 12);
        assert!(levels.peak >= 0.0 && levels.peak <= 1.0);
        assert!(levels.rms >= 0.0 && levels.rms <= 1.0);
        recorder.stop().unwrap();
        assert_eq!(recorder.levels(), None);
    }

    #[test]
    fn custom_recording_title_marks_title_edited_and_blocks_auto_rename() {
        use recorder::session::ToneBackend;
        let root = test_tmp::TestDir::new("recording-custom-title");

        let custom_store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let custom_recorder = Recorder::new(custom_store.clone(), Arc::new(ToneBackend), true);
        let custom_req = StartRecordingRequest {
            title: Some("Speaker 1 Custom Standup".into()),
            source_ids: vec!["tone:220".into()],
            report: None,
            use_last_report: false,
            skip_tasks: false,
        };
        custom_recorder
            .start(
                &root.path().join("custom"),
                custom_req,
                ReportSettings::default(),
            )
            .unwrap();
        let custom_id = custom_recorder.stop().unwrap();

        let default_store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let default_recorder = Recorder::new(default_store.clone(), Arc::new(ToneBackend), true);
        let default_req = StartRecordingRequest {
            title: Some("   ".into()),
            source_ids: vec!["tone:220".into()],
            report: None,
            use_last_report: false,
            skip_tasks: false,
        };
        default_recorder
            .start(
                &root.path().join("default"),
                default_req,
                ReportSettings::default(),
            )
            .unwrap();
        let default_id = default_recorder.stop().unwrap();

        let custom_guard = custom_store.lock().unwrap();
        assert_eq!(
            custom_guard.meeting_title_flags(&custom_id).unwrap(),
            (true, false)
        );
        custom_guard
            .rename_meeting_auto(&custom_id, "Ola Custom Standup")
            .unwrap();
        assert_eq!(
            custom_guard
                .get_meeting(&custom_id)
                .unwrap()
                .unwrap()
                .meeting
                .title,
            "Speaker 1 Custom Standup"
        );

        let default_guard = default_store.lock().unwrap();
        assert_eq!(
            default_guard.meeting_title_flags(&default_id).unwrap(),
            (false, false)
        );
        default_guard
            .rename_meeting_auto(&default_id, "Ola Standup")
            .unwrap();
        assert_eq!(
            default_guard
                .get_meeting(&default_id)
                .unwrap()
                .unwrap()
                .meeting
                .title,
            "Ola Standup"
        );
    }

    #[test]
    fn add_and_remove_tone_source_mid_recording_tracks_offset_and_ends_only_removed_track() {
        use recorder::session::ToneBackend;
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let recorder = Recorder::new(store.clone(), Arc::new(ToneBackend), true);
        let root = test_tmp::TestDir::new("recording-live-sources");

        assert_eq!(
            recorder.add_source("tone:440").unwrap_err().code,
            "not_recording"
        );
        assert_eq!(
            recorder.remove_source("tone:220").unwrap_err().code,
            "not_recording"
        );

        let req = StartRecordingRequest {
            title: None,
            source_ids: vec!["tone:220".into()],
            report: None,
            use_last_report: false,
            skip_tasks: false,
        };
        recorder
            .start(root.path(), req, ReportSettings::default())
            .unwrap();

        std::thread::sleep(std::time::Duration::from_millis(250));
        let before_add_ms = recorder.now_ms().unwrap();
        recorder.add_source("tone:440").unwrap();
        assert_eq!(
            recorder.add_source("tone:440").unwrap_err().code,
            "source_already_added"
        );

        std::thread::sleep(std::time::Duration::from_millis(250));
        let state = recorder.tick().unwrap();
        let mic = state.sources.iter().find(|s| s.id == "tone:220").unwrap();
        let added = state.sources.iter().find(|s| s.id == "tone:440").unwrap();
        assert_eq!(mic.status, SourceStatus::Recording);
        assert_eq!(added.status, SourceStatus::Recording);
        assert!(
            added.offset_ms >= before_add_ms && added.offset_ms - before_add_ms < 100.0,
            "expected added track offset near {before_add_ms}, got {}",
            added.offset_ms
        );

        let before_remove_ms = recorder.now_ms().unwrap();
        recorder.remove_source("tone:220").unwrap();
        let after_remove = recorder.tick().unwrap();
        let mic_after = after_remove
            .sources
            .iter()
            .find(|s| s.id == "tone:220")
            .unwrap();
        let added_after = after_remove
            .sources
            .iter()
            .find(|s| s.id == "tone:440")
            .unwrap();
        assert_eq!(mic_after.status, SourceStatus::Ended);
        assert_eq!(mic_after.detail.as_deref(), Some("Removed"));
        assert_eq!(added_after.status, SourceStatus::Recording);

        std::thread::sleep(std::time::Duration::from_millis(300));
        let id = recorder.stop().unwrap();

        let guard = store.lock().unwrap();
        let details = guard.get_meeting(&id).unwrap().unwrap();
        assert_eq!(details.tracks.len(), 2);
        let mic_track = details
            .tracks
            .iter()
            .find(|t| t.name == "tone-220")
            .unwrap();
        let added_track = details
            .tracks
            .iter()
            .find(|t| t.name == "tone-440")
            .unwrap();
        assert!(mic_track.ended && added_track.ended);
        assert!(
            mic_track.offset_ms < 100.0,
            "initial track offset {}",
            mic_track.offset_ms
        );
        assert!(
            added_track.offset_ms >= before_add_ms && added_track.offset_ms - before_add_ms < 100.0,
            "added track offset {} vs {before_add_ms}",
            added_track.offset_ms
        );
        let mic_end = mic_track.end_offset_ms.unwrap();
        let added_end = added_track.end_offset_ms.unwrap();
        assert!(
            mic_end < before_remove_ms + 150.0 && mic_end < added_end - 150.0,
            "removed track should stop before continuing track: mic_end={mic_end}, added_end={added_end}, remove_at={before_remove_ms}"
        );
    }

    /// Capture backend whose thread, after observing `stop`, blocks until released.
    struct GateBackend {
        entered_stop_tx: Mutex<Option<std::sync::mpsc::Sender<()>>>,
        release_rx: Mutex<Option<std::sync::mpsc::Receiver<()>>>,
    }

    impl CaptureBackend for GateBackend {
        fn run(
            &self,
            _spec: SourceSpec,
            _track: String,
            ctx: Arc<recorder::capture::CaptureContext>,
            state: recorder::capture::SharedState,
        ) {
            use recorder::capture::TrackStatus;
            use std::sync::atomic::Ordering;
            if let Ok(mut s) = state.lock() {
                s.status = TrackStatus::Running;
            }
            while !ctx.stop.load(Ordering::Relaxed) {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            if let Some(tx) = self.entered_stop_tx.lock().unwrap().take() {
                let _ = tx.send(());
            }
            if let Some(rx) = self.release_rx.lock().unwrap().take() {
                let _ = rx.recv();
            }
            if let Ok(mut s) = state.lock() {
                s.status = TrackStatus::Stopped;
            }
        }
    }

    #[test]
    fn stop_waits_for_an_active_remove_source_to_finish() {
        use std::sync::mpsc;
        use std::time::{Duration, Instant};

        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let backend = Arc::new(GateBackend {
            entered_stop_tx: Mutex::new(Some(entered_tx)),
            release_rx: Mutex::new(Some(release_rx)),
        });
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let recorder = Arc::new(Recorder::new(store, backend, true));
        let root = test_tmp::TestDir::new("recording-stop-vs-remove");
        let req = StartRecordingRequest {
            title: None,
            source_ids: vec!["tone:220".into()],
            report: None,
            use_last_report: false,
            skip_tasks: false,
        };
        recorder
            .start(root.path(), req, ReportSettings::default())
            .unwrap();

        let r1 = recorder.clone();
        let remover = std::thread::spawn(move || r1.remove_source("tone:220"));
        // The removal is in flight: its capture thread is blocked until released.
        entered_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("capture thread should observe stop");

        let r2 = recorder.clone();
        let stopper = std::thread::spawn(move || r2.stop());
        // `stop` has taken the active session once `is_recording` turns false; from then on it
        // can only be waiting for the removal (nothing else holds it up).
        let deadline = Instant::now() + Duration::from_secs(5);
        while recorder.is_recording() {
            assert!(Instant::now() < deadline, "stop did not take the session");
            std::thread::yield_now();
        }
        assert!(!stopper.is_finished(), "stop must wait for the removal");

        release_tx.send(()).unwrap();
        remover.join().unwrap().unwrap();
        let meeting_id = stopper.join().unwrap().unwrap();
        assert!(!meeting_id.is_empty());
        assert!(!recorder.is_recording());
    }

    #[test]
    fn remove_source_releases_active_lock_while_joining_capture_thread() {
        use std::sync::mpsc;

        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let backend = Arc::new(GateBackend {
            entered_stop_tx: Mutex::new(Some(entered_tx)),
            release_rx: Mutex::new(Some(release_rx)),
        });
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let recorder = Arc::new(Recorder::new(store, backend, true));
        let root = test_tmp::TestDir::new("recording-remove-unlock");

        let req = StartRecordingRequest {
            title: None,
            source_ids: vec!["tone:220".into()],
            report: None,
            use_last_report: false,
            skip_tasks: false,
        };
        recorder
            .start(root.path(), req, ReportSettings::default())
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(30));

        let rec_clone = recorder.clone();
        let remover = std::thread::spawn(move || rec_clone.remove_source("tone:220"));

        // Wait until the capture thread has observed `stop` and is blocked before exiting.
        entered_rx
            .recv_timeout(std::time::Duration::from_secs(2))
            .expect("capture thread should observe stop");

        // While `remove_source` is joining the blocked capture thread, `Recorder::active` must
        // not be locked: read operations return immediately without deadlocking.
        assert!(recorder.is_recording());
        assert!(recorder.levels().is_some());

        release_tx.send(()).unwrap();
        remover.join().unwrap().unwrap();

        let state = recorder.tick().unwrap();
        assert_eq!(state.sources[0].status, SourceStatus::Ended);
        assert_eq!(state.sources[0].detail.as_deref(), Some("Removed"));
        recorder.stop().unwrap();
    }

    #[test]
    fn continue_meeting_appends_audio_with_offset_and_enforces_latest_meeting_rules() {
        use recorder::session::ToneBackend;
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let recorder = Recorder::new(store.clone(), Arc::new(ToneBackend), true);
        let root = test_tmp::TestDir::new("recording-continue-meeting");

        let project = ReportSettings {
            cycle_id: Some("PROJ-1".into()),
            ..ReportSettings::default()
        };

        // Create an older meeting in PROJ-1 directly in the store.
        {
            let guard = store.lock().unwrap();
            guard
                .create_meeting(&Meeting {
                    id: "20261129-100000".into(),
                    title: "Older".into(),
                    started_unix_ms: 1_000,
                    duration_ms: Some(5_000),
                    state: MeetingState::Stopped,
                    dir: "20261129-100000".into(),
                })
                .unwrap();
            guard
                .set_report_settings("20261129-100000", &project)
                .unwrap();
            guard
                .upsert_track(
                    "20261129-100000",
                    &Track {
                        name: "mic".into(),
                        source: "microphone".into(),
                        pid: None,
                        offset_ms: 0.0,
                        ended: true,
                        end_offset_ms: Some(5_000.0),
                        total_samples: Some(80_000),
                    },
                )
                .unwrap();
            // Create a meeting without any recording in PROJ-2.
            guard
                .create_meeting(&Meeting {
                    id: "20261130-090000".into(),
                    title: "No Audio".into(),
                    started_unix_ms: 2_000,
                    duration_ms: None,
                    state: MeetingState::Stopped,
                    dir: "20261130-090000".into(),
                })
                .unwrap();
            guard
                .set_report_settings(
                    "20261130-090000",
                    &ReportSettings {
                        cycle_id: Some("PROJ-2".into()),
                        ..ReportSettings::default()
                    },
                )
                .unwrap();
        }

        // Start & stop the newest meeting in PROJ-1.
        let req = StartRecordingRequest {
            title: Some("Latest".into()),
            source_ids: vec!["tone:220".into()],
            report: None,
            use_last_report: false,
            skip_tasks: false,
        };
        recorder.start(root.path(), req, project).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(220));
        let latest_id = recorder.stop().unwrap();

        // Older meeting in the same project is rejected (`not_latest`).
        assert_eq!(
            recorder
                .validate_continuation("20261129-100000")
                .unwrap_err()
                .code,
            "not_latest"
        );
        // Meeting without recording is rejected (`no_recording`).
        assert_eq!(
            recorder
                .validate_continuation("20261130-090000")
                .unwrap_err()
                .code,
            "no_recording"
        );
        // Missing/deleted meeting is rejected (`not_found`).
        assert_eq!(
            recorder
                .validate_continuation("deleted-id")
                .unwrap_err()
                .code,
            "not_found"
        );

        let first_duration = store
            .lock()
            .unwrap()
            .get_meeting(&latest_id)
            .unwrap()
            .unwrap()
            .meeting
            .duration_ms
            .unwrap();
        assert!(first_duration >= 150);

        // Continue recording into the newest meeting with a different source.
        recorder
            .continue_meeting(
                root.path(),
                &latest_id,
                vec!["tone:220".into(), "tone:440".into()],
                ContinuationAction::AlreadyProcessed,
            )
            .unwrap();
        let active_state = recorder.tick().unwrap();
        assert!(active_state.continuing);
        assert_eq!(active_state.meeting_id.as_deref(), Some(latest_id.as_str()));

        // While recording, another continuation is rejected (`already_recording`).
        assert_eq!(
            recorder.validate_continuation(&latest_id).unwrap_err().code,
            "already_recording"
        );

        std::thread::sleep(std::time::Duration::from_millis(220));
        let (stopped_id, action) = recorder.stop_with_continuation().unwrap();
        assert_eq!(stopped_id, latest_id);
        assert_eq!(action, Some(ContinuationAction::AlreadyProcessed));

        let guard = store.lock().unwrap();
        let details = guard.get_meeting(&latest_id).unwrap().unwrap();
        assert!(details.meeting.duration_ms.unwrap() > first_duration + 100);
        assert_eq!(details.tracks.len(), 3);
        let conts = guard.list_continuations(&latest_id).unwrap();
        assert_eq!(conts.len(), 1);
        assert!((conts[0] - first_duration as f64).abs() < 2.0);
    }

    /// A stopped one-track meeting in project `PROJ-1`, ready to be continued.
    fn stopped_meeting(recorder: &Recorder, root: &Path) -> String {
        let project = ReportSettings {
            cycle_id: Some("PROJ-1".into()),
            ..ReportSettings::default()
        };
        let req = StartRecordingRequest {
            title: Some("Base".into()),
            source_ids: vec!["tone:220".into()],
            report: None,
            use_last_report: false,
            skip_tasks: false,
        };
        recorder.start(root, req, project).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(220));
        recorder.stop().unwrap()
    }

    #[test]
    fn a_failed_continuation_start_leaves_the_meeting_stopped_and_untouched() {
        use recorder::session::ToneBackend;
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let recorder = Recorder::new(store.clone(), Arc::new(ToneBackend), true);
        let root = test_tmp::TestDir::new("recording-continue-rollback");
        let id = stopped_meeting(&recorder, root.path());

        // The second source is a duplicate, so the start fails after the first one began.
        let err = recorder
            .continue_meeting(
                root.path(),
                &id,
                vec!["tone:440".into(), "tone:440".into()],
                ContinuationAction::None,
            )
            .unwrap_err();
        assert_eq!(err.code, "source_already_added");
        assert!(!recorder.is_recording());
        let guard = store.lock().unwrap();
        let details = guard.get_meeting(&id).unwrap().unwrap();
        assert_eq!(details.meeting.state, MeetingState::Stopped);
        assert!(guard.list_continuations(&id).unwrap().is_empty());
        drop(guard);

        // The meeting can still be continued afterwards, and the retry must not reuse the
        // track name of the failed start.
        recorder
            .continue_meeting(
                root.path(),
                &id,
                vec!["tone:440".into()],
                ContinuationAction::None,
            )
            .unwrap();
        assert!(recorder.is_recording());
        std::thread::sleep(std::time::Duration::from_millis(150));
        recorder.stop_with_continuation().unwrap();
        let guard = store.lock().unwrap();
        let mut names: Vec<String> = guard
            .get_meeting(&id)
            .unwrap()
            .unwrap()
            .tracks
            .into_iter()
            .map(|t| t.name)
            .collect();
        names.sort();
        assert_eq!(names, ["tone-220", "tone-440", "tone-440-2"]);
        assert_eq!(guard.list_continuations(&id).unwrap().len(), 1);
    }

    #[test]
    fn an_interrupted_recording_cannot_be_continued_before_recovery() {
        use recorder::session::ToneBackend;
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let recorder = Recorder::new(store.clone(), Arc::new(ToneBackend), true);
        let root = test_tmp::TestDir::new("recording-continue-recoverable");
        let id = stopped_meeting(&recorder, root.path());
        store
            .lock()
            .unwrap()
            .set_meeting_state(&id, MeetingState::Recoverable, None)
            .unwrap();
        assert_eq!(
            recorder.validate_continuation(&id).unwrap_err().code,
            "needs_recovery"
        );
    }

    #[test]
    fn a_continuation_of_only_browser_tabs_is_refused() {
        use recorder::session::ToneBackend;
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let recorder = Recorder::new(store, Arc::new(ToneBackend), true);
        let root = test_tmp::TestDir::new("recording-continue-tabs");
        let id = stopped_meeting(&recorder, root.path());
        let err = recorder
            .continue_meeting(
                root.path(),
                &id,
                vec!["tab:abc".into()],
                ContinuationAction::None,
            )
            .unwrap_err();
        assert_eq!(err.code, "source_not_found");
        assert!(!recorder.is_recording());
    }

    #[test]
    fn screenshot_numbers_of_a_continuation_follow_the_highest_existing_number() {
        use recorder::session::ToneBackend;
        assert_eq!(screenshot_seq("img/0007-00-01-02.png"), Some(7));
        assert_eq!(screenshot_seq("nothing.png"), None);

        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let recorder = Recorder::new(store.clone(), Arc::new(ToneBackend), true);
        let root = test_tmp::TestDir::new("recording-continue-shots");
        let id = stopped_meeting(&recorder, root.path());
        {
            // Shots 1 and 3 exist (2 was deleted): the count is 2, the next number must be 4.
            let guard = store.lock().unwrap();
            for file in ["img/0001-00-00-01.png", "img/0003-00-00-03.png"] {
                guard
                    .add_screenshot(
                        &id,
                        &store::Screenshot {
                            file: file.into(),
                            offset_ms: 1000.0,
                        },
                    )
                    .unwrap();
            }
        }
        recorder
            .continue_meeting(
                root.path(),
                &id,
                vec!["tone:440".into()],
                ContinuationAction::None,
            )
            .unwrap();
        let next = {
            let guard = recorder.active.lock().unwrap();
            guard.as_ref().unwrap().session.peek_screenshot_name(5000.0)
        };
        assert!(next.starts_with("img/0004-"), "{next}");
        recorder.stop_with_continuation().unwrap();
    }

    #[test]
    fn recording_project_name_never_falls_back_to_raw_cycle_id_and_guards_meeting_id() {
        use recorder::session::ToneBackend;
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let recorder = Recorder::new(store, Arc::new(ToneBackend), true);
        let root = test_tmp::TestDir::new("recording-project-name");
        let report = ReportSettings {
            cycle_id: Some("  RAW-CYCLE-ID  ".into()),
            ..Default::default()
        };
        let req = StartRecordingRequest {
            title: None,
            source_ids: vec!["tone:220".into()],
            report: None,
            use_last_report: false,
            skip_tasks: false,
        };
        recorder
            .start_with_project_name(root.path(), req, report, None)
            .unwrap();
        let active_id = recorder.meeting_id().unwrap();
        let ticked = recorder.tick().unwrap();
        assert_eq!(ticked.cycle_id.as_deref(), Some("RAW-CYCLE-ID"));
        assert_eq!(ticked.project_name, None);

        // Wrong meeting id must be ignored.
        recorder.set_project_name("other-meeting", Some("Wrong".into()));
        assert_eq!(recorder.current().project_name, None);

        // Matching meeting id updates both active and cached `last.project_name`.
        recorder.set_project_name(&active_id, Some("Nomad".into()));
        assert_eq!(recorder.current().project_name.as_deref(), Some("Nomad"));
        assert_eq!(
            recorder.tick().unwrap().project_name.as_deref(),
            Some("Nomad")
        );
        recorder.stop().unwrap();
    }

    #[test]
    fn start_recording_persists_skip_tasks_flag() {
        use recorder::session::ToneBackend;
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let recorder = Recorder::new(store.clone(), Arc::new(ToneBackend), true);
        let root = test_tmp::TestDir::new("recording-skip-tasks");

        // Starting with skip_tasks = true sets the column at meeting creation.
        let req_skip = StartRecordingRequest {
            title: Some("No tasks meeting".into()),
            source_ids: vec!["tone:220".into()],
            report: None,
            use_last_report: false,
            skip_tasks: true,
        };
        recorder
            .start(root.path(), req_skip, ReportSettings::default())
            .unwrap();
        let id_skip = recorder.stop().unwrap();
        assert!(store.lock().unwrap().meeting_skip_tasks(&id_skip).unwrap());

        // Starting with skip_tasks = false leaves skip_tasks disabled.
        let store_normal = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let recorder_normal = Recorder::new(store_normal.clone(), Arc::new(ToneBackend), true);
        let root_normal = test_tmp::TestDir::new("recording-skip-tasks-false");
        let req_normal = StartRecordingRequest {
            title: Some("Normal meeting".into()),
            source_ids: vec!["tone:220".into()],
            report: None,
            use_last_report: false,
            skip_tasks: false,
        };
        recorder_normal
            .start(root_normal.path(), req_normal, ReportSettings::default())
            .unwrap();
        let id_normal = recorder_normal.stop().unwrap();
        assert!(!store_normal
            .lock()
            .unwrap()
            .meeting_skip_tasks(&id_normal)
            .unwrap());
    }

    #[test]
    fn continuation_is_refused_after_meeting_is_published() {
        use recorder::session::ToneBackend;
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        let recorder = Recorder::new(store.clone(), Arc::new(ToneBackend), true);
        let root = test_tmp::TestDir::new("recording-continue-published");
        let id = stopped_meeting(&recorder, root.path());
        // Before publication, continuation is allowed.
        recorder.validate_continuation(&id).unwrap();
        // Record publication -> continuation must be rejected with already_published.
        store
            .lock()
            .unwrap()
            .put_publication(&store::Publication {
                meeting_id: id.clone(),
                cycle_id: "PROJ-1".into(),
                folder: Some("meetings/2026-11-16".into()),
                repo_key: Some("org/repo".into()),
                commit_sha: Some("abc1234".into()),
                report_url: Some("https://github.com/org/repo/blob/main/report.md".into()),
                snapshot_dir: String::new(),
                published_unix_ms: Some(1_700_000_000_000),
            })
            .unwrap();
        let err = recorder.validate_continuation(&id).unwrap_err();
        assert_eq!(err.code, "already_published");
    }
}
