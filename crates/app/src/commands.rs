//! IPC commands exposed to the UI.

use std::sync::Arc;

use queue::worker::JobOptions;
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, State};

use crate::cycles;
use crate::hotkeys;
use crate::ipc::{self, IpcError, IpcResult, MeetingDetails, MeetingSummary};
use crate::overlay;
use crate::processing::Processing;
use crate::recording::ContinuationAction;
use crate::recording_dto::{
    ContinueRecordingRequest, RecordingLevelsDto, RecordingState, SourceInfo, StartRecordingRequest,
};
use crate::settings::Settings;
use crate::state::AppState;

pub const EVENT_STATE: &str = "recording-state";
pub const EVENT_LEVELS: &str = "recording-levels";
pub const EVENT_MEETINGS: &str = "meetings-changed";
pub const EVENT_AUTO_PROCESS_FAILED: &str = "auto-process-failed";

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AutoProcessFailedDto {
    pub meeting_id: String,
    pub code: String,
    pub message: String,
}

pub fn emit_state(app: &AppHandle, state: &RecordingState) {
    if let Err(e) = app.emit(EVENT_STATE, state) {
        tracing::warn!(error = %e, "could not emit recording state");
    }
}

pub fn emit_levels(app: &AppHandle, levels: &RecordingLevelsDto) {
    if let Err(e) = app.emit(EVENT_LEVELS, levels) {
        tracing::warn!(error = %e, "could not emit recording levels");
    }
}

pub fn emit_meetings_changed(app: &AppHandle) {
    if let Err(e) = app.emit(EVENT_MEETINGS, ()) {
        tracing::warn!(error = %e, "could not emit meetings change");
    }
}

pub fn emit_auto_process_failed(app: &AppHandle, payload: &AutoProcessFailedDto) {
    if let Err(e) = app.emit(EVENT_AUTO_PROCESS_FAILED, payload) {
        tracing::warn!(error = %e, "could not emit automatic processing failure");
    }
}

/// Async with `spawn_blocking` so SQLite reads, cached `draft.json` stat checks, and
/// per-cycle auto-target lookups never block the Tauri UI thread; disk/git checks run
/// outside the `Store` mutex.
#[tauri::command]
pub async fn list_meetings(app: AppHandle) -> IpcResult<Vec<MeetingSummary>> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let jobs = state.processing().job_states();
        let root = state.recordings_root().unwrap_or_default();
        let threshold = state
            .settings()
            .map(|s| s.speaker_recognition_threshold)
            .unwrap_or(crate::settings::DEFAULT_SPEAKER_RECOGNITION_THRESHOLD);
        let publishing = state.publishing();
        let snapshot = state.with_store(|s| ipc::load_meeting_list_snapshot(s, threshold))?;
        Ok(ipc::assemble_meeting_summaries(
            snapshot,
            &root,
            &jobs,
            |cid| publishing.cycle_has_auto_target(cid),
        ))
    })
    .await
    .map_err(|e| crate::ipc::background_task_error(&e))?
}

/// Async with `spawn_blocking`; keeps `draft.json` and per-cycle auto-target lookups outside
/// the `Store` mutex.
#[tauri::command]
pub async fn get_meeting(app: AppHandle, id: String) -> IpcResult<MeetingDetails> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let root = state.recordings_root().unwrap_or_default();
        let jobs = state.processing().job_states();
        let threshold = state
            .settings()
            .map(|s| s.speaker_recognition_threshold)
            .unwrap_or(crate::settings::DEFAULT_SPEAKER_RECOGNITION_THRESHOLD);
        let publishing = state.publishing();
        let (mut dto, dir, needs_auto_target_check) = state
            .with_store(|s| {
                let Some(details) = s.get_meeting(&id)? else {
                    return Ok(None);
                };
                let dir = details.meeting.dir.clone();
                let mut dto = MeetingDetails::from_store(s, details);
                dto.summary.job = jobs.get(&dto.summary.id).copied();
                ipc::enrich_meeting_summary_from_store(s, &mut dto.summary);
                let needs_auto_target_check = !dto.summary.publish_locked
                    && dto.summary.cycle_id.is_some()
                    && s.list_meeting_voices(&dto.summary.id)
                        .map(|voices| !store::voices_confirmed_at_threshold(&voices, threshold))
                        .unwrap_or(false);
                Ok(Some((dto, dir, needs_auto_target_check)))
            })?
            .ok_or_else(|| IpcError::new("internal", "meeting not found"))?;
        let (has_draft, facts) = ipc::read_draft_facts_cached(&root.join(&dir));
        dto.summary.has_draft = has_draft;
        dto.summary.short_title = facts.short_title;
        dto.summary.undecided_status_changes = facts.undecided_status_changes;
        if needs_auto_target_check {
            if let Some(cid) = dto.summary.cycle_id.as_deref() {
                dto.summary.speakers_confirmation_needed = publishing.cycle_has_auto_target(cid);
            }
        }
        Ok(dto)
    })
    .await
    .map_err(|e| crate::ipc::background_task_error(&e))?
}

/// Deletes a meeting that nothing is working on. The checks and the deletion happen under one
/// store lock, so neither the queue nor the outbox can pick the meeting up in between.
fn delete_meeting_in_store(
    store: &store::Store,
    root: &std::path::Path,
    id: &str,
    recording_id: Option<&str>,
) -> IpcResult<()> {
    let recording = recording_id == Some(id)
        || store
            .get_meeting(id)?
            .is_some_and(|d| d.meeting.state == store::MeetingState::Recording);
    if recording {
        return Err(IpcError::new("busy", "Stop the recording first"));
    }
    if store
        .get_job(id)?
        .is_some_and(|job| matches!(queue::next_step(&job), queue::Next::Run { .. }))
    {
        return Err(IpcError::new(
            "busy",
            "the meeting is being processed; wait for it to finish or cancel it in the queue",
        ));
    }
    if store
        .list_ops(Some(id))?
        .iter()
        .any(|o| matches!(o.state, store::OpState::Queued | store::OpState::Running))
    {
        return Err(IpcError::new(
            "busy",
            "the meeting is being published; wait for the outbox or cancel it",
        ));
    }
    // Sample clips are voice recordings: remove the files together with the meeting.
    queue::voices::remove_clip_files(store, id, root)?;
    store.delete_meeting(id)?;
    Ok(())
}

#[tauri::command]
pub fn delete_meeting(app: AppHandle, state: State<'_, AppState>, id: String) -> IpcResult<()> {
    let root = state.recordings_root()?;
    let recording_id = state.recorder.current().meeting_id;
    state.with_store_ipc(|s| delete_meeting_in_store(s, &root, &id, recording_id.as_deref()))?;
    emit_meetings_changed(&app);
    Ok(())
}

#[tauri::command]
pub fn recover_meeting(app: AppHandle, state: State<'_, AppState>, id: String) -> IpcResult<()> {
    let root = state.recordings_root()?;
    state.recorder.recover_meeting(&root, &id)?;
    emit_meetings_changed(&app);
    Ok(())
}

fn set_meeting_skip_tasks_in_store(
    store: &store::Store,
    id: &str,
    skip_tasks: bool,
) -> IpcResult<()> {
    let details = store
        .get_meeting(id)?
        .ok_or_else(|| IpcError::new("not_found", "meeting not found"))?;
    if details.meeting.state == store::MeetingState::Recording {
        return Err(IpcError::new(
            "busy",
            "cannot change task setting while recording is in progress",
        ));
    }
    if let Some(job) = store.get_job(id)? {
        let active = !job.paused
            && job.stages.iter().any(|s| {
                matches!(
                    s.status,
                    store::StageStatus::Running | store::StageStatus::Pending
                )
            });
        if active {
            return Err(IpcError::new(
                "busy",
                "cannot change task setting while the meeting is processing",
            ));
        }
    }
    crate::draft_commands::ensure_draft_unlocked(store, id)?;
    let updated = store.set_meeting_skip_tasks(id, skip_tasks)?;
    if !updated {
        return Err(IpcError::new("not_found", "meeting not found"));
    }
    Ok(())
}

/// Toggle the per-recording "Don't create tasks" flag.
#[tauri::command]
pub fn set_meeting_skip_tasks(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
    skip_tasks: bool,
) -> IpcResult<()> {
    state.with_store_ipc(|s| set_meeting_skip_tasks_in_store(s, &id, skip_tasks))?;
    emit_meetings_changed(&app);
    Ok(())
}

#[tauri::command]
pub fn list_sources(state: State<'_, AppState>) -> IpcResult<Vec<SourceInfo>> {
    let mut sources = state.recorder.list_sources()?;
    state.browser().add_tab_sources(&mut sources);
    Ok(sources)
}

#[tauri::command]
pub fn recording_state(state: State<'_, AppState>) -> RecordingState {
    state.recorder.current()
}

/// Resolve the human-readable project name for `cycle_id` from configured cycle repositories.
/// Returns `None` when `cycle_id` is absent/blank or not found (never returns the raw id).
fn resolve_project_name(
    repos: &[crate::settings::CycleRepoSetting],
    cycle_id: Option<&str>,
) -> Option<String> {
    let trimmed = cycle_id.map(str::trim).filter(|c| !c.is_empty())?;
    cycles::list_cycles(repos)
        .into_iter()
        .find(|c| c.id == trimmed)
        .map(|c| c.name)
}

#[tauri::command]
pub fn start_recording(
    app: AppHandle,
    state: State<'_, AppState>,
    req: StartRecordingRequest,
) -> IpcResult<()> {
    // The report mode gate: no cycle and mode, no recording. Every way to start a recording
    // (the main window, the widget, the tray) arrives here.
    let settings = state.settings()?;
    let repos = state.cycle_repos();
    let report = cycles::prepare_recording(
        &repos,
        req.report.clone(),
        req.use_last_report,
        settings.last_report.as_ref(),
    )?;
    let root = state.recordings_root()?;
    // The tabs on offer that were not chosen stay out of this recording.
    let chosen = req.source_ids.clone();
    let project_name = resolve_project_name(&repos, report.cycle_id.as_deref());
    state
        .recorder
        .start_with_project_name(&root, req, report.clone(), project_name)?;
    state.browser().begin_recording(&chosen);
    state.browser().sync_recording(state.recorder.meeting_id());
    // Best effort from here on: the recording is running.
    if let Some(last) = cycles::last_report_of(&report) {
        if let Err(e) = state.update_settings(|s| {
            s.last_report = Some(last);
            Ok(())
        }) {
            tracing::warn!(error = %e, "could not remember the report settings");
        }
    }
    if let Some(cycle) = &report.cycle_id {
        if let Err(e) = cycles::sync_cycle(&repos, state.inner(), cycle) {
            tracing::warn!(error = %e, "could not sync the project participants");
        }
    }
    emit_meetings_changed(&app);
    if let Some(s) = state.recorder.tick() {
        emit_state(&app, &s);
    }
    Ok(())
}

/// Continue recording into the newest meeting of a project.
/// Async with `spawn_blocking` because aborting an active processing job waits for the worker
/// process tree to exit cleanly.
#[tauri::command]
pub async fn continue_recording(app: AppHandle, req: ContinueRecordingRequest) -> IpcResult<()> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        state.recorder.validate_continuation(&req.meeting_id)?;
        let root = state.recordings_root()?;
        let action = state.processing().prepare_for_continuation(
            &root,
            &req.meeting_id,
            req.abort_processing,
        )?;
        let chosen = req.source_ids.clone();
        let repos = state.cycle_repos();
        let cycle_id = state
            .with_store(|s| {
                let from_report = match s.get_report_settings(&req.meeting_id) {
                    Ok(r) => r.and_then(|r| r.cycle_id),
                    Err(e) => {
                        tracing::warn!(
                            meeting = %req.meeting_id,
                            error = %e,
                            "could not read report settings for continuation"
                        );
                        None
                    }
                }
                .map(|c| c.trim().to_string())
                .filter(|c| !c.is_empty());
                Ok(from_report.or_else(|| {
                    s.get_publication(&req.meeting_id)
                        .ok()
                        .flatten()
                        .map(|p| p.cycle_id.trim().to_string())
                        .filter(|c| !c.is_empty())
                }))
            })
            .ok()
            .flatten();
        let project_name = resolve_project_name(&repos, cycle_id.as_deref());
        // Start recording first: a failed start must not cost the user a queued or running job.
        state.recorder.continue_meeting_with_project_name(
            &root,
            &req.meeting_id,
            req.source_ids,
            action,
            project_name,
        )?;
        if let Err(e) = state
            .processing()
            .commit_continuation(&req.meeting_id, action)
        {
            tracing::warn!(error = %e.message, "could not update the queue for a continuation");
        }
        state.browser().begin_recording(&chosen);
        state.browser().sync_recording(state.recorder.meeting_id());
        emit_meetings_changed(&app);
        if let Some(s) = state.recorder.tick() {
            emit_state(&app, &s);
        }
        Ok(())
    })
    .await
    .map_err(|e| crate::ipc::background_task_error(&e))?
}

/// Outcome of automatic post-stop processing during [`finish_recording_stop_with`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum StopAutoProcessOutcome {
    Skipped,
    Enqueued,
    Failed(AutoProcessFailedDto),
}

/// Core stop-finalization logic shared by IPC `stop_recording`, global hotkey `on_record_hotkey`,
/// and integration tests.
///
/// Runs automatic processing synchronously **before** emitting idle state and meetings-changed
/// so a manual Process click cannot race with auto-enqueue, and any persisted failure is already
/// visible in Queue/Meetings on the very first refresh.
#[cfg(test)]
pub(crate) fn finish_recording_stop_with<FKey, FReady, FEmitState, FEmitMeetings, FEmitFailed>(
    processing: &Arc<Processing>,
    meeting_id: String,
    key_present: FKey,
    check_ready: FReady,
    on_idle: FEmitState,
    on_meetings_changed: FEmitMeetings,
    on_auto_process_failed: FEmitFailed,
) -> StopAutoProcessOutcome
where
    FKey: Fn(&str) -> bool,
    FReady: FnOnce(&JobOptions) -> IpcResult<()>,
    FEmitState: FnMut(&RecordingState),
    FEmitMeetings: FnMut(),
    FEmitFailed: FnMut(&AutoProcessFailedDto),
{
    finish_recording_stop_with_continuation(
        processing,
        meeting_id,
        None,
        key_present,
        check_ready,
        on_idle,
        on_meetings_changed,
        on_auto_process_failed,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn finish_recording_stop_with_continuation<
    FKey,
    FReady,
    FEmitState,
    FEmitMeetings,
    FEmitFailed,
>(
    processing: &Arc<Processing>,
    meeting_id: String,
    continuation: Option<ContinuationAction>,
    key_present: FKey,
    check_ready: FReady,
    mut on_idle: FEmitState,
    mut on_meetings_changed: FEmitMeetings,
    mut on_auto_process_failed: FEmitFailed,
) -> StopAutoProcessOutcome
where
    FKey: Fn(&str) -> bool,
    FReady: FnOnce(&JobOptions) -> IpcResult<()>,
    FEmitState: FnMut(&RecordingState),
    FEmitMeetings: FnMut(),
    FEmitFailed: FnMut(&AutoProcessFailedDto),
{
    let auto_res = match continuation {
        Some(action) => {
            processing.finish_continuation_stop(&meeting_id, action, key_present, check_ready)
        }
        None => processing.auto_process_after_stop(&meeting_id, key_present, check_ready),
    };
    let outcome = match auto_res {
        Ok(true) => {
            tracing::info!(
                meeting = %meeting_id,
                "automatically enqueued recording for processing"
            );
            StopAutoProcessOutcome::Enqueued
        }
        Ok(false) => StopAutoProcessOutcome::Skipped,
        Err(e) => {
            tracing::warn!(
                meeting = %meeting_id,
                code = %e.code,
                error = %e.message,
                "automatic processing after recording failed"
            );
            StopAutoProcessOutcome::Failed(AutoProcessFailedDto {
                meeting_id,
                code: e.code.to_string(),
                message: e.message,
            })
        }
    };
    on_idle(&RecordingState::idle());
    on_meetings_changed();
    if let StopAutoProcessOutcome::Failed(ref dto) = outcome {
        on_auto_process_failed(dto);
    }
    outcome
}

/// Finalize a stopped recording across every stop path (main UI, tray widget, global hotkey):
/// sync the browser bridge, cancel any screenshot overlay, enqueue automatic processing when
/// `process_after_recording == ProcessAfter::Now`, and then emit idle state + meetings refresh.
pub(crate) fn finish_recording_stop(
    app: &AppHandle,
    state: &AppState,
    meeting_id: String,
    continuation: Option<ContinuationAction>,
) {
    state.browser().sync_recording(None);
    overlay::cancel(app);
    let id_for_ready = meeting_id.clone();
    finish_recording_stop_with_continuation(
        state.processing(),
        meeting_id,
        continuation,
        |name| crate::secrets::get(name).is_some(),
        |job| crate::setup_commands::ensure_ready(state, &id_for_ready, job),
        |s| emit_state(app, s),
        || emit_meetings_changed(app),
        |dto| emit_auto_process_failed(app, dto),
    );
}

/// Async with `spawn_blocking` so recorder stop and readiness probing for automatic post-stop
/// processing never block the UI thread or the Tokio async worker pool.
#[tauri::command]
pub async fn stop_recording(app: AppHandle) -> IpcResult<()> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let (meeting_id, continuation) = state.recorder.stop_with_continuation()?;
        finish_recording_stop(&app, state.inner(), meeting_id, continuation);
        Ok(())
    })
    .await
    .map_err(|e| crate::ipc::background_task_error(&e))?
}

#[tauri::command]
pub fn add_source(app: AppHandle, state: State<'_, AppState>, source_id: String) -> IpcResult<()> {
    if source_id.starts_with("tab:") {
        // A tab on offer joins through the bridge: it asks again and is taken.
        state.browser().allow_tab(&source_id)?;
    } else {
        state.recorder.add_source(&source_id)?;
    }
    if let Some(s) = state.recorder.tick() {
        emit_state(&app, &s);
    }
    Ok(())
}

#[tauri::command]
pub fn remove_source(
    app: AppHandle,
    state: State<'_, AppState>,
    source_id: String,
) -> IpcResult<()> {
    state.recorder.remove_source(&source_id)?;
    if let Some(s) = state.recorder.tick() {
        emit_state(&app, &s);
    }
    Ok(())
}

#[tauri::command]
/// Async on purpose: creating a window from a synchronous command deadlocks on Windows.
pub async fn take_screenshot(app: AppHandle) -> IpcResult<()> {
    overlay::begin(&app)
}

#[tauri::command]
pub fn get_settings(state: State<'_, AppState>) -> IpcResult<Settings> {
    // The UI never sees the hashes of the extension secrets.
    state.settings().map(Settings::redacted)
}

#[tauri::command]
pub fn save_settings(
    app: AppHandle,
    state: State<'_, AppState>,
    settings: Settings,
) -> IpcResult<()> {
    let _guard = hotkeys::change_lock();
    let previous = state.settings()?;
    // A folder that is refused must not leave new hotkeys registered.
    settings
        .check_new_locations(&previous)
        .map_err(|p| IpcError::new("invalid", p.message))?;
    if settings.local_save_dir != previous.local_save_dir {
        crate::local_export::refuse_new_save_folder(
            &previous.local_save_dir,
            &settings.local_save_dir,
            state.data_dir(),
            &crate::local_export::export_protected(&state)?,
        )?;
    }
    // Register first: a hotkey that is taken must not be saved.
    hotkeys::replace(&app, &settings, &previous)?;
    let applied = settings.clone();
    state.save_settings(settings).inspect_err(|_| {
        // The settings were not stored: the registered hotkeys must match what is stored.
        let _ = hotkeys::replace(&app, &previous, &applied);
    })
}

/// Change only the "voice samples per person" setting. The general settings form never
/// changes it (a stale form must not overwrite it), so this is the one way to set it.
#[tauri::command]
pub fn set_voice_samples_per_person(state: State<'_, AppState>, value: u32) -> IpcResult<()> {
    state.set_voice_samples_per_person(value)
}

/// Unregister the global hotkeys while the UI records a new shortcut.
#[tauri::command]
pub fn suspend_hotkeys(app: AppHandle) {
    hotkeys::suspend(&app);
}

/// Register the saved hotkeys again after a capture ended (no-op when not suspended).
#[tauri::command]
pub fn resume_hotkeys(app: AppHandle, state: State<'_, AppState>) -> IpcResult<()> {
    let settings = state.settings()?;
    hotkeys::resume(&app, &settings);
    Ok(())
}

/// Which configured hotkeys failed to register (taken by another application or invalid).
#[tauri::command]
pub fn hotkey_status() -> hotkeys::HotkeyStatus {
    hotkeys::status()
}

#[tauri::command]
pub fn save_last_sources(state: State<'_, AppState>, keys: Vec<String>) -> IpcResult<Vec<String>> {
    state.update_settings(|s| {
        s.last_source_keys = keys;
        Ok(s.last_source_keys.clone())
    })
}

/// Validates that `raw` is a clean `http://` or `https://` URL with a non-empty host and no
/// whitespace, control characters, quotes, or backslashes. Rejects `file:`, `javascript:`, `data:`,
/// `ms-settings:`, UNC paths, malformed IPv6 literals, etc. Returns the normalized URL string.
pub(crate) fn validate_external_url(raw: &str) -> IpcResult<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(IpcError::new("invalid_url", "URL cannot be empty"));
    }
    if trimmed
        .chars()
        .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '"' | '\\'))
    {
        return Err(IpcError::new(
            "invalid_url",
            "URL contains forbidden characters",
        ));
    }
    let Some((scheme, rest)) = trimmed.split_once("://") else {
        return Err(IpcError::new(
            "invalid_url",
            "only http and https links can be opened",
        ));
    };
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return Err(IpcError::new(
            "invalid_url",
            "only http and https links can be opened",
        ));
    }
    if rest.is_empty() || rest.starts_with(['/', '?', '#', '\\']) {
        return Err(IpcError::new(
            "invalid_url",
            "URL is missing a valid host name",
        ));
    }
    let parsed =
        tauri::Url::parse(trimmed).map_err(|_| IpcError::new("invalid_url", "URL is malformed"))?;
    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        return Err(IpcError::new(
            "invalid_url",
            "only http and https links can be opened",
        ));
    }
    let Some(host) = parsed.host_str() else {
        return Err(IpcError::new(
            "invalid_url",
            "URL is missing a valid host name",
        ));
    };
    if host.is_empty() || host.starts_with('.') {
        return Err(IpcError::new(
            "invalid_url",
            "URL is missing a valid host name",
        ));
    }
    Ok(parsed.as_str().to_string())
}

#[cfg(windows)]
fn launch_external_url(url: &str) -> Result<(), String> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;

    #[link(name = "shell32")]
    extern "system" {
        fn ShellExecuteW(
            hwnd: *mut std::ffi::c_void,
            lp_operation: *const u16,
            lp_file: *const u16,
            lp_parameters: *const u16,
            lp_directory: *const u16,
            n_show_cmd: i32,
        ) -> isize;
    }

    const SW_SHOWNORMAL: i32 = 1;
    let op: Vec<u16> = OsStr::new("open").encode_wide().chain(Some(0)).collect();
    let target: Vec<u16> = OsStr::new(url).encode_wide().chain(Some(0)).collect();
    // SAFETY: `op` and `target` are NUL-terminated UTF-16 buffers valid for the duration of the call.
    let ret = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            op.as_ptr(),
            target.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    if ret > 32 {
        Ok(())
    } else {
        Err(format!(
            "could not open the link in the browser (code {ret})"
        ))
    }
}

#[cfg(not(windows))]
fn launch_external_url(url: &str) -> Result<(), String> {
    let opener = if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    std::process::Command::new(opener)
        .arg(url)
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("could not open the link in the browser: {e}"))
}

/// Opens an `http://` or `https://` URL in the user's default browser.
#[tauri::command]
pub fn open_external_url(url: String) -> IpcResult<()> {
    let safe = validate_external_url(&url)?;
    launch_external_url(&safe).map_err(|msg| IpcError::new("open_failed", msg))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store_with_meeting() -> store::Store {
        let s = store::Store::open_in_memory().unwrap();
        s.create_meeting(&store::Meeting {
            id: "m1".into(),
            title: "t".into(),
            started_unix_ms: 1,
            duration_ms: None,
            state: store::MeetingState::Stopped,
            dir: "m1".into(),
        })
        .unwrap();
        s
    }

    fn refused(store: &store::Store, root: &std::path::Path, recording: Option<&str>) {
        let err = delete_meeting_in_store(store, root, "m1", recording).unwrap_err();
        assert_eq!(err.code, "busy");
        assert!(store.get_meeting("m1").unwrap().is_some());
    }

    #[test]
    fn a_meeting_being_recorded_processed_or_published_is_not_deleted() {
        let dir = test_tmp::TestDir::new("delete-meeting-busy");
        let root = dir.path();
        let s = store_with_meeting();

        refused(&s, root, Some("m1"));
        s.set_meeting_state("m1", store::MeetingState::Recording, None)
            .unwrap();
        refused(&s, root, None);
        s.set_meeting_state("m1", store::MeetingState::Stopped, None)
            .unwrap();

        let stages: Vec<&str> = queue::STAGES.iter().map(|s| s.as_str()).collect();
        s.create_job("m1", &stages, "{}", 1).unwrap();
        refused(&s, root, None);
        s.set_stage_status("m1", stages[0], store::StageStatus::Running, None, 2)
            .unwrap();
        refused(&s, root, None);
        s.delete_job("m1").unwrap();

        let (op, _) = s
            .enqueue_op(
                &store::NewOp {
                    meeting_id: "m1".into(),
                    target: store::OutboxTarget::Issues,
                    kind: store::OutboxKind::CreateIssue,
                    op_key: "k".into(),
                    payload: "{}".into(),
                    after_op_key: None,
                },
                3,
            )
            .unwrap();
        refused(&s, root, None);
        s.cancel_op(op.id, 4).unwrap();

        delete_meeting_in_store(&s, root, "m1", Some("another")).unwrap();
        assert!(s.get_meeting("m1").unwrap().is_none());
    }

    #[test]
    fn validate_external_url_allows_http_and_https() {
        assert_eq!(
            validate_external_url("https://github.com/settings/tokens?type=beta").unwrap(),
            "https://github.com/settings/tokens?type=beta"
        );
        assert_eq!(
            validate_external_url("  http://localhost:8080/path#frag  ").unwrap(),
            "http://localhost:8080/path#frag"
        );
        assert_eq!(
            validate_external_url("HTTPS://discord.com/developers/applications").unwrap(),
            "https://discord.com/developers/applications"
        );
        assert_eq!(
            validate_external_url("https://[::1]:8443/ok").unwrap(),
            "https://[::1]:8443/ok"
        );
    }

    #[test]
    fn validate_external_url_rejects_disallowed_schemes_and_malformed_inputs() {
        for bad in [
            "",
            "   ",
            "file:///C:/Windows/System32/calc.exe",
            "javascript:alert(1)",
            "data:text/html,<script>alert(1)</script>",
            "mailto:user@example.com",
            "ms-settings:display",
            "ftp://example.com/file",
            "transcript.md",
            "\\\\server\\share\\file",
            "http://\\\\server\\share",
            "http://\\host\\share",
            "https://example.com/a\\b",
            "https://example.com/\"quote\"",
            "https://example.com/?a=\"b\"",
            "https://[]",
            "https://[::1",
            "https://.example.com/path",
            "https://",
            "https:///no-host",
            "https://example.com/has space",
            "https://example.com/has\nnewline",
            "https://example.com/c1\u{0085}control",
        ] {
            let err = validate_external_url(bad).expect_err(&format!("expected {bad:?} to fail"));
            assert_eq!(err.code, "invalid_url", "bad input: {bad:?}");
        }
    }

    struct StubRunner;
    impl queue::StageRunner for StubRunner {
        fn run(&self, _meeting_id: &str, _stage: queue::Stage) -> Result<(), queue::RunError> {
            Ok(())
        }
    }

    struct AlwaysBusyGate;
    impl queue::GpuGate for AlwaysBusyGate {
        fn check(&self, _stage: queue::Stage) -> queue::GateDecision {
            queue::GateDecision::Wait("GPU busy (test)".into())
        }
    }

    fn setup_stop_test(
        name: &str,
        process_after: crate::processing::ProcessAfter,
    ) -> (
        test_tmp::TestDir,
        Arc<std::sync::Mutex<store::Store>>,
        crate::recording::Recorder,
        Arc<Processing>,
    ) {
        let dir = test_tmp::TestDir::new(name);
        let store = Arc::new(std::sync::Mutex::new(
            store::Store::open_in_memory().unwrap(),
        ));
        let recorder = crate::recording::Recorder::new(
            store.clone(),
            Arc::new(recorder::session::ToneBackend),
            true,
        );
        let proc = Processing::new_for_test(
            store.clone(),
            dir.path(),
            Arc::new(StubRunner),
            Arc::new(AlwaysBusyGate),
        );
        proc.modify_settings(|s| s.process_after_recording = process_after)
            .unwrap();
        (dir, store, recorder, proc)
    }

    #[test]
    fn finish_recording_stop_enqueues_before_idle_and_meetings_events() {
        use super::{finish_recording_stop_with, StopAutoProcessOutcome};
        use crate::processing::{JobState, ProcessAfter};

        let (dir, _store, recorder, proc) = setup_stop_test("stop-order", ProcessAfter::Now);
        let req = StartRecordingRequest {
            title: Some("Auto stop".into()),
            source_ids: vec!["tone:220".into()],
            report: None,
            use_last_report: false,
            skip_tasks: false,
        };
        let report = store::ReportSettings {
            cycle_id: Some("NOMAD".into()),
            report_mode: Some("fixed".into()),
            report_template: None,
            meeting_type: None,
            output_language: None,
            detail_level: None,
        };
        recorder.start(dir.path(), req, report).unwrap();
        let meeting_id = recorder.stop().unwrap();

        let events = std::cell::RefCell::new(Vec::new());
        let mut queue_len_at_idle = 0usize;
        let mut queue_len_at_meetings = 0usize;
        let outcome = finish_recording_stop_with(
            &proc,
            meeting_id.clone(),
            |_| false,
            |_| Ok(()),
            |s| {
                assert_eq!(s.status, crate::recording_dto::RecordingStatus::Idle);
                queue_len_at_idle = proc.queue_state().unwrap().jobs.len();
                events.borrow_mut().push("idle");
            },
            || {
                queue_len_at_meetings = proc.queue_state().unwrap().jobs.len();
                events.borrow_mut().push("meetings");
            },
            |_| events.borrow_mut().push("failed"),
        );

        assert_eq!(outcome, StopAutoProcessOutcome::Enqueued);
        assert_eq!(*events.borrow(), vec!["idle", "meetings"]);
        assert_eq!(
            queue_len_at_idle, 1,
            "job must already be queued before idle is emitted"
        );
        assert_eq!(
            queue_len_at_meetings, 1,
            "job must already be queued before meetings-changed is emitted"
        );
        let q = proc.queue_state().unwrap();
        assert_eq!(q.jobs[0].meeting_id, meeting_id);
        // The background driver may already have moved the job to Waiting (idle-GPU gate)
        // on a slow machine; either way it is in the queue and not failed.
        assert!(
            matches!(q.jobs[0].state, JobState::Queued | JobState::Waiting),
            "unexpected state {:?}",
            q.jobs[0].state
        );
    }

    #[test]
    fn finish_recording_stop_persists_failure_before_events_and_notifies() {
        use super::{finish_recording_stop_with, StopAutoProcessOutcome};
        use crate::processing::{JobState, ProcessAfter};

        let (dir, _store, recorder, proc) = setup_stop_test("stop-fail", ProcessAfter::Now);
        let req = StartRecordingRequest {
            title: Some("Fail stop".into()),
            source_ids: vec!["tone:220".into()],
            report: None,
            use_last_report: false,
            skip_tasks: false,
        };
        let report = store::ReportSettings {
            cycle_id: Some("NOMAD".into()),
            report_mode: Some("fixed".into()),
            report_template: None,
            meeting_type: None,
            output_language: None,
            detail_level: None,
        };
        recorder.start(dir.path(), req, report).unwrap();
        let meeting_id = recorder.stop().unwrap();

        let events = std::cell::RefCell::new(Vec::new());
        let mut failed_state_at_meetings = None;
        let mut emitted_fail = None;
        let outcome = finish_recording_stop_with(
            &proc,
            meeting_id.clone(),
            |_| false,
            |_| {
                Err(IpcError::new(
                    "setup_worker_env",
                    "Worker environment is missing.",
                ))
            },
            |_| events.borrow_mut().push("idle"),
            || {
                failed_state_at_meetings = proc
                    .queue_state()
                    .unwrap()
                    .jobs
                    .into_iter()
                    .find(|j| j.meeting_id == meeting_id)
                    .map(|j| j.state);
                events.borrow_mut().push("meetings");
            },
            |dto| {
                emitted_fail = Some(dto.clone());
                events.borrow_mut().push("failed");
            },
        );

        assert!(matches!(outcome, StopAutoProcessOutcome::Failed(_)));
        assert_eq!(*events.borrow(), vec!["idle", "meetings", "failed"]);
        assert_eq!(
            failed_state_at_meetings,
            Some(JobState::Failed),
            "failed job must be persisted before meetings-changed so hidden windows see it later"
        );
        let dto = emitted_fail.expect("auto-process-failed callback should fire");
        assert_eq!(dto.meeting_id, meeting_id);
        assert_eq!(dto.code, "setup_worker_env");
    }

    #[test]
    fn finish_recording_stop_is_idempotent_when_job_already_exists() {
        use crate::processing::ProcessAfter;

        let (dir, _store, recorder, proc) = setup_stop_test("stop-idem", ProcessAfter::Now);
        let req = StartRecordingRequest {
            title: Some("Idem stop".into()),
            source_ids: vec!["tone:220".into()],
            report: None,
            use_last_report: false,
            skip_tasks: false,
        };
        let report = store::ReportSettings {
            cycle_id: Some("NOMAD".into()),
            report_mode: Some("fixed".into()),
            report_template: None,
            meeting_type: None,
            output_language: None,
            detail_level: None,
        };
        recorder.start(dir.path(), req, report).unwrap();
        let meeting_id = recorder.stop().unwrap();

        // Simulate a manual Process already having enqueued the meeting.
        proc.process(&meeting_id, JobOptions::default()).unwrap();

        let mut failed_called = false;
        let outcome = finish_recording_stop_with(
            &proc,
            meeting_id.clone(),
            |_| false,
            |_| Err(IpcError::new("setup_worker_env", "should not be called")),
            |_| {},
            || {},
            |_| failed_called = true,
        );

        assert_eq!(outcome, StopAutoProcessOutcome::Skipped);
        assert!(!failed_called);
        assert_eq!(proc.queue_state().unwrap().jobs.len(), 1);
    }

    #[test]
    fn resolve_project_name_trims_maps_known_cycle_and_returns_none_for_unknown_or_blank() {
        let dir = test_tmp::TestDir::new("w5b-resolve-project-name");
        let repo_dir = dir.join("repo");
        std::fs::create_dir_all(repo_dir.join("cycles/NOMAD")).unwrap();
        std::fs::write(
            repo_dir.join("cycles/NOMAD/cycle.yaml"),
            "id: NOMAD\nname: Nomad Project\n",
        )
        .unwrap();
        let repos = vec![crate::settings::CycleRepoSetting {
            id: "r1".into(),
            path: repo_dir.to_string_lossy().into_owned(),
            remote: None,
            kind: crate::settings::RepoKind::Local,
            github_repo: None,
            github_api: None,
        }];

        assert_eq!(
            resolve_project_name(&repos, Some("  NOMAD  ")).as_deref(),
            Some("Nomad Project")
        );
        // Unknown cycle id must resolve to None (never leak raw id into project_name).
        assert_eq!(resolve_project_name(&repos, Some("UNKNOWN")), None);
        assert_eq!(resolve_project_name(&repos, Some("   ")), None);
        assert_eq!(resolve_project_name(&repos, None), None);
    }

    #[test]
    fn set_meeting_skip_tasks_toggles_and_rejects_missing_processing_or_published() {
        let store = store::Store::open_in_memory().unwrap();
        let err = set_meeting_skip_tasks_in_store(&store, "missing", true).unwrap_err();
        assert_eq!(err.code, "not_found");

        store
            .create_meeting(&store::Meeting {
                id: "m1".into(),
                title: "Standup".into(),
                started_unix_ms: 1_000,
                duration_ms: Some(10_000),
                state: store::MeetingState::Stopped,
                dir: "m1".into(),
            })
            .unwrap();

        set_meeting_skip_tasks_in_store(&store, "m1", true).unwrap();
        assert!(store.meeting_skip_tasks("m1").unwrap());
        set_meeting_skip_tasks_in_store(&store, "m1", false).unwrap();
        assert!(!store.meeting_skip_tasks("m1").unwrap());

        // Active processing job blocks toggling.
        store
            .create_job("m1", &["extract", "reduce"], "{}", 1_500)
            .unwrap();
        let busy = set_meeting_skip_tasks_in_store(&store, "m1", true).unwrap_err();
        assert_eq!(busy.code, "busy");

        // Once job is done (no running/pending stages), toggling works again.
        for stage in &store.get_job("m1").unwrap().unwrap().stages {
            store
                .set_stage_status("m1", &stage.stage, store::StageStatus::Done, None, 1_600)
                .unwrap();
        }
        set_meeting_skip_tasks_in_store(&store, "m1", true).unwrap();
        assert!(store.meeting_skip_tasks("m1").unwrap());

        // Published / locked meeting blocks toggling.
        store
            .enqueue_op(
                &store::NewOp {
                    meeting_id: "m1".into(),
                    target: store::OutboxTarget::Github,
                    kind: store::OutboxKind::CommitMeeting,
                    op_key: "commit".into(),
                    payload: "{}".into(),
                    after_op_key: None,
                },
                2_000,
            )
            .unwrap();
        assert!(store.claim_next_op(2_000, &[]).unwrap().is_some());
        let locked = set_meeting_skip_tasks_in_store(&store, "m1", false).unwrap_err();
        assert_eq!(locked.code, "published");
    }
}
