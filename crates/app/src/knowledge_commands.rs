//! IPC commands of the project knowledge base (`ui/src/ipc/types.ts`, `Knowledge*`).
//!
//! Sources, preview, scan, deletion and the search model work; the summary and the questions
//! answer `not_implemented` until that code exists. Scan progress is the `knowledge-progress`
//! event, the answer to a question the `knowledge-ask` event.
//!
//! Nothing here logs or reports a path or the content of a file.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{LazyLock, Mutex, PoisonError};
use std::time::Duration;

use knowledge::paths;
use knowledge::runner::{watched, Block, Progress, Slot};
use knowledge::sources::{Protected, Source, SourceError, SourceKind, Sources};
use knowledge::state::Knowledge;
use queue::worker::{self, KbOp, WorkerEvent};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tauri::{AppHandle, Emitter, Manager, State};

use crate::ipc::{background_task_error, IpcError, IpcResult};
use crate::processing::{JobState, JobView, SearchModelStatus};
use crate::state::AppState;

/// Progress of a scan.
const EVENT_PROGRESS: &str = "knowledge-progress";

/// How often a running operation looks whether it has to make way.
const WATCH_EVERY: Duration = Duration::from_millis(500);

/// The longest a whole scan may take: the first one of a large folder computes vectors for
/// many hours. A worker that stops reporting is still ended by the idle watchdog.
const SCAN_TIMEOUT: Duration = Duration::from_secs(72 * 3600);

/// The last counts of each index, shown when they cannot be read right now.
static LAST_INDEX: LazyLock<Mutex<HashMap<PathBuf, Index>>> = LazyLock::new(Mutex::default);

fn not_implemented<T>() -> IpcResult<T> {
    Err(IpcError::new(
        "not_implemented",
        "the project knowledge base is not available yet",
    ))
}

macro_rules! stubs {
    ($($name:ident($($arg:ident: $type:ty),*);)*) => {
        $(
            #[tauri::command]
            pub async fn $name($($arg: $type),*) -> IpcResult<serde_json::Value> {
                $(let _ = $arg;)*
                not_implemented()
            }
        )*
    };
}

stubs! {
    knowledge_brief(cycle_id: String);
    knowledge_save_brief(cycle_id: String, corrections: String);
    knowledge_ask(cycle_id: String, ask_id: String, question: String);
    knowledge_cancel_ask(ask_id: String);
}

// ----- what the user interface gets -------------------------------------------------------------

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceView {
    id: String,
    path: String,
    kind: SourceKind,
    index_only: bool,
    exclude: Vec<String>,
    available: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all(serialize = "camelCase"))]
pub struct Index {
    files: u64,
    chunks: u64,
    embedded_chunks: u64,
    last_scan_unix_ms: Option<u64>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Overview {
    cycle_id: String,
    sources: Vec<SourceView>,
    index: Option<Index>,
    scan: Option<Progress>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all(serialize = "camelCase"))]
pub struct Preview {
    files: u64,
    bytes: u64,
    pages: u64,
    estimated_seconds: Option<u64>,
    skipped: Vec<SkippedCount>,
    warnings: Vec<String>,
}

#[derive(Debug, Serialize, Deserialize)]
struct SkippedCount {
    reason: String,
    count: u64,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all(serialize = "camelCase"))]
pub struct SkippedFile {
    source_id: String,
    file: String,
    reason: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct ScanEvent {
    cycle_id: String,
    state: &'static str,
    scan: Option<Progress>,
    error: Option<&'static str>,
}

// ----- errors -----------------------------------------------------------------------------------

fn kb_code(message: &str) -> &'static str {
    worker::KB_ERROR_CODES
        .into_iter()
        .find(|code| *code == message)
        .unwrap_or("internal")
}

fn kb_failure(code: &'static str) -> IpcError {
    let message = match code {
        "gpu_busy" => "wait until the recording or the processing has finished",
        "environment_not_ready" => "the processing environment is not ready",
        "newer_database" => "the knowledge base was written by a newer version",
        _ => "the knowledge base operation failed",
    };
    IpcError::new(code, message)
}

fn source_failure(error: SourceError) -> IpcError {
    let code = match error {
        SourceError::Invalid(_) | SourceError::Unusable { .. } => "invalid",
        SourceError::Duplicate => "duplicate",
        SourceError::NotFound => "not_found",
        SourceError::Newer => "newer_database",
        SourceError::Corrupt => "internal",
        SourceError::Io(_) => "io",
    };
    IpcError::new(code, error.to_string())
}

// ----- making way -------------------------------------------------------------------------------

/// What a scan has to make way for. A job that waits for an idle graphics card, is paused or
/// scheduled for later does not count; the one that runs or is next does.
///
/// A scan uses the processor only. An operation that uses the graphics card (summary,
/// questions) must not take this rule over: a waiting job is still there and wants the card.
fn block_of(recording: bool, jobs: &[JobView], environment_update: bool) -> Option<Block> {
    let active = jobs.iter().any(|j| {
        j.state == JobState::Running || (j.state == JobState::Queued && j.queue_position == Some(1))
    });
    if recording {
        Some(Block::Recording)
    } else if active {
        Some(Block::Processing)
    } else {
        environment_update.then_some(Block::EnvironmentUpdate)
    }
}

fn blocked(app: &AppHandle, env_dir: &Path) -> Option<Block> {
    let state = app.state::<AppState>();
    let recording = state.recorder.is_recording();
    // A queue that cannot be read is taken to be busy.
    let Ok(queue) = state.processing().queue_state() else {
        return Some(Block::Processing);
    };
    block_of(
        recording,
        &queue.jobs,
        queue::environment::env_updating(env_dir),
    )
}

/// What a preview or a status has to make way for.
fn reader_block(removing: bool, recording: bool, environment_update: bool) -> Option<Block> {
    if removing {
        Some(Block::Removal)
    } else if recording {
        Some(Block::Recording)
    } else {
        environment_update.then_some(Block::EnvironmentUpdate)
    }
}

// ----- helpers ----------------------------------------------------------------------------------

async fn blocking<T: Send + 'static>(
    app: AppHandle,
    f: impl FnOnce(&AppHandle, &AppState) -> IpcResult<T> + Send + 'static,
) -> IpcResult<T> {
    tauri::async_runtime::spawn_blocking(move || f(&app, &app.state::<AppState>()))
        .await
        .map_err(|e| background_task_error(&e))?
}

fn project_exists(state: &AppState, cycle_id: &str) -> IpcResult<()> {
    crate::cycles::locate(&state.cycle_repos(), cycle_id)?
        .map(|_| ())
        .ok_or_else(|| IpcError::new("not_found", "no such project"))
}

/// Where recordings go unless the settings name another folder (as in `AppState::open`).
fn default_recordings(app: &AppHandle) -> IpcResult<PathBuf> {
    if let Some(dir) = std::env::var_os("BBB_DATA_DIR") {
        return Ok(PathBuf::from(dir).join("recordings"));
    }
    let documents = app
        .path()
        .document_dir()
        .map_err(|_| IpcError::new("internal", "the documents folder cannot be found"))?;
    Ok(documents.join("BlahBlahBot").join("recordings"))
}

/// Every recordings folder to keep out: the current, the default and the earlier ones. Without
/// knowing the current one nothing is read.
fn recordings_folders(
    knowledge: &Knowledge,
    current: IpcResult<PathBuf>,
    default: IpcResult<PathBuf>,
) -> IpcResult<Vec<PathBuf>> {
    knowledge
        .remember_recordings(&[current?, default?])
        .map_err(source_failure)
}

fn protected(app: &AppHandle, state: &AppState) -> IpcResult<Protected> {
    let var = |name: &str| std::env::var_os(name).map(PathBuf::from);
    let mut refused: Vec<PathBuf> = [var("SystemRoot"), var("APPDATA"), var("ProgramData")]
        .into_iter()
        .flatten()
        .collect();
    // The whole `AppData` folder, with `Local` and `LocalLow`.
    refused.extend(var("LOCALAPPDATA").and_then(|p| p.parent().map(Path::to_path_buf)));
    refused.push(state.data_dir().to_path_buf());
    refused.extend(state.knowledge().root().parent().map(Path::to_path_buf));
    Ok(Protected {
        refused,
        left_out: recordings_folders(
            state.knowledge(),
            state.recordings_root(),
            default_recordings(app),
        )?,
    })
}

/// One short `kb` operation that only reads; stopped when the knowledge base is deleted, the
/// environment has to be updated or `recording` says so.
fn run_reading(
    state: &AppState,
    cycle_id: &str,
    op: KbOp,
    request: &Value,
    recording: impl Fn() -> bool + Send + Sync,
    on_event: impl FnMut(&str, &Value),
) -> IpcResult<()> {
    let knowledge = state.knowledge();
    let project = knowledge.project(cycle_id);
    let _read = project.read();
    let cfg = state.processing().worker_config();
    let cancel = AtomicBool::new(false);
    let mut on_event = on_event;
    let (result, block) = watched(
        &cancel,
        || {
            reader_block(
                project.removing(),
                recording(),
                queue::environment::env_updating(&cfg.env_dir),
            )
        },
        WATCH_EVERY,
        || {
            worker::run_kb(
                None,
                &cfg,
                op,
                request,
                &paths::requests_dir(knowledge.root()),
                &cancel,
                |event| {
                    if let WorkerEvent::Kb { kind, data } = event {
                        on_event(kind, data);
                    }
                },
            )
        },
    );
    match result {
        Ok(true) => Ok(()),
        Ok(false) => Err(kb_failure(block.map_or("internal", Block::code))),
        Err(e) => Err(kb_failure(kb_code(&e.message))),
    }
}

fn parse<T: for<'de> Deserialize<'de>>(data: &Value) -> IpcResult<T> {
    T::deserialize(data).map_err(|_| kb_failure("internal"))
}

/// The counts of the index; `None` without one.
fn read_index(state: &AppState, cycle_id: &str, dir: &Path) -> IpcResult<Option<Index>> {
    let last = || LAST_INDEX.lock().unwrap_or_else(PoisonError::into_inner);
    if !dir.join(paths::INDEX_FILE).is_file() {
        last().remove(dir);
        return Ok(None);
    }
    let mut found = None;
    let request = json!({ "kb_dir": dir });
    let run = run_reading(
        state,
        cycle_id,
        KbOp::Status,
        &request,
        || false,
        |kind, data| {
            if kind == "status" {
                found = parse::<Index>(data).ok();
            }
        },
    );
    match run {
        Err(e) if e.code == "newer_database" => Err(e),
        // The sources are still shown.
        _ => Ok(match found {
            Some(index) => {
                last().insert(dir.to_path_buf(), index);
                Some(index)
            }
            None => last().get(dir).copied(),
        }),
    }
}

fn overview(state: &AppState, cycle_id: &str, sources: Sources) -> IpcResult<Overview> {
    let knowledge = state.knowledge();
    let dir = knowledge.project_dir(cycle_id).map_err(source_failure)?;
    Ok(Overview {
        cycle_id: cycle_id.to_string(),
        sources: sources
            .sources
            .into_iter()
            .map(|s| SourceView {
                available: Path::new(&s.path).exists(),
                id: s.id,
                path: s.path,
                kind: s.kind,
                index_only: s.index_only,
                exclude: s.exclude,
            })
            .collect(),
        index: read_index(state, cycle_id, &dir)?,
        scan: knowledge.scans().progress(cycle_id),
    })
}

fn request_sources(app: &AppHandle, state: &AppState, cycle_id: &str) -> IpcResult<Vec<Source>> {
    let protected = protected(app, state)?;
    state
        .knowledge()
        .sources(cycle_id)
        .and_then(|s| s.for_request(&protected))
        .map_err(source_failure)
}

fn scan_config(mut cfg: worker::WorkerConfig) -> worker::WorkerConfig {
    cfg.step_timeout = SCAN_TIMEOUT;
    cfg
}

/// The scan itself, from its first event to its last. The slot is released before the last
/// one, so that a scan can be started again at once.
fn run_scan(
    slot: Slot,
    cycle_id: &str,
    blocked: impl Fn() -> Option<Block> + Send,
    every: Duration,
    run: impl FnOnce(&AtomicBool, &mut dyn FnMut(&WorkerEvent)) -> Result<bool, queue::RunError>,
    mut emit: impl FnMut(ScanEvent),
) {
    let event = |state, scan, error| ScanEvent {
        cycle_id: cycle_id.to_string(),
        state,
        scan,
        error,
    };
    let start = Progress {
        phase: knowledge::runner::Phase::Words,
        done: 0,
        total: 0,
    };
    slot.set_progress(start);
    emit(event("running", Some(start), None));
    let (result, block) = watched(slot.cancel_flag(), blocked, every, || {
        run(slot.cancel_flag(), &mut |worker_event| {
            let WorkerEvent::Kb { kind, data } = worker_event else {
                return;
            };
            if kind != "progress" {
                return;
            }
            if let Ok(progress) = Progress::deserialize(data) {
                slot.set_progress(progress);
                emit(event("running", Some(progress), None));
            }
        })
    });
    drop(slot);
    emit(match result {
        Ok(true) => event("done", None, None),
        Ok(false) => event("cancelled", None, block.map(Block::code)),
        Err(e) => {
            let code = kb_code(&e.message);
            tracing::warn!(code, "a scan failed");
            event("failed", None, Some(code))
        }
    });
}

// ----- commands ---------------------------------------------------------------------------------

#[tauri::command]
pub async fn knowledge_overview(app: AppHandle, cycle_id: String) -> IpcResult<Overview> {
    blocking(app, move |_, state| {
        let sources = state
            .knowledge()
            .sources(&cycle_id)
            .map_err(source_failure)?;
        overview(state, &cycle_id, sources)
    })
    .await
}

#[tauri::command]
pub async fn knowledge_add_source(
    app: AppHandle,
    cycle_id: String,
    path: String,
    kind: String,
) -> IpcResult<Overview> {
    blocking(app, move |app, state| {
        let kind = SourceKind::parse(&kind)
            .ok_or_else(|| IpcError::new("invalid", "unknown kind of source"))?;
        project_exists(state, &cycle_id)?;
        let protected = protected(app, state)?;
        let sources = state
            .knowledge()
            .edit_sources(&cycle_id, |s| s.add(Path::new(&path), kind, &protected))
            .map_err(source_failure)?;
        overview(state, &cycle_id, sources)
    })
    .await
}

/// Takes effect in the index with the next scan.
#[tauri::command]
pub async fn knowledge_remove_source(
    app: AppHandle,
    cycle_id: String,
    source_id: String,
) -> IpcResult<Overview> {
    blocking(app, move |_, state| {
        let sources = state
            .knowledge()
            .edit_sources(&cycle_id, |s| {
                s.remove(&source_id);
                Ok(())
            })
            .map_err(source_failure)?;
        overview(state, &cycle_id, sources)
    })
    .await
}

/// Takes effect in the index with the next scan.
#[tauri::command]
pub async fn knowledge_update_source(
    app: AppHandle,
    cycle_id: String,
    source_id: String,
    index_only: bool,
    exclude: Vec<String>,
) -> IpcResult<Overview> {
    blocking(app, move |_, state| {
        let sources = state
            .knowledge()
            .edit_sources(&cycle_id, |s| s.update(&source_id, index_only, &exclude))
            .map_err(source_failure)?;
        overview(state, &cycle_id, sources)
    })
    .await
}

#[tauri::command]
pub async fn knowledge_preview(app: AppHandle, cycle_id: String) -> IpcResult<Preview> {
    blocking(app, move |app, state| {
        let slot = state
            .knowledge()
            .previews()
            .begin(&cycle_id)
            .ok_or_else(|| IpcError::new("busy", "a preview is already running"))?;
        let sources = request_sources(app, state, &cycle_id)?;
        if sources.is_empty() {
            return Ok(Preview::default());
        }
        let dir = state
            .knowledge()
            .project_dir(&cycle_id)
            .map_err(source_failure)?;
        let request = json!({ "kb_dir": dir, "sources": sources });
        let mut preview = None;
        run_reading(
            state,
            &cycle_id,
            KbOp::Preview,
            &request,
            || state.recorder.is_recording(),
            |kind, data| {
                if kind == "preview" {
                    preview = Some(parse::<Preview>(data));
                }
            },
        )?;
        drop(slot);
        preview.unwrap_or_else(|| Err(kb_failure("internal")))
    })
    .await
}

/// Starts the scan, or resumes one that was stopped.
#[tauri::command]
pub async fn knowledge_start_scan(app: AppHandle, cycle_id: String) -> IpcResult<()> {
    blocking(app, move |app, state| {
        project_exists(state, &cycle_id)?;
        let cfg = scan_config(state.processing().worker_config());
        if let Some(block) = blocked(app, &cfg.env_dir) {
            return Err(kb_failure(block.code()));
        }
        let knowledge = state.knowledge().clone();
        // Claimed before the sources are read, so that a removal cannot come in between.
        let slot = knowledge
            .scans()
            .begin(&cycle_id)
            .ok_or_else(|| IpcError::new("busy", "a scan is already running"))?;
        let sources = request_sources(app, state, &cycle_id)?;
        if sources.is_empty() {
            return Err(IpcError::new("invalid", "add a folder or a file first"));
        }
        let dir = knowledge.project_dir(&cycle_id).map_err(source_failure)?;
        let request = json!({ "kb_dir": dir, "sources": sources });
        let app = app.clone();
        std::thread::Builder::new()
            .name("knowledge-scan".into())
            .spawn(move || {
                let requests = paths::requests_dir(knowledge.root());
                run_scan(
                    slot,
                    &cycle_id,
                    || blocked(&app, &cfg.env_dir),
                    WATCH_EVERY,
                    |cancel, on_event| {
                        worker::run_kb(
                            None,
                            &cfg,
                            KbOp::Scan,
                            &request,
                            &requests,
                            cancel,
                            on_event,
                        )
                    },
                    |event| {
                        if let Err(e) = app.emit(EVENT_PROGRESS, event) {
                            tracing::warn!(error = %e, "could not emit the scan progress");
                        }
                    },
                );
            })
            .map(|_| ())
            .map_err(|_| IpcError::new("internal", "could not start the scan"))
    })
    .await
}

#[tauri::command]
pub fn knowledge_cancel_scan(state: State<'_, AppState>, cycle_id: String) -> IpcResult<()> {
    state.knowledge().scans().cancel(&cycle_id);
    Ok(())
}

#[tauri::command]
pub async fn knowledge_skipped_files(
    app: AppHandle,
    cycle_id: String,
) -> IpcResult<Vec<SkippedFile>> {
    blocking(app, move |_, state| {
        let dir = state
            .knowledge()
            .project_dir(&cycle_id)
            .map_err(source_failure)?;
        if !dir.join(paths::INDEX_FILE).is_file() {
            return Ok(Vec::new());
        }
        #[derive(Deserialize)]
        struct Batch {
            files: Vec<SkippedFile>,
        }
        let mut files = Vec::new();
        let request = json!({ "kb_dir": dir });
        run_reading(
            state,
            &cycle_id,
            KbOp::Status,
            &request,
            || false,
            |kind, data| {
                if kind == "skipped" {
                    if let Ok(batch) = parse::<Batch>(data) {
                        files.extend(batch.files);
                    }
                }
            },
        )?;
        Ok(files)
    })
    .await
}

#[tauri::command]
pub async fn knowledge_delete(app: AppHandle, cycle_id: String) -> IpcResult<()> {
    blocking(app, move |_, state| {
        state.knowledge().delete(&cycle_id).map_err(|e| match e {
            SourceError::Io(kind) => IpcError::new(
                "io",
                format!("the knowledge base could not be deleted: {kind}"),
            ),
            other => source_failure(other),
        })
    })
    .await
}

#[tauri::command]
pub async fn knowledge_model_status(state: State<'_, AppState>) -> IpcResult<SearchModelStatus> {
    Ok(state.processing().search_model_status())
}

#[tauri::command]
pub fn knowledge_download_model(state: State<'_, AppState>) -> IpcResult<()> {
    state.processing().download_search_model()
}

#[tauri::command]
pub fn knowledge_cancel_model_download(state: State<'_, AppState>) -> IpcResult<()> {
    state.processing().cancel_search_model_download()
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::Ordering;

    use knowledge::runner::Scans;

    use super::*;

    fn job(state: JobState, queue_position: Option<u32>) -> JobView {
        JobView {
            meeting_id: "m".into(),
            title: "m".into(),
            project_name: None,
            state,
            progress: 0.0,
            waiting_reason: None,
            queue_position,
            scheduled_unix_ms: None,
            eta_seconds: None,
            finished_unix_ms: None,
            stages: Vec::new(),
        }
    }

    #[test]
    fn a_scan_makes_way_for_recording_running_jobs_and_updates() {
        assert_eq!(block_of(true, &[], false), Some(Block::Recording));
        for active in [
            job(JobState::Running, Some(1)),
            job(JobState::Queued, Some(1)),
        ] {
            assert_eq!(block_of(false, &[active], false), Some(Block::Processing));
        }
        // Waiting for an idle card, behind such a job, scheduled, paused or over.
        let idle = [
            job(JobState::Waiting, Some(1)),
            job(JobState::Queued, Some(2)),
            job(JobState::Queued, None),
            job(JobState::Paused, None),
            job(JobState::Done, None),
        ];
        assert_eq!(block_of(false, &idle, false), None);
        assert_eq!(block_of(false, &idle, true), Some(Block::EnvironmentUpdate));
    }

    #[test]
    fn a_preview_makes_way_for_a_removal_and_a_recording() {
        assert_eq!(reader_block(true, true, true), Some(Block::Removal));
        assert_eq!(reader_block(false, true, true), Some(Block::Recording));
        assert_eq!(
            reader_block(false, false, true),
            Some(Block::EnvironmentUpdate)
        );
        assert_eq!(reader_block(false, false, false), None);
    }

    #[test]
    fn earlier_and_default_recordings_stay_out_and_unread_settings_are_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let kb = Knowledge::new(dir.path());
        let path = |p: &str| Ok(PathBuf::from(p));
        recordings_folders(&kb, path("first"), path("default")).unwrap();
        let all = recordings_folders(&kb, path("second"), path("default")).unwrap();
        assert_eq!(all, ["first", "default", "second"].map(PathBuf::from));
        let unread = Err(IpcError::new("internal", "settings lock poisoned"));
        assert!(recordings_folders(&kb, unread, path("default")).is_err());
    }

    #[test]
    fn a_scan_may_take_longer_than_a_processing_step() {
        const { assert!(SCAN_TIMEOUT.as_secs() > 6 * 3600) };
    }

    fn scan(
        blocked: impl Fn() -> Option<Block> + Send,
        run: impl FnOnce(&AtomicBool, &mut dyn FnMut(&WorkerEvent)) -> Result<bool, queue::RunError>,
    ) -> (Scans, Vec<Value>) {
        let scans = Scans::default();
        let slot = scans.begin("a").unwrap();
        let mut events = Vec::new();
        run_scan(slot, "a", blocked, Duration::from_millis(5), run, |e| {
            events.push(serde_json::to_value(e).unwrap());
        });
        (scans, events)
    }

    #[test]
    fn a_scan_reports_its_progress_and_frees_the_project() {
        let (scans, events) = scan(
            || None,
            |_, on_event| {
                on_event(&WorkerEvent::Kb {
                    kind: "progress".into(),
                    data: json!({ "phase": "meaning", "done": 1, "total": 2 }),
                });
                Ok(true)
            },
        );
        assert_eq!(
            events[1],
            json!({ "cycleId": "a", "state": "running", "error": null,
                    "scan": { "phase": "meaning", "done": 1, "total": 2 } })
        );
        assert_eq!(events[2]["state"], "done");
        assert!(scans.begin("a").is_some());
    }

    #[test]
    fn a_recording_stops_the_scan_with_a_reason_and_a_failure_keeps_only_the_code() {
        let (scans, events) = scan(
            || Some(Block::Recording),
            |cancel, _| {
                while !cancel.load(Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Ok(false)
            },
        );
        assert_eq!(events[1]["state"], "cancelled");
        assert_eq!(events[1]["error"], "gpu_busy");
        assert!(scans.begin("a").is_some());

        let (_, events) = scan(
            || None,
            |_, _| Err(queue::RunError::new("C:/private/file.txt broke")),
        );
        assert_eq!(events[1]["state"], "failed");
        assert_eq!(events[1]["error"], "internal");
    }
}
