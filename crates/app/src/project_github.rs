//! The optional GitHub step of the project wizard: creating a **private** repository for a new
//! project through the GitHub REST API and making it the remote of the project's local Git
//! folder.
//!
//! Rules: nothing leaves the machine before the person confirmed in the wizard; the token comes
//! from the Credential Manager entry of the API host (the same entry Settings writes) and is
//! never returned, logged or part of a message; and every failure (no token, a rejected token,
//! a name that is taken, no connection) ends in the same place: the local project is created
//! anyway and the answer carries a clear message. The commands never throw for those cases.

use std::path::Path;

use cycle_store::Repo;
use publishers::github::{
    self, create_failure_message, CreatedRepo, Github, NewRepo, RepoRef, DEFAULT_API,
};
use publishers::http::{parse_endpoint, HttpClient};
use serde::{Deserialize, Serialize};
use store::Store;
use tauri::{AppHandle, Emitter, State};

use crate::cycle_commands::EVENT_CYCLES;
use crate::cycles::{self, CycleDto, ParticipantSync};
use crate::ipc::{background_task_error, IpcError, IpcResult};
use crate::project_commands::{
    validate_wizard_basics, wizard_create_project_in, WizardCreateProjectDto,
};
use crate::publish_secrets::{self, scrub_with};
use crate::secrets::{self, Credentials, SecretStore};
use crate::settings::{CycleRepoSetting, RepoKind, Settings};
use crate::state::AppState;

/// What the wizard needs to know before it offers the step: whether a token is saved. Never the
/// token.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GithubRepoStatusDto {
    pub token_set: bool,
    /// The API host the token belongs to, for the explanation in the wizard.
    pub host: String,
}

/// The repository the person confirmed.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GithubRepoRequestDto {
    /// Repository name (without the owner).
    pub name: String,
    /// An organization to create it in; empty or absent for the token's own account.
    #[serde(default)]
    pub owner: Option<String>,
    /// The person pressed the confirm button. Without it nothing is sent.
    pub confirmed: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum GithubOutcomeStatus {
    /// The private repository exists and is the project's remote.
    Created,
    /// Only the local Git folder was made; `reason` and `message` say why.
    LocalOnly,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum GithubFallbackReason {
    NoToken,
    NotConfirmed,
    InvalidName,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GithubOutcomeDto {
    pub status: GithubOutcomeStatus,
    pub reason: Option<GithubFallbackReason>,
    /// A sentence for the person, free of secrets.
    pub message: String,
    /// `owner/name` when created.
    pub repo: Option<String>,
    pub url: Option<String>,
    /// False when the repository was created but could not be linked to the project: the
    /// person has to act, so it is not a plain success.
    pub linked: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WizardCreateResultDto {
    pub cycle: CycleDto,
    pub github: GithubOutcomeDto,
}

/// What the network step of the wizard produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Attempt {
    Created {
        repo: CreatedRepo,
        /// The API the repository was created on.
        api: String,
    },
    Fallback {
        reason: GithubFallbackReason,
        /// The sentence for the wizard (the local project was created anyway).
        message: String,
        /// The same reason without the ending about the local folder, for an existing project.
        why: String,
    },
}

fn fallback(reason: GithubFallbackReason, message: impl Into<String>) -> Attempt {
    let message = message.into();
    Attempt::Fallback {
        reason,
        why: message.clone(),
        message,
    }
}

/// Whether a token is saved for `api`. A lookup in the credential store, no network.
pub fn repo_status_in(secrets: &dyn SecretStore, api: &str) -> IpcResult<GithubRepoStatusDto> {
    let entry = secrets::github_token_entry(api)?;
    Ok(GithubRepoStatusDto {
        token_set: secrets.get(&entry).is_some(),
        host: github::api_host(api).unwrap_or_default(),
    })
}

/// Creates the private repository, or says why it did not. Runs on a worker thread: it talks
/// to the network.
pub fn attempt_create(
    secrets: &dyn SecretStore,
    api: &str,
    client: HttpClient,
    req: &GithubRepoRequestDto,
) -> Attempt {
    let owner = req
        .owner
        .as_deref()
        .map(str::trim)
        .filter(|o| !o.is_empty());
    let name = req.name.trim();
    if RepoRef::parse(&format!("{}/{name}", owner.unwrap_or("owner"))).is_none()
        || name.ends_with(".git")
    {
        return fallback(
            GithubFallbackReason::InvalidName,
            "The GitHub repository name may contain only letters, digits, - _ and ., so only a local project folder was created.",
        );
    }
    if !req.confirmed {
        return fallback(
            GithubFallbackReason::NotConfirmed,
            "The GitHub repository was not confirmed, so only a local project folder was created.",
        );
    }
    let Ok(entry) = secrets::github_token_entry(api) else {
        return fallback(
            GithubFallbackReason::Failed,
            "The GitHub address is not valid, so only a local project folder was created.",
        );
    };
    let Some(token) = secrets.get(&entry) else {
        return fallback(
            GithubFallbackReason::NoToken,
            "GitHub is not connected: the repository was not created, only a local project folder. Connect GitHub in Settings > Connectors, then add it in Project settings.",
        );
    };
    let failed = |why: String| {
        let why = scrub_with(&[&token], &why);
        Attempt::Fallback {
            reason: GithubFallbackReason::Failed,
            message: format!("{why}. Only a local project folder was created."),
            why,
        }
    };
    let github = match Github::with_client(client, api, &token) {
        Ok(g) => g,
        Err(e) => return failed(e.message),
    };
    // An owner that is the token's own login is the personal account, not an organization.
    let owner = match owner {
        Some(wanted) => match github.current_user() {
            Ok(login) if login.eq_ignore_ascii_case(wanted) => None,
            Ok(_) => Some(wanted),
            Err(e) => {
                let spec = NewRepo {
                    owner: None,
                    name,
                    description: None,
                };
                return failed(create_failure_message(&e, &spec));
            }
        },
        None => None,
    };
    let spec = NewRepo {
        owner,
        name,
        description: Some("Meeting notes and reports, kept by Blah Blah Bot"),
    };
    let created = match github.create_private_repo(&spec) {
        Ok(created) => created,
        Err(e) => return failed(create_failure_message(&e, &spec)),
    };
    if !created.private {
        return failed(format!(
            "GitHub created {} but did not report it as private, so it was not linked; check its visibility on GitHub",
            created.full_name()
        ));
    }
    if parse_endpoint(&created.clone_url).is_err() {
        return failed(format!(
            "GitHub created {} but gave an address Git will not use",
            created.full_name()
        ));
    }
    Attempt::Created {
        repo: created,
        api: api.to_string(),
    }
}

/// Creates the local project (the same as the plain wizard) and, after a successful
/// [`attempt_create`], links it to the new repository: the `origin` remote, the repository
/// registration (`remote`, `githubRepo`, `githubApi`) and the cycle's GitHub target.
pub fn finish_in<S>(
    settings: &mut Settings,
    store: &Store,
    sync: &S,
    data_dir: &Path,
    mut req: WizardCreateProjectDto,
    attempt: Attempt,
) -> IpcResult<WizardCreateResultDto>
where
    S: ParticipantSync + ?Sized,
{
    if req.mode.trim() != "auto" {
        return Err(IpcError::new(
            "invalid",
            "a GitHub repository can only be created together with a new project folder",
        ));
    }
    validate_wizard_basics(&req.id, &req.name)?;
    // A link to a repository that was not created would only make publishing fail later.
    req.github_repo = match &attempt {
        Attempt::Created { repo, .. } => Some(repo.full_name()),
        Attempt::Fallback { .. } => None,
    };
    let id = req.id.trim().to_string();
    let cycle = wizard_create_project_in(settings, store, sync, data_dir, req)?;

    let github = match attempt {
        Attempt::Fallback {
            reason, message, ..
        } => GithubOutcomeDto {
            status: GithubOutcomeStatus::LocalOnly,
            reason: Some(reason),
            message,
            repo: None,
            url: None,
            linked: false,
        },
        Attempt::Created { repo, api } => {
            let mut outcome = GithubOutcomeDto {
                status: GithubOutcomeStatus::Created,
                reason: None,
                message: format!(
                    "Created the private GitHub repository {} and linked it to the project.",
                    repo.full_name()
                ),
                repo: Some(repo.full_name()),
                url: Some(repo.html_url.clone()).filter(|u| !u.is_empty()),
                linked: true,
            };
            if let Err(why) = link_remote(settings, &id, &repo, &api) {
                outcome.linked = false;
                outcome.message = format!(
                    "Created the private GitHub repository {}, but could not link it to the project folder ({why}). Add it as the remote origin to publish.",
                    repo.full_name()
                );
            }
            outcome
        }
    };
    Ok(WizardCreateResultDto { cycle, github })
}

fn link_remote(
    settings: &mut Settings,
    cycle_id: &str,
    repo: &CreatedRepo,
    api: &str,
) -> Result<(), String> {
    let located = cycles::locate(&settings.cycle_repos, cycle_id)
        .map_err(|e| e.message)?
        .ok_or_else(|| "the new project was not found".to_string())?;
    let git = Repo::open(&located.setting.path).map_err(|e| e.to_string())?;
    git.set_remote("origin", &repo.clone_url)
        .map_err(|e| e.to_string())?;
    if let Some(entry) = settings
        .cycle_repos
        .iter_mut()
        .find(|r| r.id == located.setting.id)
    {
        entry.remote = Some(repo.clone_url.clone());
        entry.github_repo = Some(repo.full_name());
        entry.github_api = (api != DEFAULT_API).then(|| api.to_string());
    }
    Ok(())
}

// ----- repository of an existing project -----------------------------------------------------

/// The ids of the cycles (projects) stored in a registered repository.
fn cycle_ids_in(setting: &CycleRepoSetting) -> IpcResult<Vec<String>> {
    let repo = Repo::open(&setting.path).map_err(|e| IpcError::new("git_failed", e.to_string()))?;
    let entries = repo
        .list_cycles()
        .map_err(|e| IpcError::new("git_failed", e.to_string()))?;
    Ok(entries.into_iter().map(|e| e.dir_name).collect())
}

/// Refuses while anything works on a project of this repository (a recording, a job, an
/// unfinished outbox operation): the repository must not change under it. Same rule as the
/// deletion of a project: `active_meeting_id` is the meeting the recorder works on, read by the
/// caller before it locks anything.
pub fn ensure_repo_idle(
    store: &Store,
    setting: &CycleRepoSetting,
    active_meeting_id: Option<&str>,
) -> IpcResult<()> {
    for id in cycle_ids_in(setting)? {
        let recording = cycles::is_recording_project(store, active_meeting_id, &id)?;
        cycles::ensure_project_idle(store, &id, recording)?;
    }
    Ok(())
}

/// The GitHub repository (lower case) and API a registered repository publishes to, `None`
/// when it is not linked to one. Also derived from a github.com remote.
fn identity_key(setting: &CycleRepoSetting) -> Option<(String, String)> {
    let (repo, api) = publish_secrets::github_identity(setting).ok()?;
    Some((repo.full_name().to_ascii_lowercase(), api))
}

fn non_empty(v: Option<&str>) -> Option<&str> {
    v.map(str::trim).filter(|s| !s.is_empty())
}

/// What the registration looks like after `set_github_repo(new_repo, new_api)`, without
/// touching Git. `None` for values `set_github_repo` rejects.
fn after_link(
    setting: &CycleRepoSetting,
    new_repo: Option<&str>,
    new_api: Option<&str>,
) -> Option<CycleRepoSetting> {
    let repo = match non_empty(new_repo) {
        Some(text) => Some(RepoRef::parse(text)?.full_name()),
        None => None,
    };
    let api = match non_empty(new_api) {
        Some(text) => Some(github::normalize_api_base(text).ok()?),
        None => None,
    };
    let mut next = setting.clone();
    // A disconnect removes the origin the link itself had put there.
    if repo.is_none() && setting.kind == RepoKind::Local {
        if let Some(prev) = setting.github_repo.as_deref() {
            let prev_api = setting.github_api.as_deref().unwrap_or(DEFAULT_API);
            let prev_url = format!("{}/{prev}.git", publishers::addr::web_base(prev_api));
            if setting.remote.as_deref() == Some(prev_url.as_str()) {
                next.remote = None;
            }
        }
    }
    next.github_repo = repo;
    next.github_api = api.filter(|a| a != DEFAULT_API);
    Some(next)
}

/// Whether `set_github_repo(new_repo, new_api)` changes the GitHub repository the project is
/// effectively linked to (A to B, and also A to nothing). A first link from "never linked" is
/// not a change. `#12` of the old repository must not tick `#12` of another one.
pub fn is_repo_switch(
    setting: &CycleRepoSetting,
    new_repo: Option<&str>,
    new_api: Option<&str>,
) -> bool {
    let Some(old) = identity_key(setting) else {
        return false;
    };
    match after_link(setting, new_repo, new_api) {
        Some(next) => identity_key(&next).as_ref() != Some(&old),
        None => false,
    }
}

/// Forgets what belonged to the old repository: the issue cache file of every project in the
/// repository and the local ticks of its issues (`#<number>`). A deliberate, narrow deletion:
/// `#12` of the old repository would otherwise tick `#12` of the new one. Ticks of tasks from
/// meeting files (`<folder>/<item>`, `draft:...`) stay. Returns how many ticks were forgotten.
/// Callers check [`ensure_repo_idle`] first and call this only after the new link is saved.
/// Every project is tried; the first failure is returned at the end.
pub fn clear_issue_state(store: &Store, setting: &CycleRepoSetting) -> IpcResult<usize> {
    let repo = Repo::open(&setting.path).map_err(|e| IpcError::new("git_failed", e.to_string()))?;
    let mut forgotten = 0;
    let mut first_error: Option<IpcError> = None;
    for id in cycle_ids_in(setting)? {
        if let Ok(path) = repo.issue_cache_path(&id) {
            match std::fs::remove_file(&path) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => {
                    first_error.get_or_insert_with(|| {
                        IpcError::new("io", format!("could not remove the issue cache: {e}"))
                    });
                }
            }
        }
        match store.delete_issue_task_completions(&id) {
            Ok(n) => forgotten += n,
            Err(e) => {
                first_error.get_or_insert_with(|| IpcError::from(e));
            }
        }
    }
    match first_error {
        Some(e) => Err(e),
        None => Ok(forgotten),
    }
}

/// [`clear_issue_state`] where a failure is a sentence for the person, not an error: the new
/// link is already saved, so the change cannot be undone by failing.
pub fn clear_with_warning(store: &Store, setting: &CycleRepoSetting) -> Option<String> {
    match clear_issue_state(store, setting) {
        Ok(_) => None,
        Err(e) => Some(format!(
            "The old issue list and ticks could not be fully cleared ({}). The new link is saved; sync GitHub issues again and re-check ticked tasks.",
            e.message
        )),
    }
}

/// What a change of the repository would throw away, for the confirm step.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GithubRepoChangePreviewDto {
    /// The change replaces or removes a linked repository, so the issue state is cleared.
    pub clears: bool,
    /// Local ticks of GitHub issues (`#N`) of the repository's projects that will be forgotten.
    pub forgotten_ticks: usize,
}

/// Previews `set_github_repo` (or, with `creating`, the creation of a new repository, which
/// always replaces a linked one).
pub fn preview_change_in(
    store: &Store,
    repos: &[CycleRepoSetting],
    repo_id: &str,
    github_repo: Option<&str>,
    github_api: Option<&str>,
    creating: bool,
) -> IpcResult<GithubRepoChangePreviewDto> {
    let setting = repos
        .iter()
        .find(|r| r.id == repo_id)
        .ok_or_else(|| IpcError::new("not_found", "this project repository is not registered"))?;
    let clears = if creating {
        identity_key(setting).is_some()
    } else {
        is_repo_switch(setting, github_repo, github_api)
    };
    let mut forgotten_ticks = 0;
    if clears {
        for id in cycle_ids_in(setting)? {
            forgotten_ticks += store.count_issue_task_completions(&id)?;
        }
    }
    Ok(GithubRepoChangePreviewDto {
        clears,
        forgotten_ticks,
    })
}

/// The settings part of `set_github_repo`: refuses a change of the linked repository while the
/// project is busy and links. Returns the new registration and whether the old issue state has
/// to be cleared, which the caller does with [`clear_with_warning`] only after the settings
/// were saved.
pub fn apply_github_repo(
    store: &Store,
    settings: &mut Settings,
    repo_id: &str,
    github_repo: Option<&str>,
    github_api: Option<&str>,
    active_meeting_id: Option<&str>,
) -> IpcResult<(CycleRepoSetting, bool)> {
    let before = settings
        .cycle_repos
        .iter()
        .find(|r| r.id == repo_id)
        .cloned();
    let switching = before
        .as_ref()
        .is_some_and(|b| is_repo_switch(b, github_repo, github_api));
    if let (true, Some(before)) = (switching, before.as_ref()) {
        ensure_repo_idle(store, before, active_meeting_id)?;
    }
    let setting = publish_secrets::set_github_repo(
        &mut settings.cycle_repos,
        repo_id,
        github_repo,
        github_api,
    )?;
    Ok((setting, switching))
}

/// [`apply_github_repo`] and the clearing in one step, for callers that do not save in
/// between. The warning is `Some` when the clearing failed.
#[cfg(test)]
pub fn set_github_repo_in(
    store: &Store,
    settings: &mut Settings,
    repo_id: &str,
    github_repo: Option<&str>,
    github_api: Option<&str>,
    active_meeting_id: Option<&str>,
) -> IpcResult<(CycleRepoSetting, Option<String>)> {
    let (setting, switching) = apply_github_repo(
        store,
        settings,
        repo_id,
        github_repo,
        github_api,
        active_meeting_id,
    )?;
    let warning = if switching {
        clear_with_warning(store, &setting)
    } else {
        None
    };
    Ok((setting, warning))
}

/// Checks that a project of the application can get a new repository: not a clone, and idle.
pub fn precheck_create_in(
    store: &Store,
    repos: &[CycleRepoSetting],
    cycle_id: &str,
    active_meeting_id: Option<&str>,
) -> IpcResult<CycleRepoSetting> {
    let located = cycles::locate(repos, cycle_id)?
        .ok_or_else(|| IpcError::new("not_found", "this project was not found"))?;
    if located.setting.kind == RepoKind::Clone {
        return Err(IpcError::new(
            "invalid",
            "a new GitHub repository can only be created for projects created in the app",
        ));
    }
    ensure_repo_idle(store, &located.setting, active_meeting_id)?;
    Ok(located.setting)
}

/// The sentence for a fallback on an existing project (the project is left as it was).
fn existing_project_message(reason: GithubFallbackReason, why: &str) -> String {
    match reason {
        GithubFallbackReason::NoToken => "GitHub is not connected, so no repository was created. Connect GitHub in Settings > Connectors and try again.".to_string(),
        GithubFallbackReason::NotConfirmed => {
            "The GitHub repository was not confirmed, so nothing was created.".to_string()
        }
        GithubFallbackReason::InvalidName => "The GitHub repository name may contain only letters, digits, - _ and ., so nothing was created.".to_string(),
        GithubFallbackReason::Failed => format!("{why}. The project was not changed."),
    }
}

/// The outcome when the repository exists on GitHub but the project could not be linked to
/// it. Not an error: the repository is there and the person has to know.
pub fn created_not_linked(repo: &CreatedRepo, because: &str) -> GithubOutcomeDto {
    let url = Some(repo.html_url.clone()).filter(|u| !u.is_empty());
    let at = url
        .as_deref()
        .map(|u| format!(" ({u})"))
        .unwrap_or_default();
    GithubOutcomeDto {
        status: GithubOutcomeStatus::Created,
        reason: None,
        message: format!(
            "Created the private GitHub repository {}{at}, not linked to the project because {because}. Use \"Use another existing repository\" to link it.",
            repo.full_name()
        ),
        repo: Some(repo.full_name()),
        url,
        linked: false,
    }
}

/// The settings part of creating a repository for an existing project: links the new
/// repository as `origin`. A fallback changes nothing. After a created repository this never
/// fails (see [`created_not_linked`]). The second value is the old registration whose issue
/// state must be cleared by the caller with [`clear_with_warning`], after the settings were
/// saved, when the new repository replaced another one.
pub fn apply_create_in(
    settings: &mut Settings,
    store: &Store,
    cycle_id: &str,
    active_meeting_id: Option<&str>,
    attempt: Attempt,
) -> IpcResult<(GithubOutcomeDto, Option<CycleRepoSetting>)> {
    // Checked again: the state may have changed while the repository was being created.
    let checked = precheck_create_in(store, &settings.cycle_repos, cycle_id, active_meeting_id);
    match attempt {
        Attempt::Fallback { reason, why, .. } => {
            checked?;
            Ok((
                GithubOutcomeDto {
                    status: GithubOutcomeStatus::LocalOnly,
                    reason: Some(reason),
                    message: existing_project_message(reason, &why),
                    repo: None,
                    url: None,
                    linked: false,
                },
                None,
            ))
        }
        Attempt::Created { repo, api } => {
            let before = match checked {
                Ok(before) => before,
                Err(e) => return Ok((created_not_linked(&repo, &e.message), None)),
            };
            let new_api = (api != DEFAULT_API).then(|| api.clone());
            let switching = is_repo_switch(&before, Some(&repo.full_name()), new_api.as_deref());
            if let Err(why) = link_remote(settings, cycle_id, &repo, &api) {
                return Ok((created_not_linked(&repo, &why), None));
            }
            let outcome = GithubOutcomeDto {
                status: GithubOutcomeStatus::Created,
                reason: None,
                message: format!(
                    "Created the private GitHub repository {} and linked it to the project.",
                    repo.full_name()
                ),
                repo: Some(repo.full_name()),
                url: Some(repo.html_url.clone()).filter(|u| !u.is_empty()),
                linked: true,
            };
            let clear = switching.then(|| {
                settings
                    .cycle_repos
                    .iter()
                    .find(|r| r.id == before.id)
                    .cloned()
                    .unwrap_or(before)
            });
            Ok((outcome, clear))
        }
    }
}

/// Adds the clearing warning, if any, to the message of an outcome.
pub fn append_warning(outcome: &mut GithubOutcomeDto, warning: Option<String>) {
    if let Some(w) = warning {
        outcome.message = format!("{} {w}", outcome.message);
    }
}

/// [`apply_create_in`] and the clearing in one step, for callers that do not save in between.
#[cfg(test)]
pub fn finish_create_in(
    settings: &mut Settings,
    store: &Store,
    cycle_id: &str,
    active_meeting_id: Option<&str>,
    attempt: Attempt,
) -> IpcResult<GithubOutcomeDto> {
    let (mut outcome, clear) =
        apply_create_in(settings, store, cycle_id, active_meeting_id, attempt)?;
    if let Some(after) = clear {
        append_warning(&mut outcome, clear_with_warning(store, &after));
    }
    Ok(outcome)
}

// ----- Tauri commands ----------------------------------------------------------------------

/// Whether a GitHub token is saved (a boolean and the host, never the token).
#[tauri::command]
pub fn github_repo_status() -> IpcResult<GithubRepoStatusDto> {
    repo_status_in(&Credentials, DEFAULT_API)
}

/// Creates the project like `wizard_create_project` and, when the person confirmed it and a
/// token is saved, a private GitHub repository that becomes the project's remote. No token, a
/// refused request or a lost connection is not an error: the local project is created and
/// `github` says what happened.
#[tauri::command]
pub async fn wizard_create_project_with_github(
    app: AppHandle,
    state: State<'_, AppState>,
    req: WizardCreateProjectDto,
    github: GithubRepoRequestDto,
) -> IpcResult<WizardCreateResultDto> {
    // Check before anything is sent: a bad id must not leave a repository behind.
    if req.mode.trim() != "auto" {
        return Err(IpcError::new(
            "invalid",
            "a GitHub repository can only be created together with a new project folder",
        ));
    }
    validate_wizard_basics(&req.id, &req.name)?;
    let attempt = tauri::async_runtime::spawn_blocking(move || {
        attempt_create(&Credentials, DEFAULT_API, HttpClient::new(), &github)
    })
    .await
    .map_err(|e| background_task_error(&e))?;
    let data_dir = state.data_dir().to_path_buf();
    // Lock order of the application: store, then settings.
    let result = state.with_store_ipc(|store| {
        state.update_settings(|settings| finish_in(settings, store, store, &data_dir, req, attempt))
    })?;
    let _ = app.emit(EVENT_CYCLES, ());
    Ok(result)
}

/// What a change of the project's repository would throw away: whether the issue state is
/// cleared and how many local ticks of GitHub issues are forgotten. For the confirm step;
/// changes nothing. With `creating`, the change is the creation of a new repository.
#[tauri::command]
pub fn preview_github_repo_change(
    state: State<'_, AppState>,
    repo_id: String,
    github_repo: Option<String>,
    github_api: Option<String>,
    creating: Option<bool>,
) -> IpcResult<GithubRepoChangePreviewDto> {
    state.with_store_ipc(|store| {
        preview_change_in(
            store,
            &state.cycle_repos(),
            &repo_id,
            github_repo.as_deref(),
            github_api.as_deref(),
            creating.unwrap_or(false),
        )
    })
}

/// Creates a private GitHub repository for a project made in the app (after the person
/// confirmed) and makes it the project's remote. Refused for cloned projects and while the
/// project is busy. No token, a refused request or a lost connection is not an error: the
/// outcome says what happened and nothing changes. Once the repository exists this never
/// fails: when it cannot be linked the outcome says so (`linked` is false). When the project
/// was linked to another repository, the issue cache and the ticks of its issues are cleared
/// after the new link is saved.
#[tauri::command]
pub async fn create_project_github_repo(
    app: AppHandle,
    state: State<'_, AppState>,
    cycle_id: String,
    github: GithubRepoRequestDto,
) -> IpcResult<GithubOutcomeDto> {
    // Refuse before anything is sent: a busy or cloned project must not get a repository.
    // The recorder is asked first, with nothing locked.
    let active = state.recorder.meeting_id();
    state.with_store_ipc(|store| {
        precheck_create_in(store, &state.cycle_repos(), &cycle_id, active.as_deref()).map(|_| ())
    })?;
    let attempt = tauri::async_runtime::spawn_blocking(move || {
        attempt_create(&Credentials, DEFAULT_API, HttpClient::new(), &github)
    })
    .await
    .map_err(|e| background_task_error(&e))?;
    let created = match &attempt {
        Attempt::Created { repo, .. } => Some(repo.clone()),
        Attempt::Fallback { .. } => None,
    };
    let active = state.recorder.meeting_id();
    // Lock order of the application: store, then settings. The old issue state goes only after
    // the settings were saved, still under the store lock.
    let result = state.with_store_ipc(|store| {
        let (mut outcome, clear) = state.update_settings(|settings| {
            apply_create_in(settings, store, &cycle_id, active.as_deref(), attempt)
        })?;
        if let Some(after) = clear {
            append_warning(&mut outcome, clear_with_warning(store, &after));
        }
        Ok(outcome)
    });
    let outcome = match (result, created) {
        (Ok(outcome), _) => outcome,
        // The repository exists on GitHub: say so instead of failing.
        (Err(e), Some(repo)) => created_not_linked(&repo, &e.message),
        (Err(e), None) => return Err(e),
    };
    let _ = app.emit(EVENT_CYCLES, ());
    Ok(outcome)
}

#[cfg(test)]
mod tests;
