//! IPC commands exposed to the UI.

use tauri::{AppHandle, Emitter, State};

use crate::cycles;
use crate::hotkeys;
use crate::ipc::{self, IpcError, IpcResult, MeetingDetails, MeetingSummary};
use crate::overlay;
use crate::recording_dto::{RecordingLevelsDto, RecordingState, SourceInfo, StartRecordingRequest};
use crate::settings::Settings;
use crate::state::AppState;

pub const EVENT_STATE: &str = "recording-state";
pub const EVENT_LEVELS: &str = "recording-levels";
pub const EVENT_MEETINGS: &str = "meetings-changed";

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

#[tauri::command]
pub fn list_meetings(state: State<'_, AppState>) -> IpcResult<Vec<MeetingSummary>> {
    let jobs = state.processing().job_states();
    let root = state.recordings_root().unwrap_or_default();
    state.with_store(|s| {
        let summaries = s.list_summaries()?;
        Ok(summaries
            .into_iter()
            .map(|row| {
                let dir = row.meeting.dir.clone();
                let mut summary: MeetingSummary = row.into();
                summary.job = jobs.get(&summary.id).copied();
                ipc::enrich_meeting_summary(s, &root, &dir, &mut summary);
                summary
            })
            .collect())
    })
}

#[tauri::command]
pub fn get_meeting(state: State<'_, AppState>, id: String) -> IpcResult<MeetingDetails> {
    let root = state.recordings_root().unwrap_or_default();
    let jobs = state.processing().job_states();
    state
        .with_store(|s| {
            let Some(details) = s.get_meeting(&id)? else {
                return Ok(None);
            };
            let dir = details.meeting.dir.clone();
            let mut dto = MeetingDetails::from(details);
            dto.summary.job = jobs.get(&dto.summary.id).copied();
            ipc::enrich_meeting_summary(s, &root, &dir, &mut dto.summary);
            Ok(Some(dto))
        })?
        .ok_or_else(|| IpcError::new("internal", "meeting not found"))
}

#[tauri::command]
pub fn delete_meeting(app: AppHandle, state: State<'_, AppState>, id: String) -> IpcResult<()> {
    // Sample clips are voice recordings: remove the files together with the meeting.
    let root = state.recordings_root()?;
    state.with_store(|s| queue::voices::remove_clip_files(s, &id, &root).map(|_| ()))?;
    state.with_store(|s| s.delete_meeting(&id))?;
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
    state.recorder.start(&root, req, report.clone())?;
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

#[tauri::command]
pub fn stop_recording(app: AppHandle, state: State<'_, AppState>) -> IpcResult<()> {
    state.recorder.stop()?;
    state.browser().sync_recording(None);
    overlay::cancel(&app);
    emit_state(&app, &RecordingState::idle());
    emit_meetings_changed(&app);
    Ok(())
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
    // Register first: a hotkey that is taken must not be saved.
    hotkeys::replace(&app, &settings, &previous)?;
    let applied = settings.clone();
    state.save_settings(settings).inspect_err(|_| {
        // The settings were not stored: the registered hotkeys must match what is stored.
        let _ = hotkeys::replace(&app, &previous, &applied);
    })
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
    use super::validate_external_url;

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
}
