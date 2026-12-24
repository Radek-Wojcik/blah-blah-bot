//! Running the Python worker: environment bootstrap with `uv`, one process per stage,
//! progress events from its output, timeout and process-tree kill.

use std::ffi::OsString;
use std::fmt;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use store::{LlmChoice, LlmKind, MeetingDetails, MeetingState, Screenshot, Segment, Store, Track};

use crate::environment::{self, set_python_preference};
use crate::stage::Stage;
use crate::supervisor::RunError;

/// A secret that never shows up in logs or debug output. It can be read only through
/// [`Secret::expose`], which is called where the secret is handed to a child process.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(String);

impl Secret {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(<redacted>)")
    }
}

/// Name of the environment variable that carries the API key of an external or cloud
/// language model to the worker. The key is never written to the manifest.
pub const LLM_API_KEY_ENV: &str = "BBB_LLM_API_KEY";

/// How to find and run the worker.
#[derive(Clone)]
pub struct WorkerConfig {
    /// The `uv` executable.
    pub uv: PathBuf,
    /// Folder with the worker's `pyproject.toml` and `uv.lock`.
    pub worker_dir: PathBuf,
    /// Where the Python environment is created (outside the installation folder).
    pub env_dir: PathBuf,
    /// Dedicated `uv` cache folder under Local AppData (never `%TEMP%`).
    pub uv_cache_dir: Option<PathBuf>,
    /// Managed CPython folder (`UV_PYTHON_INSTALL_DIR`); must match the one used when the
    /// environment was created, so later `uv` calls never fall back to `%APPDATA%\uv\python`.
    pub uv_python_dir: Option<PathBuf>,
    /// Build the environment only from `uv`-managed CPython; `false` for a shared development
    /// environment (`BBB_WORKER_ENV_DIR`) and in tests.
    pub managed_python: bool,
    /// Cache folder for downloaded models; `None` uses the Hugging Face default cache.
    pub models_dir: Option<PathBuf>,
    /// `llama-server` executable for the managed vision model.
    pub llama_server: Option<PathBuf>,
    /// The draft model that speeds up the default language model. The worker uses it only when
    /// the file is complete and the GPU has room.
    pub llama_draft: Option<PathBuf>,
    /// Hugging Face access token for gated models; passed only through the environment.
    pub hf_token: Option<String>,
    /// A stage that runs longer than this is killed and marked failed.
    pub step_timeout: Duration,
    /// API key of the external or cloud language model, read by the application from the
    /// Windows Credential Manager. Passed only through the environment of the `extract` and
    /// `reduce` processes of those backends: not in the manifest, not in any log.
    pub llm_api_key: Option<Secret>,
}

impl fmt::Debug for WorkerConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let redact = |present: bool| if present { "Some(<redacted>)" } else { "None" };
        f.debug_struct("WorkerConfig")
            .field("uv", &self.uv)
            .field("worker_dir", &self.worker_dir)
            .field("env_dir", &self.env_dir)
            .field("uv_cache_dir", &self.uv_cache_dir)
            .field("uv_python_dir", &self.uv_python_dir)
            .field("managed_python", &self.managed_python)
            .field("models_dir", &self.models_dir)
            .field("llama_server", &self.llama_server)
            .field("llama_draft", &self.llama_draft)
            .field(
                "hf_token",
                &format_args!("{}", redact(self.hf_token.is_some())),
            )
            .field("step_timeout", &self.step_timeout)
            .field(
                "llm_api_key",
                &format_args!("{}", redact(self.llm_api_key.is_some())),
            )
            .finish()
    }
}

/// Runs a different program in place of `uv run ... python -m bbb_worker`. The step and its
/// arguments follow `args`. For tests that fake the worker with a small script.
#[derive(Debug, Clone)]
pub struct Launcher {
    pub program: PathBuf,
    pub args: Vec<OsString>,
}

/// Cache state of a managed worker model.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ModelCacheState {
    Ready,
    Older,
    #[default]
    Missing,
}

impl ModelCacheState {
    pub fn from_str_or_missing(s: &str) -> Self {
        match s {
            "ready" => Self::Ready,
            "older" => Self::Older,
            _ => Self::Missing,
        }
    }
}

/// One line of the worker's output.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum WorkerEvent {
    Progress {
        step: String,
        fraction: f64,
        #[serde(default)]
        message: String,
    },
    Done {
        step: String,
    },
    /// A duration or a resource reading of a step, for the application log. `name` is a
    /// fixed identifier of the worker, never meeting content.
    Metric {
        step: String,
        name: String,
        value: f64,
    },
    Error {
        step: String,
        message: String,
    },
    Models {
        cached: serde_json::Map<String, Value>,
        #[serde(default)]
        states: serde_json::Map<String, Value>,
    },
    /// A result or progress of a `kb` process (`schemas/knowledge-event.schema.json`).
    Kb {
        kind: String,
        data: Value,
    },
}

/// Parse one output line; anything that is not a protocol event is ignored.
pub fn parse_event(line: &str) -> Option<WorkerEvent> {
    serde_json::from_str(line.trim()).ok()
}

/// Backend of the `extract` and `reduce` stages: `options.llm` of the manifest
/// (`schemas/job-manifest.schema.json`). It holds no key.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct LlmOptions {
    pub kind: LlmKind,
    /// Managed: path to the GGUF file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_path: Option<String>,
    /// Context size in tokens (at least 2048).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ctx: Option<u32>,
    /// External and cloud: OpenAI-compatible base URL.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    /// External and cloud: model name sent in the request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Cloud runs only when this is true. It is decided from the store (see
    /// [`confirmed_for_run`]), never taken from the job options as stored.
    #[serde(default)]
    pub cloud_confirmed: bool,
}

/// Options a job was created with (stored as JSON in the job row).
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(default)]
pub struct JobOptions {
    /// `auto`, `pl` or `en`.
    pub language: String,
    /// `turbo`.
    pub asr_model: String,
    pub glossary: Vec<String>,
    pub max_speakers: Option<u32>,
    /// Base URL of an external OpenAI-compatible server for the vision step.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vision_base_url: Option<String>,
    /// Backend of `extract` and `reduce`. Without it (and without a cycle on the meeting)
    /// those stages are skipped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub llm: Option<LlmOptions>,
    /// The user chose `llm` for this job, `None` meaning "no draft": the settings of the
    /// project must not replace it. Kept with the job only, never written to the manifest.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub llm_explicit: bool,
    /// Leave the screenshots undescribed: the `vision` stage is skipped (the user turned
    /// screenshot analysis off). Written to the manifest only when set.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub skip_vision: bool,
}

impl Default for JobOptions {
    fn default() -> Self {
        Self {
            language: "auto".into(),
            asr_model: "turbo".into(),
            glossary: Vec::new(),
            max_speakers: None,
            vision_base_url: None,
            llm: None,
            llm_explicit: false,
            skip_vision: false,
        }
    }
}

impl JobOptions {
    pub fn from_json(s: &str) -> Self {
        serde_json::from_str::<Self>(s)
            .unwrap_or_default()
            .normalized()
    }

    /// Maps an ASR model that no longer exists (jobs queued before `large-v3` was removed)
    /// to `turbo`, so old queue rows and retries keep passing the manifest schema.
    pub fn normalized(mut self) -> Self {
        if self.asr_model != "turbo" {
            self.asr_model = "turbo".into();
        }
        self
    }
}

/// Host part of a URL (`https://api.example.com:443/v1` gives `api.example.com`).
pub fn url_host(url: &str) -> Option<String> {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let authority = rest.split(['/', '?', '#']).next()?;
    let authority = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let host = if let Some(v6) = authority.strip_prefix('[') {
        v6.split(']').next()?
    } else {
        authority.split(':').next()?
    };
    (!host.is_empty()).then(|| host.to_ascii_lowercase())
}

/// Whether a cloud backend may run: the store holds a confirmation for this meeting that
/// was given for the endpoint in `llm`. Other kinds need no confirmation and give `false`.
pub fn confirmed_for_run(llm: &LlmOptions, choice: Option<&LlmChoice>) -> bool {
    if llm.kind != LlmKind::Cloud {
        return false;
    }
    let Some(c) = choice else {
        return false;
    };
    if c.kind != LlmKind::Cloud || !c.cloud_confirmed {
        return false;
    }
    // A confirmation is for one host: without a recorded host, or without a host in the
    // job's address, nothing is confirmed.
    match (
        c.endpoint_host.as_deref(),
        llm.base_url.as_deref().and_then(url_host),
    ) {
        (Some(confirmed), Some(actual)) => {
            !confirmed.trim().is_empty() && confirmed.eq_ignore_ascii_case(&actual)
        }
        _ => false,
    }
}

/// The options to run a stage with: `cloud_confirmed` is taken from the store, so a value
/// in the stored job options can neither grant nor lose the confirmation.
pub fn with_store_confirmation(options: &JobOptions, choice: Option<&LlmChoice>) -> JobOptions {
    let mut out = options.clone();
    if let Some(llm) = &mut out.llm {
        llm.cloud_confirmed = confirmed_for_run(llm, choice);
    }
    out
}

/// Refuses options that would send a meeting to the cloud without confirmation.
pub fn check_llm_options(options: &JobOptions) -> Result<(), RunError> {
    match &options.llm {
        Some(l) if l.kind == LlmKind::Cloud && !l.cloud_confirmed => Err(RunError::new(
            "the cloud language model was not confirmed for this meeting",
        )),
        _ => Ok(()),
    }
}

/// The manifest the worker reads: tracks with their segments, screenshots and options.
/// Fails for a cloud backend that is not confirmed (see [`check_llm_options`]).
pub fn build_manifest(details: &MeetingDetails, options: &JobOptions) -> Result<Value, RunError> {
    build_manifest_with_continuations(details, options, &[])
}

/// Like [`build_manifest`], also including continuation start offsets when present.
pub fn build_manifest_with_continuations(
    details: &MeetingDetails,
    options: &JobOptions,
    continuations: &[f64],
) -> Result<Value, RunError> {
    check_llm_options(options)?;
    let mut options = options.clone().normalized();
    options.llm_explicit = false;
    let tracks: Vec<Value> = details
        .tracks
        .iter()
        .map(|t| {
            let mut segs: Vec<_> = details
                .segments
                .iter()
                .filter(|s| s.track == t.name)
                .collect();
            segs.sort_by_key(|s| s.segment);
            json!({
                "name": t.name,
                "source": t.source,
                "offset_ms": t.offset_ms,
                "segments": segs.iter().map(|s| s.file.clone()).collect::<Vec<_>>(),
            })
        })
        .collect();
    let screenshots: Vec<Value> = details
        .screenshots
        .iter()
        .map(|s| json!({ "file": s.file, "offset_ms": s.offset_ms }))
        .collect();
    let mut doc = json!({
        "version": 1,
        "meeting_id": details.meeting.id,
        "tracks": tracks,
        "screenshots": screenshots,
        "options": &options,
    });
    if !continuations.is_empty() {
        doc["continuations"] = json!(continuations);
    }
    Ok(doc)
}

/// Kill a process and everything it started (the worker may have a `llama-server` child).
fn kill_tree(child: &mut Child) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let _ = Command::new("taskkill")
            .args(["/PID", &child.id().to_string(), "/T", "/F"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
            .status();
    }
    let _ = child.kill();
    let _ = child.wait();
}

fn command(cfg: &WorkerConfig, args: &[&str]) -> Command {
    command_with(cfg, None, args)
}

fn command_with(cfg: &WorkerConfig, launcher: Option<&Launcher>, args: &[&str]) -> Command {
    let mut cmd = match launcher {
        Some(l) => {
            let mut c = Command::new(&l.program);
            c.args(&l.args);
            c
        }
        None => {
            let mut c = Command::new(&cfg.uv);
            c.args(args).arg("--project").arg(&cfg.worker_dir);
            c
        }
    };
    cmd.env("UV_PROJECT_ENVIRONMENT", &cfg.env_dir)
        // Only `run_step` hands the key to a process; nothing inherits it by accident.
        .env_remove(LLM_API_KEY_ENV)
        // Only `ensure_models` gets `HF_TOKEN`; inference steps and `llama-server` never see it.
        .env_remove("HF_TOKEN")
        .env_remove("HUGGING_FACE_HUB_TOKEN")
        .env("PYTHONUNBUFFERED", "1")
        .env("PYTHONIOENCODING", "utf-8")
        .env("PYTHONDONTWRITEBYTECODE", "1")
        // pyannote sends usage telemetry by default; nothing leaves the machine.
        .env("PYANNOTE_METRICS_ENABLED", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(cache_dir) = &cfg.uv_cache_dir {
        cmd.env("UV_CACHE_DIR", cache_dir);
    }
    if let Some(python_dir) = &cfg.uv_python_dir {
        cmd.env("UV_PYTHON_INSTALL_DIR", python_dir);
    }
    set_python_preference(&mut cmd, cfg.managed_python);
    if let Some(dir) = &cfg.models_dir {
        cmd.env("BBB_MODELS_DIR", dir);
    }
    if let Some(p) = &cfg.llama_server {
        cmd.env("BBB_LLAMA_SERVER", p);
    }
    if let Some(p) = &cfg.llama_draft {
        cmd.env("BBB_LLAMA_DRAFT_FILE", p);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    cmd
}

/// Run a command, forwarding worker events, and enforce the timeout.
fn run_process(
    cmd: Command,
    timeout: Duration,
    on_event: impl FnMut(&WorkerEvent),
) -> Result<Option<String>, RunError> {
    run_process_cancellable(cmd, timeout, None, on_event).map(|_| None)
}

/// A stage process that prints nothing (stdout or stderr) for this long is considered hung:
/// it is killed and the stage is retried once (see [`run_step_cancellable`]). Cold starts of
/// torch/pyannote have been seen to take close to five minutes, so the value is conservative.
pub const STEP_IDLE_TIMEOUT: Duration = Duration::from_secs(15 * 60);

/// Idle limit for the language-model stages, which can be silent while the model generates.
pub const LLM_STEP_IDLE_TIMEOUT: Duration = Duration::from_secs(60 * 60);

/// Prefix of the error message of a stage killed by the idle watchdog twice in a row.
const IDLE_ERROR_PREFIX: &str = "the worker stopped responding";

/// Idle limit for a worker step (`None` disables the watchdog).
fn idle_timeout_for_step(step: &str) -> Option<Duration> {
    match step {
        "extract" | "reduce" => Some(LLM_STEP_IDLE_TIMEOUT),
        _ => Some(STEP_IDLE_TIMEOUT),
    }
}

/// How a watched process ended, other than by an error.
#[derive(Debug, PartialEq, Eq)]
enum ProcessOutcome {
    Done,
    Cancelled,
    /// Killed because nothing was printed for the idle limit.
    Idle,
}

/// A gap between two rounds of the watch loop longer than this means the machine was
/// suspended (or the process starved): the silence in that gap proves nothing.
const SUSPEND_GAP: Duration = Duration::from_secs(30);

/// The time of the last output to measure silence from: `now` when the loop itself was not
/// running for longer than `max_gap` (laptop sleep), otherwise unchanged.
fn after_suspend_gap(
    last_output: Instant,
    last_tick: Instant,
    now: Instant,
    max_gap: Duration,
) -> Instant {
    if now.saturating_duration_since(last_tick) > max_gap {
        now
    } else {
        last_output
    }
}

/// Lines of a stream, decoded lossily: a line that is not valid UTF-8 (a legacy code page in
/// a library message) does not end the reader. Ends at end of stream or a read error.
fn read_lossy_lines(stream: impl std::io::Read) -> impl Iterator<Item = String> {
    let mut reader = BufReader::new(stream);
    std::iter::from_fn(move || {
        let mut buf = Vec::new();
        match reader.read_until(b'\n', &mut buf) {
            Ok(0) | Err(_) => None,
            Ok(_) => {
                let text = String::from_utf8_lossy(&buf);
                Some(text.trim_end_matches(['\n', '\r']).to_string())
            }
        }
    })
}

/// Technical summary of the last stderr lines that is safe to log: no line content, only the
/// number of lines and the names of exceptions (`ImportError`, `RuntimeError`, ...).
fn summarize_stderr_tail(lines: &[String]) -> String {
    let mut names: Vec<String> = Vec::new();
    for line in lines {
        let first = line.trim_start().split([':', ' ']).next().unwrap_or("");
        let is_exception = !first.is_empty()
            && first
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.')
            && ["Error", "Exception", "Interrupt", "Exit"]
                .iter()
                .any(|suffix| first.ends_with(suffix));
        if is_exception && !names.iter().any(|n| n == first) {
            names.push(first.to_string());
        }
    }
    format!("stderr_lines={} exceptions={:?}", lines.len(), names)
}

fn log_stopped_worker(reason: &str, tail: &std::sync::Mutex<std::collections::VecDeque<String>>) {
    let lines: Vec<String> = tail
        .lock()
        .map(|t| t.iter().cloned().collect())
        .unwrap_or_default();
    tracing::warn!(
        reason,
        tail = %summarize_stderr_tail(&lines),
        "the worker process was stopped"
    );
}

/// Run a command, forwarding worker events, enforcing `timeout`, and stopping early when
/// `cancel` is set. Returns `Ok(true)` on normal completion and `Ok(false)` when cancelled.
fn run_process_cancellable(
    cmd: Command,
    timeout: Duration,
    cancel: Option<&AtomicBool>,
    on_event: impl FnMut(&WorkerEvent),
) -> Result<bool, RunError> {
    match run_process_watched(cmd, timeout, None, cancel, on_event)? {
        ProcessOutcome::Done => Ok(true),
        ProcessOutcome::Cancelled => Ok(false),
        ProcessOutcome::Idle => unreachable!("the idle watchdog is off"),
    }
}

/// Like [`run_process_cancellable`] with an idle watchdog: when `idle` is set and neither
/// stdout nor stderr produced a line for that long, the process tree is killed and
/// [`ProcessOutcome::Idle`] is returned. The cancel flag (which pause uses as well) is checked
/// first in every round, so a paused or cancelled stage is never reported as idle. In all
/// stop cases the stderr tail is logged (without its content, see [`summarize_stderr_tail`]).
fn run_process_watched(
    mut cmd: Command,
    timeout: Duration,
    idle: Option<Duration>,
    cancel: Option<&AtomicBool>,
    mut on_event: impl FnMut(&WorkerEvent),
) -> Result<ProcessOutcome, RunError> {
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};

    let is_cancelled = || cancel.is_some_and(|c| c.load(Ordering::SeqCst));
    if is_cancelled() {
        return Ok(ProcessOutcome::Cancelled);
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| RunError::new(format!("could not start the worker: {e}")))?;
    // The child runs briefly unattached; a crash of the app in that window is accepted.
    crate::job::attach(&child);
    let stdout = child.stdout.take().expect("piped");
    let stderr = child.stderr.take().expect("piped");

    let started = Instant::now();
    // Time of the last output line of either stream.
    let last_output = Arc::new(Mutex::new(started));

    let (tx, rx) = mpsc::channel::<String>();
    let last_for_stdout = Arc::clone(&last_output);
    std::thread::spawn(move || {
        for line in read_lossy_lines(stdout) {
            if let Ok(mut t) = last_for_stdout.lock() {
                *t = Instant::now();
            }
            if tx.send(line).is_err() {
                break;
            }
        }
    });
    // Keep the tail of stderr for the error message. It is shared (not joined) so that it can
    // be read when the process is killed.
    let tail: Arc<Mutex<VecDeque<String>>> = Arc::new(Mutex::new(VecDeque::new()));
    let tail_for_thread = Arc::clone(&tail);
    let last_for_stderr = Arc::clone(&last_output);
    let err_thread = std::thread::spawn(move || {
        for line in read_lossy_lines(stderr) {
            if let Ok(mut t) = last_for_stderr.lock() {
                *t = Instant::now();
            }
            if let Ok(mut t) = tail_for_thread.lock() {
                if t.len() == 12 {
                    t.pop_front();
                }
                t.push_back(line);
            }
        }
    });
    let tail_text = |tail: &Mutex<VecDeque<String>>| {
        tail.lock()
            .map(|t| t.iter().cloned().collect::<Vec<_>>().join("\n"))
            .unwrap_or_default()
    };

    let mut reported_error: Option<String> = None;
    let mut stdout_closed = false;
    let mut last_tick = Instant::now();
    let status = loop {
        if is_cancelled() {
            kill_tree(&mut child);
            log_stopped_worker("cancelled or paused", &tail);
            return Ok(ProcessOutcome::Cancelled);
        }
        // After stdout closed `recv_timeout` would return at once: poll the process instead,
        // so that cancel, timeout and the watchdog keep working while it winds down.
        let received = if stdout_closed {
            if let Some(status) = child
                .try_wait()
                .map_err(|e| RunError::new(format!("worker wait failed: {e}")))?
            {
                break status;
            }
            std::thread::sleep(Duration::from_millis(200));
            Err(mpsc::RecvTimeoutError::Timeout)
        } else {
            rx.recv_timeout(Duration::from_millis(200))
        };
        match received {
            Ok(line) => {
                if let Some(ev) = parse_event(&line) {
                    if let WorkerEvent::Error { message, .. } = &ev {
                        reported_error = Some(message.clone());
                    }
                    if let WorkerEvent::Metric { step, name, value } = &ev {
                        tracing::info!(step, name, value, "worker metric");
                    }
                    on_event(&ev);
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => stdout_closed = true,
        }
        if started.elapsed() > timeout {
            kill_tree(&mut child);
            log_stopped_worker("timeout", &tail);
            return Err(RunError::new(format!(
                "the worker was stopped after {} minutes without finishing",
                timeout.as_secs() / 60
            )));
        }
        if let Some(idle) = idle {
            let now = Instant::now();
            let quiet = last_output
                .lock()
                .map(|mut t| {
                    *t = after_suspend_gap(*t, last_tick, now, SUSPEND_GAP);
                    t.elapsed()
                })
                .unwrap_or(Duration::ZERO);
            // A pause or cancel that arrived meanwhile wins over the watchdog.
            if quiet > idle && !is_cancelled() {
                kill_tree(&mut child);
                log_stopped_worker("idle", &tail);
                return Ok(ProcessOutcome::Idle);
            }
        }
        last_tick = Instant::now();
    };
    if is_cancelled() {
        return Ok(ProcessOutcome::Cancelled);
    }
    let _ = err_thread.join();
    let tail = tail_text(&tail);
    if status.success() {
        Ok(ProcessOutcome::Done)
    } else {
        Err(RunError::new(match reported_error {
            Some(m) => m,
            None if tail.is_empty() => format!("the worker exited with {status}"),
            None => tail,
        }))
    }
}

/// Runs a step process under the idle watchdog. When the watchdog kills it, the step is run
/// once more (`make_cmd` builds a fresh command) after a visible status message; a second
/// idle kill is an error. Returns `Ok(true)` on completion and `Ok(false)` when cancelled.
fn run_step_with_idle_retry(
    mut make_cmd: impl FnMut() -> Command,
    step: &str,
    timeout: Duration,
    idle: Option<Duration>,
    cancel: Option<&AtomicBool>,
    mut on_event: impl FnMut(&WorkerEvent),
) -> Result<bool, RunError> {
    for attempt in 0..2 {
        match run_process_watched(make_cmd(), timeout, idle, cancel, &mut on_event)? {
            ProcessOutcome::Done => return Ok(true),
            ProcessOutcome::Cancelled => return Ok(false),
            ProcessOutcome::Idle if attempt == 0 => {
                tracing::warn!(
                    step,
                    "no output from the worker for too long; retrying once"
                );
                // A pause or cancel that arrived meanwhile: no status message for the UI.
                if cancel.is_some_and(|c| c.load(Ordering::SeqCst)) {
                    return Ok(false);
                }
                on_event(&WorkerEvent::Progress {
                    step: step.to_string(),
                    fraction: 0.0,
                    message: "The worker stopped responding; retrying this step".to_string(),
                });
            }
            ProcessOutcome::Idle => {}
        }
    }
    Err(RunError::new(format!(
        "{IDLE_ERROR_PREFIX} (no output for {} minutes, retried once); retry the stage",
        idle.map_or(0, |d| d.as_secs() / 60)
    )))
}

fn ensure_environment_command(cfg: &WorkerConfig) -> Command {
    let mut cmd = Command::new(&cfg.uv);
    cmd.args(["sync", "--frozen", "--color", "never", "--project"])
        .arg(&cfg.worker_dir)
        .env("UV_PROJECT_ENVIRONMENT", &cfg.env_dir)
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    if let Some(cache_dir) = &cfg.uv_cache_dir {
        cmd.env("UV_CACHE_DIR", cache_dir);
    }
    if let Some(python_dir) = &cfg.uv_python_dir {
        cmd.env("UV_PYTHON_INSTALL_DIR", python_dir);
    }
    set_python_preference(&mut cmd, cfg.managed_python);
    environment::set_uv_defaults(&mut cmd);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    cmd
}

/// Create or update the Python environment from the lock file. Needs the network on the
/// first run (several GB) and waits while another process uses the environment.
pub fn ensure_environment(cfg: &WorkerConfig) -> Result<(), RunError> {
    ensure_environment_cancellable(cfg, &AtomicBool::new(false)).map(|_| ())
}

/// Longest `uv sync --check` may take.
const ENV_CHECK_TIMEOUT: Duration = Duration::from_secs(60);

/// Pauses before a sync that could not remove a file in use is tried again.
#[cfg(not(test))]
const IN_USE_BACKOFF: [Duration; 3] = [
    Duration::from_secs(2),
    Duration::from_secs(5),
    Duration::from_secs(10),
];
#[cfg(test)]
const IN_USE_BACKOFF: [Duration; 3] = [Duration::from_millis(10); 3];

/// Longest an environment preparation (`uv sync`) may run before it is stopped.
const ENSURE_ENV_TIMEOUT: Duration = Duration::from_secs(2 * 3600);

/// How a waited-for child process ended.
enum WaitOutcome {
    Exited(std::process::ExitStatus),
    Cancelled,
    TimedOut,
}

/// Waits for `child`, killing its process tree on cancellation, timeout or a wait error.
fn wait_cancellable(
    child: &mut std::process::Child,
    cancel: &AtomicBool,
    timeout: Duration,
) -> Result<WaitOutcome, RunError> {
    let started = std::time::Instant::now();
    loop {
        if cancel.load(Ordering::SeqCst) {
            kill_tree(child);
            return Ok(WaitOutcome::Cancelled);
        }
        if started.elapsed() > timeout {
            kill_tree(child);
            return Ok(WaitOutcome::TimedOut);
        }
        match child.try_wait() {
            Ok(Some(status)) => return Ok(WaitOutcome::Exited(status)),
            Ok(None) => std::thread::sleep(Duration::from_millis(100)),
            Err(e) => {
                kill_tree(child);
                return Err(RunError::new(format!("waiting for uv failed: {e}")));
            }
        }
    }
}

/// Cancellable variant of [`ensure_environment`]. Returns `Ok(true)` on success and
/// `Ok(false)` when stopped via `cancel`. A hung `uv` is stopped after two hours.
pub fn ensure_environment_cancellable(
    cfg: &WorkerConfig,
    cancel: &AtomicBool,
) -> Result<bool, RunError> {
    ensure_environment_with_timeout(cfg, cancel, ENSURE_ENV_TIMEOUT)
}

fn ensure_environment_with_timeout(
    cfg: &WorkerConfig,
    cancel: &AtomicBool,
    timeout: Duration,
) -> Result<bool, RunError> {
    if cancel.load(Ordering::SeqCst) {
        return Ok(false);
    }
    let lock = environment::env_lock(&cfg.env_dir);
    {
        // Usually there is nothing to do, and other processes can keep using the environment.
        let Some(_shared) = lock.shared(Some(cancel)) else {
            return Ok(false);
        };
        if environment::env_ready(&cfg.env_dir) {
            match run_sync(cfg, environment_check_command(cfg), cancel, timeout)? {
                SyncRun::Ok => return Ok(true),
                SyncRun::Cancelled => return Ok(false),
                SyncRun::Failed { .. } => {}
            }
        }
    }
    let Some(_exclusive) = lock.exclusive(Some(cancel)) else {
        return Ok(false);
    };
    let was_ready = environment::env_ready(&cfg.env_dir);
    _exclusive.set_updating_ready(was_ready);
    if cfg.managed_python && was_ready {
        // Without the interpreter (offline) the working environment is not touched.
        let install = environment::python_install_command(
            &cfg.uv,
            &cfg.worker_dir,
            cfg.uv_python_dir.as_deref(),
            cfg.uv_cache_dir.as_deref(),
        );
        let failure = match run_sync(cfg, install, cancel, timeout) {
            Ok(SyncRun::Ok) => None,
            Ok(SyncRun::Cancelled) => return Ok(false),
            Ok(SyncRun::Failed { tail, .. }) => Some(tail),
            Err(e) => Some(e.message),
        };
        if let Some(error) = failure {
            tracing::warn!(
                %error,
                "Python could not be downloaded; using the current environment for now"
            );
            return Ok(true);
        }
    }
    let before = was_ready
        .then(|| environment::installed_files(&cfg.env_dir))
        .flatten();
    // Stays until a sync succeeds: a stopped or failed one leaves the environment not ready.
    // The one exception: a ready environment, every attempt a failed download, nothing changed.
    environment::mark_sync_started(&cfg.env_dir);
    let mut only_downloads = true;
    let mut retries = IN_USE_BACKOFF.iter();
    loop {
        // A timeout or a wait error leaves the marker.
        match run_sync(cfg, ensure_environment_command(cfg), cancel, timeout)? {
            SyncRun::Ok => {
                environment::mark_sync_finished(&cfg.env_dir);
                return Ok(true);
            }
            SyncRun::Cancelled => {
                // Giving up on a slow or missing network must not cost a working environment.
                if only_downloads {
                    environment::keep_unchanged_environment(&cfg.env_dir, before.as_ref());
                }
                return Ok(false);
            }
            SyncRun::Failed { tail, .. } if environment::environment_in_use(&tail) => {
                only_downloads = false;
                let Some(delay) = retries.next() else {
                    return Err(RunError::new(format!(
                        "{}: {tail}",
                        environment::IN_USE_MESSAGE
                    )));
                };
                let until = std::time::Instant::now() + *delay;
                while std::time::Instant::now() < until {
                    if cancel.load(Ordering::SeqCst) {
                        return Ok(false);
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
            }
            SyncRun::Failed { tail, .. }
                if only_downloads
                    && environment::download_failed(&tail)
                    && environment::keep_unchanged_environment(&cfg.env_dir, before.as_ref()) =>
            {
                tracing::warn!(
                    error = %tail,
                    "the environment was not updated; using the current one for now"
                );
                return Ok(true);
            }
            SyncRun::Failed { tail, .. } => {
                return Err(RunError::new(format!(
                    "creating the Python environment failed: {tail}"
                )));
            }
        }
    }
}

/// Fails unless the environment can be used as it is. For callers that must not wait or start a
/// long rebuild (voice enrollment runs while the database is locked). Hold the returned guard
/// while using the environment.
pub fn require_current_environment(cfg: &WorkerConfig) -> Result<environment::EnvGuard, RunError> {
    let lock = environment::env_lock(&cfg.env_dir);
    let shared = lock.try_shared().ok_or_else(environment_busy)?;
    let current = environment::env_ready(&cfg.env_dir)
        && matches!(
            run_sync(
                cfg,
                environment_check_command(cfg),
                &AtomicBool::new(false),
                ENV_CHECK_TIMEOUT,
            )?,
            SyncRun::Ok
        );
    if current {
        Ok(shared)
    } else {
        Err(RunError::new(
            "the processing environment has to be prepared or updated first; use \"Update \
             environment\" or \"Prepare environment\" in the setup, or process a meeting, then \
             try again",
        ))
    }
}

/// [`require_current_environment`] for voice enrollment, which also accepts an outdated
/// environment when the update would only add packages: every package it has is then at the
/// version of the lock file. Without this an application update that adds packages for other
/// features would stop enrollment until the computer is online.
pub fn require_enrollment_environment(
    cfg: &WorkerConfig,
) -> Result<environment::EnvGuard, RunError> {
    let lock = environment::env_lock(&cfg.env_dir);
    let shared = lock.try_shared().ok_or_else(environment_busy)?;
    let usable = environment::env_ready(&cfg.env_dir)
        && matches!(
            run_sync(
                cfg,
                environment_check_command(cfg),
                &AtomicBool::new(false),
                ENV_CHECK_TIMEOUT,
            )?,
            SyncRun::Ok
                | SyncRun::Failed {
                    only_adds: true,
                    ..
                }
        );
    if usable {
        Ok(shared)
    } else {
        drop(shared);
        require_current_environment(cfg)
    }
}

fn environment_busy() -> RunError {
    RunError::new("the processing environment is being updated; try again when it has finished")
}

/// `uv sync --check`: succeeds only when a sync would change nothing. It changes nothing itself.
fn environment_check_command(cfg: &WorkerConfig) -> Command {
    let mut cmd = ensure_environment_command(cfg);
    cmd.arg("--check").env("UV_PYTHON_DOWNLOADS", "never");
    cmd
}

/// Whether a ready environment would be changed by the next sync (an older interpreter or lock
/// file). `false` while that cannot be told.
pub fn environment_outdated(cfg: &WorkerConfig) -> bool {
    let lock = environment::env_lock(&cfg.env_dir);
    let Some(_shared) = lock.try_shared() else {
        return false;
    };
    environment::env_ready(&cfg.env_dir)
        && matches!(
            run_sync(
                cfg,
                environment_check_command(cfg),
                &AtomicBool::new(false),
                ENV_CHECK_TIMEOUT,
            ),
            Ok(SyncRun::Failed { .. })
        )
}

enum SyncRun {
    Ok,
    Cancelled,
    Failed {
        /// The last lines of the error output.
        tail: String,
        /// A `--check` whose plan installs packages and removes or replaces none (the worker
        /// itself aside, which is installed from the application's folder).
        only_adds: bool,
    },
}

fn run_sync(
    cfg: &WorkerConfig,
    mut cmd: Command,
    cancel: &AtomicBool,
    timeout: Duration,
) -> Result<SyncRun, RunError> {
    // Only stderr is read: an unread stdout pipe could fill up and block `uv`.
    let mut child = cmd
        .stdout(Stdio::null())
        .spawn()
        .map_err(|e| RunError::new(format!("could not run uv ({}): {e}", cfg.uv.display())))?;
    // The child runs briefly unattached; a crash of the app in that window is accepted.
    crate::job::attach(&child);
    let stderr = child.stderr.take();
    let err_tail = std::thread::spawn(move || {
        let mut tail = std::collections::VecDeque::new();
        // Only `--check` says "Would ..."; it can exit with 0 although it would replace.
        let mut replaces = false;
        let (mut adds, mut removes) = (false, false);
        if let Some(stderr) = stderr {
            // Read bytes: the system error text may not be UTF-8.
            for line in BufReader::new(stderr).split(b'\n').map_while(Result::ok) {
                if tail.len() == 20 {
                    tail.pop_front();
                }
                let line = String::from_utf8_lossy(&line).trim_end().to_string();
                replaces |= line.starts_with("Would replace project environment");
                adds |= line.starts_with("Would install ");
                removes |= line
                    .strip_prefix(" - ")
                    .is_some_and(|package| !package.starts_with("bbb-worker"));
                tail.push_back(line);
            }
        }
        let tail = tail.into_iter().collect::<Vec<_>>().join(" | ");
        (tail, replaces, adds && !removes && !replaces)
    });
    let status = match wait_cancellable(&mut child, cancel, timeout)? {
        WaitOutcome::Exited(status) => status,
        WaitOutcome::Cancelled => return Ok(SyncRun::Cancelled),
        WaitOutcome::TimedOut => {
            return Err(RunError::new(
                "creating the Python environment timed out; check your connection and retry",
            ));
        }
    };
    if cancel.load(Ordering::SeqCst) {
        return Ok(SyncRun::Cancelled);
    }
    let (tail, replaces, only_adds) = err_tail.join().unwrap_or_default();
    Ok(if status.success() && !replaces {
        SyncRun::Ok
    } else {
        SyncRun::Failed { tail, only_adds }
    })
}

fn ensure_models_command(cfg: &WorkerConfig, keys: &[&str]) -> Command {
    let list = keys.join(",");
    command(cfg, &["run", "--frozen", "--no-sync"]).tap(|c| {
        c.args(["python", "-m", "bbb_worker", "models", "--ensure", &list]);
        if let Some(t) = &cfg.hf_token {
            c.env("HF_TOKEN", t);
        }
    })
}

/// Download models (needs the network). `keys` are model keys known to the worker.
pub fn ensure_models(
    cfg: &WorkerConfig,
    keys: &[&str],
    on_event: impl FnMut(&WorkerEvent),
) -> Result<(), RunError> {
    let lock = environment::env_lock(&cfg.env_dir);
    let _env = lock.shared(None);
    let cmd = ensure_models_command(cfg, keys);
    run_process(cmd, Duration::from_secs(6 * 3600), on_event).map(|_| ())
}

/// Cancellable variant of [`ensure_models`]. Returns `Ok(true)` on success and `Ok(false)`
/// when stopped via `cancel`.
pub fn ensure_models_cancellable(
    cfg: &WorkerConfig,
    keys: &[&str],
    cancel: &AtomicBool,
    on_event: impl FnMut(&WorkerEvent),
) -> Result<bool, RunError> {
    let lock = environment::env_lock(&cfg.env_dir);
    let Some(_env) = lock.shared(Some(cancel)) else {
        return Ok(false);
    };
    let cmd = ensure_models_command(cfg, keys);
    run_process_cancellable(cmd, Duration::from_secs(6 * 3600), Some(cancel), on_event)
}

/// Parse per-model cache states from a `WorkerEvent::Models` payload, falling back to the
/// legacy `cached` booleans when `states` is absent.
pub fn parse_model_states(
    cached: &serde_json::Map<String, Value>,
    states: &serde_json::Map<String, Value>,
) -> Vec<(String, ModelCacheState)> {
    if !states.is_empty() {
        states
            .iter()
            .map(|(k, v)| {
                let state = v
                    .as_str()
                    .map(ModelCacheState::from_str_or_missing)
                    .unwrap_or(ModelCacheState::Missing);
                (k.clone(), state)
            })
            .collect()
    } else {
        cached
            .iter()
            .map(|(k, v)| {
                let state = if v.as_bool().unwrap_or(false) {
                    ModelCacheState::Ready
                } else {
                    ModelCacheState::Missing
                };
                (k.clone(), state)
            })
            .collect()
    }
}

/// The command that asks the worker which models are cached.
fn model_status_command(cfg: &WorkerConfig) -> Command {
    command(cfg, &["run", "--frozen", "--no-sync"]).tap(|c| {
        c.args(["python", "-m", "bbb_worker", "models", "--status"]);
    })
}

/// A status probe never builds or changes the environment and never waits for a rebuild: without
/// a ready environment `uv` is not started at all (`uv run` would create an empty one).
fn status_probe_guard(cfg: &WorkerConfig) -> Result<environment::EnvGuard, RunError> {
    let guard = environment::env_lock(&cfg.env_dir)
        .try_shared()
        .ok_or_else(environment_busy)?;
    if !environment::env_ready(&cfg.env_dir) {
        return Err(RunError::new("the processing environment is not ready"));
    }
    Ok(guard)
}

/// Which models are cached: `(key, cached)` pairs.
pub fn model_status(cfg: &WorkerConfig) -> Result<Vec<(String, bool)>, RunError> {
    let _env = status_probe_guard(cfg)?;
    let cmd = model_status_command(cfg);
    let mut out = Vec::new();
    run_process(cmd, Duration::from_secs(120), |ev| {
        if let WorkerEvent::Models { cached, .. } = ev {
            out = cached
                .iter()
                .map(|(k, v)| (k.clone(), v.as_bool().unwrap_or(false)))
                .collect();
        }
    })?;
    Ok(out)
}

/// Cache state (`ready`, `older`, `missing`) for each model known to the worker.
pub fn model_cache_status(cfg: &WorkerConfig) -> Result<Vec<(String, ModelCacheState)>, RunError> {
    let _env = status_probe_guard(cfg)?;
    let cmd = model_status_command(cfg);
    let mut out = Vec::new();
    run_process(cmd, Duration::from_secs(120), |ev| {
        if let WorkerEvent::Models { cached, states } = ev {
            out = parse_model_states(cached, states);
        }
    })?;
    Ok(out)
}

trait Tap: Sized {
    fn tap(mut self, f: impl FnOnce(&mut Self)) -> Self {
        f(&mut self);
        self
    }
}
impl Tap for Command {}

/// Write the manifest and run one worker step for a meeting. The caller reads `details`
/// from the store beforehand and must not hold any store lock while this runs.
pub fn run_step(
    cfg: &WorkerConfig,
    details: &MeetingDetails,
    meeting_root: &Path,
    options: &JobOptions,
    step: &str,
    on_event: impl FnMut(&WorkerEvent),
) -> Result<(), RunError> {
    run_step_with(None, cfg, details, meeting_root, options, step, on_event)
}

/// [`run_step`] with an optional replacement for the `uv` command line.
///
/// The worker is not started when the options would send the meeting to the cloud without
/// confirmation. The API key, when there is one, goes into the environment of the
/// `extract` and `reduce` steps of an external or cloud backend and nowhere else.
fn step_command(
    launcher: Option<&Launcher>,
    cfg: &WorkerConfig,
    manifest_path: &Path,
    meeting_dir: &Path,
    options: &JobOptions,
    step: &str,
) -> Command {
    let mut cmd = command_with(cfg, launcher, &["run", "--frozen", "--no-sync"]).tap(|c| {
        if launcher.is_none() {
            c.args(["python", "-m", "bbb_worker"]);
        }
        c.arg(step)
            .arg("--manifest")
            .arg(manifest_path)
            .arg("--meeting-dir")
            .arg(meeting_dir);
    });
    let remote = options
        .llm
        .as_ref()
        .is_some_and(|l| l.kind != LlmKind::Managed);
    if remote && matches!(step, "extract" | "reduce") {
        if let Some(key) = &cfg.llm_api_key {
            cmd.env(LLM_API_KEY_ENV, key.expose());
        }
    }
    cmd
}

pub fn run_step_with(
    launcher: Option<&Launcher>,
    cfg: &WorkerConfig,
    details: &MeetingDetails,
    meeting_root: &Path,
    options: &JobOptions,
    step: &str,
    on_event: impl FnMut(&WorkerEvent),
) -> Result<(), RunError> {
    run_step_cancellable(
        launcher,
        cfg,
        details,
        &[],
        meeting_root,
        options,
        step,
        None,
        on_event,
    )
    .map(|_| ())
}

/// Like [`run_step_with`], passing continuation offsets to the manifest and supporting safe
/// cancellation via `cancel` (which kills the worker process tree). Returns `Ok(true)` on
/// normal completion and `Ok(false)` when cancelled.
#[allow(clippy::too_many_arguments)]
pub fn run_step_cancellable(
    launcher: Option<&Launcher>,
    cfg: &WorkerConfig,
    details: &MeetingDetails,
    continuations: &[f64],
    meeting_root: &Path,
    options: &JobOptions,
    step: &str,
    cancel: Option<&AtomicBool>,
    on_event: impl FnMut(&WorkerEvent),
) -> Result<bool, RunError> {
    let manifest = build_manifest_with_continuations(details, options, continuations)?;
    let meeting_dir = meeting_root.join(&details.meeting.dir);
    let work = meeting_dir.join("work");
    std::fs::create_dir_all(&work).map_err(|e| RunError::new(e.to_string()))?;
    let manifest_path = work.join("manifest.json");
    std::fs::write(
        &manifest_path,
        serde_json::to_vec_pretty(&manifest).unwrap_or_default(),
    )
    .map_err(|e| RunError::new(e.to_string()))?;

    // The environment must not be replaced under a running step.
    let lock = environment::env_lock(&cfg.env_dir);
    let _env = match launcher {
        Some(_) => None,
        None => match lock.shared(cancel) {
            Some(guard) => Some(guard),
            None => return Ok(false),
        },
    };

    run_step_with_idle_retry(
        || step_command(launcher, cfg, &manifest_path, &meeting_dir, options, step),
        step,
        cfg.step_timeout,
        idle_timeout_for_step(step),
        cancel,
        on_event,
    )
}

// ----- project knowledge base -----------------------------------------------------------------

/// An operation of `python -m bbb_worker kb`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KbOp {
    Preview,
    Scan,
    Status,
    Ask,
    Brief,
    Meetings,
}

impl KbOp {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Preview => "preview",
            Self::Scan => "scan",
            Self::Status => "status",
            Self::Ask => "ask",
            Self::Brief => "brief",
            Self::Meetings => "meetings",
        }
    }

    /// Operations that may wait a long time for a language model.
    fn uses_llm(self) -> bool {
        matches!(self, Self::Ask | Self::Brief)
    }
}

/// The request file of one `kb` process, removed when dropped.
struct KbRequest(PathBuf);

impl KbRequest {
    fn write(dir: &Path, op: KbOp, request: &Value) -> Result<Self, RunError> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let failed =
            |e: std::io::Error| RunError::new(format!("could not write the request: {}", e.kind()));
        let mut doc = request.clone();
        let fields = doc
            .as_object_mut()
            .ok_or_else(|| RunError::new("bad_request"))?;
        fields.insert("version".into(), json!(1));
        fields.insert("op".into(), json!(op.as_str()));
        std::fs::create_dir_all(dir).map_err(failed)?;
        let path = dir.join(format!(
            "{}-{}.json",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        // Created before writing, so that a partly written file is removed as well.
        let file = Self(path);
        std::fs::write(&file.0, doc.to_string()).map_err(failed)?;
        Ok(file)
    }
}

impl Drop for KbRequest {
    fn drop(&mut self) {
        if let Err(e) = std::fs::remove_file(&self.0) {
            if e.kind() != std::io::ErrorKind::NotFound {
                tracing::warn!(error = %e.kind(), "a knowledge request file was not removed");
            }
        }
    }
}

/// Every code a knowledge base operation can fail with: those of the worker
/// (`kb/contracts.py`) and those the application adds itself.
pub const KB_ERROR_CODES: [&str; 11] = [
    "bad_request",
    "environment_not_ready",
    "gpu_busy",
    "index_busy",
    "internal",
    "llm_not_local",
    "model_missing",
    "newer_database",
    "no_knowledge_base",
    "not_implemented",
    "timeout",
];

/// Only the request path goes on the command line: the question and the folders are in the
/// file. No Hugging Face token; the key of the external language model server only for the
/// operations that call it (`external_llm`: the request asks for that server).
fn kb_command(
    launcher: Option<&Launcher>,
    cfg: &WorkerConfig,
    op: KbOp,
    request_path: &Path,
    external_llm: bool,
) -> Command {
    let mut cmd = command_with(cfg, launcher, &["run", "--frozen", "--no-sync"]).tap(|c| {
        if launcher.is_none() {
            c.args(["python", "-m", "bbb_worker"]);
        }
        c.args(["kb", op.as_str(), "--request"]).arg(request_path);
        c.env("HF_HUB_OFFLINE", "1");
    });
    if op.uses_llm() && external_llm {
        if let Some(key) = &cfg.llm_api_key {
            cmd.env(LLM_API_KEY_ENV, key.expose());
        }
    }
    cmd
}

/// A `kb` process reads the owner's files, so its error output may quote them: only one of
/// [`KB_ERROR_CODES`] is passed on.
fn kb_error(error: RunError) -> RunError {
    let message = error.message.as_str();
    if KB_ERROR_CODES.contains(&message) {
        return error;
    }
    if message.starts_with("the worker was stopped after ") {
        return RunError::new("timeout");
    }
    // Written by this module, so safe to log.
    if ["could not start the worker: ", "the worker exited with "]
        .iter()
        .any(|prefix| message.starts_with(prefix))
    {
        tracing::warn!(error = %message, "a knowledge operation failed");
    }
    RunError::new("internal")
}

/// Run one knowledge base operation. `request` holds the fields of
/// `schemas/knowledge-request.schema.json` without `version` and `op`; it is written to a file
/// in `requests_dir` that is removed before this returns. Never waits for an environment
/// update. Returns `Ok(true)` on completion and `Ok(false)` when stopped via `cancel`; an
/// error message is one of [`KB_ERROR_CODES`].
#[allow(clippy::too_many_arguments)]
pub fn run_kb(
    launcher: Option<&Launcher>,
    cfg: &WorkerConfig,
    op: KbOp,
    request: &Value,
    requests_dir: &Path,
    cancel: &AtomicBool,
    on_event: impl FnMut(&WorkerEvent),
) -> Result<bool, RunError> {
    let _env = match launcher {
        Some(_) => None,
        None => Some(require_current_environment(cfg).map_err(|e| {
            tracing::warn!(error = %e.message, "a knowledge operation was not started");
            RunError::new("environment_not_ready")
        })?),
    };
    let file = KbRequest::write(requests_dir, op, request).map_err(kb_error)?;
    let external_llm = request.pointer("/llm/kind").and_then(Value::as_str) == Some("external");
    let idle = if op.uses_llm() {
        LLM_STEP_IDLE_TIMEOUT
    } else {
        STEP_IDLE_TIMEOUT
    };
    match run_process_watched(
        kb_command(launcher, cfg, op, &file.0, external_llm),
        cfg.step_timeout,
        Some(idle),
        Some(cancel),
        on_event,
    )
    .map_err(kb_error)?
    {
        ProcessOutcome::Done => Ok(true),
        ProcessOutcome::Cancelled => Ok(false),
        ProcessOutcome::Idle => Err(RunError::new("timeout")),
    }
}

/// The worker step that implements a stage, if the stage is not done in Rust.
pub fn step_name(stage: Stage) -> Option<&'static str> {
    match stage {
        Stage::Asr => Some("asr"),
        Stage::Diarize => Some("diarize"),
        Stage::Merge => Some("merge"),
        Stage::Vision => Some("vision"),
        Stage::Extract => Some("extract"),
        Stage::Reduce => Some("reduce"),
        Stage::AudioCleanup | Stage::SpeakerId | Stage::Clips => None,
    }
}

// ----- media ingest and manual voice enrollment -----------------------------------------------

/// Mode for media file ingest (`"audio_only"` or `"audio_and_slides"`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum IngestMode {
    AudioOnly,
    #[default]
    AudioAndSlides,
}

impl IngestMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::AudioOnly => "audio_only",
            Self::AudioAndSlides => "audio_and_slides",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "audio_only" => Some(Self::AudioOnly),
            "audio_and_slides" => Some(Self::AudioAndSlides),
            _ => None,
        }
    }
}

/// Request to ingest an external audio or video file into a meeting directory.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct IngestRequest {
    pub meeting_id: String,
    pub input_path: PathBuf,
    pub meeting_dir: PathBuf,
    pub mode: IngestMode,
}

/// One track entry produced by `ingest` in `work/ingest.json`.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct IngestTrack {
    pub name: String,
    pub source: String,
    pub offset_ms: f64,
    #[serde(default)]
    pub segments: Vec<String>,
}

fn default_ingest_track() -> String {
    "imported".into()
}

/// One 60 s WAV segment entry produced by `ingest` in `work/ingest.json`.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct IngestSegment {
    #[serde(default = "default_ingest_track")]
    pub track: String,
    #[serde(default)]
    pub segment: u32,
    pub file: String,
    pub offset_ms: f64,
    #[serde(default)]
    pub duration_ms: u64,
    #[serde(default)]
    pub samples: u64,
}

impl IngestSegment {
    /// Sample count at 16 kHz (`samples` if reported, else `duration_ms * 16`).
    pub fn sample_count(&self) -> u64 {
        if self.samples > 0 {
            self.samples
        } else {
            self.duration_ms.saturating_mul(16)
        }
    }
}

/// One extracted slide screenshot entry produced by `ingest` in `work/ingest.json`.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct IngestScreenshot {
    pub file: String,
    pub offset_ms: f64,
}

/// Parsed contents of `<meeting_dir>/work/ingest.json` after the worker finishes `ingest`.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct IngestResponse {
    #[serde(default)]
    pub meeting_id: String,
    #[serde(default)]
    pub duration_ms: i64,
    #[serde(default)]
    pub tracks: Vec<IngestTrack>,
    #[serde(default)]
    pub segments: Vec<IngestSegment>,
    #[serde(default)]
    pub screenshots: Vec<IngestScreenshot>,
}

/// Longest an ingest run may take before it is stopped (scaled for multi-hour recordings).
const INGEST_MIN_TIMEOUT: Duration = Duration::from_secs(6 * 3600);

/// Run the worker's `"ingest"` command for an imported audio or video file.
pub fn run_ingest(
    cfg: &WorkerConfig,
    req: &IngestRequest,
    on_event: impl FnMut(&WorkerEvent),
) -> Result<IngestResponse, RunError> {
    run_ingest_with(None, cfg, req, on_event)
}

/// [`run_ingest`] with an optional replacement launcher for tests.
pub fn run_ingest_with(
    launcher: Option<&Launcher>,
    cfg: &WorkerConfig,
    req: &IngestRequest,
    on_event: impl FnMut(&WorkerEvent),
) -> Result<IngestResponse, RunError> {
    run_ingest_cancellable(launcher, cfg, req, None, on_event)?
        .ok_or_else(|| RunError::new("import cancelled"))
}

/// Cancellable variant of [`run_ingest_with`]. Returns `Ok(Some(response))` on completion and
/// `Ok(None)` when stopped via `cancel`.
pub fn run_ingest_cancellable(
    launcher: Option<&Launcher>,
    cfg: &WorkerConfig,
    req: &IngestRequest,
    cancel: Option<&AtomicBool>,
    on_event: impl FnMut(&WorkerEvent),
) -> Result<Option<IngestResponse>, RunError> {
    if cancel.is_some_and(|c| c.load(Ordering::SeqCst)) {
        return Ok(None);
    }
    let work = req.meeting_dir.join("work");
    std::fs::create_dir_all(&work).map_err(|e| RunError::new(e.to_string()))?;
    let manifest_path = work.join("ingest-manifest.json");
    let manifest = json!({
        "version": 1,
        "meeting_id": req.meeting_id,
        "tracks": [],
        "screenshots": [],
        "options": {
            "ingest": {
                "input_path": req.input_path,
                "mode": req.mode.as_str(),
            }
        }
    });
    std::fs::write(
        &manifest_path,
        serde_json::to_vec_pretty(&manifest).unwrap_or_default(),
    )
    .map_err(|e| RunError::new(e.to_string()))?;

    let lock = environment::env_lock(&cfg.env_dir);
    let Some(_env) = lock.shared(cancel) else {
        return Ok(None);
    };
    let cmd = command_with(cfg, launcher, &["run", "--frozen", "--no-sync"]).tap(|c| {
        if launcher.is_none() {
            c.args(["python", "-m", "bbb_worker"]);
        }
        c.arg("ingest")
            .arg("--manifest")
            .arg(&manifest_path)
            .arg("--meeting-dir")
            .arg(&req.meeting_dir)
            .arg("--input-path")
            .arg(&req.input_path)
            .arg("--mode")
            .arg(req.mode.as_str());
    });
    let timeout = cfg.step_timeout.max(INGEST_MIN_TIMEOUT);
    let completed = run_process_cancellable(cmd, timeout, cancel, on_event)?;
    if !completed {
        return Ok(None);
    }

    let out_path = work.join("ingest.json");
    let bytes = std::fs::read(&out_path)
        .map_err(|e| RunError::new(format!("could not read {}: {e}", out_path.display())))?;
    let mut parsed: IngestResponse = serde_json::from_slice(&bytes)
        .map_err(|e| RunError::new(format!("invalid ingest.json: {e}")))?;
    if parsed.meeting_id.is_empty() {
        parsed.meeting_id = req.meeting_id.clone();
    }
    for (idx, seg) in parsed.segments.iter_mut().enumerate() {
        if seg.segment == 0 && idx > 0 {
            seg.segment = idx as u32;
        }
    }
    Ok(Some(parsed))
}

/// Record the tracks, segments, screenshots and duration from [`IngestResponse`] in the store.
pub fn record_ingest(
    store: &Store,
    meeting_id: &str,
    resp: &IngestResponse,
) -> Result<(), store::StoreError> {
    let total_samples: u64 = resp.segments.iter().map(IngestSegment::sample_count).sum();
    if resp.tracks.is_empty() {
        store.upsert_track(
            meeting_id,
            &Track {
                name: "imported".into(),
                source: "file:imported".into(),
                pid: None,
                offset_ms: 0.0,
                ended: true,
                end_offset_ms: Some(resp.duration_ms as f64),
                total_samples: Some(total_samples),
            },
        )?;
    } else {
        for t in &resp.tracks {
            let track_samples: u64 = resp
                .segments
                .iter()
                .filter(|s| s.track == t.name)
                .map(IngestSegment::sample_count)
                .sum();
            store.upsert_track(
                meeting_id,
                &Track {
                    name: t.name.clone(),
                    source: t.source.clone(),
                    pid: None,
                    offset_ms: t.offset_ms,
                    ended: true,
                    end_offset_ms: Some(resp.duration_ms as f64),
                    total_samples: Some(track_samples),
                },
            )?;
        }
    }
    for (i, s) in resp.segments.iter().enumerate() {
        store.add_segment(
            meeting_id,
            &Segment {
                track: s.track.clone(),
                segment: if s.segment == 0 && i > 0 {
                    i as u32
                } else {
                    s.segment
                },
                file: s.file.clone(),
                offset_ms: s.offset_ms,
                samples: s.sample_count(),
            },
        )?;
    }
    for sc in &resp.screenshots {
        store.add_screenshot(
            meeting_id,
            &Screenshot {
                file: sc.file.clone(),
                offset_ms: sc.offset_ms,
            },
        )?;
    }
    store.set_meeting_state(meeting_id, MeetingState::Stopped, Some(resp.duration_ms))?;
    Ok(())
}

/// Request to enroll a speaker profile from a 15-30 s user-supplied audio/video sample.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct EnrollRequest {
    pub input_path: PathBuf,
    pub clip_out_path: PathBuf,
    pub output_path: PathBuf,
}

/// Result written by the worker's `enroll` command to `output_path`.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct EnrollResponse {
    pub embedding: Vec<f32>,
    pub duration_ms: u64,
    pub clip_file: String,
}

/// Run the worker's `"enroll"` command to extract a preview clip and 256-dim speaker embedding.
pub fn run_enroll(
    cfg: &WorkerConfig,
    req: &EnrollRequest,
    on_event: impl FnMut(&WorkerEvent),
) -> Result<EnrollResponse, RunError> {
    run_enroll_with(None, cfg, req, on_event)
}

/// [`run_enroll`] with an optional replacement launcher for tests. The caller holds the
/// environment (see [`require_current_environment`]).
pub fn run_enroll_with(
    launcher: Option<&Launcher>,
    cfg: &WorkerConfig,
    req: &EnrollRequest,
    on_event: impl FnMut(&WorkerEvent),
) -> Result<EnrollResponse, RunError> {
    if let Some(parent) = req.clip_out_path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| RunError::new(e.to_string()))?;
    }
    if let Some(parent) = req.output_path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| RunError::new(e.to_string()))?;
    }
    let work_dir = req
        .output_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf();
    let manifest_path = work_dir.join("enroll-manifest.json");
    let manifest = json!({
        "version": 1,
        "meeting_id": "enroll",
        "tracks": [],
        "screenshots": [],
        "options": {
            "enroll": {
                "input_path": req.input_path,
                "clip_out_path": req.clip_out_path,
                "output_path": req.output_path,
            }
        }
    });
    std::fs::write(
        &manifest_path,
        serde_json::to_vec_pretty(&manifest).unwrap_or_default(),
    )
    .map_err(|e| RunError::new(e.to_string()))?;

    let cmd = command_with(cfg, launcher, &["run", "--frozen", "--no-sync"]).tap(|c| {
        if launcher.is_none() {
            c.args(["python", "-m", "bbb_worker"]);
        }
        c.arg("enroll")
            .arg("--manifest")
            .arg(&manifest_path)
            .arg("--meeting-dir")
            .arg(&work_dir)
            .arg("--input-path")
            .arg(&req.input_path)
            .arg("--clip-out-path")
            .arg(&req.clip_out_path)
            .arg("--output-path")
            .arg(&req.output_path);
    });
    run_process(cmd, cfg.step_timeout, on_event)?;

    let bytes = std::fs::read(&req.output_path)
        .map_err(|e| RunError::new(format!("could not read {}: {e}", req.output_path.display())))?;
    let parsed: EnrollResponse = serde_json::from_slice(&bytes)
        .map_err(|e| RunError::new(format!("invalid enroll output JSON: {e}")))?;
    if parsed.embedding.is_empty() || !parsed.embedding.iter().all(|x| x.is_finite()) {
        return Err(RunError::new(
            "enrollment produced an empty or non-finite speaker embedding",
        ));
    }
    Ok(parsed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use store::{Meeting, MeetingState, Screenshot, Segment, Track};

    const QUESTION: &str = "zanzibar-quokka-7731 & what is the budget?";

    fn kb_test_config(dir: &Path) -> WorkerConfig {
        WorkerConfig {
            uv: "uv".into(),
            worker_dir: dir.to_path_buf(),
            env_dir: dir.join("env"),
            uv_cache_dir: None,
            uv_python_dir: None,
            managed_python: false,
            models_dir: None,
            llama_server: None,
            llama_draft: None,
            hf_token: Some("hf_SECRETTOKEN".into()),
            step_timeout: Duration::from_secs(60),
            llm_api_key: Some(Secret::new("llm-key")),
        }
    }

    #[test]
    fn a_kb_command_carries_only_the_request_path_and_no_token() {
        let cfg = kb_test_config(Path::new("worker"));
        for op in [KbOp::Preview, KbOp::Scan, KbOp::Ask] {
            let cmd = kb_command(None, &cfg, op, Path::new("request.json"), true);
            let args: Vec<_> = cmd
                .get_args()
                .map(|a| a.to_string_lossy().into_owned())
                .collect();
            let tail = &args[args.len() - 4..];
            assert_eq!(tail, ["kb", op.as_str(), "--request", "request.json"]);
            let env: std::collections::HashMap<_, _> = cmd
                .get_envs()
                .map(|(k, v)| (k.to_string_lossy().into_owned(), v.is_some()))
                .collect();
            assert!(!env["HF_TOKEN"] && !env["HUGGING_FACE_HUB_TOKEN"]);
            assert!(env["HF_HUB_OFFLINE"]);
            assert_eq!(env[LLM_API_KEY_ENV], op == KbOp::Ask);
        }
    }

    #[test]
    fn only_an_external_language_model_gets_the_key() {
        let cfg = kb_test_config(Path::new("worker"));
        let cmd = kb_command(None, &cfg, KbOp::Ask, Path::new("r.json"), false);
        assert_eq!(env_of(&cmd, LLM_API_KEY_ENV), Some(None));
        let cmd = kb_command(None, &cfg, KbOp::Ask, Path::new("r.json"), true);
        assert_eq!(env_of(&cmd, LLM_API_KEY_ENV), Some(Some("llm-key".into())));
    }

    #[test]
    fn a_knowledge_error_is_always_a_listed_code() {
        for (message, expected) in [
            ("model_missing", "model_missing"),
            ("secret_budget", "internal"),
            ("SECRET FILE TEXT", "internal"),
            ("the worker exited with exit status: 1", "internal"),
            (
                "the worker was stopped after 30 minutes without finishing",
                "timeout",
            ),
        ] {
            assert_eq!(kb_error(RunError::new(message)).message, expected);
        }
    }

    #[test]
    fn run_kb_without_a_current_environment_says_so_with_a_code() {
        let dir = crate::test_util::TestDir::new("kb-env");
        let cfg = kb_test_config(&dir);
        let error = run_kb(
            None,
            &cfg,
            KbOp::Ask,
            &json!({}),
            &dir.join("requests"),
            &AtomicBool::new(false),
            |_| {},
        )
        .unwrap_err();
        assert_eq!(error.message, "environment_not_ready");
    }

    #[test]
    fn metric_events_are_part_of_the_protocol() {
        let line = r#"{"event":"metric","step":"diarize","name":"embeddings_s","value":12.5}"#;
        assert_eq!(
            parse_event(line),
            Some(WorkerEvent::Metric {
                step: "diarize".into(),
                name: "embeddings_s".into(),
                value: 12.5,
            })
        );
    }

    #[test]
    fn kb_events_are_part_of_the_protocol() {
        let line = r#"{"event":"kb","kind":"progress","data":{"done":1}}"#;
        assert_eq!(
            parse_event(line),
            Some(WorkerEvent::Kb {
                kind: "progress".into(),
                data: json!({ "done": 1 }),
            })
        );
    }

    #[test]
    fn run_kb_hands_the_question_over_in_a_file_that_is_removed() {
        let Some(python) = ["python", "python3", "py"].iter().find(|p| {
            Command::new(p)
                .arg("--version")
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success())
        }) else {
            eprintln!("skipped: no Python interpreter found");
            return;
        };
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let requests = dir.join("requests");
        let script = |name: &str, body: &str| {
            let path = dir.join(name);
            std::fs::write(&path, body).unwrap();
            Launcher {
                program: (*python).into(),
                args: vec![path.into()],
            }
        };
        let left = || std::fs::read_dir(&requests).unwrap().count();
        let cfg = kb_test_config(dir);
        let request = json!({ "question": QUESTION });
        let never = AtomicBool::new(false);

        let echo = script(
            "echo.py",
            "import json, os, sys\n\
             doc = json.load(open(sys.argv[-1], encoding='utf-8'))\n\
             data = {'doc': doc, 'argv': sys.argv[1:], 'token': 'HF_TOKEN' in os.environ}\n\
             print(json.dumps({'event': 'kb', 'kind': 'status', 'data': data}), flush=True)\n",
        );
        let mut seen = None;
        let done = run_kb(
            Some(&echo),
            &cfg,
            KbOp::Ask,
            &request,
            &requests,
            &never,
            |ev| {
                if let WorkerEvent::Kb { data, .. } = ev {
                    seen = Some(data.clone());
                }
            },
        )
        .unwrap();
        let seen = seen.expect("the event of the script");
        assert!(done);
        assert_eq!(
            seen["doc"],
            json!({ "version": 1, "op": "ask", "question": QUESTION })
        );
        assert!(!seen["argv"].to_string().contains("zanzibar"));
        assert_eq!(seen["token"], json!(false));
        assert_eq!(left(), 0);

        // A crash that quotes a file does not reach the caller.
        let crash = script(
            "crash.py",
            "import sys\nprint('SECRET FILE TEXT', file=sys.stderr)\nsys.exit(1)\n",
        );
        let coded = script(
            "coded.py",
            "import json, sys\n\
             print(json.dumps({'event': 'error', 'step': 'kb', 'message': 'model_missing'}), flush=True)\n\
             sys.exit(1)\n",
        );
        // The key reaches the process only when the request names the external server.
        let key = script(
            "key.py",
            "import json, os\n\
             data = {'key': os.environ.get('BBB_LLM_API_KEY')}\n\
             print(json.dumps({'event': 'kb', 'kind': 'status', 'data': data}), flush=True)\n",
        );
        for (kind, expected) in [("managed", json!(null)), ("external", json!("llm-key"))] {
            let mut seen = None;
            run_kb(
                Some(&key),
                &cfg,
                KbOp::Ask,
                &json!({ "llm": { "kind": kind } }),
                &requests,
                &never,
                |ev| {
                    if let WorkerEvent::Kb { data, .. } = ev {
                        seen = Some(data["key"].clone());
                    }
                },
            )
            .unwrap();
            assert_eq!(seen, Some(expected), "{kind}");
        }

        for (launcher, expected) in [(crash, "internal"), (coded, "model_missing")] {
            let error = run_kb(
                Some(&launcher),
                &cfg,
                KbOp::Ask,
                &request,
                &requests,
                &never,
                |_| {},
            )
            .unwrap_err();
            assert_eq!(error.message, expected);
            assert_eq!(left(), 0);
        }

        let slow = script(
            "slow.py",
            "import json, time\n\
             print(json.dumps({'event': 'progress', 'step': 'kb', 'fraction': 0.5}), flush=True)\n\
             time.sleep(30)\n",
        );
        let cancel = AtomicBool::new(false);
        let done = run_kb(
            Some(&slow),
            &cfg,
            KbOp::Scan,
            &request,
            &requests,
            &cancel,
            |_| cancel.store(true, Ordering::SeqCst),
        )
        .unwrap();
        assert!(!done);
        assert_eq!(left(), 0);
    }

    fn sleeper() -> std::process::Child {
        #[cfg(windows)]
        let mut cmd = {
            let mut c = Command::new("ping");
            c.args(["-n", "30", "127.0.0.1"]);
            c
        };
        #[cfg(not(windows))]
        let mut cmd = {
            let mut c = Command::new("sleep");
            c.arg("30");
            c
        };
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn a sleeping process")
    }

    #[test]
    fn wait_cancellable_stops_a_process_that_runs_past_the_timeout() {
        let mut child = sleeper();
        let cancel = AtomicBool::new(false);
        let outcome = wait_cancellable(&mut child, &cancel, Duration::from_millis(300))
            .expect("wait must not fail");
        assert!(matches!(outcome, WaitOutcome::TimedOut));
        assert!(child.try_wait().expect("try_wait").is_some());
    }

    #[test]
    fn wait_cancellable_stops_a_process_when_cancelled() {
        let mut child = sleeper();
        let cancel = AtomicBool::new(true);
        let outcome = wait_cancellable(&mut child, &cancel, Duration::from_secs(60))
            .expect("wait must not fail");
        assert!(matches!(outcome, WaitOutcome::Cancelled));
        assert!(child.try_wait().expect("try_wait").is_some());
    }

    #[test]
    fn parses_protocol_lines_and_ignores_noise() {
        assert_eq!(
            parse_event(r#"{"event":"progress","step":"asr","fraction":0.5,"message":"x"}"#),
            Some(WorkerEvent::Progress {
                step: "asr".into(),
                fraction: 0.5,
                message: "x".into()
            })
        );
        assert_eq!(
            parse_event(r#"{"event":"done","step":"asr"}"#),
            Some(WorkerEvent::Done { step: "asr".into() })
        );
        assert!(parse_event("Loading model...").is_none());
        assert!(parse_event(r#"{"event":"unknown"}"#).is_none());
    }

    #[test]
    fn options_default_when_missing_or_invalid() {
        assert_eq!(JobOptions::from_json("{}"), JobOptions::default());
        assert_eq!(JobOptions::from_json("not json"), JobOptions::default());
        let o = JobOptions::from_json(r#"{"language":"pl","max_speakers":4}"#);
        assert_eq!(o.language, "pl");
        assert_eq!(o.max_speakers, Some(4));
        assert_eq!(o.asr_model, "turbo");
    }

    #[test]
    fn removed_asr_model_in_old_jobs_is_normalized_to_turbo() {
        let o = JobOptions::from_json(r#"{"language":"pl","asr_model":"large-v3"}"#);
        assert_eq!(o.asr_model, "turbo");
        assert_eq!(o.language, "pl");
        // A manifest built from options that still carry the old value passes the schema.
        let legacy = JobOptions {
            asr_model: "large-v3".into(),
            ..JobOptions::default()
        };
        let doc = build_manifest(&details(), &legacy).unwrap();
        assert_eq!(doc["options"]["asr_model"], "turbo");
    }

    #[test]
    fn manifest_lists_segments_in_order_per_track() {
        let details = MeetingDetails {
            meeting: Meeting {
                id: "m".into(),
                title: "t".into(),
                started_unix_ms: 0,
                duration_ms: None,
                state: MeetingState::Stopped,
                dir: "m".into(),
            },
            tracks: vec![Track {
                name: "mic".into(),
                source: "microphone".into(),
                pid: None,
                offset_ms: 0.0,
                ended: true,
                end_offset_ms: None,
                total_samples: None,
            }],
            segments: vec![
                Segment {
                    track: "mic".into(),
                    segment: 1,
                    file: "mic/000001.wav".into(),
                    offset_ms: 60000.0,
                    samples: 1,
                },
                Segment {
                    track: "mic".into(),
                    segment: 0,
                    file: "mic/000000.wav".into(),
                    offset_ms: 0.0,
                    samples: 1,
                },
            ],
            screenshots: vec![Screenshot {
                file: "screenshots/1.png".into(),
                offset_ms: 12.0,
            }],
        };
        let m = build_manifest(&details, &JobOptions::default()).unwrap();
        assert_eq!(
            m["tracks"][0]["segments"],
            json!(["mic/000000.wav", "mic/000001.wav"])
        );
        assert_eq!(m["screenshots"][0]["file"], "screenshots/1.png");
        assert_eq!(m["options"]["asr_model"], "turbo");
    }

    #[test]
    fn stages_map_to_worker_steps() {
        assert_eq!(step_name(Stage::Asr), Some("asr"));
        assert_eq!(step_name(Stage::AudioCleanup), None);
    }

    fn details() -> MeetingDetails {
        MeetingDetails {
            meeting: Meeting {
                id: "m".into(),
                title: "t".into(),
                started_unix_ms: 0,
                duration_ms: None,
                state: MeetingState::Stopped,
                dir: "m".into(),
            },
            tracks: vec![],
            segments: vec![],
            screenshots: vec![],
        }
    }

    fn llm(kind: LlmKind, confirmed: bool) -> JobOptions {
        JobOptions {
            llm: Some(LlmOptions {
                kind,
                model_path: Some("C:/models/gemma.gguf".into()),
                ctx: Some(16384),
                base_url: Some("https://api.example.com/v1".into()),
                model: Some("some-model".into()),
                cloud_confirmed: confirmed,
            }),
            ..JobOptions::default()
        }
    }

    fn manifest_validator() -> jsonschema::Validator {
        let schema: Value =
            serde_json::from_str(include_str!("../../../schemas/job-manifest.schema.json"))
                .unwrap();
        jsonschema::validator_for(&schema).unwrap()
    }

    #[test]
    fn the_manifest_carries_the_llm_options_as_the_schema_wants_them() {
        let v = manifest_validator();
        for kind in [LlmKind::Managed, LlmKind::External] {
            let m = build_manifest(&details(), &llm(kind, false)).unwrap();
            assert!(v.is_valid(&m), "{kind:?}: {m}");
            assert_eq!(m["options"]["llm"]["kind"], kind.as_str());
            assert_eq!(m["options"]["llm"]["ctx"], 16384);
            assert_eq!(m["options"]["llm"]["model_path"], "C:/models/gemma.gguf");
        }
        let mut chosen = llm(LlmKind::Managed, false);
        chosen.llm_explicit = true;
        let m = build_manifest(&details(), &chosen).unwrap();
        assert!(m["options"].get("llm_explicit").is_none());

        let cloud = build_manifest(&details(), &llm(LlmKind::Cloud, true)).unwrap();
        assert!(v.is_valid(&cloud), "{cloud}");
        assert_eq!(cloud["options"]["llm"]["cloud_confirmed"], true);
        // Without a backend the key is absent, so an old job's manifest is unchanged.
        let plain = build_manifest(&details(), &JobOptions::default()).unwrap();
        assert!(v.is_valid(&plain));
        assert!(plain["options"].get("llm").is_none());
        // Optional fields are left out rather than written as null.
        let bare = JobOptions {
            llm: Some(LlmOptions {
                kind: LlmKind::Managed,
                model_path: None,
                ctx: None,
                base_url: None,
                model: None,
                cloud_confirmed: false,
            }),
            ..JobOptions::default()
        };
        let m = build_manifest(&details(), &bare).unwrap();
        assert!(v.is_valid(&m), "{m}");
        assert_eq!(
            m["options"]["llm"],
            json!({"kind": "managed", "cloud_confirmed": false})
        );
    }

    #[test]
    fn no_manifest_is_built_for_an_unconfirmed_cloud() {
        let e = build_manifest(&details(), &llm(LlmKind::Cloud, false)).unwrap_err();
        assert!(e.message.contains("not confirmed"), "{e}");
        assert!(check_llm_options(&llm(LlmKind::Cloud, true)).is_ok());
        assert!(check_llm_options(&llm(LlmKind::External, false)).is_ok());
    }

    #[test]
    fn the_confirmation_comes_from_the_store_for_the_endpoint_that_was_confirmed() {
        let choice = |kind, confirmed, host: Option<&str>| LlmChoice {
            kind,
            cloud_confirmed: confirmed,
            confirmed_unix_ms: confirmed.then_some(1),
            endpoint_host: host.map(str::to_string),
        };
        let granted = |options: &JobOptions, choice: Option<&LlmChoice>| {
            with_store_confirmation(options, choice)
                .llm
                .unwrap()
                .cloud_confirmed
        };
        let stored_claim = llm(LlmKind::Cloud, true);
        // The claim in the job options means nothing without the store's record.
        assert!(!granted(&stored_claim, None));
        let unconfirmed = choice(LlmKind::Cloud, false, Some("api.example.com"));
        assert!(!granted(&stored_claim, Some(&unconfirmed)));
        // Confirmed for the endpoint of the job: granted, even if the options said false.
        let ok = choice(LlmKind::Cloud, true, Some("API.example.com"));
        assert!(granted(&llm(LlmKind::Cloud, false), Some(&ok)));
        // Confirmed for another host, or the choice is another kind: refused.
        let other = choice(LlmKind::Cloud, true, Some("evil.example.net"));
        assert!(!granted(&stored_claim, Some(&other)));
        let ext = choice(LlmKind::External, true, Some("api.example.com"));
        assert!(!granted(&stored_claim, Some(&ext)));
        // A confirmation that records no host (or an empty one) confirms nothing.
        for host in [None, Some(""), Some("  ")] {
            let hostless = choice(LlmKind::Cloud, true, host);
            assert!(!granted(&stored_claim, Some(&hostless)), "{host:?}");
        }
        // Neither does a job whose address has no host.
        let mut no_host = llm(LlmKind::Cloud, true);
        no_host.llm.as_mut().unwrap().base_url = Some("https:///v1".into());
        assert!(!granted(&no_host, Some(&ok)));
        // Only the cloud kind has a confirmation.
        assert!(!granted(&llm(LlmKind::External, true), Some(&ok)));
        // No options, nothing to decide.
        assert_eq!(
            with_store_confirmation(&JobOptions::default(), Some(&ok)),
            JobOptions::default()
        );
    }

    fn env_of(cmd: &Command, key: &str) -> Option<Option<String>> {
        cmd.get_envs()
            .find(|(k, _)| *k == std::ffi::OsStr::new(key))
            .map(|(_, v)| v.map(|s| s.to_string_lossy().into_owned()))
    }

    #[test]
    fn the_draft_model_reaches_the_worker_through_its_environment() {
        let mut cfg = python_cfg(PathBuf::from("env"));
        cfg.llama_draft = Some(PathBuf::from("models/mtp-draft.gguf"));
        let cmd = command(&cfg, &["run"]);
        let value = cmd
            .get_envs()
            .find(|(k, _)| *k == "BBB_LLAMA_DRAFT_FILE")
            .and_then(|(_, v)| v);
        assert_eq!(value, Some(std::ffi::OsStr::new("models/mtp-draft.gguf")));
    }

    fn python_cfg(env_dir: PathBuf) -> WorkerConfig {
        WorkerConfig {
            uv: "uv".into(),
            worker_dir: "worker".into(),
            env_dir,
            uv_cache_dir: None,
            uv_python_dir: Some("uv-python".into()),
            managed_python: true,
            models_dir: None,
            llama_server: None,
            llama_draft: None,
            hf_token: None,
            llm_api_key: None,
            step_timeout: Duration::from_secs(10),
        }
    }

    /// A stand-in for `uv` that appends its arguments to `calls.txt` and then runs `body`.
    fn fake_uv(dir: &Path, windows: &str, unix: &str) -> PathBuf {
        #[cfg(windows)]
        {
            let _ = unix;
            let path = dir.join("uv.cmd");
            let log = dir.join("calls.txt");
            std::fs::write(
                &path,
                format!(
                    "@echo off\r\necho %*>>\"{}\"\r\n{windows}\r\n",
                    log.display()
                ),
            )
            .unwrap();
            path
        }
        #[cfg(not(windows))]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = windows;
            let path = dir.join("uv.sh");
            let log = dir.join("calls.txt");
            std::fs::write(
                &path,
                format!("#!/bin/sh\necho \"$@\" >> '{}'\n{unix}\n", log.display()),
            )
            .unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            path
        }
    }

    fn calls(dir: &Path) -> Vec<String> {
        std::fs::read_to_string(dir.join("calls.txt"))
            .unwrap_or_default()
            .lines()
            .map(|l| l.trim().to_string())
            .collect()
    }

    fn make_env(env_dir: &Path) {
        std::fs::create_dir_all(env_dir.join("Scripts")).unwrap();
        std::fs::write(env_dir.join("pyvenv.cfg"), "home = x").unwrap();
        std::fs::write(env_dir.join("Scripts").join("python.exe"), "x").unwrap();
    }

    #[test]
    fn every_uv_command_follows_the_python_setting_and_run_never_syncs() {
        for (managed, expected) in [(true, Some("1".to_string())), (false, None)] {
            let mut cfg = python_cfg("env".into());
            cfg.managed_python = managed;
            let step = step_command(
                None,
                &cfg,
                Path::new("m.json"),
                Path::new("dir"),
                &JobOptions::default(),
                "asr",
            );
            let runs = [
                ensure_models_command(&cfg, &["whisper-turbo"]),
                model_status_command(&cfg),
                step,
            ];
            for cmd in &runs {
                assert!(cmd.get_args().any(|a| a == "--no-sync"));
            }
            for cmd in runs.into_iter().chain([ensure_environment_command(&cfg)]) {
                assert_eq!(env_of(&cmd, "UV_MANAGED_PYTHON"), Some(expected.clone()));
            }
        }
    }

    #[test]
    fn an_interrupted_rebuild_is_not_ready_and_the_next_run_repairs_it() {
        let dir = crate::test_util::TestDir::new("env-interrupted");
        let mut cfg = python_cfg(dir.join("env"));
        make_env(&cfg.env_dir);
        // The interpreter is there, the sync stops after it has installed a package.
        cfg.uv = failing_sync_uv(&dir, INSTALL_WINDOWS, INSTALL_UNIX);
        let never = AtomicBool::new(false);
        assert!(ensure_environment_cancellable(&cfg, &never).is_err());
        assert!(!environment::env_ready(&cfg.env_dir));

        cfg.uv = fake_uv(&dir, "exit /b 0", "exit 0");
        std::fs::remove_file(dir.join("calls.txt")).unwrap();
        assert!(ensure_environment_cancellable(&cfg, &never).unwrap());
        assert!(environment::env_ready(&cfg.env_dir));
        // Not ready: synced at once, without asking first.
        let repair = calls(&dir);
        assert_eq!(repair.len(), 1, "{repair:?}");
        assert!(!repair[0].contains("--check"));

        // Ready and current: only the check, which changes nothing.
        std::fs::remove_file(dir.join("calls.txt")).unwrap();
        ensure_environment(&cfg).unwrap();
        drop(require_current_environment(&cfg).unwrap());
        assert!(calls(&dir).iter().all(|c| c.contains("--check")));
    }

    #[test]
    fn a_file_in_use_is_retried_and_explained() {
        let dir = crate::test_util::TestDir::new("env-in-use");
        let mut cfg = python_cfg(dir.join("env"));
        cfg.uv = fake_uv(
            &dir,
            "echo error: failed to remove directory x: denied. (os error 5) 1>&2\r\nexit /b 2",
            "echo 'error: failed to remove directory x: denied. (os error 5)' >&2; exit 2",
        );
        let err = ensure_environment(&cfg).unwrap_err();
        assert!(
            err.message.starts_with(environment::IN_USE_MESSAGE),
            "{}",
            err.message
        );
        assert_eq!(calls(&dir).len(), 1 + IN_USE_BACKOFF.len());
    }

    #[test]
    fn a_rebuild_waits_until_the_environment_is_free() {
        let dir = crate::test_util::TestDir::new("env-wait");
        let mut cfg = python_cfg(dir.join("env"));
        cfg.uv = fake_uv(&dir, "exit /b 0", "exit 0");
        let running = environment::env_lock(&cfg.env_dir).try_shared().unwrap();
        let worker = {
            let cfg = cfg.clone();
            std::thread::spawn(move || ensure_environment(&cfg))
        };
        std::thread::sleep(Duration::from_millis(500));
        assert!(calls(&dir).is_empty(), "synced under a running process");
        drop(running);
        worker.join().unwrap().unwrap();
        assert_eq!(calls(&dir).len(), 1);
    }

    #[test]
    fn a_step_waits_for_a_rebuild_and_can_be_cancelled_meanwhile() {
        let dir = crate::test_util::TestDir::new("env-step");
        let mut cfg = python_cfg(dir.join("env"));
        cfg.uv = fake_uv(&dir, "exit /b 0", "exit 0");
        let sync = environment::env_lock(&cfg.env_dir).exclusive(None).unwrap();
        let cancel = std::sync::Arc::new(AtomicBool::new(false));
        let step = {
            let (cfg, cancel, root) = (cfg.clone(), cancel.clone(), dir.to_path_buf());
            std::thread::spawn(move || {
                run_step_cancellable(
                    None,
                    &cfg,
                    &details(),
                    &[],
                    &root,
                    &JobOptions::default(),
                    "asr",
                    Some(&cancel),
                    |_| {},
                )
            })
        };
        std::thread::sleep(Duration::from_millis(500));
        assert!(calls(&dir).is_empty(), "started during a rebuild");
        cancel.store(true, Ordering::SeqCst);
        assert!(!step.join().unwrap().unwrap());
        assert!(calls(&dir).is_empty());
        drop(sync);
    }

    const INSTALL_WINDOWS: &str =
        "mkdir \"%UV_PROJECT_ENVIRONMENT%\\Lib\\site-packages\\new-1.0.dist-info\"\r\nexit /b 2";
    const INSTALL_UNIX: &str =
        "mkdir -p \"$UV_PROJECT_ENVIRONMENT/lib/python3/site-packages/new-1.0.dist-info\"; exit 2";
    const OFFLINE_WINDOWS: &str = "echo error: Failed to fetch: dns error 1>&2\r\nexit /b 2";
    const OFFLINE_UNIX: &str = "echo 'error: Failed to fetch: dns error' >&2; exit 2";

    /// A `uv` that has Python, reports an outdated environment and then runs `sync`.
    fn failing_sync_uv(dir: &Path, windows: &str, unix: &str) -> PathBuf {
        fake_uv(
            dir,
            &format!(
                "if \"%1\"==\"python\" exit /b 0\r\n\
                 echo %* | findstr /C:--check >nul && exit /b 1\r\n{windows}"
            ),
            &format!("case \"$*\" in python*) exit 0;; *--check*) exit 1;; esac\n{unix}"),
        )
    }

    /// A ready environment with one installed package.
    fn installed_env(env_dir: &Path) {
        make_env(env_dir);
        let site = env_dir.join("Lib").join("site-packages");
        std::fs::create_dir_all(site.join("old")).unwrap();
        std::fs::create_dir_all(site.join("old-1.0.dist-info")).unwrap();
        std::fs::write(site.join("old").join("m.py"), "code").unwrap();
        std::fs::write(
            site.join("old-1.0.dist-info").join("RECORD"),
            "old/m.py,sha256=x,4\nold-1.0.dist-info/RECORD,,\n",
        )
        .unwrap();
    }

    /// Runs an update of an installed environment with a sync that does `windows` / `unix`.
    fn update(name: &str, windows: &str, unix: &str) -> (Result<bool, RunError>, bool) {
        let dir = crate::test_util::TestDir::new(name);
        let mut cfg = python_cfg(dir.join("env"));
        installed_env(&cfg.env_dir);
        cfg.uv = failing_sync_uv(&dir, windows, unix);
        let result = ensure_environment_cancellable(&cfg, &AtomicBool::new(false));
        (result, environment::env_ready(&cfg.env_dir))
    }

    #[test]
    fn a_failed_download_that_changed_nothing_keeps_the_environment_ready() {
        let (result, ready) = update("env-sync-offline", OFFLINE_WINDOWS, OFFLINE_UNIX);
        assert!(result.unwrap());
        assert!(ready);
    }

    #[test]
    fn a_failed_update_that_installed_a_package_leaves_the_environment_not_ready() {
        let (result, ready) = update("env-sync-half", INSTALL_WINDOWS, INSTALL_UNIX);
        assert!(result.is_err());
        assert!(!ready);
    }

    #[test]
    fn files_removed_under_a_remaining_dist_info_leave_the_environment_not_ready() {
        let (result, ready) = update(
            "env-sync-removed",
            &format!(
                "del \"%UV_PROJECT_ENVIRONMENT%\\Lib\\site-packages\\old\\m.py\"\r\n{OFFLINE_WINDOWS}"
            ),
            &format!("rm \"$UV_PROJECT_ENVIRONMENT/Lib/site-packages/old/m.py\"; {OFFLINE_UNIX}"),
        );
        assert!(result.is_err());
        assert!(!ready);
    }

    #[test]
    fn a_failure_that_is_no_download_leaves_the_environment_not_ready() {
        let (result, ready) = update("env-sync-other", "exit /b 2", "exit 2");
        assert!(result.is_err());
        assert!(!ready);
    }

    #[test]
    fn a_file_in_use_followed_by_a_failed_download_leaves_the_environment_not_ready() {
        let (result, ready) = update(
            "env-sync-in-use",
            &format!(
                "if exist \"%~dp0second\" goto offline\r\necho x>\"%~dp0second\"\r\n\
                 echo error: failed to remove directory x: denied. (os error 5) 1>&2\r\n\
                 exit /b 2\r\n:offline\r\n{OFFLINE_WINDOWS}"
            ),
            &format!(
                "if [ ! -f \"$0.second\" ]; then : > \"$0.second\"; \
                 echo 'error: failed to remove directory x: denied. (os error 5)' >&2; exit 2; fi\n\
                 {OFFLINE_UNIX}"
            ),
        );
        let message = result.unwrap_err().message;
        assert!(message.contains("dns error"), "{message}");
        assert!(!ready);
    }

    #[test]
    fn a_timed_out_update_leaves_the_environment_not_ready() {
        let dir = crate::test_util::TestDir::new("env-sync-timeout");
        let mut cfg = python_cfg(dir.join("env"));
        installed_env(&cfg.env_dir);
        cfg.uv = failing_sync_uv(&dir, "ping -n 60 127.0.0.1 >nul", "exec sleep 60");
        let never = AtomicBool::new(false);
        assert!(ensure_environment_with_timeout(&cfg, &never, Duration::from_secs(5)).is_err());
        assert!(!environment::env_ready(&cfg.env_dir));
    }

    #[test]
    fn a_cancelled_update_that_changed_nothing_keeps_the_environment_ready() {
        let (done, ready) = cancelled_update(
            "env-sync-cancel",
            "ping -n 60 127.0.0.1 >nul",
            "exec sleep 60",
        );
        assert!(!done);
        assert!(ready);
    }

    #[test]
    fn a_cancelled_update_that_changed_files_leaves_the_environment_not_ready() {
        // A package half unpacked: no `dist-info` yet.
        let (done, ready) = cancelled_update(
            "env-sync-cancel-half",
            "mkdir \"%UV_PROJECT_ENVIRONMENT%\\Lib\\site-packages\\new\"\r\n\
             ping -n 60 127.0.0.1 >nul",
            "mkdir -p \"$UV_PROJECT_ENVIRONMENT/lib/python3/site-packages/new\"; exec sleep 60",
        );
        assert!(!done);
        assert!(!ready);
    }

    /// Cancels an update once its sync runs; returns what it answered and whether the
    /// environment is ready.
    fn cancelled_update(name: &str, windows: &str, unix: &str) -> (bool, bool) {
        let dir = crate::test_util::TestDir::new(name);
        let mut cfg = python_cfg(dir.join("env"));
        installed_env(&cfg.env_dir);
        cfg.uv = failing_sync_uv(&dir, windows, unix);
        let cancel = AtomicBool::new(false);
        let done = std::thread::scope(|scope| {
            scope.spawn(|| {
                // Python download, check, then the sync that is cancelled.
                for _ in 0..600 {
                    if calls(&dir).len() == 3 {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
                // Time for the sync to make its change.
                std::thread::sleep(Duration::from_millis(500));
                cancel.store(true, Ordering::SeqCst);
            });
            ensure_environment_cancellable(&cfg, &cancel).unwrap()
        });
        (done, environment::env_ready(&cfg.env_dir))
    }

    #[test]
    fn enrollment_accepts_an_environment_that_only_misses_packages() {
        // The plan of `uv sync --check` (uv 0.11) as (name, lines, usable for enrollment).
        let plans: [(&str, &[&str], bool); 4] = [
            (
                "adds",
                &["Would install 1 package", " + openpyxl==3.1.5"],
                true,
            ),
            (
                "worker",
                &[
                    "Would install 2 packages",
                    " - bbb-worker==0.3.0",
                    " + bbb-worker==0.4.0",
                ],
                true,
            ),
            (
                "version",
                &["Would install 1 package", " - torch==1.0", " + torch==2.0"],
                false,
            ),
            ("no-plan", &["error: the lockfile is broken"], false),
        ];
        for (name, lines, usable) in plans {
            let dir = crate::test_util::TestDir::new(&format!("env-enroll-{name}"));
            let mut cfg = python_cfg(dir.join("env"));
            make_env(&cfg.env_dir);
            let windows: String = lines
                .iter()
                .map(|line| format!("echo.{line}1>&2\r\n"))
                .collect();
            let unix: String = lines
                .iter()
                .map(|line| format!("echo '{line}' >&2; "))
                .collect();
            cfg.uv = fake_uv(
                &dir,
                &format!("{windows}exit /b 1"),
                &format!("{unix}exit 1"),
            );
            assert_eq!(
                require_enrollment_environment(&cfg).is_ok(),
                usable,
                "{name}"
            );
            // Everything else still needs the current environment.
            assert!(require_current_environment(&cfg).is_err(), "{name}");
        }
    }

    /// A `uv` whose check reports an outdated environment and whose Python download fails.
    fn offline_uv(dir: &Path) -> PathBuf {
        fake_uv(
            dir,
            "if \"%1\"==\"python\" exit /b 2\r\necho %* | findstr /C:--check >nul && exit /b 1\r\nexit /b 0",
            "case \"$*\" in python*) exit 2;; *--check*) exit 1;; esac",
        )
    }

    #[test]
    fn without_the_interpreter_a_ready_environment_stays_usable() {
        let dir = crate::test_util::TestDir::new("env-offline");
        let mut cfg = python_cfg(dir.join("env"));
        make_env(&cfg.env_dir);
        cfg.uv = offline_uv(&dir);
        ensure_environment(&cfg).unwrap();
        assert!(environment::env_ready(&cfg.env_dir));
        let seen = calls(&dir);
        assert_eq!(seen.len(), 2, "{seen:?}");
        assert!(seen[1].starts_with("python install --color never"));
        // The next run tries again, and it stays reported as outdated.
        ensure_environment(&cfg).unwrap();
        assert_eq!(calls(&dir).len(), 4);
        assert!(environment_outdated(&cfg));
        assert!(require_current_environment(&cfg).is_err());
    }

    #[test]
    fn the_check_never_downloads_and_a_replacement_is_outdated_despite_exit_0() {
        let cfg = python_cfg("env".into());
        assert_eq!(
            env_of(&environment_check_command(&cfg), "UV_PYTHON_DOWNLOADS"),
            Some(Some("never".to_string()))
        );
        assert_eq!(
            env_of(&ensure_environment_command(&cfg), "UV_PYTHON_DOWNLOADS"),
            Some(None)
        );
        // The output is matched as text: no inherited colour or offline switch.
        let check = environment_check_command(&cfg);
        assert!(check.get_args().any(|a| a == "never"));
        for removed in ["FORCE_COLOR", "CLICOLOR_FORCE", "UV_OFFLINE"] {
            assert_eq!(env_of(&check, removed), Some(None), "{removed}");
        }
        let dir = crate::test_util::TestDir::new("env-replace");
        let mut cfg = python_cfg(dir.join("env"));
        make_env(&cfg.env_dir);
        cfg.uv = fake_uv(
            &dir,
            "echo Would replace project environment at: x 1>&2\r\nexit /b 0",
            "echo 'Would replace project environment at: x' >&2",
        );
        assert!(environment_outdated(&cfg));
    }

    #[test]
    fn a_status_probe_without_an_environment_does_not_run_uv() {
        let dir = crate::test_util::TestDir::new("env-probe");
        let mut cfg = python_cfg(dir.join("env"));
        cfg.uv = fake_uv(&dir, "exit /b 0", "exit 0");
        assert!(model_status(&cfg).is_err());
        assert!(model_cache_status(&cfg).is_err());
        assert!(require_current_environment(&cfg).is_err());
        // Half built: the files are there, the marker too.
        make_env(&cfg.env_dir);
        environment::mark_sync_started(&cfg.env_dir);
        assert!(model_status(&cfg).is_err());
        assert!(calls(&dir).is_empty());
        assert!(!dir.join("env").join("Lib").exists());

        environment::mark_sync_finished(&cfg.env_dir);
        model_status(&cfg).unwrap();
        assert!(calls(&dir)[0].contains("--no-sync"));
    }

    #[test]
    fn worker_commands_disable_python_bytecode_writes() {
        let cfg = WorkerConfig {
            uv: "uv".into(),
            worker_dir: "worker".into(),
            env_dir: "env".into(),
            uv_cache_dir: None,
            uv_python_dir: None,
            managed_python: false,
            models_dir: None,
            llama_server: None,
            llama_draft: None,
            hf_token: None,
            llm_api_key: None,
            step_timeout: Duration::from_secs(10),
        };
        let has_no_bytecode = |cmd: &Command| {
            cmd.get_envs().any(|(k, v)| {
                k == std::ffi::OsStr::new("PYTHONDONTWRITEBYTECODE")
                    && v == Some(std::ffi::OsStr::new("1"))
            })
        };
        assert!(has_no_bytecode(&command_with(&cfg, None, &["run"])));
        assert!(has_no_bytecode(&ensure_environment_command(&cfg)));
    }

    #[test]
    fn worker_commands_disable_pyannote_telemetry() {
        let cfg = WorkerConfig {
            uv: "uv".into(),
            worker_dir: "worker".into(),
            env_dir: "env".into(),
            uv_cache_dir: None,
            uv_python_dir: None,
            managed_python: false,
            models_dir: None,
            llama_server: None,
            llama_draft: None,
            hf_token: None,
            llm_api_key: None,
            step_timeout: Duration::from_secs(10),
        };
        let cmd = command_with(&cfg, None, &["run"]);
        assert!(cmd.get_envs().any(|(k, v)| {
            k == std::ffi::OsStr::new("PYANNOTE_METRICS_ENABLED")
                && v == Some(std::ffi::OsStr::new("0"))
        }));
        let step = step_command(
            None,
            &cfg,
            Path::new("m.json"),
            Path::new("dir"),
            &JobOptions::default(),
            "diarize",
        );
        assert!(step.get_envs().any(|(k, v)| {
            k == std::ffi::OsStr::new("PYANNOTE_METRICS_ENABLED")
                && v == Some(std::ffi::OsStr::new("0"))
        }));
    }

    #[test]
    fn stderr_tail_summary_keeps_no_line_content() {
        let lines = vec![
            "transcript text that must not be logged".to_string(),
            "Traceback (most recent call last):".to_string(),
            "RuntimeError: secret words here".to_string(),
        ];
        let s = summarize_stderr_tail(&lines);
        assert!(s.contains("stderr_lines=3"), "{s}");
        assert!(s.contains("RuntimeError"), "{s}");
        assert!(!s.contains("transcript"), "{s}");
        assert!(!s.contains("secret"), "{s}");
    }

    /// A Python interpreter for the fake-worker tests. Without one the test is skipped
    /// locally but fails when `CI` is set.
    fn find_python() -> Option<&'static str> {
        let found = find_python_inner();
        assert!(
            found.is_some() || std::env::var_os("CI").is_none(),
            "no Python interpreter found, but CI is set"
        );
        found
    }

    fn find_python_inner() -> Option<&'static str> {
        ["python3", "python"].into_iter().find(|p| {
            Command::new(p)
                .arg("--version")
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success())
        })
    }

    fn piped_python(python: &str, script: &Path, arg: Option<&Path>) -> Command {
        let mut c = Command::new(python);
        c.arg(script);
        if let Some(a) = arg {
            c.arg(a);
        }
        c.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        c
    }

    #[test]
    fn a_suspend_gap_resets_the_silence_clock() {
        let t0 = Instant::now();
        let gap = Duration::from_secs(30);
        // Normal rounds keep the old time.
        let near = t0 + Duration::from_millis(300);
        assert_eq!(after_suspend_gap(t0, t0, near, gap), t0);
        // A long gap between rounds (sleep) moves it to now.
        let later = t0 + Duration::from_secs(3600);
        assert_eq!(after_suspend_gap(t0, t0, later, gap), later);
    }

    #[test]
    fn lines_that_are_not_utf8_do_not_end_the_reader() {
        let data: &[u8] = b"first\r\nbad \xb1\xea line\nlast";
        let lines: Vec<String> = read_lossy_lines(data).collect();
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0], "first");
        assert!(lines[1].starts_with("bad ") && lines[1].ends_with(" line"));
        assert_eq!(lines[2], "last");
    }

    #[test]
    fn output_in_a_legacy_code_page_does_not_hide_later_events() {
        let Some(python) = find_python() else {
            eprintln!("skipped: no Python interpreter found");
            return;
        };
        let dir = crate::test_util::TestDir::new("idle-cp1250");
        let script = dir.join("legacy.py");
        std::fs::write(
            &script,
            "import json, sys\nsys.stderr.buffer.write(b'bad \\xb1\\xea\\n'); sys.stderr.flush()\nsys.stdout.buffer.write(b'junk \\xb1\\xea\\n')\nsys.stdout.flush()\nprint(json.dumps({'event': 'progress', 'step': 'diarize', 'fraction': 0.5, 'message': 'x'}), flush=True)\n",
        )
        .unwrap();
        let mut seen = 0;
        let out = run_process_watched(
            piped_python(python, &script, None),
            Duration::from_secs(60),
            Some(Duration::from_secs(10)),
            None,
            |_| seen += 1,
        )
        .unwrap();
        assert_eq!(out, ProcessOutcome::Done);
        assert_eq!(seen, 1);
    }

    #[test]
    fn idle_watchdog_kills_a_silent_process() {
        let Some(python) = find_python() else {
            eprintln!("skipped: no Python interpreter found");
            return;
        };
        let dir = crate::test_util::TestDir::new("idle-kill");
        let script = dir.join("silent.py");
        std::fs::write(&script, "import time\ntime.sleep(60)\n").unwrap();
        let started = Instant::now();
        let out = run_process_watched(
            piped_python(python, &script, None),
            Duration::from_secs(120),
            Some(Duration::from_secs(1)),
            None,
            |_| {},
        )
        .unwrap();
        assert_eq!(out, ProcessOutcome::Idle);
        assert!(started.elapsed() < Duration::from_secs(20));
    }

    #[test]
    fn idle_watchdog_does_not_fire_while_output_keeps_coming() {
        let Some(python) = find_python() else {
            eprintln!("skipped: no Python interpreter found");
            return;
        };
        let dir = crate::test_util::TestDir::new("idle-chatty");
        let script = dir.join("chatty.py");
        std::fs::write(
            &script,
            "import sys, time\nfor i in range(8):\n    sys.stderr.write('tick\\n'); sys.stderr.flush()\n    time.sleep(0.4)\n",
        )
        .unwrap();
        let out = run_process_watched(
            piped_python(python, &script, None),
            Duration::from_secs(60),
            Some(Duration::from_secs(8)),
            None,
            |_| {},
        )
        .unwrap();
        assert_eq!(out, ProcessOutcome::Done);
    }

    #[test]
    fn idle_watchdog_does_not_fire_when_cancelled_or_paused() {
        let Some(python) = find_python() else {
            eprintln!("skipped: no Python interpreter found");
            return;
        };
        let dir = crate::test_util::TestDir::new("idle-cancel");
        let script = dir.join("silent.py");
        std::fs::write(&script, "import time\ntime.sleep(60)\n").unwrap();
        let cancel = std::sync::Arc::new(AtomicBool::new(false));
        let setter = cancel.clone();
        let t = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(500));
            setter.store(true, Ordering::SeqCst);
        });
        let out = run_process_watched(
            piped_python(python, &script, None),
            Duration::from_secs(120),
            Some(Duration::from_secs(10)),
            Some(&cancel),
            |_| {},
        )
        .unwrap();
        t.join().unwrap();
        assert_eq!(out, ProcessOutcome::Cancelled);
    }

    #[test]
    fn a_hung_step_is_retried_once_with_a_status_message() {
        let Some(python) = find_python() else {
            eprintln!("skipped: no Python interpreter found");
            return;
        };
        let dir = crate::test_util::TestDir::new("idle-retry");
        let script = dir.join("flaky.py");
        // The first run hangs; the second one (marker exists) finishes.
        std::fs::write(
            &script,
            "import json, os, sys, time\nm = sys.argv[1]\nif not os.path.exists(m):\n    open(m, 'w').close()\n    time.sleep(60)\nprint(json.dumps({'event': 'done', 'step': 'diarize'}), flush=True)\n",
        )
        .unwrap();
        let marker = dir.join("marker");
        let mut messages = Vec::new();
        let done = run_step_with_idle_retry(
            || piped_python(python, &script, Some(&marker)),
            "diarize",
            Duration::from_secs(120),
            Some(Duration::from_secs(3)),
            None,
            |ev| {
                if let WorkerEvent::Progress { message, .. } = ev {
                    messages.push(message.clone());
                }
            },
        )
        .unwrap();
        assert!(done);
        assert_eq!(messages.len(), 1);
        assert!(messages[0].contains("retrying"), "{messages:?}");
    }

    #[test]
    fn a_step_that_hangs_twice_fails() {
        let Some(python) = find_python() else {
            eprintln!("skipped: no Python interpreter found");
            return;
        };
        let dir = crate::test_util::TestDir::new("idle-twice");
        let script = dir.join("silent.py");
        std::fs::write(&script, "import time\ntime.sleep(60)\n").unwrap();
        let err = run_step_with_idle_retry(
            || piped_python(python, &script, None),
            "diarize",
            Duration::from_secs(120),
            Some(Duration::from_secs(1)),
            None,
            |_| {},
        )
        .unwrap_err();
        assert!(err.message.starts_with(IDLE_ERROR_PREFIX), "{err}");
    }

    #[test]
    fn hosts_are_read_from_urls() {
        let host = |u: &str| url_host(u);
        assert_eq!(
            host("https://API.example.com:8443/v1").as_deref(),
            Some("api.example.com")
        );
        assert_eq!(
            host("http://127.0.0.1:11434/v1").as_deref(),
            Some("127.0.0.1")
        );
        assert_eq!(host("http://[::1]:8080/v1").as_deref(), Some("::1"));
        assert_eq!(
            host("https://user:pw@host.example/x").as_deref(),
            Some("host.example")
        );
        assert_eq!(host("localhost:1234").as_deref(), Some("localhost"));
        assert_eq!(host("https:///nohost"), None);
    }

    #[test]
    fn the_api_key_never_appears_in_debug_output_or_the_manifest() {
        let key = "placeholder-not-a-key";
        let cfg = WorkerConfig {
            uv: "uv".into(),
            worker_dir: "worker".into(),
            env_dir: "env".into(),
            uv_cache_dir: None,
            uv_python_dir: None,
            managed_python: false,
            models_dir: None,
            llama_server: None,
            llama_draft: None,
            hf_token: Some("hf_SECRETTOKEN".into()),
            step_timeout: Duration::from_secs(1),
            llm_api_key: Some(Secret::new(key)),
        };
        for text in [
            format!("{cfg:?}"),
            format!("{cfg:#?}"),
            format!("{:?}", cfg.llm_api_key),
            format!("{:#?}", Some(&cfg)),
        ] {
            assert!(!text.contains(key), "{text}");
            assert!(!text.contains("hf_SECRETTOKEN"), "{text}");
            assert!(text.contains("redacted"), "{text}");
        }
        assert_eq!(cfg.llm_api_key.as_ref().unwrap().expose(), key);
        let m = build_manifest(&details(), &llm(LlmKind::External, false)).unwrap();
        assert!(!m.to_string().contains(key));
        let options = serde_json::to_string(&llm(LlmKind::Cloud, true)).unwrap();
        assert!(!options.contains(key));
        assert!(!format!("{:?}", llm(LlmKind::Cloud, true)).contains(key));
    }

    #[test]
    fn options_with_a_backend_survive_the_job_row() {
        let o = llm(LlmKind::External, false);
        let back = JobOptions::from_json(&serde_json::to_string(&o).unwrap());
        assert_eq!(back, o);
        // A job row from before the backend existed reads as no backend.
        assert_eq!(JobOptions::from_json(r#"{"language":"pl"}"#).llm, None);
    }

    #[test]
    fn language_model_stages_map_to_worker_steps() {
        assert_eq!(step_name(Stage::Extract), Some("extract"));
        assert_eq!(step_name(Stage::Reduce), Some("reduce"));
    }

    #[test]
    fn hf_token_is_passed_only_to_model_downloads() {
        use std::ffi::OsStr;
        let cfg = WorkerConfig {
            uv: "uv".into(),
            uv_cache_dir: None,
            uv_python_dir: None,
            managed_python: false,
            worker_dir: "worker".into(),
            env_dir: "env".into(),
            models_dir: None,
            llama_server: None,
            llama_draft: None,
            hf_token: Some("hf_SECRETTOKEN".into()),
            step_timeout: Duration::from_secs(1),
            llm_api_key: None,
        };
        let env_of = |cmd: &Command, key: &str| -> Option<Option<String>> {
            cmd.get_envs()
                .find(|(k, _)| *k == OsStr::new(key))
                .map(|(_, v)| v.map(|s| s.to_string_lossy().into_owned()))
        };

        let models_cmd = ensure_models_command(&cfg, &["diarization"]);
        assert_eq!(
            env_of(&models_cmd, "HF_TOKEN"),
            Some(Some("hf_SECRETTOKEN".to_string()))
        );

        let opts = JobOptions::default();
        for step in ["asr", "diarize", "vision", "extract", "reduce"] {
            let cmd = step_command(
                None,
                &cfg,
                Path::new("m.json"),
                Path::new("dir"),
                &opts,
                step,
            );
            assert_eq!(
                env_of(&cmd, "HF_TOKEN"),
                Some(None),
                "step {step} must strip HF_TOKEN"
            );
            assert_eq!(
                env_of(&cmd, "HUGGING_FACE_HUB_TOKEN"),
                Some(None),
                "step {step} must strip HUGGING_FACE_HUB_TOKEN"
            );
        }
    }

    #[test]
    fn ingest_mode_and_response_round_trip_and_record_in_store() {
        assert_eq!(IngestMode::AudioOnly.as_str(), "audio_only");
        assert_eq!(IngestMode::AudioAndSlides.as_str(), "audio_and_slides");
        assert_eq!(IngestMode::parse("audio_only"), Some(IngestMode::AudioOnly));
        assert_eq!(
            IngestMode::parse("audio_and_slides"),
            Some(IngestMode::AudioAndSlides)
        );
        assert_eq!(IngestMode::parse("unknown"), None);

        let resp: IngestResponse = serde_json::from_value(json!({
            "meeting_id": "m-imp",
            "duration_ms": 75_000,
            "tracks": [{
                "name": "imported",
                "source": "file:demo.mp4",
                "offset_ms": 0.0,
                "segments": ["tracks/imported/000000.wav", "tracks/imported/000001.wav"]
            }],
            "segments": [
                {
                    "track": "imported",
                    "segment": 0,
                    "file": "tracks/imported/000000.wav",
                    "offset_ms": 0.0,
                    "duration_ms": 60_000,
                    "samples": 960_000
                },
                {
                    "track": "imported",
                    "segment": 1,
                    "file": "tracks/imported/000001.wav",
                    "offset_ms": 60_000.0,
                    "duration_ms": 15_000
                }
            ],
            "screenshots": [
                {"file": "img/slide-0001-0.png", "offset_ms": 0.0},
                {"file": "img/slide-0002-12000.png", "offset_ms": 12_000.0}
            ]
        }))
        .unwrap();
        assert_eq!(resp.segments[1].sample_count(), 240_000);

        let s = Store::open_in_memory().unwrap();
        s.create_meeting(&Meeting {
            id: "m-imp".into(),
            title: "Imported".into(),
            started_unix_ms: 100,
            duration_ms: None,
            state: MeetingState::Recording,
            dir: "m-imp".into(),
        })
        .unwrap();
        record_ingest(&s, "m-imp", &resp).unwrap();
        let d = s.get_meeting("m-imp").unwrap().unwrap();
        assert_eq!(d.meeting.state, MeetingState::Stopped);
        assert_eq!(d.meeting.duration_ms, Some(75_000));
        assert_eq!(d.tracks.len(), 1);
        assert_eq!(d.segments.len(), 2);
        assert_eq!(d.screenshots.len(), 2);
    }

    #[test]
    fn uv_cache_dir_is_passed_to_uv_commands() {
        use std::ffi::OsStr;
        let cache = PathBuf::from("C:/Users/test/AppData/Local/BlahBlahBot/uv-cache");
        let cfg = WorkerConfig {
            uv: "C:/app/bin/uv.exe".into(),
            worker_dir: "C:/app/worker".into(),
            env_dir: "C:/Users/test/AppData/Local/BlahBlahBot/worker-venv".into(),
            uv_cache_dir: Some(cache.clone()),
            uv_python_dir: None,
            managed_python: false,
            models_dir: None,
            llama_server: None,
            llama_draft: None,
            hf_token: None,
            step_timeout: Duration::from_secs(1),
            llm_api_key: None,
        };
        let env_of = |cmd: &Command, key: &str| -> Option<Option<String>> {
            cmd.get_envs()
                .find(|(k, _)| *k == OsStr::new(key))
                .map(|(_, v)| v.map(|s| s.to_string_lossy().into_owned()))
        };
        let expected = Some(Some(cache.to_string_lossy().into_owned()));

        let sync_cmd = ensure_environment_command(&cfg);
        assert_eq!(env_of(&sync_cmd, "UV_CACHE_DIR"), expected);

        let models_cmd = ensure_models_command(&cfg, &["whisper-turbo"]);
        assert_eq!(env_of(&models_cmd, "UV_CACHE_DIR"), expected);

        let step_cmd = step_command(
            None,
            &cfg,
            Path::new("m.json"),
            Path::new("dir"),
            &JobOptions::default(),
            "asr",
        );
        assert_eq!(env_of(&step_cmd, "UV_CACHE_DIR"), expected);

        // The managed CPython folder reaches every uv command (sync and run).
        let mut cfg = cfg.clone();
        let py = PathBuf::from("C:/Users/test/AppData/Local/BlahBlahBot/uv-python");
        cfg.uv_python_dir = Some(py.clone());
        let expected_py = Some(Some(py.to_string_lossy().into_owned()));
        assert_eq!(
            env_of(&ensure_environment_command(&cfg), "UV_PYTHON_INSTALL_DIR"),
            expected_py
        );
        assert_eq!(
            env_of(
                &ensure_models_command(&cfg, &["whisper-turbo"]),
                "UV_PYTHON_INSTALL_DIR"
            ),
            expected_py
        );
    }

    #[test]
    fn parses_model_states_and_falls_back_to_cached_booleans() {
        let ev = parse_event(
            r#"{"event":"models","cached":{"whisper-turbo":true,"vision":false,"diarization":false},"states":{"whisper-turbo":"ready","vision":"older","diarization":"missing"}}"#,
        )
        .unwrap();
        let WorkerEvent::Models { cached, states } = ev else {
            panic!("expected models event");
        };
        let parsed: std::collections::HashMap<_, _> =
            parse_model_states(&cached, &states).into_iter().collect();
        assert_eq!(parsed.get("whisper-turbo"), Some(&ModelCacheState::Ready));
        assert_eq!(parsed.get("vision"), Some(&ModelCacheState::Older));
        assert_eq!(parsed.get("diarization"), Some(&ModelCacheState::Missing));

        let legacy =
            parse_event(r#"{"event":"models","cached":{"whisper-turbo":true,"vision":false}}"#)
                .unwrap();
        let WorkerEvent::Models { cached, states } = legacy else {
            panic!("expected legacy models event");
        };
        let fallback: std::collections::HashMap<_, _> =
            parse_model_states(&cached, &states).into_iter().collect();
        assert_eq!(fallback.get("whisper-turbo"), Some(&ModelCacheState::Ready));
        assert_eq!(fallback.get("vision"), Some(&ModelCacheState::Missing));
    }

    #[test]
    fn run_ingest_cancellable_stops_worker_promptly_and_handles_corrupt_media_gracefully() {
        let dir = crate::test_util::TestDir::new("ingest-cancel");
        let synthetic_media = dir.join("sample.mkv");
        std::fs::write(&synthetic_media, b"synthetic-mkv-bytes").unwrap();
        let meeting_dir = dir.join("m-cancel");
        std::fs::create_dir_all(&meeting_dir).unwrap();

        let Some(python) = ["python3", "python"].into_iter().find(|p| {
            Command::new(p)
                .arg("--version")
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success())
        }) else {
            eprintln!("skipped: no Python interpreter found");
            return;
        };

        // 1) Cancellable slow ingest stops promptly and returns Ok(None).
        let slow_script = dir.join("slow_ingest.py");
        std::fs::write(
            &slow_script,
            "import json, sys, time\n\
             print(json.dumps({'event': 'progress', 'step': 'ingest', 'fraction': 0.25, 'message': 'decoding audio'}), flush=True)\n\
             time.sleep(30)\n",
        )
        .unwrap();

        let cfg = WorkerConfig {
            uv: "uv".into(),
            worker_dir: dir.to_path_buf(),
            env_dir: dir.join("env"),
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
        let req = IngestRequest {
            meeting_id: "m-cancel".into(),
            input_path: synthetic_media.clone(),
            meeting_dir: meeting_dir.clone(),
            mode: IngestMode::AudioAndSlides,
        };
        let launcher = Launcher {
            program: python.into(),
            args: vec![slow_script.into()],
        };
        let cancel = std::sync::Arc::new(AtomicBool::new(false));
        let cancel_on_progress = cancel.clone();
        let started = Instant::now();
        let mut saw_progress = false;
        let res = run_ingest_cancellable(Some(&launcher), &cfg, &req, Some(&cancel), |ev| {
            if matches!(ev, WorkerEvent::Progress { .. }) {
                saw_progress = true;
                cancel_on_progress.store(true, Ordering::SeqCst);
            }
        })
        .unwrap();
        assert!(
            saw_progress,
            "expected at least one progress event before cancel"
        );
        assert!(res.is_none(), "expected Ok(None) on cancellation");
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "cancellation took too long: {:?}",
            started.elapsed()
        );

        // 2) Corrupt media returns a graceful RunError without panicking.
        let err_script = dir.join("err_ingest.py");
        std::fs::write(
            &err_script,
            "import json, sys\n\
             print(json.dumps({'event': 'error', 'step': 'ingest', 'message': 'ValueError: corrupt mkv container'}), flush=True)\n\
             sys.exit(1)\n",
        )
        .unwrap();
        let err_launcher = Launcher {
            program: python.into(),
            args: vec![err_script.into()],
        };
        let err = run_ingest_cancellable(
            Some(&err_launcher),
            &cfg,
            &req,
            Some(&AtomicBool::new(false)),
            |_| {},
        )
        .unwrap_err();
        assert!(
            err.message.contains("corrupt mkv container"),
            "unexpected error: {}",
            err.message
        );
    }
}
