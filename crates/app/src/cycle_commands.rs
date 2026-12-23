//! IPC commands for cycles: repositories, the cycle editor, templates and the report mode
//! gate. The rules live in `cycles.rs`; these wrappers take the state, call them and tell the
//! UI that something changed.

use cycle_store::Repo;
use serde::Deserialize;
use tauri::{AppHandle, Emitter, Manager, State};

use crate::cycles::{
    self, CycleDetails, CycleDto, CycleListItem, PullResult, RepoDto, ReportDefaults,
    SaveCycleResult, TemplateCheck, TemplateDto, TemplateSummaryDto,
};
use crate::ipc::{IpcError, IpcResult};
use crate::settings::RepoKind;
use crate::state::AppState;

pub const EVENT_CYCLES: &str = "cycles-changed";

fn changed(app: &AppHandle) {
    if let Err(e) = app.emit(EVENT_CYCLES, ()) {
        tracing::warn!(error = %e, "could not emit the projects change");
    }
}

#[tauri::command]
pub fn list_cycles(state: State<'_, AppState>) -> Vec<CycleListItem> {
    let mut out = cycles::list_cycles(&state.cycle_repos());
    if let Ok(settings) = state.settings() {
        cycles::sort_cycles_by_order(&mut out, &settings.project_order);
    }
    out
}

#[tauri::command]
pub fn set_project_order(
    app: AppHandle,
    state: State<'_, AppState>,
    order: Vec<String>,
) -> IpcResult<Vec<String>> {
    let normalized = cycles::normalize_project_order(order);
    let saved = state.update_settings(|s| {
        s.project_order = normalized.clone();
        Ok(s.project_order.clone())
    })?;
    changed(&app);
    Ok(saved)
}

#[tauri::command]
pub fn list_cycle_repos(state: State<'_, AppState>) -> Vec<RepoDto> {
    cycles::list_repos(&state.cycle_repos())
}

#[tauri::command]
pub fn get_cycle(state: State<'_, AppState>, cycle_id: String) -> IpcResult<CycleDetails> {
    cycles::get_cycle(&state.cycle_repos(), &cycle_id)
}

/// Creates a cycle. Without `repo_id` it goes to the default local repository, which is
/// created on first use.
#[tauri::command]
pub fn create_cycle(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
    name: String,
    repo_id: Option<String>,
) -> IpcResult<CycleDetails> {
    let data_dir = state.data_dir().to_path_buf();
    let target =
        state.update_settings(|s| cycles::resolve_target_repo(s, repo_id.as_deref(), &data_dir))?;
    let repos = state.cycle_repos();
    // The files are written (and Git asked about them) without the database locked.
    let details = cycles::create_cycle(&repos, &target, id.trim(), &name)?;
    cycles::sync_cycle(&repos, state.inner(), id.trim())?;
    changed(&app);
    Ok(details)
}

/// "Reset project memory": forgets what the application learned about the project. The
/// content of the memory is never sent to the UI, so this only reports whether it existed.
#[tauri::command]
pub fn reset_project_memory(state: State<'_, AppState>, cycle_id: String) -> IpcResult<bool> {
    cycles::reset_project_memory(&state.recordings_root()?, &cycle_id)
}

/// Saves `cycle.yaml` when it is valid; otherwise returns the issues and writes nothing.
#[tauri::command]
pub fn save_cycle(
    app: AppHandle,
    state: State<'_, AppState>,
    cycle: CycleDto,
) -> IpcResult<SaveCycleResult> {
    let repos = state.cycle_repos();
    let id = cycle.id.clone();
    let participants = || {
        let located = cycles::locate(&repos, &id).ok().flatten();
        crate::draft_commands::participants_of(located.as_ref())
    };
    let before = participants();
    // Writing `cycle.yaml` may wait for a pull of the repository: the database is locked
    // only for the participant sync inside.
    let result = cycles::save_cycle(&repos, state.inner(), cycle)?;
    if result.saved {
        changed(&app);
        // A report without detected speakers lists the project's participants.
        if participants() != before {
            if let Err(e) = crate::speaker_commands::refresh_project(&app, &state, &id) {
                tracing::warn!(project = %id, error = %e, "the reports of the project were not refreshed");
            }
        }
    }
    Ok(result)
}

/// Async: the work (and the Shell call that moves the folder to the Recycle Bin, which can
/// take long or ask the user) runs off the UI thread.
#[tauri::command]
pub async fn delete_project(
    app: AppHandle,
    cycle_id: String,
    delete_meetings: bool,
    delete_folder: bool,
) -> IpcResult<()> {
    tauri::async_runtime::spawn_blocking(move || {
        delete_project_blocking(&app, &cycle_id, delete_meetings, delete_folder)
    })
    .await
    .map_err(|e| crate::ipc::background_task_error(&e))?
}

/// The knowledge base of the project goes first, see [`cycles::delete_with_knowledge`].
///
/// Lock order of the application is store, then settings (the publishing code takes them in
/// that order), and the recorder's own lock before the store. So: the recorder is asked first,
/// with nothing locked; then, in ONE store critical section, the project must be idle, the
/// settings are changed and saved (a failing save stops everything before anything
/// irreversible), and the database and clips go. The folder goes last, outside every lock.
fn delete_project_blocking(
    app: &AppHandle,
    cycle_id: &str,
    delete_meetings: bool,
    delete_folder: bool,
) -> IpcResult<()> {
    let state = app.state::<AppState>();
    let root = state.recordings_root()?;
    let data_dir = state.data_dir().to_path_buf();
    let active_meeting_id = state.recorder.meeting_id();
    // Meetings being recorded, jobs and outbox operations are read from the locked store.
    let idle = |store: &store::Store| {
        let recording_this_project =
            cycles::is_recording_project(store, active_meeting_id.as_deref(), cycle_id)?;
        cycles::ensure_project_idle(store, cycle_id, recording_this_project)
    };
    let ((folder, finished), knowledge_gone) = cycles::delete_with_knowledge(
        state.knowledge(),
        cycle_id,
        // Its save folder goes with the project preferences; the meetings written there stay.
        || state.warn_save_folders(),
        || {
            state.with_store_ipc(|store| {
                idle(store)?;
                // On a copy: only whether the deletion would be refused.
                let mut settings = state.settings()?;
                cycles::plan_project_deletion(&mut settings, &data_dir, cycle_id, delete_folder)
                    .map(|_| ())
            })
        },
        || {
            state.with_store_ipc(|store| {
                // Again: something may have started since the check.
                idle(store)?;
                let folder = state.update_settings(|s| {
                    cycles::plan_project_deletion(s, &data_dir, cycle_id, delete_folder)
                })?;
                let finished = cycles::finish_project_deletion(
                    store,
                    Some(root.as_path()),
                    cycle_id,
                    delete_meetings,
                );
                Ok((folder, finished))
            })
        },
    )?;
    changed(app);
    crate::commands::emit_meetings_changed(app);
    finished.map_err(|e| {
        IpcError::new(
            e.code,
            format!(
                "the project was removed from the list, but cleaning its data failed part way; its folder was kept: {}",
                e.message
            ),
        )
    })?;
    if let Some(folder) = folder {
        let moved = cycles::move_to_recycle_bin(&folder);
        changed(app);
        moved.map_err(|e| {
            IpcError::new(
                e.code,
                format!(
                    "the project was removed but its folder was kept: {}",
                    e.message
                ),
            )
        })?;
    }
    knowledge_gone
}

#[tauri::command]
pub fn list_templates(
    state: State<'_, AppState>,
    cycle_id: String,
) -> IpcResult<Vec<TemplateSummaryDto>> {
    cycles::list_templates(&state.cycle_repos(), &cycle_id)
}

#[tauri::command]
pub fn get_template(
    state: State<'_, AppState>,
    cycle_id: String,
    name: String,
) -> IpcResult<TemplateDto> {
    cycles::get_template(&state.cycle_repos(), &cycle_id, &name)
}

/// Writes a template when it is valid; otherwise returns the issues.
#[tauri::command]
pub fn save_template(
    app: AppHandle,
    state: State<'_, AppState>,
    cycle_id: String,
    template: TemplateDto,
) -> IpcResult<TemplateCheck> {
    let check = cycles::save_template(&state.cycle_repos(), &cycle_id, &template)?;
    if check.saved {
        changed(&app);
    }
    Ok(check)
}

/// Checks a template (sections and placeholders) without writing it.
#[tauri::command]
pub fn validate_template(template: TemplateDto) -> TemplateCheck {
    cycles::validate_template(&template)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AddRepoRequest {
    pub kind: RepoKind,
    /// `clone`: the address to clone.
    #[serde(default)]
    pub url: Option<String>,
    /// `local`: an existing folder.
    #[serde(default)]
    pub path: Option<String>,
}

fn join_error(e: impl std::fmt::Display) -> IpcError {
    crate::ipc::background_task_error(&e)
}

/// Registers a repository: an existing folder (`local`) or a clone of a remote one
/// (`clone`). Cloning runs in the background and never blocks the window.
#[tauri::command]
pub async fn add_cycle_repo(
    app: AppHandle,
    state: State<'_, AppState>,
    req: AddRepoRequest,
) -> IpcResult<RepoDto> {
    let setting = match req.kind {
        RepoKind::Local => {
            let path = req.path.unwrap_or_default();
            state.update_settings(|s| cycles::add_local_repo(s, &path))?
        }
        RepoKind::Clone => {
            let url = cycles::validate_remote(&req.url.unwrap_or_default())?;
            let (id, dest) = cycles::plan_clone(&state.settings()?, state.data_dir(), &url);
            let (clone_url, clone_dest) = (url.clone(), dest.clone());
            tauri::async_runtime::spawn_blocking(move || Repo::clone(&clone_url, &clone_dest))
                .await
                .map_err(join_error)??;
            state.update_settings(|s| Ok(cycles::register_clone(s, &id, &dest, &url)))?
        }
    };
    // Cycles that came with the repository get their participants right away.
    for note in cycles::sync_repo(&setting, state.inner()) {
        tracing::warn!("{note}");
    }
    changed(&app);
    Ok(cycles::repo_dto(&setting))
}

/// `git pull --rebase` of one repository. A failure (offline, conflict) is reported in the
/// result and the working tree stays as it was. With uncommitted cycle edits nothing is
/// pulled and the error code is `repo_dirty`.
#[tauri::command]
pub async fn pull_cycle_repo(
    app: AppHandle,
    state: State<'_, AppState>,
    repo_id: String,
) -> IpcResult<PullResult> {
    let setting = state
        .cycle_repos()
        .into_iter()
        .find(|r| r.id == repo_id)
        .ok_or_else(|| IpcError::new("not_found", "this project repository is not registered"))?;
    let task = setting.clone();
    let mut result = tauri::async_runtime::spawn_blocking(move || {
        let mut result = cycles::pull_repo(&task)?;
        // The state of the issues is part of what a pull brings up to date.
        result
            .warnings
            .extend(crate::issue_sync::refresh_repo_issues(
                &crate::secrets::Credentials,
                &task,
                crate::issue_sync::quick_client,
            ));
        Ok::<_, IpcError>(result)
    })
    .await
    .map_err(join_error)??;
    result
        .warnings
        .extend(cycles::sync_repo(&setting, state.inner()));
    changed(&app);
    Ok(result)
}

/// What the report mode gate offers for a cycle: the cycle's defaults, the allowed templates
/// and meeting types, and the last choice when it was made for this cycle.
#[tauri::command]
pub fn report_defaults(state: State<'_, AppState>, cycle_id: String) -> IpcResult<ReportDefaults> {
    let last = state.settings()?.last_report;
    cycles::report_defaults(&state.cycle_repos(), &cycle_id, last.as_ref())
}
