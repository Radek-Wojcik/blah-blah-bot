//! IPC commands of the project knowledge base (`ui/src/ipc/types.ts`, `Knowledge*`).
//!
//! Scan progress is the `knowledge-progress` event, the answer to a question the
//! `knowledge-ask` event.
//!
//! A scan reads with the processor and makes way for a recording and for the job that runs or
//! is next. The summary and the questions use the graphics card: they also make way for a job
//! that waits for the card or is queued behind another one, so that no job is starved.
//!
//! Nothing here logs or reports a path or the content of a file.

use std::cell::Cell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::Duration;

use knowledge::runner::{watched, Block, Card, Progress, Scans, Slot};
use knowledge::sources::{self, Protected, Source, SourceError, SourceKind, Sources};
use knowledge::state::Knowledge;
use knowledge::{brief, paths};
use queue::worker::{self, KbOp, Secret, WorkerEvent};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use store::LlmKind;
use tauri::{AppHandle, Emitter, Manager, State};

use crate::ipc::{background_task_error, IpcError, IpcResult};
use crate::llm::{self, LlmSettings};
use crate::processing::{JobState, JobView, SearchModelStatus};
use crate::state::AppState;
use crate::{knowledge_meetings, local_export, secrets};

/// Progress of a scan.
const EVENT_PROGRESS: &str = "knowledge-progress";

/// The stages of an answer.
const EVENT_ASK: &str = "knowledge-ask";

/// The longest one question may take, loading the models included.
const ASK_TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// The longest question, as in `schemas/knowledge-request.schema.json`.
const MAX_QUESTION: usize = 2000;

/// The questions being answered, by ask id, with their flags.
static ASKS: LazyLock<Mutex<HashMap<String, Arc<AskFlags>>>> = LazyLock::new(Mutex::default);

/// Why a question stops.
#[derive(Debug, Default)]
struct AskFlags {
    /// The owner has cancelled it: nothing more is said about it.
    cancelled: AtomicBool,
    /// Stops its worker on the graphics card: cancelled, or it has to make way.
    stop: Arc<AtomicBool>,
}

/// How often a running operation looks whether it has to make way.
const WATCH_EVERY: Duration = Duration::from_millis(500);

/// The longest a whole scan may take: the first one of a large folder computes vectors for
/// many hours. A worker that stops reporting is still ended by the idle watchdog.
const SCAN_TIMEOUT: Duration = Duration::from_secs(72 * 3600);

/// The last counts of each index, shown when they cannot be read right now.
static LAST_INDEX: LazyLock<Mutex<HashMap<PathBuf, Index>>> = LazyLock::new(Mutex::default);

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

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Brief {
    generated: Option<String>,
    /// There is a summary, but it holds text of a meeting that has since been deleted or
    /// changed, so it is not shown.
    stale: bool,
    corrections: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct AskEvent {
    ask_id: String,
    cycle_id: String,
    #[serde(flatten)]
    stage: AskStage,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "stage", rename_all = "snake_case")]
enum AskStage {
    Searching,
    Passages { passages: Value },
    Answer { answer: Value },
    Failed { error: &'static str },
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
        "index_busy" => "the knowledge base is busy; try again in a moment",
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
        SourceError::Busy => "busy",
        SourceError::NotFound => "not_found",
        SourceError::Newer => "newer_database",
        SourceError::Corrupt => "internal",
        SourceError::Io(_) => "io",
    };
    IpcError::new(code, error.to_string())
}

// ----- making way -------------------------------------------------------------------------------

/// What the summary and the questions have to make way for: every job that wants the card now,
/// also one that waits for it to be free or is queued behind another. A job that is paused or
/// scheduled for later does not count.
fn gpu_block_of(recording: bool, jobs: &[JobView], environment_update: bool) -> Option<Block> {
    let wanted = jobs.iter().any(|j| {
        matches!(j.state, JobState::Running | JobState::Waiting)
            || (j.state == JobState::Queued && j.queue_position.is_some())
    });
    if recording {
        Some(Block::Recording)
    } else if wanted {
        Some(Block::Processing)
    } else {
        environment_update.then_some(Block::EnvironmentUpdate)
    }
}

/// What a scan has to make way for. A job that waits for an idle graphics card, is paused or
/// scheduled for later does not count; the one that runs or is next does.
///
/// A scan uses the processor only; what uses the graphics card follows [`gpu_block_of`].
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

type Rule = fn(bool, &[JobView], bool) -> Option<Block>;

fn blocked(app: &AppHandle, env_dir: &Path, rule: Rule) -> Option<Block> {
    let state = app.state::<AppState>();
    let recording = state.recorder.is_recording();
    // A queue that cannot be read is taken to be busy.
    let Ok(queue) = state.processing().queue_state() else {
        return Some(Block::Processing);
    };
    rule(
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

pub(crate) fn protected(app: &AppHandle, state: &AppState) -> IpcResult<Protected> {
    Ok(Protected {
        refused: refused_folders(state),
        left_out: recordings_folders(
            state.knowledge(),
            state.recordings_root(),
            default_recordings(app),
        )?,
    })
}

/// The Windows folder, application data and the folders of this application.
pub(crate) fn refused_folders(state: &AppState) -> Vec<PathBuf> {
    let var = |name: &str| std::env::var_os(name).map(PathBuf::from);
    let mut refused: Vec<PathBuf> = [var("SystemRoot"), var("APPDATA"), var("ProgramData")]
        .into_iter()
        .flatten()
        .collect();
    // The whole `AppData` folder, with `Local` and `LocalLow`.
    refused.extend(var("LOCALAPPDATA").and_then(|p| p.parent().map(Path::to_path_buf)));
    refused.push(state.data_dir().to_path_buf());
    refused.extend(state.knowledge().root().parent().map(Path::to_path_buf));
    refused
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
    let mut sources = state
        .knowledge()
        .sources(cycle_id)
        .and_then(|s| s.for_request(&protected))
        .map_err(source_failure)?;
    sources::leave_out_exports(&mut sources, &export_folders(state)?);
    Ok(sources)
}

/// Every folder the meetings are or were saved to.
fn export_folders(state: &AppState) -> IpcResult<Vec<PathBuf>> {
    let mut folders = state.save_folders()?;
    folders.push(local_export::default_local_save_dir(state.data_dir()));
    Ok(folders)
}

/// The sources as a question sees them, so that a removed or excluded file is not quoted
/// before the next scan. Unlike [`request_sources`], a source that cannot be used any more
/// does not stop the question.
fn listed_sources(
    state: &AppState,
    cycle_id: &str,
    protected: &Protected,
) -> IpcResult<Vec<Source>> {
    let listed = state
        .knowledge()
        .sources(cycle_id)
        .map_err(source_failure)?
        .sources;
    Ok(as_asked(listed, &export_folders(state)?, protected))
}

/// The listed sources without the exports of meetings and the recordings folders: what was
/// indexed there earlier is not quoted either.
fn as_asked(mut listed: Vec<Source>, exports: &[PathBuf], protected: &Protected) -> Vec<Source> {
    sources::leave_out_exports(&mut listed, exports);
    sources::leave_out_protected(&mut listed, protected);
    listed
}

fn scan_config(mut cfg: worker::WorkerConfig) -> worker::WorkerConfig {
    cfg.step_timeout = SCAN_TIMEOUT;
    cfg
}

/// The settings of the language model as a request carries them, and the key of an external
/// server. What cannot be used is left to the worker to refuse, so that a question still finds
/// its passages: `model_missing` without a model file, `llm_not_local` for anything else.
fn llm_request(
    settings: &LlmSettings,
    key: impl Fn(&str) -> Option<String>,
) -> (Value, Option<Secret>) {
    let kind = settings.default_kind;
    match settings.options_for(kind) {
        Ok(options) if options.kind != LlmKind::Cloud => {
            let mut llm = json!({ "kind": options.kind.as_str() });
            for (name, value) in [
                ("model_path", options.model_path.clone().map(Value::from)),
                ("ctx", options.ctx.map(Value::from)),
                ("base_url", options.base_url.clone().map(Value::from)),
                ("model", options.model.clone().map(Value::from)),
            ] {
                if let Some(value) = value {
                    llm[name] = value;
                }
            }
            (llm, llm::key_for(&options, key))
        }
        _ if kind == LlmKind::Managed => (json!({ "kind": "managed" }), None),
        _ => (json!({ "kind": "external" }), None),
    }
}

/// The request's `llm` and a worker configuration that carries the key it needs.
fn with_llm(state: &AppState, timeout: Duration) -> (Value, worker::WorkerConfig) {
    let mut cfg = state.processing().worker_config();
    cfg.step_timeout = timeout;
    let settings = state.processing().llm_settings().unwrap_or_default();
    let (llm, key) = llm_request(&settings, secrets::get);
    cfg.llm_api_key = key;
    (llm, cfg)
}

/// The language the project is written in, when it names one.
fn language_of(state: &AppState, cycle_id: &str) -> Option<String> {
    let located = crate::cycles::locate(&state.cycle_repos(), cycle_id).ok()??;
    let output = located.entry.cycle?.languages.output;
    match serde_json::to_value(output).ok()?.as_str()? {
        language @ ("en" | "pl") => Some(language.to_string()),
        _ => None,
    }
}

/// The meetings of the project, indexed, as the ids an answer may use. Takes the read lock of
/// the project itself: never call it while holding that lock.
fn prepare(
    app: &AppHandle,
    cycle_id: &str,
    cancel: &AtomicBool,
    blocked: impl Fn() -> Option<Block> + Send,
    indexing: impl FnOnce(&knowledge::meetings::Export),
) -> Result<Vec<String>, &'static str> {
    knowledge_meetings::prepare(
        &app.state::<AppState>(),
        cycle_id,
        cancel,
        blocked,
        indexing,
    )
    .map_err(|e| kb_code(e.code))
}

/// What a scan reports until its first step does.
const SCAN_START: Progress = Progress {
    phase: knowledge::runner::Phase::Words,
    done: 0,
    total: 0,
};

/// Claims the scan of a project. It reads as running at once: the screen asks right after the
/// start, before the thread of the scan has said anything.
fn claim_scan(scans: &Scans, cycle_id: &str) -> Option<Slot> {
    let slot = scans.begin(cycle_id)?;
    slot.set_progress(SCAN_START);
    Some(slot)
}

/// One operation on the graphics card: not started, or stopped, when it has to make way. The
/// error is the code of why it did not finish.
fn on_card(
    cancel: &AtomicBool,
    blocked: impl Fn() -> Option<Block> + Send,
    every: Duration,
    run: impl FnOnce(&AtomicBool) -> Result<bool, queue::RunError>,
) -> Result<(), &'static str> {
    if let Some(block) = blocked() {
        return Err(block.code());
    }
    let (result, block) = watched(cancel, blocked, every, || run(cancel));
    match result {
        Ok(true) => Ok(()),
        // Without a reason it was stopped by whoever took the card over.
        Ok(false) => Err(block.map_or("gpu_busy", Block::code)),
        Err(e) => Err(kb_code(&e.message)),
    }
}

/// The summary at the end of a scan; `stop` is the cancel flag of the scan.
fn write_brief(
    card: &Card,
    stop: &AtomicBool,
    blocked: impl Fn() -> Option<Block> + Send + Sync,
    every: Duration,
    run: impl FnOnce(&AtomicBool) -> Result<bool, queue::RunError>,
) -> Result<(), &'static str> {
    let cancel = Arc::new(AtomicBool::new(false));
    let Some(_card) = card.try_claim(&cancel) else {
        return Err("gpu_busy");
    };
    let watch = || {
        if stop.load(Ordering::SeqCst) {
            cancel.store(true, Ordering::SeqCst);
        }
        blocked()
    };
    on_card(&cancel, watch, every, run)
}

type OnEvent<'a> = &'a mut dyn FnMut(&WorkerEvent);

/// The scan itself, from its first event to its last: the meetings, the files, the meetings
/// again (a rebuilt index has lost them) and the summary. The slot is released before the last
/// event, so that a scan can be started again at once. A summary that could not be written
/// leaves the scan `done`, with the reason as its error.
#[allow(clippy::too_many_arguments)]
fn run_scan(
    slot: Slot,
    cycle_id: &str,
    blocked: impl Fn() -> Option<Block> + Send,
    every: Duration,
    meetings: impl Fn(&AtomicBool) -> Result<Vec<String>, &'static str>,
    scan: impl FnOnce(&[String], &AtomicBool, OnEvent) -> Result<bool, queue::RunError>,
    summary: impl FnOnce(&[String], &AtomicBool, OnEvent) -> Result<(), &'static str>,
    mut emit: impl FnMut(ScanEvent),
) {
    let event = |state, scan, error| ScanEvent {
        cycle_id: cycle_id.to_string(),
        state,
        scan,
        error,
    };
    slot.set_progress(SCAN_START);
    emit(event("running", Some(SCAN_START), None));
    let cancel = slot.cancel_flag();
    let cancelled = || cancel.load(Ordering::SeqCst);
    let mut progress = |worker_event: &WorkerEvent| {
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
    };
    let (state, error) = 'scan: {
        let allowed = match meetings(cancel) {
            Ok(allowed) => allowed,
            // Stopped, by the owner or to make way: `internal` says no more than that.
            Err(code) if cancelled() => {
                break 'scan ("cancelled", Some(code).filter(|c| *c != "internal"))
            }
            Err(code) => break 'scan ("failed", Some(code)),
        };
        if cancelled() {
            break 'scan ("cancelled", None);
        }
        let (result, block) = watched(cancel, blocked, every, || {
            scan(&allowed, cancel, &mut progress)
        });
        match result {
            Ok(true) if !cancelled() => {}
            Ok(_) => break 'scan ("cancelled", block.map(Block::code)),
            Err(e) => break 'scan ("failed", Some(kb_code(&e.message))),
        }
        let allowed = match meetings(cancel) {
            Ok(allowed) => allowed,
            // Stopped, by the owner or to make way: `internal` says no more than that.
            Err(code) if cancelled() => {
                break 'scan ("cancelled", Some(code).filter(|c| *c != "internal"))
            }
            Err(code) => break 'scan ("failed", Some(code)),
        };
        if cancelled() {
            break 'scan ("cancelled", None);
        }
        let written = summary(&allowed, cancel, &mut progress);
        if cancelled() {
            ("cancelled", None)
        } else {
            ("done", written.err())
        }
    };
    if let Some(code) = error {
        tracing::warn!(code, state, "a scan did not finish all of its work");
    }
    drop(slot);
    emit(event(state, None, error));
}

/// Answers one question, from its first event to its last. Nothing more is reported once the
/// owner has cancelled it.
///
/// `run` is told with `true` to only find the passages: while a recording or a job has the
/// graphics card, they are still searched for (on the processor) before the question fails.
#[allow(clippy::too_many_arguments)]
fn run_ask(
    card: &Card,
    flags: &AskFlags,
    blocked: impl Fn() -> Option<Block> + Send + Sync,
    search_blocked: impl Fn() -> Option<Block> + Send + Sync,
    every: Duration,
    meetings: impl FnOnce(&AtomicBool) -> Result<Vec<String>, &'static str>,
    mut run: impl FnMut(&[String], bool, &AtomicBool, OnEvent) -> Result<bool, queue::RunError>,
    mut emit: impl FnMut(AskStage),
) {
    emit(AskStage::Searching);
    let found = Cell::new(false);
    let answered = Cell::new(false);
    let result = (|| {
        match blocked() {
            Some(block) if block.code() != "gpu_busy" => return Err(block.code()),
            _ => {}
        }
        let allowed = meetings(&flags.stop)?;
        let mut on_event = |worker_event: &WorkerEvent| {
            let WorkerEvent::Kb { kind, data } = worker_event else {
                return;
            };
            match kind.as_str() {
                "passages" => {
                    found.set(true);
                    emit(AskStage::Passages {
                        passages: data["passages"].clone(),
                    });
                }
                "answer" => {
                    answered.set(true);
                    emit(AskStage::Answer {
                        answer: data.clone(),
                    });
                }
                _ => {}
            }
        };
        let written = match blocked() {
            Some(block) => Err(block.code()),
            None => {
                let Some(_card) = card.take_over(&flags.stop) else {
                    return Ok(());
                };
                on_card(&flags.stop, &blocked, every, |stop| {
                    run(&allowed, false, stop, &mut on_event)
                })
            }
        };
        match written {
            Err("gpu_busy") if !found.get() && !answered.get() => {
                let stop = AtomicBool::new(false);
                let watch = || {
                    if flags.cancelled.load(Ordering::SeqCst) {
                        stop.store(true, Ordering::SeqCst);
                    }
                    search_blocked()
                };
                on_card(&stop, watch, every, |stop| {
                    run(&allowed, true, stop, &mut on_event)
                })?;
                Err("gpu_busy")
            }
            written => written,
        }?;
        if answered.get() {
            Ok(())
        } else {
            Err("internal")
        }
    })();
    match result {
        Err(error) if !answered.get() && !flags.cancelled.load(Ordering::SeqCst) => {
            tracing::warn!(code = error, "a question was not answered");
            emit(AskStage::Failed { error });
        }
        _ => {}
    }
}

/// A question that can be cancelled by its id until this is dropped.
struct Asking {
    id: String,
    flags: Arc<AskFlags>,
}

impl Asking {
    fn register(ask_id: &str) -> IpcResult<Self> {
        let mut asks = ASKS.lock().unwrap_or_else(PoisonError::into_inner);
        if asks.contains_key(ask_id) {
            return Err(IpcError::new(
                "busy",
                "this question is already being asked",
            ));
        }
        let flags = Arc::new(AskFlags::default());
        asks.insert(ask_id.to_string(), flags.clone());
        Ok(Self {
            id: ask_id.to_string(),
            flags,
        })
    }
}

impl Drop for Asking {
    fn drop(&mut self) {
        ASKS.lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.id);
    }
}

fn cancel_ask(ask_id: &str) {
    let asks = ASKS.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(flags) = asks.get(ask_id) {
        flags.cancelled.store(true, Ordering::SeqCst);
        flags.stop.store(true, Ordering::SeqCst);
    }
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

/// Starts the scan, or resumes one that was stopped. A project whose last source was removed
/// is scanned too: that is what takes the text out of its index.
#[tauri::command]
pub async fn knowledge_start_scan(app: AppHandle, cycle_id: String) -> IpcResult<()> {
    blocking(app, move |app, state| {
        project_exists(state, &cycle_id)?;
        let cfg = scan_config(state.processing().worker_config());
        if let Some(block) = blocked(app, &cfg.env_dir, block_of) {
            return Err(kb_failure(block.code()));
        }
        let knowledge = state.knowledge().clone();
        // Claimed before the sources are read, so that a removal cannot come in between.
        let slot = claim_scan(knowledge.scans(), &cycle_id)
            .ok_or_else(|| IpcError::new("busy", "a scan is already running"))?;
        let listed = knowledge.sources(&cycle_id).map_err(source_failure)?;
        let sources = request_sources(app, state, &cycle_id)?;
        let dir = knowledge.project_dir(&cycle_id).map_err(source_failure)?;
        if sources.is_empty() && !dir.join(paths::INDEX_FILE).is_file() {
            return Err(IpcError::new("invalid", "add a folder or a file first"));
        }
        let (llm, llm_cfg) = with_llm(state, SCAN_TIMEOUT);
        let mut request = json!({ "kb_dir": dir, "sources": sources });
        if let Some(language) = language_of(state, &cycle_id) {
            request["language"] = language.into();
        }
        let app = app.clone();
        std::thread::Builder::new()
            .name("knowledge-scan".into())
            .spawn(move || {
                let requests = paths::requests_dir(knowledge.root());
                // The meetings as they were last indexed: the summary may hold text that is
                // gone by the time it is written.
                let indexed = Cell::new(None);
                let kb = |cfg: &worker::WorkerConfig,
                          op,
                          request: &Value,
                          cancel: &AtomicBool,
                          on_event: OnEvent| {
                    worker::run_kb(None, cfg, op, request, &requests, cancel, on_event)
                };
                run_scan(
                    slot,
                    &cycle_id,
                    || blocked(&app, &cfg.env_dir, block_of),
                    WATCH_EVERY,
                    |cancel| {
                        let blocked = || blocked(&app, &cfg.env_dir, block_of);
                        indexed.set(None);
                        prepare(&app, &cycle_id, cancel, blocked, |export| {
                            indexed.set(Some(brief::marks(&export.ids(), export)));
                        })
                    },
                    |allowed, cancel, on_event| {
                        let mut request = request.clone();
                        request["allowed_meetings"] = json!(allowed);
                        kb(&cfg, KbOp::Scan, &request, cancel, on_event)
                    },
                    |allowed, stop, on_event| {
                        let mut request = request.clone();
                        request["allowed_meetings"] = json!(allowed);
                        request["llm"] = llm;
                        let written = write_brief(
                            knowledge.card(),
                            stop,
                            || blocked(&app, &llm_cfg.env_dir, gpu_block_of),
                            WATCH_EVERY,
                            |cancel| kb(&llm_cfg, KbOp::Brief, &request, cancel, on_event),
                        );
                        // The sources may have been changed while the scan ran.
                        if knowledge
                            .forget_brief_if_narrowed(&cycle_id, &listed)
                            .is_err()
                        {
                            tracing::warn!("could not check the summary against the sources");
                        }
                        written?;
                        if let Some(marks) = indexed.take() {
                            if brief::save_marks(&dir, &marks).is_err() {
                                tracing::warn!("could not record what the summary was made from");
                            }
                        }
                        Ok(())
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

fn read_brief(state: &AppState, cycle_id: &str) -> IpcResult<Brief> {
    let dir = state
        .knowledge()
        .project_dir(cycle_id)
        .map_err(source_failure)?;
    let mut generated = brief::generated(&dir).map_err(source_failure)?;
    let mut stale = false;
    if generated.is_some() {
        stale = brief::outdated(&dir, |ids| {
            knowledge_meetings::export(state, cycle_id).map(|export| brief::marks(ids, &export))
        })?;
    }
    if stale {
        generated = None;
    }
    Ok(Brief {
        generated,
        stale,
        corrections: brief::corrections(&dir).map_err(source_failure)?,
    })
}

#[tauri::command]
pub async fn knowledge_brief(app: AppHandle, cycle_id: String) -> IpcResult<Brief> {
    blocking(app, move |_, state| read_brief(state, &cycle_id)).await
}

#[tauri::command]
pub async fn knowledge_save_brief(
    app: AppHandle,
    cycle_id: String,
    corrections: String,
) -> IpcResult<Brief> {
    blocking(app, move |_, state| {
        project_exists(state, &cycle_id)?;
        state
            .knowledge()
            .save_corrections(&cycle_id, &corrections)
            .map_err(source_failure)?;
        read_brief(state, &cycle_id)
    })
    .await
}

/// Starts answering; the stages arrive as `knowledge-ask` events with `ask_id`.
#[tauri::command]
pub async fn knowledge_ask(
    app: AppHandle,
    cycle_id: String,
    ask_id: String,
    question: String,
) -> IpcResult<()> {
    // Before anything is awaited, so that an early cancel is not lost.
    let asking = Asking::register(&ask_id)?;
    blocking(app, move |app, state| {
        let question = question.trim().to_string();
        if question.is_empty() || question.chars().count() > MAX_QUESTION {
            return Err(IpcError::new(
                "invalid",
                "type a question of at most 2000 characters",
            ));
        }
        project_exists(state, &cycle_id)?;
        let dir = state
            .knowledge()
            .project_dir(&cycle_id)
            .map_err(source_failure)?;
        let (llm, cfg) = with_llm(state, ASK_TIMEOUT);
        let mut request = json!({ "kb_dir": dir, "question": question, "llm": llm });
        let protected = protected(app, state)?;
        request["sources"] = json!(listed_sources(state, &cycle_id, &protected)?);
        if let Some(language) = language_of(state, &cycle_id) {
            request["language"] = language.into();
        }
        let knowledge = state.knowledge().clone();
        let app = app.clone();
        std::thread::Builder::new()
            .name("knowledge-ask".into())
            .spawn(move || {
                let project = knowledge.project(&cycle_id);
                run_ask(
                    knowledge.card(),
                    &asking.flags,
                    || {
                        if project.removing() {
                            Some(Block::Removal)
                        } else {
                            blocked(&app, &cfg.env_dir, gpu_block_of)
                        }
                    },
                    || {
                        reader_block(
                            project.removing(),
                            false,
                            queue::environment::env_updating(&cfg.env_dir),
                        )
                    },
                    WATCH_EVERY,
                    // Also needed to only find the passages, so a recording does not stop it.
                    |cancel| {
                        prepare(
                            &app,
                            &cycle_id,
                            cancel,
                            || {
                                reader_block(
                                    false,
                                    false,
                                    queue::environment::env_updating(&cfg.env_dir),
                                )
                            },
                            |_| {},
                        )
                    },
                    |allowed, passages_only, cancel, on_event| {
                        request["allowed_meetings"] = json!(allowed);
                        request["passages_only"] = json!(passages_only);
                        let _read = project.read();
                        worker::run_kb(
                            None,
                            &cfg,
                            KbOp::Ask,
                            &request,
                            &paths::requests_dir(knowledge.root()),
                            cancel,
                            on_event,
                        )
                    },
                    |stage| {
                        let event = AskEvent {
                            ask_id: asking.id.clone(),
                            cycle_id: cycle_id.clone(),
                            stage,
                        };
                        if let Err(e) = app.emit(EVENT_ASK, event) {
                            tracing::warn!(error = %e, "could not emit a stage of an answer");
                        }
                    },
                );
            })
            .map(|_| ())
            .map_err(|_| IpcError::new("internal", "could not ask"))
    })
    .await
}

#[tauri::command]
pub fn knowledge_cancel_ask(ask_id: String) -> IpcResult<()> {
    cancel_ask(&ask_id);
    Ok(())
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
pub async fn knowledge_model_status(app: AppHandle) -> IpcResult<SearchModelStatus> {
    // Starts a process of the worker: not on a thread of the async runtime.
    blocking(app, |_, state| Ok(state.processing().search_model_status())).await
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
    fn a_question_does_not_quote_the_recordings_folder() {
        let dir = tempfile::tempdir().unwrap();
        let recordings = dir.path().join("recordings");
        std::fs::create_dir_all(&recordings).unwrap();
        let listed = vec![Source {
            id: "a".into(),
            path: recordings.to_string_lossy().into_owned(),
            kind: knowledge::sources::SourceKind::Folder,
            index_only: false,
            exclude: Vec::new(),
        }];
        let protected = Protected {
            refused: Vec::new(),
            left_out: vec![recordings],
        };
        assert!(as_asked(listed, &[], &protected).is_empty());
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

    #[test]
    fn work_on_the_card_makes_way_for_every_job_that_wants_it() {
        for wanting in [
            job(JobState::Running, Some(1)),
            job(JobState::Waiting, Some(1)),
            job(JobState::Queued, Some(1)),
            job(JobState::Queued, Some(2)),
        ] {
            let block = gpu_block_of(false, &[wanting], false);
            assert_eq!(block, Some(Block::Processing));
        }
        // Scheduled for later, paused or over.
        let idle = [
            job(JobState::Queued, None),
            job(JobState::Paused, None),
            job(JobState::Failed, None),
            job(JobState::Done, None),
        ];
        assert_eq!(gpu_block_of(false, &idle, false), None);
        assert_eq!(gpu_block_of(true, &idle, false), Some(Block::Recording));
        assert_eq!(
            gpu_block_of(false, &idle, true),
            Some(Block::EnvironmentUpdate)
        );
    }

    const EVERY: Duration = Duration::from_millis(5);

    fn kb_event(kind: &str, data: Value) -> WorkerEvent {
        WorkerEvent::Kb {
            kind: kind.into(),
            data,
        }
    }

    fn until_cancelled(cancel: &AtomicBool) -> Result<bool, queue::RunError> {
        let started = std::time::Instant::now();
        while !cancel.load(Ordering::SeqCst) {
            assert!(started.elapsed() < Duration::from_secs(10), "not cancelled");
            std::thread::sleep(EVERY);
        }
        Ok(false)
    }

    fn scan(
        blocked: impl Fn() -> Option<Block> + Send,
        run: impl FnOnce(&AtomicBool, OnEvent) -> Result<bool, queue::RunError>,
        summary: Result<(), &'static str>,
    ) -> (Scans, Vec<Value>, Vec<String>) {
        let scans = Scans::default();
        let slot = scans.begin("a").unwrap();
        let mut events = Vec::new();
        let calls = std::cell::RefCell::new(Vec::new());
        run_scan(
            slot,
            "a",
            blocked,
            EVERY,
            |_| {
                calls.borrow_mut().push("meetings".to_string());
                Ok(vec!["m1".into()])
            },
            |allowed, cancel, on_event| {
                calls.borrow_mut().push(format!("scan {allowed:?}"));
                run(cancel, on_event)
            },
            |allowed, _, on_event| {
                calls.borrow_mut().push(format!("brief {allowed:?}"));
                on_event(&kb_event(
                    "progress",
                    json!({ "phase": "brief", "done": 0, "total": 1 }),
                ));
                summary
            },
            |e| events.push(serde_json::to_value(e).unwrap()),
        );
        (scans, events, calls.into_inner())
    }

    #[test]
    fn a_scan_indexes_the_meetings_first_and_writes_the_summary_last() {
        let (scans, events, calls) = scan(
            || None,
            |_, on_event| {
                on_event(&kb_event(
                    "progress",
                    json!({ "phase": "meaning", "done": 1, "total": 2 }),
                ));
                Ok(true)
            },
            Ok(()),
        );
        assert_eq!(
            calls,
            ["meetings", r#"scan ["m1"]"#, "meetings", r#"brief ["m1"]"#]
        );
        assert_eq!(
            events[1],
            json!({ "cycleId": "a", "state": "running", "error": null,
                    "scan": { "phase": "meaning", "done": 1, "total": 2 } })
        );
        assert_eq!(events[2]["scan"]["phase"], "brief");
        assert_eq!(events[3]["state"], "done");
        assert_eq!(events[3]["error"], Value::Null);
        assert!(scans.begin("a").is_some());

        // The files are indexed also when the summary cannot be written.
        let (_, events, _) = scan(|| None, |_, _| Ok(true), Err("gpu_busy"));
        let last = events.last().unwrap();
        assert_eq!(
            (&last["state"], &last["error"]),
            (&json!("done"), &json!("gpu_busy"))
        );
    }

    #[test]
    fn a_recording_stops_the_scan_with_a_reason_and_a_failure_keeps_only_the_code() {
        let (scans, events, calls) = scan(
            || Some(Block::Recording),
            |cancel, _| until_cancelled(cancel),
            Ok(()),
        );
        assert_eq!(events[1]["state"], "cancelled");
        assert_eq!(events[1]["error"], "gpu_busy");
        assert_eq!(calls.len(), 2, "no summary after a stopped scan");
        assert!(scans.begin("a").is_some());

        let (_, events, _) = scan(
            || None,
            |_, _| Err(queue::RunError::new("C:/private/file.txt broke")),
            Ok(()),
        );
        assert_eq!(events[1]["state"], "failed");
        assert_eq!(events[1]["error"], "internal");
    }

    #[test]
    fn a_scan_reads_as_running_as_soon_as_it_is_claimed() {
        let scans = Scans::default();
        let _slot = claim_scan(&scans, "a").unwrap();
        assert!(scans.progress("a").is_some());
        assert!(claim_scan(&scans, "a").is_none());
    }

    #[test]
    fn a_scan_stopped_while_the_meetings_are_indexed_is_cancelled() {
        for (code, reason) in [("internal", None), ("gpu_busy", Some("gpu_busy"))] {
            let scans = Scans::default();
            let mut events = Vec::new();
            run_scan(
                scans.begin("a").unwrap(),
                "a",
                || None,
                EVERY,
                |cancel| {
                    cancel.store(true, Ordering::SeqCst);
                    Err(code)
                },
                |_, _, _| panic!("scanned"),
                |_, _, _| panic!("summarised"),
                |e| events.push((e.state, e.error)),
            );
            assert_eq!(events.last(), Some(&("cancelled", reason)));
        }
    }

    #[test]
    fn a_summary_needs_the_card_and_stops_with_the_scan() {
        let card = Card::default();
        let stop = AtomicBool::new(false);
        let never = |_: &AtomicBool| -> Result<bool, queue::RunError> { panic!("started") };
        let waiting = || gpu_block_of(false, &[job(JobState::Waiting, Some(1))], false);
        assert_eq!(
            write_brief(&card, &stop, waiting, EVERY, never),
            Err("gpu_busy")
        );
        let asking = Arc::new(AtomicBool::new(false));
        let held = card.try_claim(&asking);
        assert_eq!(
            write_brief(&card, &stop, || None, EVERY, never),
            Err("gpu_busy")
        );
        drop(held);

        // A job that gets queued while the summary is written stops it.
        let queued = AtomicBool::new(false);
        let result = write_brief(
            &card,
            &stop,
            || queued.load(Ordering::SeqCst).then_some(Block::Processing),
            EVERY,
            |cancel| {
                queued.store(true, Ordering::SeqCst);
                until_cancelled(cancel)
            },
        );
        assert_eq!(result, Err("gpu_busy"));

        let result = write_brief(
            &card,
            &stop,
            || None,
            EVERY,
            |cancel| {
                stop.store(true, Ordering::SeqCst);
                until_cancelled(cancel)
            },
        );
        assert!(result.is_err());
    }

    fn ask(
        flags: &AskFlags,
        blocked: impl Fn() -> Option<Block> + Send + Sync,
        run: impl FnMut(&[String], bool, &AtomicBool, OnEvent) -> Result<bool, queue::RunError>,
    ) -> Vec<Value> {
        let mut events = Vec::new();
        run_ask(
            &Card::default(),
            flags,
            blocked,
            || None,
            EVERY,
            |_| Ok(vec!["m1".into()]),
            run,
            |stage| {
                let event = AskEvent {
                    ask_id: "q".into(),
                    cycle_id: "a".into(),
                    stage,
                };
                events.push(serde_json::to_value(event).unwrap());
            },
        );
        events
    }

    #[test]
    fn a_question_sends_its_passages_then_the_answer() {
        let flag = AskFlags::default;
        let events = ask(
            &flag(),
            || None,
            |allowed, _, _, on_event| {
                assert_eq!(allowed, ["m1"]);
                on_event(&kb_event("passages", json!({ "passages": [] })));
                on_event(&kb_event("answer", json!({ "mark": "general" })));
                Ok(true)
            },
        );
        assert_eq!(
            events,
            [
                json!({ "askId": "q", "cycleId": "a", "stage": "searching" }),
                json!({ "askId": "q", "cycleId": "a", "stage": "passages", "passages": [] }),
                json!({ "askId": "q", "cycleId": "a", "stage": "answer",
                        "answer": { "mark": "general" } }),
            ]
        );

        let events = ask(
            &flag(),
            || None,
            |_, _, _, _| Err(queue::RunError::new("index_busy")),
        );
        assert_eq!(events[1]["error"], "index_busy");

        let events = ask(
            &flag(),
            || Some(Block::EnvironmentUpdate),
            |_, _, _, _| panic!("started"),
        );
        assert_eq!(events[1]["error"], "environment_not_ready");
    }

    #[test]
    fn a_busy_card_still_gives_the_passages() {
        let passages = |on_event: OnEvent| {
            on_event(&kb_event("passages", json!({ "passages": ["p"] })));
        };
        let stages = |events: &[Value]| {
            events
                .iter()
                .map(|e| e["stage"].as_str().unwrap().to_string())
                .collect::<Vec<_>>()
        };

        // During a recording only the search runs.
        let mut runs = Vec::new();
        let events = ask(
            &AskFlags::default(),
            || Some(Block::Recording),
            |allowed, passages_only, _, on_event| {
                assert_eq!(allowed, ["m1"]);
                runs.push(passages_only);
                passages(on_event);
                Ok(true)
            },
        );
        assert_eq!(runs, [true]);
        assert_eq!(stages(&events), ["searching", "passages", "failed"]);
        assert_eq!(events[2]["error"], "gpu_busy");

        // A job that starts before the passages are found: they are searched for again.
        let queued = AtomicBool::new(false);
        let mut runs = Vec::new();
        let events = ask(
            &AskFlags::default(),
            || queued.load(Ordering::SeqCst).then_some(Block::Processing),
            |_, passages_only, stop, on_event| {
                runs.push(passages_only);
                if !passages_only {
                    queued.store(true, Ordering::SeqCst);
                    return until_cancelled(stop);
                }
                passages(on_event);
                Ok(true)
            },
        );
        assert_eq!(runs, [false, true]);
        assert_eq!(stages(&events), ["searching", "passages", "failed"]);
    }

    #[test]
    fn nothing_is_said_about_a_cancelled_question() {
        let asking = Asking::register("cancelled-while-writing").unwrap();
        let events = ask(
            &asking.flags,
            || None,
            |_, _, stop, _| {
                cancel_ask("cancelled-while-writing");
                until_cancelled(stop)
            },
        );
        assert_eq!(events.len(), 1, "{events:?}");

        let asking = Asking::register("cancelled-while-searching").unwrap();
        let events = ask(
            &asking.flags,
            || Some(Block::Recording),
            |_, _, stop, _| {
                cancel_ask("cancelled-while-searching");
                until_cancelled(stop)
            },
        );
        assert_eq!(events.len(), 1, "{events:?}");
    }

    #[test]
    fn a_question_is_cancelled_by_its_id() {
        let asking = Asking::register("cancel-me").unwrap();
        assert!(Asking::register("cancel-me").is_err());
        cancel_ask("other");
        assert!(!asking.flags.stop.load(Ordering::SeqCst));
        cancel_ask("cancel-me");
        assert!(asking.flags.stop.load(Ordering::SeqCst));
        assert!(asking.flags.cancelled.load(Ordering::SeqCst));
        drop(asking);
        assert!(Asking::register("cancel-me").is_ok());
    }

    #[test]
    fn a_request_names_the_report_model_and_carries_no_key() {
        let mut settings = LlmSettings::default();
        assert_eq!(
            llm_request(&settings, |_| None).0,
            json!({ "kind": "managed" })
        );
        settings.managed.model_path = "C:/models/gemma.gguf".into();
        let (llm, key) = llm_request(&settings, |_| Some("secret".into()));
        assert_eq!(llm["model_path"], "C:/models/gemma.gguf");
        assert!(llm["ctx"].is_u64() && key.is_none());

        settings.default_kind = LlmKind::External;
        settings.external.base_url = "http://127.0.0.1:8080/v1".into();
        settings.external.model = "local".into();
        let (llm, key) = llm_request(&settings, |_| Some("secret".into()));
        assert_eq!(
            llm,
            json!({ "kind": "external", "base_url": "http://127.0.0.1:8080/v1", "model": "local" })
        );
        assert!(key.is_some());
    }
}
