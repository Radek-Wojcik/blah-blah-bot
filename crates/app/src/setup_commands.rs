//! IPC commands of the setup: the readiness report, detection of `llama-server`, GGUF files,
//! path checks, the processing environment and the first-run flag. The logic is in
//! [`crate::setup`]; this module gathers the facts from the machine and the application.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use queue::worker::{self, JobOptions};
use store::LlmKind;
use tauri::State;

use crate::downloads::{
    self, DownloadError, DownloadPhase, CUDART_ZIP, GEMMA_12B_Q4_K_M, LLAMA_CPP_ZIP,
};
use crate::ipc::{IpcError, IpcResult};
use crate::processing::{BusyGuard, Processing};
use crate::secrets;
use crate::setup::{
    self, DetectEnv, GgufFile, JobNeeds, LlamaResolution, PathCheck, PathKind, PathProblem, Probe,
    SetupItem, SetupPhase, SetupProgressEvent, SetupStatus, SetupTask, UvSyncOutcome,
};
use crate::state::AppState;
use crate::uv_progress::UvStage;

/// Collects the facts about this machine. `probe_llama` also runs `llama-server --version`.
/// Asking the worker which models are cached starts a Python process, so call this off the
/// main thread.
pub(crate) fn gather(
    p: &Processing,
    probe_llama: bool,
) -> (crate::processing::ProcessingSettings, Probe) {
    gather_with(p, probe_llama, true)
}

fn gather_with(
    p: &Processing,
    probe_llama: bool,
    probe_models: bool,
) -> (crate::processing::ProcessingSettings, Probe) {
    let s = p.settings_snapshot();
    let env = DetectEnv::from_process();
    let cfg = p.worker_config();

    let uv = setup::resolve_uv(&s.uv_path, p.resource_dir(), env.path_var.as_deref());
    let worker_dir = if cfg.worker_dir.is_absolute() {
        setup::validate_path(PathKind::WorkerDir, &cfg.worker_dir.to_string_lossy())
    } else {
        Err(PathProblem::new(
            "path_not_found",
            "no worker folder was found next to the application",
        ))
    };
    let env_working = p.env_busy().load(Ordering::SeqCst);
    let models_working = p.models_busy();
    let models_active_keys = p.models_active_keys();
    let llama_working = p.llama_busy().load(Ordering::SeqCst);
    let llm_working = p.llm_busy().load(Ordering::SeqCst);

    let ((env_ready, models), env_updating) = queue::environment::settled(
        || queue::environment::env_updating(p.env_dir()),
        || {
            let env_ready = setup::env_ready(p.env_dir());
            let models = (probe_models
                && env_ready
                && uv.is_ok()
                && worker_dir.is_ok()
                && !env_working
                && !models_working)
                .then(|| worker::model_status(&cfg).ok())
                .flatten()
                .map(|v| v.into_iter().collect::<HashMap<_, _>>());
            (env_ready, models)
        },
    );

    let llama = setup::resolve_llama(&s.llama_server_path, &env);
    let llama_version = match (&llama, probe_llama && !llama_working) {
        (LlamaResolution::Configured(path) | LlamaResolution::Detected(path), true) => {
            Some(setup::probe_llama_version(path, setup::VERSION_TIMEOUT))
        }
        _ => None,
    };
    let model_path = s.llm.managed.model_path.trim();
    let llm_model =
        (!model_path.is_empty()).then(|| setup::validate_path(PathKind::LlmModel, model_path));
    let legacy_venv_notice = setup::legacy_venv_migration_notice(
        p.roaming_data_dir(),
        p.local_data_dir(),
        p.env_dir(),
        s.legacy_venv_notice_dismissed,
    );

    let probe = Probe {
        uv,
        worker_dir,
        env_ready,
        env_working,
        env_updating,
        env_outdated: false,
        models,
        models_working,
        models_active_keys,
        hf_token_set: secrets::get(secrets::HF_TOKEN).is_some(),
        llama,
        llama_working,
        llama_version,
        llama_candidates: setup::detect_llama_candidates(&s.llama_server_path, &env),
        llm_model,
        llm_working,
        legacy_venv_notice,
    };
    (s, probe)
}

/// The readiness report of the whole setup.
pub(crate) fn status_of(p: &Processing) -> SetupStatus {
    let (settings, mut probe) = gather(p, true);
    let cfg = p.worker_config();
    probe.env_outdated = cfg.managed_python
        && probe.env_ready
        && !probe.env_working
        && !probe.env_updating
        && probe.uv.is_ok()
        && probe.worker_dir.is_ok()
        && worker::environment_outdated(&cfg);
    setup::build_status(&settings, &probe)
}

/// Work that uses the environment waits while it is updated, so the update does not block it.
fn accept_env_update(probe: &mut Probe) {
    if !probe.env_updating {
        return;
    }
    probe.env_updating = false;
    probe.env_working = false;
    probe.env_ready = true;
    // They could not be checked; the job does that itself.
    probe.models.get_or_insert_with(|| {
        ["whisper-turbo", "diarization", "vision"]
            .map(|key| (key.to_string(), true))
            .into()
    });
}

/// The IPC error for an item that blocks processing: the code of the item, its message and its
/// suggested fix in one text.
pub(crate) fn blocker_error(item: &SetupItem) -> IpcError {
    let text = match &item.fix_hint {
        Some(hint) => format!("{} {hint}", item.message),
        None => item.message.clone(),
    };
    IpcError::new(item.code.unwrap_or("setup_incomplete"), text)
}

/// Converts the first blocking item of `status` for a processing job into the IPC error shown
/// to the user.
pub(crate) fn check_readiness_for_queue(status: &SetupStatus, needs: &JobNeeds) -> IpcResult<()> {
    match setup::first_blocker(status, needs) {
        Some(item) => Err(blocker_error(item)),
        None => Ok(()),
    }
}

/// Converts a worker-environment blocker in `status` into the same IPC error as
/// [`check_readiness_for_queue`], for commands that invoke the worker directly (recording import).
pub(crate) fn check_readiness_for_import(status: &SetupStatus) -> IpcResult<()> {
    match setup::worker_env_blocker(status) {
        Some(item) => Err(blocker_error(item)),
        None => Ok(()),
    }
}

/// Refuses to process a meeting while something it needs is missing, with the message of the
/// setup instead of an error from deep inside the worker. `job` is the job as it will be
/// created.
pub(crate) fn ensure_ready(state: &AppState, meeting_id: &str, job: &JobOptions) -> IpcResult<()> {
    let p = state.processing();
    let settings = p.settings_snapshot();
    let (has_screenshots, has_cycle) = {
        let details = state.with_store(|s| s.get_meeting(meeting_id))?;
        let cycle = state.with_store(|s| s.get_report_settings(meeting_id))?;
        (
            details.is_some_and(|d| !d.screenshots.is_empty()),
            cycle.and_then(|r| r.cycle_id).is_some(),
        )
    };
    let needs = JobNeeds {
        vision: settings.describe_screenshots
            && !settings.skip_screenshot_analysis
            && has_screenshots,
        llm_local: job.llm.as_ref().is_some_and(|l| l.kind == LlmKind::Managed),
        llm_missing: has_cycle && job.llm.is_none() && !settings.skip_reports,
    };
    let (settings, mut probe) = gather(p, needs.vision || needs.llm_local);
    accept_env_update(&mut probe);
    let status = setup::build_status(&settings, &probe);
    check_readiness_for_queue(&status, &needs)
}

/// Refuses to import a recording while the worker environment is missing, invalid, or still
/// being prepared, with the exact same readiness message as [`ensure_ready`].
pub(crate) fn ensure_import_ready(p: &Processing) -> IpcResult<()> {
    let (settings, mut probe) = gather_with(p, false, false);
    accept_env_update(&mut probe);
    let status = setup::build_status(&settings, &probe);
    check_readiness_for_import(&status)
}

/// Async: the report asks the worker which models are cached and may run `llama-server
/// --version`, both of which start a process.
#[tauri::command]
pub async fn setup_status(state: State<'_, AppState>) -> IpcResult<SetupStatus> {
    Ok(status_of(state.processing()))
}

/// The `llama-server` programs found on this machine (the configured one first). Only
/// detection: nothing is downloaded or run.
#[tauri::command]
pub async fn detect_llama_server(state: State<'_, AppState>) -> IpcResult<Vec<String>> {
    let configured = state.processing().settings_snapshot().llama_server_path;
    Ok(
        setup::detect_llama_candidates(&configured, &DetectEnv::from_process())
            .into_iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect(),
    )
}

fn push_local_dir(dirs: &mut Vec<PathBuf>, candidate: PathBuf) {
    if setup::is_local_dir(&candidate) && !dirs.contains(&candidate) {
        dirs.push(candidate);
    }
}

fn default_model_dir_groups(
    downloads: PathBuf,
    app_models: PathBuf,
    env_dir: Option<std::ffi::OsString>,
    models_dir: &str,
    env: &DetectEnv,
) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let mut priority = Vec::new();
    push_local_dir(&mut priority, downloads);
    push_local_dir(&mut priority, app_models);
    if let Some(env_dir) = env_dir {
        push_local_dir(&mut priority, PathBuf::from(env_dir));
    }
    if !models_dir.trim().is_empty() {
        push_local_dir(&mut priority, PathBuf::from(models_dir.trim()));
    }
    let mut common = Vec::new();
    for d in setup::common_model_dirs(models_dir, env) {
        if !priority.contains(&d) && !common.contains(&d) {
            common.push(d);
        }
    }
    (priority, common)
}

struct ModelScanGuard {
    processing: Arc<Processing>,
    token: Arc<AtomicBool>,
}

impl Drop for ModelScanGuard {
    fn drop(&mut self) {
        self.processing.finish_model_scan(&self.token);
    }
}

/// GGUF files below `dir`, or, without a folder, in the usual model folders across all fixed
/// local drives followed by a bounded-depth walk of fixed drive roots. Language models come
/// first; a `mmproj-*` file is marked as a vision projector. Runs off the main thread, is
/// cancellable via [`cancel_model_scan`], and emits `model-scan-progress` events.
#[tauri::command]
pub async fn find_gguf_models(
    state: State<'_, AppState>,
    dir: Option<String>,
) -> IpcResult<Vec<GgufFile>> {
    let processing = state.processing().clone();
    match dir.as_deref().map(str::trim).filter(|d| !d.is_empty()) {
        Some(d) => {
            let path = setup::validate_path(PathKind::ModelsDir, d)
                .map_err(|p| IpcError::new(p.code, p.message))?;
            if !path.is_dir() {
                return Err(IpcError::new(
                    "path_not_found",
                    format!("models folder: nothing exists at {d}"),
                ));
            }
            let cancel = processing.begin_model_scan();
            tauri::async_runtime::spawn_blocking(move || {
                let _guard = ModelScanGuard {
                    processing: processing.clone(),
                    token: cancel.clone(),
                };
                setup::find_gguf_in_dir_cancellable(&path, &cancel, |progress| {
                    if !cancel.load(Ordering::Relaxed) {
                        processing.emit_model_scan_progress(progress);
                    }
                })
            })
            .await
            .map_err(|e| IpcError::new("scan_failed", format!("models folder scan failed: {e}")))
        }
        None => {
            let cancel = processing.begin_model_scan();
            let models_dir = processing.settings_snapshot().models_dir;
            let downloads_dir = processing.downloads_dir();
            let app_models_dir = processing.local_data_dir().join("models");
            let env_dir = std::env::var_os("BBB_MODELS_DIR");
            tauri::async_runtime::spawn_blocking(move || {
                let _guard = ModelScanGuard {
                    processing: processing.clone(),
                    token: cancel.clone(),
                };
                if cancel.load(Ordering::Relaxed) {
                    return Vec::new();
                }
                let env = DetectEnv::from_process();
                if cancel.load(Ordering::Relaxed) {
                    return Vec::new();
                }
                let (priority, common) = default_model_dir_groups(
                    downloads_dir,
                    app_models_dir,
                    env_dir,
                    &models_dir,
                    &env,
                );
                if cancel.load(Ordering::Relaxed) {
                    return Vec::new();
                }
                let drive_roots = setup::ordered_drive_roots(&env);
                if cancel.load(Ordering::Relaxed) {
                    return Vec::new();
                }
                setup::find_gguf_all_drives_cancellable(
                    &priority,
                    &common,
                    &drive_roots,
                    &cancel,
                    |progress| {
                        if !cancel.load(Ordering::Relaxed) {
                            processing.emit_model_scan_progress(progress);
                        }
                    },
                )
            })
            .await
            .map_err(|e| IpcError::new("scan_failed", format!("models folder scan failed: {e}")))
        }
    }
}

/// Cancels an active model-file scan started by [`find_gguf_models`].
#[tauri::command]
pub fn cancel_model_scan(state: State<'_, AppState>) {
    state.processing().cancel_model_scan();
}

/// Checks a path the user typed or chose before it is saved. Reads only.
#[tauri::command]
pub fn check_setup_path(kind: PathKind, path: String) -> PathCheck {
    setup::validate_path(kind, &path).into()
}

/// Minimum interval between progress events emitted during a file download.
const DOWNLOAD_EVENT_THROTTLE: Duration = Duration::from_millis(200);

/// Creates or updates the processing environment (`uv sync --frozen`) in the background and
/// reports it with `setup-progress` events. Needs the network on the first run (several GB).
/// Running it again continues an interrupted or cancelled run.
#[tauri::command]
pub fn prepare_worker_env(state: State<'_, AppState>) -> IpcResult<()> {
    let processing: Arc<Processing> = state.processing().clone();
    let settings = processing.settings_snapshot();
    let cfg = processing.worker_config();
    let uv = setup::resolve_uv(
        &settings.uv_path,
        processing.resource_dir(),
        std::env::var_os("PATH").as_deref(),
    )
    .map_err(|p| {
        IpcError::new(
            setup::CODE_WORKER_ENV,
            format!("uv is not available: {}", p.message),
        )
    })?;
    if !cfg.worker_dir.is_absolute() {
        return Err(IpcError::new(
            setup::CODE_WORKER_ENV,
            "no worker folder was found next to the application; set it in Settings > Processing",
        ));
    }
    let worker_dir = setup::validate_path(PathKind::WorkerDir, &cfg.worker_dir.to_string_lossy())
        .map_err(|p| IpcError::new(setup::CODE_WORKER_ENV, p.message))?;
    if processing.env_busy().swap(true, Ordering::SeqCst) {
        return Err(IpcError::new(
            "busy",
            "the environment is already being prepared",
        ));
    }
    let busy_guard = BusyGuard::new(processing.env_busy());
    // The sync needs the environment to itself; the draft is fetched again when it is done.
    processing.stop_draft_download();
    let cancel = processing.env_cancel().clone();
    cancel.store(false, Ordering::SeqCst);
    let env_dir = processing.env_dir().to_path_buf();
    let uv_cache_dir = processing.uv_cache_dir().to_path_buf();
    let uv_python_dir = processing.uv_python_dir();
    let diag_log_dir = crate::logging::log_dir().map(PathBuf::from);
    let spawned = std::thread::Builder::new()
        .name("worker-env".into())
        .spawn(move || {
            let started = Instant::now();
            processing.emit_setup_event(SetupProgressEvent {
                task: SetupTask::UvSync,
                phase: SetupPhase::Started,
                downloaded_bytes: None,
                total_bytes: None,
                elapsed_secs: 0,
                message: "Checking what needs to be installed".to_string(),
                stage: Some(UvStage::Planning),
                ..Default::default()
            });
            let result = setup::run_uv_sync_with_dirs(
                &uv,
                &worker_dir,
                &env_dir,
                &uv_cache_dir,
                Some(&uv_python_dir),
                cfg.managed_python,
                diag_log_dir.as_deref(),
                &cancel,
                |update| {
                    processing.emit_setup_event(SetupProgressEvent {
                        task: SetupTask::UvSync,
                        phase: SetupPhase::Progress,
                        downloaded_bytes: update.downloaded_bytes,
                        total_bytes: update.total_bytes,
                        elapsed_secs: update.elapsed_secs,
                        message: update.message,
                        stage: update.stage,
                        percent: update.percent,
                        items_done: update.items_done,
                        items_total: update.items_total,
                        detail: update.detail,
                    });
                },
            );
            let elapsed_secs = started.elapsed().as_secs();
            // Clear busy BEFORE emitting the terminal event so an immediate Retry is not refused.
            drop(busy_guard);
            match result {
                Ok(UvSyncOutcome::Done) => {
                    processing.emit_setup_event(SetupProgressEvent {
                        task: SetupTask::UvSync,
                        phase: SetupPhase::Done,
                        downloaded_bytes: None,
                        total_bytes: None,
                        elapsed_secs,
                        message: "The processing environment is ready".to_string(),
                        ..Default::default()
                    });
                    processing.auto_download_draft();
                }
                Ok(UvSyncOutcome::Cancelled) => {
                    processing.emit_setup_event(SetupProgressEvent {
                        task: SetupTask::UvSync,
                        phase: SetupPhase::Cancelled,
                        downloaded_bytes: None,
                        total_bytes: None,
                        elapsed_secs,
                        message: "Environment preparation was cancelled; you can resume later"
                            .to_string(),
                        ..Default::default()
                    });
                }
                Err(e) => {
                    tracing::error!(error = %e, "preparing the processing environment failed");
                    processing.emit_setup_event(SetupProgressEvent {
                        task: SetupTask::UvSync,
                        phase: SetupPhase::Failed,
                        downloaded_bytes: None,
                        total_bytes: None,
                        elapsed_secs,
                        message: e,
                        ..Default::default()
                    });
                }
            }
        });
    if spawned.is_err() {
        return Err(IpcError::new("internal", "could not start the set-up"));
    }
    Ok(())
}

/// Cancels any running setup task (environment preparation or pinned download).
#[tauri::command]
pub fn cancel_setup_task(state: State<'_, AppState>) {
    state.processing().cancel_setup_tasks();
}

/// Updates `settings` to use the downloaded managed GGUF model and enables reports.
pub(crate) fn apply_downloaded_language_model(
    settings: &mut crate::processing::ProcessingSettings,
    model_path: &std::path::Path,
) {
    settings.llm.managed.model_path = model_path.to_string_lossy().into_owned();
    settings.llm.default_kind = LlmKind::Managed;
    settings.skip_reports = false;
}

/// Downloads the pinned `llama-server` and CUDA runtime archives into Local AppData, extracts
/// them safely, persists the `llama-server.exe` path, and emits `setup-progress` events.
/// Resumes from `.part` files on retry.
#[tauri::command]
pub fn download_llama_server(state: State<'_, AppState>) -> IpcResult<()> {
    let processing: Arc<Processing> = state.processing().clone();
    if processing.llama_busy().swap(true, Ordering::SeqCst) {
        return Err(IpcError::new(
            "busy",
            "llama-server is already being downloaded",
        ));
    }
    let busy_guard = BusyGuard::new(processing.llama_busy());
    let cancel = processing.llama_cancel().clone();
    cancel.store(false, Ordering::SeqCst);
    let download_dir = processing.downloads_dir();
    let extract_dir = processing.llama_server_dir();
    let spawned = std::thread::Builder::new()
        .name("download-llama-server".into())
        .spawn(move || {
            let started = Instant::now();
            let total_bytes = LLAMA_CPP_ZIP.size + CUDART_ZIP.size;
            processing.emit_setup_event(SetupProgressEvent {
                task: SetupTask::LlamaServer,
                phase: SetupPhase::Started,
                downloaded_bytes: Some(0),
                total_bytes: Some(total_bytes),
                elapsed_secs: 0,
                message: "Starting llama-server download".to_string(),
                ..Default::default()
            });

            let pins = [
                (&LLAMA_CPP_ZIP, 0u64, "Downloading llama-server"),
                (&CUDART_ZIP, LLAMA_CPP_ZIP.size, "Downloading CUDA runtime"),
            ];
            let mut archive_paths: Vec<PathBuf> = Vec::with_capacity(pins.len());
            let mut outcome: Result<(), DownloadError> = Ok(());
            for (pin, offset, label) in pins {
                let mut last_emit = Instant::now()
                    .checked_sub(DOWNLOAD_EVENT_THROTTLE)
                    .unwrap_or_else(Instant::now);
                let res = downloads::download_pin(pin, &download_dir, &cancel, |p| {
                    let phase = match p.phase {
                        DownloadPhase::Progress => SetupPhase::Progress,
                        DownloadPhase::Verifying => SetupPhase::Verifying,
                    };
                    if phase == SetupPhase::Progress
                        && last_emit.elapsed() < DOWNLOAD_EVENT_THROTTLE
                    {
                        return;
                    }
                    last_emit = Instant::now();
                    let message = if phase == SetupPhase::Verifying {
                        format!("Verifying {}", pin.file_name)
                    } else {
                        label.to_string()
                    };
                    processing.emit_setup_event(SetupProgressEvent {
                        task: SetupTask::LlamaServer,
                        phase,
                        downloaded_bytes: Some(offset + p.downloaded_bytes),
                        total_bytes: Some(total_bytes),
                        elapsed_secs: started.elapsed().as_secs(),
                        message,
                        ..Default::default()
                    });
                });
                match res {
                    Ok(path) => archive_paths.push(path),
                    Err(err) => {
                        outcome = Err(err);
                        break;
                    }
                }
            }

            if outcome.is_ok() {
                if cancel.load(Ordering::SeqCst) {
                    outcome = Err(DownloadError::Cancelled);
                } else {
                    processing.emit_setup_event(SetupProgressEvent {
                        task: SetupTask::LlamaServer,
                        phase: SetupPhase::Verifying,
                        downloaded_bytes: Some(total_bytes),
                        total_bytes: Some(total_bytes),
                        elapsed_secs: started.elapsed().as_secs(),
                        message: "Extracting llama-server archives".to_string(),
                        ..Default::default()
                    });
                    outcome = downloads::extract_archives_atomic(
                        &archive_paths,
                        &extract_dir,
                        downloads::MAX_UNPACKED_BYTES,
                        &cancel,
                    );
                }
            }

            if outcome.is_ok() {
                match downloads::rename_managed_llama(&extract_dir) {
                    Some(exe_path) => {
                        if let Err(e) = processing.set_llama_server_path(&exe_path) {
                            outcome = Err(DownloadError::Failed(format!(
                                "could not save llama-server path: {}",
                                e.message
                            )));
                        }
                    }
                    None => {
                        outcome = Err(DownloadError::Failed(
                            "llama-server.exe was not found in the extracted archive".to_string(),
                        ));
                    }
                }
            }

            let elapsed_secs = started.elapsed().as_secs();
            // Clear busy BEFORE emitting the terminal event so an immediate Retry is not refused.
            drop(busy_guard);
            match outcome {
                Ok(()) => {
                    processing.emit_setup_event(SetupProgressEvent {
                        task: SetupTask::LlamaServer,
                        phase: SetupPhase::Done,
                        downloaded_bytes: Some(total_bytes),
                        total_bytes: Some(total_bytes),
                        elapsed_secs,
                        message: "llama-server is ready".to_string(),
                        ..Default::default()
                    });
                }
                Err(DownloadError::Cancelled) => {
                    processing.emit_setup_event(SetupProgressEvent {
                        task: SetupTask::LlamaServer,
                        phase: SetupPhase::Cancelled,
                        downloaded_bytes: None,
                        total_bytes: Some(total_bytes),
                        elapsed_secs,
                        message: "llama-server download was cancelled; you can resume later"
                            .to_string(),
                        ..Default::default()
                    });
                }
                Err(DownloadError::Failed(msg)) => {
                    tracing::error!(error = %msg, "llama-server download failed");
                    processing.emit_setup_event(SetupProgressEvent {
                        task: SetupTask::LlamaServer,
                        phase: SetupPhase::Failed,
                        downloaded_bytes: None,
                        total_bytes: Some(total_bytes),
                        elapsed_secs,
                        message: msg,
                        ..Default::default()
                    });
                }
            }
        });
    if spawned.is_err() {
        return Err(IpcError::new(
            "internal",
            "could not start the llama-server download",
        ));
    }
    Ok(())
}

/// Downloads the pinned default language model (Gemma 4 12B Q4_K_M GGUF) into Local AppData,
/// saves it as the configured managed model, and emits `setup-progress` events. Resumes from
/// `.part` on retry.
#[tauri::command]
pub fn download_language_model(state: State<'_, AppState>) -> IpcResult<()> {
    let processing: Arc<Processing> = state.processing().clone();
    if processing.llm_busy().swap(true, Ordering::SeqCst) {
        return Err(IpcError::new(
            "busy",
            "the language model is already being downloaded",
        ));
    }
    let busy_guard = BusyGuard::new(processing.llm_busy());
    let cancel = processing.llm_cancel().clone();
    cancel.store(false, Ordering::SeqCst);
    let download_dir = processing.downloads_dir();
    let spawned = std::thread::Builder::new()
        .name("download-language-model".into())
        .spawn(move || {
            let started = Instant::now();
            let total_bytes = GEMMA_12B_Q4_K_M.size;
            processing.emit_setup_event(SetupProgressEvent {
                task: SetupTask::LanguageModel,
                phase: SetupPhase::Started,
                downloaded_bytes: Some(0),
                total_bytes: Some(total_bytes),
                elapsed_secs: 0,
                message: "Starting language model download".to_string(),
                ..Default::default()
            });

            let mut last_emit = Instant::now()
                .checked_sub(DOWNLOAD_EVENT_THROTTLE)
                .unwrap_or_else(Instant::now);
            let res = downloads::download_pin(&GEMMA_12B_Q4_K_M, &download_dir, &cancel, |p| {
                let phase = match p.phase {
                    DownloadPhase::Progress => SetupPhase::Progress,
                    DownloadPhase::Verifying => SetupPhase::Verifying,
                };
                if phase == SetupPhase::Progress && last_emit.elapsed() < DOWNLOAD_EVENT_THROTTLE {
                    return;
                }
                last_emit = Instant::now();
                let message = if phase == SetupPhase::Verifying {
                    format!("Verifying {}", GEMMA_12B_Q4_K_M.file_name)
                } else {
                    "Downloading language model".to_string()
                };
                processing.emit_setup_event(SetupProgressEvent {
                    task: SetupTask::LanguageModel,
                    phase,
                    downloaded_bytes: Some(p.downloaded_bytes),
                    total_bytes: p.total_bytes,
                    elapsed_secs: p.elapsed_secs,
                    message,
                    ..Default::default()
                });
            });

            let outcome: Result<(), DownloadError> = match res {
                Ok(final_path) => processing
                    .modify_settings(|s| apply_downloaded_language_model(s, &final_path))
                    .map_err(|e| {
                        DownloadError::Failed(format!(
                            "could not save language model path: {}",
                            e.message
                        ))
                    }),
                Err(err) => Err(err),
            };

            let elapsed_secs = started.elapsed().as_secs();
            // Clear busy BEFORE emitting the terminal event so an immediate Retry is not refused.
            drop(busy_guard);
            match outcome {
                Ok(()) => {
                    processing.emit_setup_event(SetupProgressEvent {
                        task: SetupTask::LanguageModel,
                        phase: SetupPhase::Done,
                        downloaded_bytes: Some(total_bytes),
                        total_bytes: Some(total_bytes),
                        elapsed_secs,
                        message: "Language model downloaded and configured".to_string(),
                        ..Default::default()
                    });
                    processing.auto_download_draft();
                }
                Err(DownloadError::Cancelled) => {
                    processing.emit_setup_event(SetupProgressEvent {
                        task: SetupTask::LanguageModel,
                        phase: SetupPhase::Cancelled,
                        downloaded_bytes: None,
                        total_bytes: Some(total_bytes),
                        elapsed_secs,
                        message: "Language model download was cancelled; you can resume later"
                            .to_string(),
                        ..Default::default()
                    });
                }
                Err(DownloadError::Failed(msg)) => {
                    tracing::error!(error = %msg, "language model download failed");
                    processing.emit_setup_event(SetupProgressEvent {
                        task: SetupTask::LanguageModel,
                        phase: SetupPhase::Failed,
                        downloaded_bytes: None,
                        total_bytes: Some(total_bytes),
                        elapsed_secs,
                        message: msg,
                        ..Default::default()
                    });
                }
            }
        });
    if spawned.is_err() {
        return Err(IpcError::new(
            "internal",
            "could not start the language model download",
        ));
    }
    Ok(())
}

/// Marks the first-run setup as completed (`done: true`) or to be shown again (`false`).
#[tauri::command]
pub fn set_first_run_done(state: State<'_, AppState>, done: bool) -> IpcResult<()> {
    state.processing().set_first_run_done(done)
}

/// Dismisses the one-time notice about a legacy Roaming `worker-venv` folder.
#[tauri::command]
pub fn dismiss_legacy_venv_notice(state: State<'_, AppState>) -> IpcResult<()> {
    state.processing().dismiss_legacy_venv_notice()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::processing::ProcessingSettings;

    #[test]
    fn import_and_queue_readiness_produce_the_same_error_when_worker_env_is_not_ready() {
        let settings = ProcessingSettings::default();
        let needs = JobNeeds {
            vision: false,
            llm_local: false,
            llm_missing: false,
        };

        // 1. Missing uv
        let mut p_no_uv = Probe::empty();
        p_no_uv.worker_dir = Ok(PathBuf::from("C:/app/worker"));
        let st = setup::build_status(&settings, &p_no_uv);
        let q_err = check_readiness_for_queue(&st, &needs).unwrap_err();
        let i_err = check_readiness_for_import(&st).unwrap_err();
        assert_eq!(i_err.code, q_err.code);
        assert_eq!(i_err.message, q_err.message);
        assert_eq!(i_err.code, setup::CODE_WORKER_ENV);

        // 2. Missing worker folder
        let mut p_no_worker = Probe::empty();
        p_no_worker.uv = Ok(PathBuf::from("C:/app/bin/uv.exe"));
        let st = setup::build_status(&settings, &p_no_worker);
        let q_err = check_readiness_for_queue(&st, &needs).unwrap_err();
        let i_err = check_readiness_for_import(&st).unwrap_err();
        assert_eq!(i_err.code, q_err.code);
        assert_eq!(i_err.message, q_err.message);

        // 3. Worker env not created yet
        let mut p_no_env = Probe::empty();
        p_no_env.uv = Ok(PathBuf::from("C:/app/bin/uv.exe"));
        p_no_env.worker_dir = Ok(PathBuf::from("C:/app/worker"));
        p_no_env.env_ready = false;
        let st = setup::build_status(&settings, &p_no_env);
        let q_err = check_readiness_for_queue(&st, &needs).unwrap_err();
        let i_err = check_readiness_for_import(&st).unwrap_err();
        assert_eq!(i_err.code, q_err.code);
        assert_eq!(i_err.message, q_err.message);
        assert!(i_err.message.contains("has not been created yet"));

        // 4. Worker env currently being prepared
        let mut p_working = p_no_env;
        p_working.env_working = true;
        let st = setup::build_status(&settings, &p_working);
        let q_err = check_readiness_for_queue(&st, &needs).unwrap_err();
        let i_err = check_readiness_for_import(&st).unwrap_err();
        assert_eq!(i_err.code, q_err.code);
        assert_eq!(i_err.message, q_err.message);
    }

    #[test]
    fn an_environment_update_does_not_refuse_work() {
        let settings = ProcessingSettings::default();
        let mut probe = Probe::empty();
        probe.uv = Ok(PathBuf::from("uv"));
        probe.worker_dir = Ok(PathBuf::from("worker"));
        probe.env_updating = true;
        probe.env_working = true;
        let blocked = setup::build_status(&settings, &probe);
        assert!(check_readiness_for_import(&blocked).is_err());
        accept_env_update(&mut probe);
        let status = setup::build_status(&settings, &probe);
        check_readiness_for_import(&status).unwrap();
        assert!(status
            .items
            .iter()
            .filter(|i| i.key.starts_with("model:"))
            .all(|i| i.state == setup::ItemState::Ok));
    }

    #[test]
    fn apply_downloaded_language_model_sets_path_kind_and_enables_reports() {
        let mut settings = ProcessingSettings::default();
        settings.llm.default_kind = LlmKind::External;
        settings.skip_reports = true;

        let path = PathBuf::from("C:/local/downloads/gemma-4-12B-it-Q4_K_M.gguf");
        apply_downloaded_language_model(&mut settings, &path);

        assert_eq!(
            settings.llm.managed.model_path,
            "C:/local/downloads/gemma-4-12B-it-Q4_K_M.gguf"
        );
        assert_eq!(settings.llm.default_kind, LlmKind::Managed);
        assert!(!settings.skip_reports);
    }

    #[test]
    fn default_model_dirs_prioritizes_app_folders_then_env_then_common_and_deduplicates() {
        let base = test_tmp::TestDir::new("setup-commands-model-dirs");
        let downloads = base.path().join("downloads");
        let app_models = base.path().join("models");
        let env_models = base.path().join("env-models");
        let settings_models = base.path().join("settings-models");
        let home = base.path().join("home");
        let user_models = home.join("Models");
        let user_docs = home.join("Documents");
        for dir in [
            &downloads,
            &app_models,
            &env_models,
            &settings_models,
            &user_models,
            &user_docs,
        ] {
            std::fs::create_dir_all(dir).unwrap();
        }
        let env = DetectEnv {
            user_profile: Some(home.clone()),
            ..DetectEnv::default()
        };

        let (priority, common) = default_model_dir_groups(
            downloads.clone(),
            app_models.clone(),
            Some(env_models.as_os_str().to_os_string()),
            &settings_models.to_string_lossy(),
            &env,
        );
        assert_eq!(
            priority,
            vec![
                downloads.clone(),
                app_models.clone(),
                env_models,
                settings_models,
            ]
        );
        assert_eq!(
            common,
            vec![user_models.clone(), user_docs.clone(), home.clone()]
        );

        // Duplicate BBB_MODELS_DIR equal to downloads is not added twice, and UNC paths are ignored.
        let (dedup_priority, dedup_common) = default_model_dir_groups(
            downloads.clone(),
            base.path().join("missing-models"),
            Some(downloads.as_os_str().to_os_string()),
            r"\\server\share\models",
            &env,
        );
        assert_eq!(dedup_priority, vec![downloads]);
        assert_eq!(dedup_common, vec![user_models, user_docs, home]);
    }
}
