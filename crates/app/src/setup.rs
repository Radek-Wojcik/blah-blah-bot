//! Setup readiness: what the application needs before a meeting can be processed, checked
//! item by item, with a stable code, a short message and a suggested fix for each failure.
//!
//! The checks that touch the system (files, `PATH`, a child process) are small functions that
//! take their inputs as arguments, and the report itself ([`build_status`]) is a pure function
//! of the settings and a [`Probe`] of facts, so all of it is tested without Tauri. Nothing here
//! returns a token or key value; a stored token is reported as a yes or no.
//!
//! Paths a user supplies (the `uv` executable, `llama-server`, the language model, the worker
//! folder) are validated before they are saved: an absolute local path, an existing file of the
//! expected kind. A path is never handed to a shell and nothing is run from it except the
//! `--version` probe of a file that passed the check for `llama-server`.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::io::{BufReader, Read, Write};
use std::path::{Component, Path, PathBuf, Prefix};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub use queue::environment::env_ready;
use queue::environment::{self, env_files_present, mark_sync_finished, mark_sync_started};
use serde::{Deserialize, Serialize};
use store::LlmKind;

use crate::platform::{self, exe_name};
use crate::processing::ProcessingSettings;
#[cfg(test)]
use crate::uv_progress::NoSampler;
use crate::uv_progress::{
    merge_dry_run_with_baseline, parse_uv_dry_run, plan_from_uv_lock, FsSampler, UvPlan,
    UvProgressModel, UvSample, UvSampler, UvSnapshot, UvStage,
};

// ----- item keys and codes ---------------------------------------------------------------------

pub const KEY_WORKER_ENV: &str = "workerEnv";
pub const KEY_MODEL_WHISPER: &str = "model:whisper-turbo";
pub const KEY_MODEL_DIARIZATION: &str = "model:diarization";
pub const KEY_HF_TOKEN: &str = "hfToken";
pub const KEY_LLAMA_SERVER: &str = "llamaServer";
pub const KEY_LLM_MODEL: &str = "llmModel";
pub const KEY_VISION: &str = "vision";

/// Codes of the items; `process_meeting` returns the code of the first item that blocks it.
pub const CODE_WORKER_ENV: &str = "setup_worker_env";
/// On an `ok` worker environment item: it works, but the next sync changes it.
pub const CODE_ENV_OUTDATED: &str = "setup_env_outdated";
pub const CODE_MODEL_MISSING: &str = "setup_model_missing";
pub const CODE_HF_TOKEN: &str = "setup_hf_token";
pub const CODE_LLAMA_SERVER: &str = "setup_llama_server";
pub const CODE_LLM_MODEL: &str = "setup_llm_model";
pub const CODE_VISION: &str = "setup_vision";

/// How long `llama-server --version` may take.
pub const VERSION_TIMEOUT: Duration = Duration::from_secs(5);
/// An environment that takes longer than this to build is stopped.
const ENV_TIMEOUT: Duration = Duration::from_secs(2 * 3600);

// ----- path validation -------------------------------------------------------------------------

/// What a user-supplied path is meant to be.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PathKind {
    /// The `uv` executable.
    Uv,
    /// The `llama-server` executable.
    LlamaServer,
    /// A GGUF language model.
    LlmModel,
    /// The folder with the worker (`pyproject.toml`, `uv.lock`).
    WorkerDir,
    /// The folder of the downloaded models.
    ModelsDir,
}

impl PathKind {
    fn label(self) -> &'static str {
        match self {
            Self::Uv => "uv",
            Self::LlamaServer => "llama-server",
            Self::LlmModel => "language model",
            Self::WorkerDir => "worker folder",
            Self::ModelsDir => "models folder",
        }
    }
}

/// Why a path was refused. `code` is stable and machine readable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PathProblem {
    pub code: &'static str,
    pub message: String,
}

impl PathProblem {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

/// The answer of `check_setup_path`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PathCheck {
    pub ok: bool,
    pub code: Option<&'static str>,
    pub message: Option<String>,
}

impl From<Result<PathBuf, PathProblem>> for PathCheck {
    fn from(r: Result<PathBuf, PathProblem>) -> Self {
        match r {
            Ok(_) => Self {
                ok: true,
                code: None,
                message: None,
            },
            Err(p) => Self {
                ok: false,
                code: Some(p.code),
                message: Some(p.message),
            },
        }
    }
}

/// A file name without a folder (`uv`, `llama-server.exe`): it is looked up on `PATH`.
fn is_bare_name(raw: &str) -> bool {
    !raw.contains(['/', '\\'])
}

fn file_stem_lower(path: &Path) -> String {
    path.file_stem()
        .map(|s| s.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default()
}

/// A network or device path: executing or reading it would leave the machine.
fn is_network_or_device(path: &Path) -> bool {
    path.components().next().is_some_and(|c| match c {
        Component::Prefix(p) => !matches!(p.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)),
        _ => false,
    })
}

/// True when `path` is an existing absolute folder on a local drive (never a UNC share or device).
pub fn is_local_dir(path: &Path) -> bool {
    path.is_absolute() && !is_network_or_device(path) && path.is_dir()
}

/// Checks that `raw` names a folder on a local drive: an absolute path that is not a network
/// (a UNC share) or device path. Touching such a path sends the user's Windows credentials
/// to another machine, and a repository there is controlled by whoever runs that machine.
pub fn check_local_folder(label: &str, raw: &str) -> Result<(), PathProblem> {
    let path = Path::new(raw.trim());
    if !path.is_absolute() {
        return Err(PathProblem::new(
            "path_not_absolute",
            format!(
                "{label}: the path must be absolute ({}): {raw}",
                platform::ABSOLUTE_PATH_HINT
            ),
        ));
    }
    if is_network_or_device(path) {
        return Err(PathProblem::new(
            "path_network",
            format!("{label}: network and device paths are not accepted: {raw}"),
        ));
    }
    Ok(())
}

/// The first bytes of a file, fewer when it is shorter.
fn head(path: &Path, n: usize) -> std::io::Result<Vec<u8>> {
    let mut buf = Vec::with_capacity(n);
    std::fs::File::open(path)?
        .take(n as u64)
        .read_to_end(&mut buf)?;
    Ok(buf)
}

/// Whether the file starts like a GGUF model.
pub fn is_gguf(path: &Path) -> bool {
    head(path, 4).is_ok_and(|h| h == b"GGUF")
}

/// Looks for `file` in the folders of `path_var` (absolute entries only: a relative entry,
/// and so the current folder, is never searched).
pub fn find_on_path(file: &str, path_var: Option<&OsStr>) -> Option<PathBuf> {
    let var = path_var?;
    std::env::split_paths(var)
        .filter(|d| d.is_absolute())
        .map(|d| d.join(file))
        .find(|p| p.is_file())
}

/// Validates `raw` as a path of `kind` (see the module notes). `path_var` is used to look up
/// a bare name such as `uv`.
pub fn validate_path_in(
    kind: PathKind,
    raw: &str,
    path_var: Option<&OsStr>,
) -> Result<PathBuf, PathProblem> {
    let label = kind.label();
    let raw = raw.trim();
    if raw.is_empty() {
        return Err(PathProblem::new(
            "path_empty",
            format!("{label}: no path was given"),
        ));
    }
    let executable = matches!(kind, PathKind::Uv | PathKind::LlamaServer);
    if executable && is_bare_name(raw) {
        let name = Path::new(raw);
        let ok_name = match kind {
            PathKind::Uv => file_stem_lower(name) == "uv",
            _ => crate::downloads::is_llama_server_stem(&file_stem_lower(name)),
        };
        if !ok_name {
            return Err(PathProblem::new(
                "path_wrong_kind",
                format!("{label}: '{raw}' is not the name of this program; give the full path"),
            ));
        }
        let file = if Path::new(raw).extension().is_some() {
            raw.to_string()
        } else {
            exe_name(raw)
        };
        return find_on_path(&file, path_var).ok_or_else(|| {
            PathProblem::new(
                "path_not_found",
                format!("{label}: '{raw}' was not found on the PATH; give the full path"),
            )
        });
    }
    let path = PathBuf::from(raw);
    if !path.is_absolute() {
        return Err(PathProblem::new(
            "path_not_absolute",
            format!(
                "{label}: the path must be absolute ({}): {raw}",
                platform::ABSOLUTE_PATH_HINT
            ),
        ));
    }
    if is_network_or_device(&path) {
        return Err(PathProblem::new(
            "path_network",
            format!("{label}: network and device paths are not accepted: {raw}"),
        ));
    }
    let must_exist = kind != PathKind::ModelsDir;
    if !path.exists() {
        if must_exist {
            return Err(PathProblem::new(
                "path_not_found",
                format!("{label}: nothing exists at {raw}"),
            ));
        }
        return Ok(path);
    }
    match kind {
        PathKind::Uv | PathKind::LlamaServer | PathKind::LlmModel => {
            if !path.is_file() {
                return Err(PathProblem::new(
                    "path_not_file",
                    format!("{label}: this is not a file: {raw}"),
                ));
            }
        }
        PathKind::WorkerDir | PathKind::ModelsDir => {
            if !path.is_dir() {
                return Err(PathProblem::new(
                    "path_not_dir",
                    format!("{label}: this is not a folder: {raw}"),
                ));
            }
        }
    }
    check_kind(kind, &path, raw)?;
    Ok(path)
}

/// [`validate_path_in`] with the `PATH` of this process.
pub fn validate_path(kind: PathKind, raw: &str) -> Result<PathBuf, PathProblem> {
    validate_path_in(kind, raw, std::env::var_os("PATH").as_deref())
}

/// The content checks of an existing path.
fn check_kind(kind: PathKind, path: &Path, raw: &str) -> Result<(), PathProblem> {
    let label = kind.label();
    let wrong = |what: String| {
        Err(PathProblem::new(
            "path_wrong_kind",
            format!("{label}: {what}"),
        ))
    };
    match kind {
        PathKind::Uv | PathKind::LlamaServer => {
            let stem = file_stem_lower(path);
            let name_ok = if kind == PathKind::Uv {
                stem == "uv"
            } else {
                crate::downloads::is_llama_server_stem(&stem)
            };
            if !name_ok {
                let expected = if kind == PathKind::Uv {
                    exe_name("uv")
                } else {
                    format!(
                        "{} or {}",
                        exe_name("llama-server"),
                        exe_name(crate::downloads::MANAGED_LLAMA_STEM)
                    )
                };
                return wrong(format!("the file is not named {expected}: {raw}"));
            }
            if cfg!(windows) {
                let is_exe = path
                    .extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case("exe"));
                if !is_exe {
                    return wrong(format!("an .exe file is expected: {raw}"));
                }
                if head(path, 2).map_or(true, |h| h != b"MZ") {
                    return wrong(format!("this is not a Windows program: {raw}"));
                }
            }
        }
        PathKind::LlmModel => {
            let is_gguf_name = path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("gguf"));
            if !is_gguf_name {
                return wrong(format!("a .gguf file is expected: {raw}"));
            }
            if !is_gguf(path) {
                return wrong(format!("the file is not a valid GGUF model: {raw}"));
            }
            if is_projector_name(path) {
                return wrong(format!(
                    "this is a vision projector (mmproj), not a language model: {raw}"
                ));
            }
            if is_draft_model_path(path) {
                return wrong(format!(
                    "this is a helper file for faster summaries, not a language model: {raw}"
                ));
            }
        }
        PathKind::WorkerDir => {
            for file in ["pyproject.toml", "uv.lock"] {
                if !path.join(file).is_file() {
                    return wrong(format!("the folder has no {file}: {raw}"));
                }
            }
        }
        PathKind::ModelsDir => {}
    }
    Ok(())
}

fn is_projector_name(path: &Path) -> bool {
    path.file_name()
        .is_some_and(|n| n.to_string_lossy().to_ascii_lowercase().contains("mmproj"))
}

/// True for the draft model of speculative decoding (`mtp-*`): it only speeds up another model,
/// so it is never offered or accepted as a language model.
pub fn is_draft_model_name(name_lower: &str) -> bool {
    name_lower.starts_with("mtp-")
}

pub fn is_draft_model_path(path: &Path) -> bool {
    path.file_name()
        .is_some_and(|n| is_draft_model_name(&n.to_string_lossy().to_ascii_lowercase()))
}

/// True when `vl` appears as a token, as in `Qwen3-VL-8B`, `Qwen3VL-8B`, `Qwen3VL2B`, `qwen2.5vl-7b`, `vl-8b`.
pub fn has_vl_token(name_lower: &str) -> bool {
    let bytes = name_lower.as_bytes();
    let mut from = 0;
    while let Some(pos) = name_lower[from..].find("vl") {
        let start = from + pos;
        let end = start + 2;
        let before_ok = start == 0 || {
            let b = bytes[start - 1];
            b.is_ascii_digit() || b == b'-' || b == b'_' || b == b'.'
        };
        let after_ok = end >= bytes.len() || {
            let b = bytes[end];
            b.is_ascii_digit() || b == b'-' || b == b'_' || b == b'.'
        };
        if before_ok && after_ok {
            return true;
        }
        from = end;
    }
    false
}

/// True when a GGUF file name belongs to a vision/multimodal model rather than a text-only LLM.
pub fn is_vision_model_name(name_lower: &str) -> bool {
    has_vl_token(name_lower)
        || name_lower.contains("internvl")
        || name_lower.contains("vision")
        || name_lower.contains("llava")
        || name_lower.contains("pixtral")
        || name_lower.contains("minicpm-v")
}

fn is_vision_model_path(path: &Path) -> bool {
    path.file_name()
        .is_some_and(|n| is_vision_model_name(&n.to_string_lossy().to_ascii_lowercase()))
}

/// Checks the paths of `new` that differ from `current`: a stored path that went stale (a
/// moved file) must not stop the user from saving something unrelated. Empty means default.
pub fn validate_settings_paths(
    new: &ProcessingSettings,
    current: &ProcessingSettings,
) -> Result<(), PathProblem> {
    let fields: [(PathKind, &str, &str); 5] = [
        (PathKind::Uv, &new.uv_path, &current.uv_path),
        (
            PathKind::LlamaServer,
            &new.llama_server_path,
            &current.llama_server_path,
        ),
        (PathKind::WorkerDir, &new.worker_dir, &current.worker_dir),
        (PathKind::ModelsDir, &new.models_dir, &current.models_dir),
        (
            PathKind::LlmModel,
            &new.llm.managed.model_path,
            &current.llm.managed.model_path,
        ),
    ];
    for (kind, new_value, old_value) in fields {
        if new_value.trim().is_empty() || new_value.trim() == old_value.trim() {
            continue;
        }
        validate_path(kind, new_value)?;
    }
    Ok(())
}

// ----- finding tools ---------------------------------------------------------------------------

/// Where tools are looked for. Built from the process environment, or by hand in tests.
#[derive(Debug, Clone, Default)]
pub struct DetectEnv {
    pub path_var: Option<OsString>,
    pub local_app_data: Option<PathBuf>,
    pub user_profile: Option<PathBuf>,
    /// `BBB_LLAMA_SERVER`.
    pub llama_override: Option<OsString>,
    /// `HF_HOME`.
    pub hf_home: Option<PathBuf>,
    /// `HF_HUB_CACHE` or `HUGGINGFACE_HUB_CACHE`.
    pub hf_hub_cache: Option<PathBuf>,
    /// `OLLAMA_MODELS`.
    pub ollama_models: Option<PathBuf>,
    /// Fixed local drive roots (e.g. `C:\`, `D:\`), populated from the OS in [`Self::from_process`].
    pub fixed_drives: Vec<PathBuf>,
    /// Folders beyond the `PATH` where llama-server is installed (Linux).
    pub llama_dirs: Vec<PathBuf>,
    /// Model stores that are not under a folder searched anyway (Linux).
    pub model_dirs: Vec<PathBuf>,
}

impl DetectEnv {
    pub fn from_process() -> Self {
        let home = platform::home_dir();
        Self {
            path_var: std::env::var_os("PATH"),
            local_app_data: std::env::var_os("LOCALAPPDATA").map(PathBuf::from),
            llama_dirs: platform::llama_install_dirs(home.as_deref()),
            model_dirs: platform::model_store_dirs(home.as_deref()),
            user_profile: home,
            llama_override: std::env::var_os("BBB_LLAMA_SERVER"),
            hf_home: std::env::var_os("HF_HOME").map(PathBuf::from),
            hf_hub_cache: std::env::var_os("HF_HUB_CACHE")
                .or_else(|| std::env::var_os("HUGGINGFACE_HUB_CACHE"))
                .map(PathBuf::from),
            ollama_models: std::env::var_os("OLLAMA_MODELS").map(PathBuf::from),
            fixed_drives: fixed_local_drives(),
        }
    }
}

/// Whether a drive letter is a disk of this computer (fixed, removable or RAM), and not a
/// mapped network drive or a letter with nothing behind it. Asks Windows without touching the
/// drive.
pub fn is_local_drive(letter: u8) -> bool {
    #[cfg(windows)]
    {
        extern "system" {
            fn GetDriveTypeW(lp_root_path_name: *const u16) -> u32;
        }
        let root_w: [u16; 4] = [u16::from(letter), u16::from(b':'), u16::from(b'\\'), 0];
        // SAFETY: `root_w` is a valid null-terminated UTF-16 drive root path.
        let drive_type = unsafe { GetDriveTypeW(root_w.as_ptr()) };
        // DRIVE_REMOVABLE, DRIVE_FIXED, DRIVE_RAMDISK.
        matches!(drive_type, 2 | 3 | 6)
    }
    #[cfg(not(windows))]
    {
        let _ = letter;
        true
    }
}

/// Returns the root directories of all fixed local drives (never network, removable, or optical
/// drives). On Windows, queries `GetLogicalDrives` and filters by `DRIVE_FIXED`.
pub fn fixed_local_drives() -> Vec<PathBuf> {
    #[cfg(windows)]
    {
        const DRIVE_FIXED: u32 = 3;
        extern "system" {
            fn GetLogicalDrives() -> u32;
            fn GetDriveTypeW(lp_root_path_name: *const u16) -> u32;
        }
        // SAFETY: `GetLogicalDrives` takes no pointers and returns a bitmask of drive letters A..Z.
        let mask = unsafe { GetLogicalDrives() };
        let mut drives = Vec::new();
        for bit in 0..26u32 {
            if (mask & (1u32 << bit)) == 0 {
                continue;
            }
            let letter = (b'A' + bit as u8) as char;
            let root_w: [u16; 4] = [letter as u16, b':' as u16, b'\\' as u16, 0];
            // SAFETY: `root_w` is a valid null-terminated UTF-16 drive root path (e.g. "C:\\\0").
            let drive_type = unsafe { GetDriveTypeW(root_w.as_ptr()) };
            if drive_type == DRIVE_FIXED {
                drives.push(PathBuf::from(format!("{letter}:\\")));
            }
        }
        drives
    }
    #[cfg(not(windows))]
    {
        Vec::new()
    }
}

fn dirs_starting_with(parent: &Path, prefix: &str) -> Vec<PathBuf> {
    let Ok(read) = std::fs::read_dir(parent) else {
        return Vec::new();
    };
    let mut out: Vec<PathBuf> = read
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter(|e| {
            e.file_name()
                .to_string_lossy()
                .to_ascii_lowercase()
                .starts_with(prefix)
        })
        .map(|e| e.path())
        .collect();
    out.sort();
    out
}

/// The `llama-server` programs found on this machine, best first: the configured one, the
/// `BBB_LLAMA_SERVER` override, the `PATH`, WinGet and the usual install folders. Only
/// detection: nothing is downloaded and nothing is run.
pub fn detect_llama_candidates(configured: &str, env: &DetectEnv) -> Vec<PathBuf> {
    let name = exe_name("llama-server");
    let mut found: Vec<PathBuf> = Vec::new();
    let path_var = env.path_var.as_deref();
    let mut push = |p: PathBuf| {
        if validate_path_in(PathKind::LlamaServer, &p.to_string_lossy(), path_var).is_ok()
            && !found.contains(&p)
        {
            found.push(p);
        }
    };
    if !configured.trim().is_empty() {
        if let Ok(p) = validate_path_in(PathKind::LlamaServer, configured, path_var) {
            push(p);
        }
    }
    if let Some(o) = &env.llama_override {
        push(PathBuf::from(o));
    }
    if let Some(p) = find_on_path(&name, path_var) {
        push(p);
    }
    if let Some(local) = &env.local_app_data {
        push(local.join("Microsoft/WinGet/Links").join(&name));
        for dir in dirs_starting_with(&local.join("Microsoft/WinGet/Packages"), "ggml.llamacpp") {
            push(dir.join(&name));
        }
        for dir in dirs_starting_with(&local.join("Programs"), "llama.cpp") {
            push(dir.join(&name));
            push(dir.join("bin").join(&name));
        }
    }
    for dir in &env.llama_dirs {
        push(dir.join(&name));
    }
    found
}

/// Which `llama-server` the application uses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LlamaResolution {
    /// The path of the settings.
    Configured(PathBuf),
    /// Nothing in the settings: the first program found on this machine.
    Detected(PathBuf),
    NotSet,
    /// The path of the settings does not pass the check.
    Invalid {
        path: String,
        problem: PathProblem,
    },
}

pub fn resolve_llama(configured: &str, env: &DetectEnv) -> LlamaResolution {
    let configured = configured.trim();
    if configured.is_empty() {
        return detect_llama_candidates("", env)
            .into_iter()
            .next()
            .map_or(LlamaResolution::NotSet, LlamaResolution::Detected);
    }
    match validate_path_in(PathKind::LlamaServer, configured, env.path_var.as_deref()) {
        Ok(p) => LlamaResolution::Configured(p),
        Err(problem) => LlamaResolution::Invalid {
            path: configured.to_string(),
            problem,
        },
    }
}

impl LlamaResolution {
    /// The program to start, if there is one. A path that failed the check is never returned:
    /// a program that did not pass is not started (the readiness check says what to fix).
    pub fn path(&self) -> Option<PathBuf> {
        match self {
            Self::Configured(p) | Self::Detected(p) => Some(p.clone()),
            Self::NotSet | Self::Invalid { .. } => None,
        }
    }
}

/// The `uv` to run: the settings (a full path, or a bare `uv` looked up on the `PATH`), then
/// the one bundled with the installation (`<resources>/bin/uv.exe`), then the `PATH`. Looked up
/// by absolute folders only, so a `uv.exe` in the current folder is never picked up.
pub fn resolve_uv(
    configured: &str,
    resource_dir: Option<&Path>,
    path_var: Option<&OsStr>,
) -> Result<PathBuf, PathProblem> {
    if !configured.trim().is_empty() {
        return validate_path_in(PathKind::Uv, configured, path_var);
    }
    if let Some(dir) = resource_dir {
        let bundled = dir.join("bin").join(exe_name("uv"));
        if bundled.is_file() {
            return Ok(bundled);
        }
    }
    find_on_path(&exe_name("uv"), path_var).ok_or_else(|| {
        PathProblem::new(
            "tool_not_found",
            "uv was not found on this computer".to_string(),
        )
    })
}

/// `llama-server --version` with a time limit. The first line of the output on success.
pub fn probe_llama_version(path: &Path, timeout: Duration) -> Result<String, String> {
    let mut cmd = Command::new(path);
    cmd.arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    queue::job::isolate(&mut cmd);
    let mut child = cmd.spawn().map_err(|e| e.to_string())?;
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let reader = std::thread::spawn(move || {
        // llama.cpp prints its version on stderr.
        let mut text = String::new();
        if let Some(mut s) = stderr {
            let _ = s.by_ref().take(4096).read_to_string(&mut text);
        }
        if let Some(mut s) = stdout {
            let _ = s.by_ref().take(4096).read_to_string(&mut text);
        }
        text
    });
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if started.elapsed() > timeout => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("no answer within {} seconds", timeout.as_secs()));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(e) => return Err(e.to_string()),
        }
    };
    let text = reader.join().unwrap_or_default();
    let line = text
        .lines()
        .find(|l| l.to_ascii_lowercase().contains("version"))
        .or_else(|| text.lines().next())
        .unwrap_or("")
        .trim()
        .to_string();
    if status.success() {
        Ok(line)
    } else {
        Err(if line.is_empty() {
            format!("it exited with {status}")
        } else {
            line
        })
    }
}

// ----- GGUF files ------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum GgufKind {
    /// A text language model.
    Llm,
    /// A vision model (used for screenshot analysis, not the text-only language model picker).
    Vision,
    /// The projector of a vision model (`mmproj-*`).
    Mmproj,
}

impl GgufKind {
    fn sort_rank(self) -> u8 {
        match self {
            Self::Llm => 0,
            Self::Vision => 1,
            Self::Mmproj => 2,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GgufFile {
    pub path: String,
    /// Size in bytes.
    pub size: u64,
    pub kind: GgufKind,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelScanProgress {
    pub current_dir: String,
    pub found_count: usize,
    pub scanned_count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit_reached: Option<String>,
}

const GGUF_MAX_DEPTH: usize = 10;
const GGUF_EXPLICIT_MAX_DEPTH: usize = 16;
const GGUF_MAX_VISITED: usize = 25_000;
const GGUF_EXPLICIT_MAX_VISITED: usize = 200_000;
const GGUF_MAX_ENTRIES_PER_DIR: usize = 4096;
const GGUF_MAX_RESULTS: usize = 200;
const GGUF_MAX_DURATION: Duration = Duration::from_secs(15);
const GGUF_EXPLICIT_MAX_DURATION: Duration = Duration::from_secs(45);
const DRIVE_ROOT_MAX_DEPTH: usize = 4;
const DRIVE_ROOT_MAX_VISITED: usize = 4000;
const DRIVE_ROOT_PER_DRIVE_DURATION: Duration = Duration::from_secs(2);
const DRIVE_ROOT_TOTAL_DURATION: Duration = Duration::from_secs(6);
const ALL_DRIVES_TOTAL_DURATION: Duration = Duration::from_secs(25);
const SCAN_PROGRESS_THROTTLE: Duration = Duration::from_millis(120);
const HF_MAX_REPOS: usize = 200;

#[derive(Clone, Copy, PartialEq, Eq)]
enum ScanScope {
    ExplicitDir,
    CommonDirs,
    DriveRoot,
}

/// Operating-system and vendor folders are skipped only directly below a drive root
/// (`C:\Windows`, `D:\NVIDIA`), never deeper (`D:\Models\nvidia`) and never when the user chose
/// the folder explicitly.
fn is_system_or_vendor_dir(parent: &Path, name_lower: &str, known_roots: &HashSet<String>) -> bool {
    (parent.parent().is_none() || known_roots.contains(&normalize_path_key(parent)))
        && (name_lower.starts_with("$windows.~")
            || matches!(
                name_lower,
                "windows"
                    | "program files"
                    | "program files (x86)"
                    | "programdata"
                    | "recovery"
                    | "perflogs"
                    | "msocache"
                    | "windows.old"
                    | "winsxs"
                    | "intel"
                    | "amd"
                    | "nvidia"
                    | "drivers"
            ))
}

/// True for a folder like `C:\Users\<name>`.
fn is_user_profile_dir(dir: &Path) -> bool {
    dir.parent()
        .and_then(|p| p.file_name())
        .is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case("users"))
}

fn should_skip_scan_dir(
    parent: &Path,
    name_lower: &str,
    scope: ScanScope,
    known_roots: &HashSet<String>,
) -> bool {
    let parent_lower = parent
        .file_name()
        .map(|p| p.to_string_lossy().to_ascii_lowercase());
    let is_hidden_worktrees =
        name_lower == "worktrees" && parent_lower.as_deref().is_some_and(|p| p.starts_with('.'));
    let is_system_temp =
        name_lower == "temp" && matches!(parent_lower.as_deref(), Some("local" | "windows"));
    let always_skip = is_hidden_worktrees
        || is_system_temp
        || matches!(
            name_lower,
            "blobs"
                | "refs"
                | ".locks"
                | ".no_exist"
                | ".git"
                | "node_modules"
                | ".venv"
                | "venv"
                | "site-packages"
                | "target"
                | ".cargo"
                | "__pycache__"
                | "$recycle.bin"
                | "system volume information"
                | ".rustup"
                | ".gradle"
                | ".m2"
        )
        || is_system_or_vendor_dir(parent, name_lower, known_roots)
        || (scope != ScanScope::ExplicitDir
            && name_lower == "appdata"
            && is_user_profile_dir(parent));
    if always_skip || scope == ScanScope::ExplicitDir {
        return always_skip;
    }
    let common_skip = matches!(name_lower, "build" | "dist" | ".npm" | "onedrive");
    if common_skip || scope == ScanScope::CommonDirs {
        return common_skip;
    }
    name_lower == "users"
}

fn is_model_hint_dir(name_lower: &str) -> bool {
    name_lower.contains("model")
        || name_lower.contains("gguf")
        || name_lower.contains("huggingface")
        || name_lower.contains("lm-studio")
        || name_lower.contains("lmstudio")
        || name_lower.contains("ollama")
        || matches!(
            name_lower,
            "desktop" | "documents" | "downloads" | "ai" | "llm" | "llms"
        )
}

/// Windows reparse tag for an NTFS directory junction / mount point (`IO_REPARSE_TAG_MOUNT_POINT`).
const IO_REPARSE_TAG_MOUNT_POINT: u32 = 0xA000_0003;
/// Windows reparse tag for a symbolic link (`IO_REPARSE_TAG_SYMLINK`).
const IO_REPARSE_TAG_SYMLINK: u32 = 0xA000_000C;

/// True only for real symlinks and NTFS directory junctions, never for non-symlink reparse
/// points such as OneDrive Files On-Demand (`IO_REPARSE_TAG_CLOUD*`) or NTFS deduplication.
fn is_symlink_or_junction_reparse_tag(reparse_tag: u32) -> bool {
    matches!(
        reparse_tag,
        IO_REPARSE_TAG_SYMLINK | IO_REPARSE_TAG_MOUNT_POINT
    )
}

/// True when a directory entry should be skipped as a symlink or junction.
/// `DirEntry::file_type().is_symlink()` already covers both `IO_REPARSE_TAG_SYMLINK` and
/// `IO_REPARSE_TAG_MOUNT_POINT` in Rust's standard library without an extra syscall.
fn is_skipped_dir_link(is_symlink: bool, reparse_tag: Option<u32>) -> bool {
    is_symlink || reparse_tag.is_some_and(is_symlink_or_junction_reparse_tag)
}

fn normalize_path_key(path: &Path) -> String {
    let raw = path.to_string_lossy();
    if cfg!(windows) {
        raw.replace('/', "\\").to_ascii_lowercase()
    } else {
        raw.into_owned()
    }
}

fn join_segments(base: &Path, segments: &[&str]) -> PathBuf {
    segments.iter().fold(base.to_path_buf(), |p, s| p.join(s))
}

fn is_cloud_placeholder(meta: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_OFFLINE: u32 = 0x0000_1000;
        const FILE_ATTRIBUTE_RECALL_ON_OPEN: u32 = 0x0004_0000;
        const FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS: u32 = 0x0040_0000;
        let attrs = meta.file_attributes();
        (attrs
            & (FILE_ATTRIBUTE_OFFLINE
                | FILE_ATTRIBUTE_RECALL_ON_OPEN
                | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS))
            != 0
    }
    #[cfg(not(windows))]
    {
        let _ = meta;
        false
    }
}

struct ScanState<'a> {
    scope: ScanScope,
    max_depth: usize,
    max_visited: usize,
    deadline: Option<Instant>,
    cancel: &'a AtomicBool,
    total_scanned: usize,
    last_progress: Instant,
    last_dir: PathBuf,
    limit_reason: Option<&'static str>,
    on_progress: &'a mut dyn FnMut(&ModelScanProgress),
    /// Drive roots of this scan, in addition to filesystem roots, below which operating-system
    /// and vendor folders are skipped.
    root_keys: HashSet<String>,
    visited_dirs: HashSet<String>,
    seen_paths: HashSet<String>,
    out: Vec<GgufFile>,
}

impl<'a> ScanState<'a> {
    fn record_limit(&mut self, reason: &'static str) {
        if !self.cancel.load(Ordering::Relaxed) && self.limit_reason.is_none() {
            self.limit_reason = Some(reason);
        }
    }

    fn stopped(&mut self) -> bool {
        if self.cancel.load(Ordering::Relaxed) {
            return true;
        }
        if self.out.len() >= GGUF_MAX_RESULTS {
            self.record_limit("result limit");
            return true;
        }
        if self.deadline.is_some_and(|d| Instant::now() >= d) {
            self.record_limit("time limit");
            return true;
        }
        false
    }

    fn maybe_emit_progress(&mut self, dir: &Path, force: bool) {
        self.last_dir = dir.to_path_buf();
        if force || self.last_progress.elapsed() >= SCAN_PROGRESS_THROTTLE {
            self.last_progress = Instant::now();
            (self.on_progress)(&ModelScanProgress {
                current_dir: dir.to_string_lossy().into_owned(),
                found_count: self.out.len(),
                scanned_count: self.total_scanned,
                limit_reached: None,
            });
        }
    }
}

struct DirItem {
    rank: u8,
    name_lower: String,
    ft: std::fs::FileType,
    path: PathBuf,
}

/// True when `child` lies below `root` on a path-component boundary (`c:\users\al` is not a
/// parent of `c:\users\alice`). Both keys come from `normalize_path_key`.
fn key_is_inside(child: &str, root: &str) -> bool {
    let Some(rest) = child.strip_prefix(root) else {
        return false;
    };
    root.ends_with(['\\', '/']) || rest.starts_with(['\\', '/'])
}

fn canonical_dir_key(dir: &Path) -> String {
    match std::fs::canonicalize(dir) {
        Ok(canon) => normalize_path_key(&canon),
        Err(_) => normalize_path_key(dir),
    }
}

fn scan_one(root: &Path, visited: &mut usize, state: &mut ScanState<'_>) {
    // Priority queue ordered by (depth, hint_rank, seq): shallower levels first (BFS),
    // and model-hint directories before non-hint directories at each level.
    let mut queue: BinaryHeap<Reverse<(usize, u8, usize, PathBuf)>> = BinaryHeap::new();
    let mut next_seq: usize = 0;
    queue.push(Reverse((0, 0, next_seq, root.to_path_buf())));
    next_seq += 1;

    while let Some(Reverse((depth, _hint_rank, _seq, dir))) = queue.pop() {
        if depth > state.max_depth {
            continue;
        }
        if *visited >= state.max_visited {
            state.record_limit("entry limit");
            break;
        }
        if state.stopped() {
            break;
        }
        if !state.visited_dirs.insert(canonical_dir_key(&dir)) {
            continue;
        }
        state.maybe_emit_progress(&dir, false);
        let Ok(read) = std::fs::read_dir(&dir) else {
            continue;
        };
        let remaining = state.max_visited.saturating_sub(*visited);
        if remaining == 0 {
            state.record_limit("entry limit");
            break;
        }
        let dir_cap = remaining.min(GGUF_MAX_ENTRIES_PER_DIR);
        let mut items = Vec::new();
        for (idx, item) in read.enumerate() {
            if (idx & 63) == 0 && state.stopped() {
                return;
            }
            let Ok(entry) = item else {
                continue;
            };
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            let name_lower = entry.file_name().to_string_lossy().to_ascii_lowercase();
            let rank: u8 = if name_lower.ends_with(".gguf") {
                0
            } else if ft.is_dir() && is_model_hint_dir(&name_lower) {
                1
            } else {
                2
            };
            if items.len() >= dir_cap {
                state.record_limit("entry limit");
                break;
            }
            items.push(DirItem {
                rank,
                name_lower,
                ft,
                path: entry.path(),
            });
        }
        items.sort_by(|a, b| (a.rank, &a.name_lower).cmp(&(b.rank, &b.name_lower)));

        for item in items {
            *visited += 1;
            state.total_scanned += 1;
            if *visited > state.max_visited {
                state.record_limit("entry limit");
                return;
            }
            if state.stopped() {
                return;
            }
            if item.ft.is_dir() && !is_skipped_dir_link(item.ft.is_symlink(), None) {
                if depth < state.max_depth
                    && !should_skip_scan_dir(&dir, &item.name_lower, state.scope, &state.root_keys)
                {
                    let hint_rank: u8 = if is_model_hint_dir(&item.name_lower) {
                        0
                    } else {
                        1
                    };
                    queue.push(Reverse((depth + 1, hint_rank, next_seq, item.path)));
                    next_seq += 1;
                }
            } else if !item.ft.is_dir()
                && !is_draft_model_name(&item.name_lower)
                && item
                    .path
                    .extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case("gguf"))
            {
                let key = normalize_path_key(&item.path);
                if state.seen_paths.contains(&key) {
                    continue;
                }
                // Follows file symlinks (Hugging Face snapshots/<rev>/x.gguf -> ../../blobs/...).
                // A symlink to a directory named *.gguf has meta.is_file() == false and is ignored.
                let Ok(meta) = std::fs::metadata(&item.path) else {
                    continue;
                };
                if meta.is_file() && !is_cloud_placeholder(&meta) && is_gguf(&item.path) {
                    let kind = if is_projector_name(&item.path) {
                        GgufKind::Mmproj
                    } else if is_vision_model_path(&item.path) {
                        GgufKind::Vision
                    } else {
                        GgufKind::Llm
                    };
                    if state.seen_paths.insert(key) {
                        state.out.push(GgufFile {
                            path: item.path.to_string_lossy().into_owned(),
                            size: meta.len(),
                            kind,
                        });
                        state.maybe_emit_progress(&dir, true);
                    }
                }
            }
        }
    }
}

fn finalize_gguf_results(mut out: Vec<GgufFile>) -> Vec<GgufFile> {
    let mut seen = HashSet::new();
    out.retain(|f| seen.insert(normalize_path_key(Path::new(&f.path))));
    out.sort_by(|a, b| (a.kind.sort_rank(), &a.path).cmp(&(b.kind.sort_rank(), &b.path)));
    out
}

#[cfg(test)]
fn find_gguf_with_limits(
    priority_dirs: &[PathBuf],
    dirs: &[PathBuf],
    max_visited: usize,
    max_duration: Option<Duration>,
) -> Vec<GgufFile> {
    let cancel = AtomicBool::new(false);
    let mut noop = |_: &ModelScanProgress| {};
    find_gguf_full(
        priority_dirs,
        dirs,
        &[],
        &[],
        ScanScope::CommonDirs,
        false,
        GGUF_MAX_DEPTH,
        max_visited,
        max_duration,
        &cancel,
        &mut noop,
    )
}

#[allow(clippy::too_many_arguments)]
fn find_gguf_full(
    priority_dirs: &[PathBuf],
    dirs: &[PathBuf],
    drive_roots: &[PathBuf],
    known_roots: &[PathBuf],
    dirs_scope: ScanScope,
    priority_uses_deadline: bool,
    max_depth: usize,
    max_visited: usize,
    max_duration: Option<Duration>,
    cancel: &AtomicBool,
    on_progress: &mut dyn FnMut(&ModelScanProgress),
) -> Vec<GgufFile> {
    let scan_started = Instant::now();
    let deadline_if_timed = max_duration.map(|d| scan_started + d);
    let mut state = ScanState {
        scope: ScanScope::ExplicitDir,
        max_depth,
        max_visited,
        deadline: if priority_uses_deadline {
            deadline_if_timed
        } else {
            None
        },
        cancel,
        total_scanned: 0,
        last_progress: scan_started
            .checked_sub(SCAN_PROGRESS_THROTTLE)
            .unwrap_or(scan_started),
        last_dir: PathBuf::new(),
        limit_reason: None,
        on_progress,
        root_keys: drive_roots
            .iter()
            .chain(known_roots)
            .map(|r| normalize_path_key(r))
            .collect(),
        visited_dirs: HashSet::new(),
        seen_paths: HashSet::new(),
        out: Vec::new(),
    };
    // An explicit scan shares one entry budget across the priority folders and the chosen folder;
    // the automatic scan gives every folder its own budget.
    let shared_budget = dirs_scope == ScanScope::ExplicitDir;

    let mut shared_visited = 0;
    for dir in priority_dirs {
        if state.stopped() {
            break;
        }
        if !is_local_dir(dir) {
            continue;
        }
        let mut own_visited = 0;
        scan_one(
            dir,
            if shared_budget {
                &mut shared_visited
            } else {
                &mut own_visited
            },
            &mut state,
        );
    }

    state.scope = dirs_scope;
    state.deadline = if priority_uses_deadline {
        deadline_if_timed
    } else {
        max_duration.map(|d| Instant::now() + d)
    };
    for dir in dirs {
        if state.stopped() {
            break;
        }
        if !is_local_dir(dir) {
            continue;
        }
        let mut own_visited = 0;
        scan_one(
            dir,
            if shared_budget {
                &mut shared_visited
            } else {
                &mut own_visited
            },
            &mut state,
        );
    }

    // The best-effort drive-root walk is bounded by design; hitting its own caps is not reported
    // as a limit when the earlier phases finished without one (a full result list still is).
    let earlier_limit = state.limit_reason;
    if !drive_roots.is_empty()
        && !cancel.load(Ordering::Relaxed)
        && state.out.len() < GGUF_MAX_RESULTS
    {
        let overall_deadline = scan_started + ALL_DRIVES_TOTAL_DURATION;
        let total_drive_deadline =
            (Instant::now() + DRIVE_ROOT_TOTAL_DURATION).min(overall_deadline);
        state.scope = ScanScope::DriveRoot;
        state.max_depth = DRIVE_ROOT_MAX_DEPTH;
        state.max_visited = DRIVE_ROOT_MAX_VISITED;
        for root in drive_roots {
            let now = Instant::now();
            if now >= total_drive_deadline {
                state.record_limit("time limit");
                break;
            }
            if cancel.load(Ordering::Relaxed) || state.out.len() >= GGUF_MAX_RESULTS {
                if state.out.len() >= GGUF_MAX_RESULTS {
                    state.record_limit("result limit");
                }
                break;
            }
            if !is_local_dir(root) {
                continue;
            }
            let per_drive_deadline =
                (now + DRIVE_ROOT_PER_DRIVE_DURATION).min(total_drive_deadline);
            state.deadline = Some(per_drive_deadline);
            let mut drive_visited = 0;
            scan_one(root, &mut drive_visited, &mut state);
        }
        if earlier_limit.is_none() && state.out.len() < GGUF_MAX_RESULTS {
            state.limit_reason = None;
        }
    }

    if !cancel.load(Ordering::Relaxed) {
        if let Some(reason) = state.limit_reason {
            (state.on_progress)(&ModelScanProgress {
                current_dir: state.last_dir.to_string_lossy().into_owned(),
                found_count: state.out.len(),
                scanned_count: state.total_scanned,
                limit_reached: Some(reason.to_string()),
            });
        }
    }

    finalize_gguf_results(state.out)
}

/// Returns likely model/user-profile subdirectories located strictly inside `root` so that
/// scanning a broad folder (such as `C:\`) visits Desktop, Documents, Downloads, and Models
/// before generic or large decoy subtrees.
fn prioritized_subdirs_in(root: &Path, env: &DetectEnv) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let mut seen = HashSet::new();
    let root_key = canonical_dir_key(root);
    let mut push_if_inside = |candidate: PathBuf| {
        if !is_local_dir(&candidate) {
            return;
        }
        let cand_key = canonical_dir_key(&candidate);
        if cand_key == root_key || !key_is_inside(&cand_key, &root_key) {
            return;
        }
        if seen.insert(cand_key) {
            dirs.push(candidate);
        }
    };
    if let Some(home) = &env.user_profile {
        for sub in ["Models", "models", "Desktop", "Documents", "Downloads"] {
            push_if_inside(home.join(sub));
        }
        push_if_inside(home.clone());
    }
    for sub in [
        "Models",
        "models",
        "Desktop",
        "Documents",
        "Downloads",
        "AI",
        "LLM",
        "LLMs",
        "GGUF",
    ] {
        push_if_inside(root.join(sub));
    }
    dirs
}

#[cfg(test)]
fn find_gguf_with_limit(dirs: &[PathBuf], max_visited: usize) -> Vec<GgufFile> {
    find_gguf_with_limits(&[], dirs, max_visited, None)
}

/// The GGUF files below `dirs` (depth-limited, time-bounded, no network drives, directory links
/// are not followed), language models first. A file that does not start with the GGUF marker is
/// left out.
#[cfg(test)]
pub fn find_gguf(dirs: &[PathBuf]) -> Vec<GgufFile> {
    find_gguf_with_limits(&[], dirs, GGUF_MAX_VISITED, Some(GGUF_MAX_DURATION))
}

#[allow(clippy::too_many_arguments)]
fn find_gguf_in_dir_with_env_and_limits(
    dir: &Path,
    env: &DetectEnv,
    max_depth: usize,
    max_visited: usize,
    max_duration: Option<Duration>,
    cancel: &AtomicBool,
    on_progress: &mut dyn FnMut(&ModelScanProgress),
) -> Vec<GgufFile> {
    let priority = prioritized_subdirs_in(dir, env);
    find_gguf_full(
        &priority,
        &[dir.to_path_buf()],
        &[],
        &env.fixed_drives,
        ScanScope::ExplicitDir,
        true,
        max_depth,
        max_visited,
        max_duration,
        cancel,
        on_progress,
    )
}

/// Scans a user-chosen folder recursively with generous depth/entry budgets, prioritising likely
/// user/model locations first, with cancellation and throttled progress callbacks.
pub fn find_gguf_in_dir_cancellable(
    dir: &Path,
    cancel: &AtomicBool,
    mut on_progress: impl FnMut(&ModelScanProgress),
) -> Vec<GgufFile> {
    let env = DetectEnv::from_process();
    find_gguf_in_dir_with_env_and_limits(
        dir,
        &env,
        GGUF_EXPLICIT_MAX_DEPTH,
        GGUF_EXPLICIT_MAX_VISITED,
        Some(GGUF_EXPLICIT_MAX_DURATION),
        cancel,
        &mut on_progress,
    )
}

/// Like [`find_gguf`], but scans `priority_dirs` (such as the app's own downloads and models
/// folders) first without the global time cap so previously downloaded app models are always
/// found before broad user folders are scanned.
#[cfg(test)]
pub fn find_gguf_prioritized(priority_dirs: &[PathBuf], dirs: &[PathBuf]) -> Vec<GgufFile> {
    find_gguf_with_limits(
        priority_dirs,
        dirs,
        GGUF_MAX_VISITED,
        Some(GGUF_MAX_DURATION),
    )
}

/// Full multi-drive scan: priority app folders first, then common model folders across all fixed
/// local drives, then a bounded-depth walk of fixed drive roots (non-home drives first).
/// Cancellable via `cancel` and reports throttled progress via `on_progress`.
pub fn find_gguf_all_drives_cancellable(
    priority_dirs: &[PathBuf],
    common_dirs: &[PathBuf],
    drive_roots: &[PathBuf],
    cancel: &AtomicBool,
    mut on_progress: impl FnMut(&ModelScanProgress),
) -> Vec<GgufFile> {
    find_gguf_full(
        priority_dirs,
        common_dirs,
        drive_roots,
        &[],
        ScanScope::CommonDirs,
        false,
        GGUF_MAX_DEPTH,
        GGUF_MAX_VISITED,
        Some(GGUF_MAX_DURATION),
        cancel,
        &mut on_progress,
    )
}

/// Returns fixed local drive roots ordered with secondary (non-home) drives before the drive that
/// holds the home folder, so a large system drive does not delay discovering models on data drives.
pub fn ordered_drive_roots(env: &DetectEnv) -> Vec<PathBuf> {
    let home_prefix = env
        .user_profile
        .as_ref()
        .and_then(|p| p.components().next())
        .map(|c| c.as_os_str().to_string_lossy().to_ascii_lowercase());
    let mut secondary = Vec::new();
    let mut primary = Vec::new();
    let mut seen = HashSet::new();
    for drive in &env.fixed_drives {
        if !is_local_dir(drive) {
            continue;
        }
        let key = drive.to_string_lossy().to_ascii_lowercase();
        if !seen.insert(key) {
            continue;
        }
        let drive_prefix = drive
            .components()
            .next()
            .map(|c| c.as_os_str().to_string_lossy().to_ascii_lowercase());
        if home_prefix.is_some() && drive_prefix == home_prefix {
            primary.push(drive.clone());
        } else {
            secondary.push(drive.clone());
        }
    }
    secondary.extend(primary);
    secondary
}

fn push_local_unique(dirs: &mut Vec<PathBuf>, seen: &mut HashSet<String>, candidate: PathBuf) {
    if !is_local_dir(&candidate) {
        return;
    }
    let key = normalize_path_key(&candidate);
    if seen.insert(key) {
        dirs.push(candidate);
    }
}

/// Expands `<hub>/models--*/snapshots/*` directories inside a local Hugging Face cache.
fn hf_snapshot_dirs(hub: &Path) -> Vec<PathBuf> {
    if !is_local_dir(hub) {
        return Vec::new();
    }
    let mut snapshots = Vec::new();
    for model_dir in dirs_starting_with(hub, "models--")
        .into_iter()
        .take(HF_MAX_REPOS)
    {
        let snaps_root = model_dir.join("snapshots");
        let Ok(read) = std::fs::read_dir(&snaps_root) else {
            continue;
        };
        let mut rev_dirs: Vec<PathBuf> = read
            .flatten()
            .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
            .map(|e| e.path())
            .collect();
        rev_dirs.sort();
        snapshots.extend(rev_dirs);
    }
    snapshots
}

/// The folders where language models usually are: the models folder of the settings, the
/// LM Studio, Ollama, llama.cpp and Hugging Face caches (`hub/models--*/snapshots/*`), the user's
/// `Models`, `Downloads`, `Documents` and `Desktop` folders, and typical model folders on all
/// fixed local drives. Network and device paths are skipped.
pub fn common_model_dirs(models_dir: &str, env: &DetectEnv) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let mut seen = HashSet::new();
    if !models_dir.trim().is_empty() {
        push_local_unique(&mut dirs, &mut seen, PathBuf::from(models_dir.trim()));
    }
    if let Some(home) = &env.user_profile {
        push_local_unique(
            &mut dirs,
            &mut seen,
            join_segments(home, &[".lmstudio", "models"]),
        );
        push_local_unique(
            &mut dirs,
            &mut seen,
            join_segments(home, &[".cache", "lm-studio", "models"]),
        );
    }
    if let Some(ollama) = &env.ollama_models {
        push_local_unique(&mut dirs, &mut seen, ollama.clone());
    }
    if let Some(home) = &env.user_profile {
        push_local_unique(
            &mut dirs,
            &mut seen,
            join_segments(home, &[".ollama", "models"]),
        );
    }
    for store in &env.model_dirs {
        push_local_unique(&mut dirs, &mut seen, store.clone());
    }
    let mut hf_hubs = Vec::new();
    let mut seen_hubs = HashSet::new();
    let mut push_hub = |hub: PathBuf| {
        if seen_hubs.insert(normalize_path_key(&hub)) {
            hf_hubs.push(hub);
        }
    };
    if let Some(hub) = &env.hf_hub_cache {
        push_hub(hub.clone());
    }
    if let Some(hf_home) = &env.hf_home {
        push_hub(hf_home.join("hub"));
    }
    if let Some(home) = &env.user_profile {
        push_hub(join_segments(home, &[".cache", "huggingface", "hub"]));
    }
    for drive in &env.fixed_drives {
        push_hub(join_segments(drive, &["HuggingFace", "hub"]));
        push_hub(join_segments(drive, &["huggingface", "hub"]));
        push_hub(join_segments(drive, &[".cache", "huggingface", "hub"]));
    }
    for hub in hf_hubs {
        for snap in hf_snapshot_dirs(&hub) {
            push_local_unique(&mut dirs, &mut seen, snap);
        }
        push_local_unique(&mut dirs, &mut seen, hub);
    }
    if let Some(home) = &env.user_profile {
        push_local_unique(&mut dirs, &mut seen, home.join("Models"));
        push_local_unique(&mut dirs, &mut seen, home.join("models"));
        push_local_unique(&mut dirs, &mut seen, home.join("Desktop"));
        push_local_unique(&mut dirs, &mut seen, home.join("Documents"));
        push_local_unique(&mut dirs, &mut seen, home.join("Downloads"));
    }
    if let Some(local) = &env.local_app_data {
        push_local_unique(&mut dirs, &mut seen, local.join("llama.cpp"));
    }
    for drive in &env.fixed_drives {
        for rel in [
            &["Models"][..],
            &["models"],
            &["AI"],
            &["LLM"],
            &["LLMs"],
            &["GGUF"],
            &["LMStudio", "models"],
            &["lm-studio", "models"],
            &[".lmstudio", "models"],
            &["Ollama", "models"],
            &[".ollama", "models"],
            &["Downloads"],
            &["Documents"],
            &["Desktop"],
            &["llama.cpp"],
        ] {
            push_local_unique(&mut dirs, &mut seen, join_segments(drive, rel));
        }
    }
    // The whole profile is the broadest (and slowest) location, so it goes last.
    if let Some(home) = &env.user_profile {
        push_local_unique(&mut dirs, &mut seen, home.clone());
    }
    dirs
}

// ----- the report ------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ItemState {
    Ok,
    Missing,
    Invalid,
    Skipped,
    Working,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SetupItem {
    pub key: String,
    pub state: ItemState,
    /// Stable code of a problem; absent for `ok` and `skipped`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<&'static str>,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fix_hint: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SetupStatus {
    /// Every item is `ok` or `skipped`.
    pub ready: bool,
    pub first_run_done: bool,
    pub items: Vec<SetupItem>,
    /// `llama-server` programs found on this machine.
    pub llama_candidates: Vec<String>,
    /// One-time notice when a legacy Roaming `worker-venv` folder still exists on disk.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub legacy_venv_notice: Option<String>,
}

/// Facts about the machine, gathered by the caller.
pub struct Probe {
    pub uv: Result<PathBuf, PathProblem>,
    pub worker_dir: Result<PathBuf, PathProblem>,
    pub env_ready: bool,
    pub env_working: bool,
    /// A sync is changing an environment that was ready; work can wait for it.
    pub env_updating: bool,
    /// The environment is ready, but not what a sync would build now.
    pub env_outdated: bool,
    /// Which models the worker reports as cached; `None` when it could not be asked.
    pub models: Option<HashMap<String, bool>>,
    pub models_working: bool,
    /// Keys of the models being downloaded while `models_working` is set. Empty means
    /// unknown: every model is then reported as downloading, because the cache state is not
    /// probed while a download runs.
    pub models_active_keys: Vec<String>,
    pub hf_token_set: bool,
    pub llama: LlamaResolution,
    pub llama_working: bool,
    /// Result of `--version`, when it was tried.
    pub llama_version: Option<Result<String, String>>,
    pub llama_candidates: Vec<PathBuf>,
    /// The check of the configured language-model file; `None` while no path is set.
    pub llm_model: Option<Result<PathBuf, PathProblem>>,
    pub llm_working: bool,
    /// One-time migration notice when an old Roaming `worker-venv` exists.
    pub legacy_venv_notice: Option<String>,
}

impl Probe {
    /// A machine with nothing set up.
    #[cfg(test)]
    pub fn empty() -> Self {
        Self {
            uv: Err(PathProblem::new("tool_not_found", "uv was not found")),
            worker_dir: Err(PathProblem::new("path_not_found", "no worker folder")),
            env_ready: false,
            env_working: false,
            env_updating: false,
            env_outdated: false,
            models: None,
            models_working: false,
            models_active_keys: Vec::new(),
            hf_token_set: false,
            llama: LlamaResolution::NotSet,
            llama_working: false,
            llama_version: None,
            llama_candidates: Vec::new(),
            llm_model: None,
            llm_working: false,
            legacy_venv_notice: None,
        }
    }
}

fn item(
    key: &str,
    state: ItemState,
    code: &'static str,
    message: impl Into<String>,
    hint: impl Into<String>,
) -> SetupItem {
    let problem = matches!(
        state,
        ItemState::Missing | ItemState::Invalid | ItemState::Working
    );
    SetupItem {
        key: key.into(),
        state,
        code: problem.then_some(code),
        message: message.into(),
        fix_hint: Some(hint.into()).filter(|h: &String| !h.is_empty()),
    }
}

fn ok(key: &str, message: impl Into<String>) -> SetupItem {
    item(key, ItemState::Ok, "", message, "")
}

fn skipped(key: &str, message: impl Into<String>, hint: impl Into<String>) -> SetupItem {
    item(key, ItemState::Skipped, "", message, hint)
}

fn worker_env_item(p: &Probe) -> SetupItem {
    let key = KEY_WORKER_ENV;
    // First: a set-up run that updates an environment is both.
    if p.env_updating {
        return item(
            key,
            ItemState::Working,
            CODE_WORKER_ENV,
            "The processing environment is being updated.",
            "Processing waits for it.",
        );
    }
    if p.env_working {
        return item(
            key,
            ItemState::Working,
            CODE_WORKER_ENV,
            "The processing environment is being prepared.",
            "Wait until it finishes; the first run downloads several GB.",
        );
    }
    if let Err(problem) = &p.uv {
        let state = if problem.code == "tool_not_found" {
            ItemState::Missing
        } else {
            ItemState::Invalid
        };
        return item(
            key,
            state,
            CODE_WORKER_ENV,
            format!(
                "uv, the installer of the processing environment, is not available: {}.",
                problem.message
            ),
            format!(
                "Install uv, or set the path to {} in Settings > Processing.",
                exe_name("uv")
            ),
        );
    }
    if let Err(problem) = &p.worker_dir {
        return item(
            key,
            ItemState::Invalid,
            CODE_WORKER_ENV,
            format!("The processing worker was not found: {}.", problem.message),
            "Reinstall the application, or set the worker folder in Settings > Processing.",
        );
    }
    if !p.env_ready {
        return item(
            key,
            ItemState::Missing,
            CODE_WORKER_ENV,
            "The processing environment has not been created yet.",
            "Prepare it in the setup. The first run needs a network connection and downloads several GB.",
        );
    }
    if p.env_outdated {
        return SetupItem {
            code: Some(CODE_ENV_OUTDATED),
            fix_hint: Some("Update it in the setup, or just process a meeting.".into()),
            ..ok(key, "The processing environment needs an update.")
        };
    }
    ok(key, "The processing environment is ready.")
}

/// Whether the model `key` is being downloaded right now.
fn model_downloading(p: &Probe, key: &str) -> bool {
    p.models_working
        && (p.models_active_keys.is_empty() || p.models_active_keys.iter().any(|k| k == key))
}

fn model_item(p: &Probe, key: &str, name: &str, hint_missing: &str) -> SetupItem {
    let model_key = key.trim_start_matches("model:");
    if model_downloading(p, model_key) {
        return item(
            key,
            ItemState::Working,
            CODE_MODEL_MISSING,
            format!("{name} is being downloaded."),
            "Wait until the download finishes.",
        );
    }
    match &p.models {
        None if p.env_updating => skipped(
            key,
            format!("{name} is checked again after the environment update."),
            "",
        ),
        None if p.models_working => item(
            key,
            ItemState::Missing,
            CODE_MODEL_MISSING,
            format!("{name} is not downloaded."),
            "Download it when the current download finishes.",
        ),
        None => item(
            key,
            ItemState::Missing,
            CODE_MODEL_MISSING,
            format!("{name} cannot be checked until the processing environment is ready."),
            "Prepare the processing environment first, then download the model.",
        ),
        Some(m) if m.get(model_key).copied().unwrap_or(false) => {
            ok(key, format!("{name} is downloaded."))
        }
        Some(_) => item(
            key,
            ItemState::Missing,
            CODE_MODEL_MISSING,
            format!("{name} is not downloaded."),
            hint_missing,
        ),
    }
}

fn hf_token_item(p: &Probe) -> SetupItem {
    let diarization_cached = p
        .models
        .as_ref()
        .is_some_and(|m| m.get("diarization").copied().unwrap_or(false));
    if p.hf_token_set {
        ok(KEY_HF_TOKEN, "A Hugging Face token is stored.")
    } else if p.models.is_none() && p.env_updating {
        skipped(
            KEY_HF_TOKEN,
            "Whether a Hugging Face token is needed is checked after the environment update.",
            "",
        )
    } else if diarization_cached {
        skipped(
            KEY_HF_TOKEN,
            "No Hugging Face token is stored, and none is needed: the speaker model is already downloaded.",
            "",
        )
    } else {
        item(
            KEY_HF_TOKEN,
            ItemState::Missing,
            CODE_HF_TOKEN,
            "No Hugging Face token is stored. The speaker model needs one.",
            "Accept the terms of the speaker model on Hugging Face, create a read token and enter it in the setup.",
        )
    }
}

fn llama_needed(s: &ProcessingSettings) -> bool {
    (s.describe_screenshots && !s.skip_screenshot_analysis)
        || (s.llm.default_kind == LlmKind::Managed && !s.skip_reports)
}

fn llama_item(s: &ProcessingSettings, p: &Probe) -> SetupItem {
    let key = KEY_LLAMA_SERVER;
    if p.llama_working {
        return item(
            key,
            ItemState::Working,
            CODE_LLAMA_SERVER,
            "llama-server is being downloaded.",
            "Wait until the download finishes.",
        );
    }
    let found = |path: &Path, detected: bool| match &p.llama_version {
        Some(Err(e)) => item(
            key,
            ItemState::Invalid,
            CODE_LLAMA_SERVER,
            format!("llama-server at {} did not run: {e}.", path.display()),
            "Check the file, or choose another llama-server in the setup.",
        ),
        version => {
            let how = if detected {
                "found automatically"
            } else {
                "set in the settings"
            };
            let extra = match version {
                Some(Ok(v)) if !v.is_empty() => format!(" ({v})"),
                _ => String::new(),
            };
            ok(
                key,
                format!("llama-server {how}: {}{extra}.", path.display()),
            )
        }
    };
    match &p.llama {
        LlamaResolution::Configured(path) => found(path, false),
        LlamaResolution::Detected(path) => found(path, true),
        LlamaResolution::Invalid { problem, .. } => item(
            key,
            ItemState::Invalid,
            CODE_LLAMA_SERVER,
            format!(
                "The llama-server path in the settings is not usable: {}.",
                problem.message
            ),
            format!(
                "Choose a detected llama-server or enter the full path to {} in the setup.",
                exe_name("llama-server")
            ),
        ),
        LlamaResolution::NotSet if llama_needed(s) => item(
            key,
            ItemState::Missing,
            CODE_LLAMA_SERVER,
            "llama-server was not found on this computer.",
            platform::LLAMA_INSTALL_HINT,
        ),
        LlamaResolution::NotSet => skipped(
            key,
            "llama-server is not needed with the current choices.",
            "",
        ),
    }
}

fn no_model_chosen(s: &ProcessingSettings) -> SetupItem {
    if s.skip_reports {
        skipped(
            KEY_LLM_MODEL,
            "Reports are turned off: meetings get a transcript only.",
            "Choose a language model in the setup to get reports.",
        )
    } else {
        item(
            KEY_LLM_MODEL,
            ItemState::Missing,
            CODE_LLM_MODEL,
            "No language model was chosen, so no report can be written.",
            "Choose a .gguf model file, use an external server, or skip reports for now (transcripts only).",
        )
    }
}

fn llm_item(s: &ProcessingSettings, p: &Probe) -> SetupItem {
    if p.llm_working {
        return item(
            KEY_LLM_MODEL,
            ItemState::Working,
            CODE_LLM_MODEL,
            "The language model is being downloaded.",
            "Wait until the download finishes.",
        );
    }
    match s.llm.default_kind {
        LlmKind::External => {
            let e = &s.llm.external;
            if e.base_url.trim().is_empty() || e.model.trim().is_empty() {
                return no_model_chosen(s);
            }
            let host = queue::worker::url_host(&e.base_url).unwrap_or_default();
            ok(
                KEY_LLM_MODEL,
                format!("The language model runs on an external server ({host})."),
            )
        }
        _ => match &p.llm_model {
            None => no_model_chosen(s),
            Some(Ok(path)) => ok(
                KEY_LLM_MODEL,
                format!(
                    "Language model: {}.",
                    path.file_name().unwrap_or_default().to_string_lossy()
                ),
            ),
            Some(Err(problem)) => item(
                KEY_LLM_MODEL,
                if problem.code == "path_not_found" {
                    ItemState::Missing
                } else {
                    ItemState::Invalid
                },
                CODE_LLM_MODEL,
                format!(
                    "The chosen language model cannot be used: {}.",
                    problem.message
                ),
                "Choose the model file again in the setup.",
            ),
        },
    }
}

fn vision_item(s: &ProcessingSettings, p: &Probe) -> SetupItem {
    if !s.describe_screenshots || s.skip_screenshot_analysis {
        return skipped(
            KEY_VISION,
            "Screenshot analysis is turned off.",
            "Turn it on in Settings > AI Models to have screenshots described.",
        );
    }
    if model_downloading(p, "vision") {
        return item(
            KEY_VISION,
            ItemState::Working,
            CODE_VISION,
            "The screenshot model is being downloaded.",
            "Wait until the download finishes.",
        );
    }
    match &p.models {
        Some(m) if m.get("vision").copied().unwrap_or(false) => {
            ok(KEY_VISION, "The screenshot model is downloaded.")
        }
        None if p.env_updating => skipped(
            KEY_VISION,
            "The screenshot model is checked again after the environment update.",
            "",
        ),
        Some(_) => item(
            KEY_VISION,
            ItemState::Missing,
            CODE_VISION,
            "The screenshot model is not downloaded.",
            "Download it in the setup (about 5 GB), or skip screenshot analysis.",
        ),
        None if p.models_working => item(
            KEY_VISION,
            ItemState::Missing,
            CODE_VISION,
            "The screenshot model is not downloaded.",
            "Download it when the current download finishes.",
        ),
        None => item(
            KEY_VISION,
            ItemState::Missing,
            CODE_VISION,
            "The screenshot model cannot be checked until the processing environment is ready.",
            "Prepare the processing environment first, then download the model or skip screenshot analysis.",
        ),
    }
}

/// The report: one item per requirement, in the order a user fixes them.
pub fn build_status(s: &ProcessingSettings, p: &Probe) -> SetupStatus {
    let items = vec![
        worker_env_item(p),
        model_item(
            p,
            KEY_MODEL_WHISPER,
            "The speech recognition model (Whisper turbo)",
            "Download it in the setup (about 1.6 GB).",
        ),
        model_item(
            p,
            KEY_MODEL_DIARIZATION,
            "The speaker model (pyannote)",
            if p.hf_token_set {
                "Accept its terms on Hugging Face if you have not, then download it in the setup."
            } else {
                "Enter a Hugging Face token (after accepting the model terms), then download it in the setup."
            },
        ),
        hf_token_item(p),
        llama_item(s, p),
        llm_item(s, p),
        vision_item(s, p),
    ];
    SetupStatus {
        ready: items
            .iter()
            .all(|i| matches!(i.state, ItemState::Ok | ItemState::Skipped)),
        first_run_done: s.first_run_done,
        items,
        llama_candidates: p
            .llama_candidates
            .iter()
            .map(|c| c.to_string_lossy().into_owned())
            .collect(),
        legacy_venv_notice: p.legacy_venv_notice.clone(),
    }
}

/// What a job will need beyond the always-needed pieces.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JobNeeds {
    /// The meeting has screenshots and their analysis is on.
    pub vision: bool,
    /// The job extracts with the managed (local) language model.
    pub llm_local: bool,
    /// The meeting has a cycle, but no language model is chosen and reports are not skipped.
    pub llm_missing: bool,
}

fn is_blocking(state: ItemState) -> bool {
    matches!(
        state,
        ItemState::Missing | ItemState::Invalid | ItemState::Working
    )
}

/// The worker-environment blocker, if any (missing `uv`, missing worker folder, uncreated
/// environment, or environment setup currently running).
///
/// Reused by commands that invoke the worker directly (such as recording import) so they
/// produce the exact same readiness error as [`first_blocker`] in the processing queue.
pub fn worker_env_blocker(status: &SetupStatus) -> Option<&SetupItem> {
    status
        .items
        .iter()
        .find(|i| i.key == KEY_WORKER_ENV && is_blocking(i.state))
}

/// The first item that stops a job from running, if any.
pub fn first_blocker<'a>(status: &'a SetupStatus, needs: &JobNeeds) -> Option<&'a SetupItem> {
    status.items.iter().find(|i| {
        let relevant = match i.key.as_str() {
            KEY_WORKER_ENV | KEY_MODEL_WHISPER | KEY_MODEL_DIARIZATION => true,
            KEY_LLAMA_SERVER => needs.vision || needs.llm_local,
            KEY_LLM_MODEL => needs.llm_local || needs.llm_missing,
            KEY_VISION => needs.vision,
            _ => false,
        };
        relevant && is_blocking(i.state)
    })
}

// ----- the environment -------------------------------------------------------------------------

/// Decides whether to show a one-time notice when a legacy Roaming `worker-venv` folder exists
/// on disk. The old folder is never deleted automatically; the notice tells the user it can be
/// removed safely to free disk space.
pub fn legacy_venv_migration_notice(
    roaming_data_dir: &Path,
    local_data_dir: &Path,
    active_env_dir: &Path,
    notice_dismissed: bool,
) -> Option<String> {
    if notice_dismissed || roaming_data_dir == local_data_dir {
        return None;
    }
    let legacy = roaming_data_dir.join("worker-venv");
    if active_env_dir == legacy || !legacy.is_dir() {
        return None;
    }
    Some(format!(
        "The processing environment now lives in Local AppData. You can safely delete the old folder at {} to free disk space.",
        legacy.display()
    ))
}

/// Task identifier in the `setup-progress` Tauri event contract.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub enum SetupTask {
    #[default]
    #[serde(rename = "uv-sync")]
    UvSync,
    #[serde(rename = "llama-server")]
    LlamaServer,
    #[serde(rename = "language-model")]
    LanguageModel,
    #[serde(rename = "speech-models")]
    SpeechModels,
}

/// Lifecycle phase in the `setup-progress` Tauri event contract.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SetupPhase {
    #[default]
    Started,
    Progress,
    Verifying,
    Done,
    Failed,
    Cancelled,
}

/// Payload emitted on the `setup-progress` Tauri event. The structured fields (`stage`, `percent`,
/// `items_done`, `items_total`, `detail`) are optional and `null` for tasks that do not report them.
/// Build literals with `..Default::default()` so new optional fields need no edits elsewhere.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SetupProgressEvent {
    pub task: SetupTask,
    pub phase: SetupPhase,
    pub downloaded_bytes: Option<u64>,
    pub total_bytes: Option<u64>,
    pub elapsed_secs: u64,
    pub message: String,
    pub stage: Option<UvStage>,
    pub percent: Option<u8>,
    pub items_done: Option<u32>,
    pub items_total: Option<u32>,
    pub detail: Option<String>,
}

/// One progress tick of `uv sync`: the structured snapshot plus elapsed time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UvProgressUpdate {
    pub elapsed_secs: u64,
    pub message: String,
    pub stage: Option<UvStage>,
    pub percent: Option<u8>,
    pub items_done: Option<u32>,
    pub items_total: Option<u32>,
    pub downloaded_bytes: Option<u64>,
    pub total_bytes: Option<u64>,
    pub detail: Option<String>,
}

impl UvProgressUpdate {
    fn from_snapshot(snap: UvSnapshot, elapsed_secs: u64) -> Self {
        Self {
            elapsed_secs,
            message: snap.message,
            stage: Some(snap.stage),
            percent: snap.percent,
            items_done: snap.items_done,
            items_total: snap.items_total,
            downloaded_bytes: snap.downloaded_bytes,
            total_bytes: snap.total_bytes,
            detail: snap.detail,
        }
    }
}

/// Outcome of [`run_uv_sync`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UvSyncOutcome {
    Done,
    Cancelled,
}

/// Strips ANSI CSI (`ESC [ ...`) and OSC (`ESC ] ... BEL` / `ESC ] ... ESC \`) escape sequences.
pub(crate) fn strip_ansi(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            match chars.peek().copied() {
                Some('[') => {
                    chars.next();
                    for next in chars.by_ref() {
                        if ('\x40'..='\x7e').contains(&next) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    chars.next();
                    while let Some(next) = chars.next() {
                        if next == '\x07' {
                            break;
                        }
                        if next == '\x1b' && chars.peek() == Some(&'\\') {
                            chars.next();
                            break;
                        }
                    }
                }
                _ => {}
            }
        } else {
            out.push(c);
        }
    }
    out
}

pub use queue::environment::{UV_HTTP_RETRIES, UV_HTTP_TIMEOUT_SECS};
/// Total attempts of `uv sync` on transient network or file-lock failures before surfacing an error.
pub const UV_SYNC_MAX_ATTEMPTS: usize = 4;
/// Backoff delays between automatic `uv sync` retry attempts.
const UV_SYNC_RETRY_BACKOFF: [Duration; 3] = [
    Duration::from_secs(2),
    Duration::from_secs(5),
    Duration::from_secs(10),
];
/// How long to wait for `pyvenv.cfg` and the Python interpreter to become visible after `uv sync` exits.
const ENV_READY_VERIFY_TIMEOUT: Duration = Duration::from_secs(2);
/// Interval between progress snapshots (and filesystem samples) while `uv` runs, whether or not
/// it prints anything.
const UV_PROGRESS_INTERVAL: Duration = Duration::from_secs(1);
/// How long the up-front `uv sync --dry-run` may take before falling back to the `uv.lock` plan.
const UV_DRY_RUN_TIMEOUT: Duration = Duration::from_secs(15);
/// Interval between persistent diagnostic log entries while `uv sync` runs.
const UV_DIAG_INTERVAL: Duration = Duration::from_secs(5);
/// Persistent diagnostic log file written under the app's log directory during `uv sync`.
pub const UV_SETUP_DIAG_LOG_FILE: &str = "uv-setup-diag.log";
/// The diagnostics log is rotated to `<name>.1` once it grows past this size.
const UV_SETUP_DIAG_LOG_MAX_BYTES: u64 = 512 * 1024;

fn contains_ascii_word(haystack: &str, word: &str) -> bool {
    let bytes = haystack.as_bytes();
    let word_len = word.len();
    let mut from = 0;
    while let Some(pos) = haystack[from..].find(word) {
        let start = from + pos;
        let end = start + word_len;
        let before_ok = start == 0 || !bytes[start - 1].is_ascii_alphanumeric();
        let after_ok = end >= bytes.len() || !bytes[end].is_ascii_alphanumeric();
        if before_ok && after_ok {
            return true;
        }
        from = start + 1;
    }
    false
}

/// Returns true when a `uv sync` failure message is a file-lock problem (another process, such as
/// an antivirus scanner, holds a file) and not a network error.
fn is_file_lock_error(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    [
        "os error 32",
        "sharing violation",
        "being used by another process",
        "os error 145",
        "directory is not empty",
    ]
    .iter()
    .any(|p| lower.contains(p))
}

/// Returns true when a `uv sync` failure message looks like a transient network or server error
/// that is worth retrying automatically.
pub fn is_transient_network_error(message: &str) -> bool {
    // Before the list below: a replacement blocked by an open file reports "access is denied".
    if environment::environment_in_use(message) {
        return true;
    }
    let lower = message.to_ascii_lowercase();
    const NON_TRANSIENT: &[&str] = &[
        "could not be started",
        "no space left",
        "disk full",
        "not enough space on the disk",
        "os error 112",
        "permission denied",
        "access is denied",
        "failed to download and build",
        "took longer than two hours",
        "certificate",
        "verify failed",
        "unknown issuer",
        "self-signed",
        "401 unauthorized",
        "403 forbidden",
        "404 not found",
        "client error (401",
        "client error (403",
        "client error (404",
        "status 401",
        "status 403",
        "status 404",
        "status code 401",
        "status code 403",
        "status code 404",
        "status: 401",
        "status: 403",
        "status: 404",
    ];
    if NON_TRANSIENT.iter().any(|p| lower.contains(p)) {
        return false;
    }
    if contains_ascii_word(&lower, "dns") || contains_ascii_word(&lower, "timed out") {
        return true;
    }
    const PATTERNS: &[&str] = &[
        "operation timeout",
        "request timeout",
        "read timeout",
        "connect timeout",
        "connection timeout",
        "connection reset",
        "connection refused",
        "connection aborted",
        "connection closed",
        "broken pipe",
        "unexpected eof",
        "early eof",
        "incomplete message",
        "stream error",
        "error decoding response body",
        "error reading a body",
        "failed to lookup address",
        "could not resolve",
        "temporary failure in name resolution",
        "no such host",
        "network error",
        "network is unreachable",
        "host is unreachable",
        "failed to connect",
        "could not reach",
        "request failed after",
        "client error (connect)",
        "too many requests",
        "bad gateway",
        "service unavailable",
        "gateway timeout",
        "http status server error",
        "500 internal server error",
        "502 bad gateway",
        "503 service unavailable",
        "504 gateway timeout",
        "429 too many requests",
        "os error 10054",
        "os error 10053",
        "os error 10060",
        "os error 10051",
        "os error 11001",
        "os error 10061",
        "forcibly closed",
        "reset by peer",
        "http2 error",
        "h2 protocol error",
        "error sending request",
        "body write aborted",
        "channel closed",
        "unexpected end of file",
        "incomplete chunked",
        "os error 32",
        "sharing violation",
        "being used by another process",
        "os error 145",
        "directory is not empty",
        "processing environment was not created",
    ];
    PATTERNS.iter().any(|p| lower.contains(p))
}

fn sleep_cancellable(duration: Duration, cancel: &AtomicBool) -> bool {
    let started = Instant::now();
    while started.elapsed() < duration {
        if cancel.load(Ordering::SeqCst) {
            return true;
        }
        let remaining = duration.saturating_sub(started.elapsed());
        std::thread::sleep(remaining.min(Duration::from_millis(50)));
    }
    cancel.load(Ordering::SeqCst)
}

/// Best-effort append-only diagnostic log for `uv sync` runs in the app's log directory.
struct SetupDiagLog {
    path: Option<PathBuf>,
}

impl SetupDiagLog {
    fn new(log_dir: Option<&Path>) -> Self {
        Self {
            path: log_dir.map(|d| d.join(UV_SETUP_DIAG_LOG_FILE)),
        }
    }

    #[cfg(test)]
    fn disabled() -> Self {
        Self { path: None }
    }

    fn append(&self, line: &str) {
        let Some(path) = &self.path else {
            return;
        };
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        // Keep one previous generation so the log never grows without bound.
        if std::fs::metadata(path).is_ok_and(|m| m.len() > UV_SETUP_DIAG_LOG_MAX_BYTES) {
            let mut rotated = path.as_os_str().to_owned();
            rotated.push(".1");
            let _ = std::fs::remove_file(&rotated);
            let _ = std::fs::rename(path, &rotated);
        }
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
        {
            let _ = writeln!(file, "[ts={ts}] {line}");
        }
    }
}

fn format_command_line(cmd: &Command) -> String {
    let mut parts = vec![cmd.get_program().to_string_lossy().into_owned()];
    for arg in cmd.get_args() {
        parts.push(arg.to_string_lossy().into_owned());
    }
    parts.join(" ")
}

/// Replaces credentials in a log line: `scheme://user:pass@host` userinfo and the value after
/// `Bearer`, `token=`, `password=`, `api_key=`, `authorization:` and similar keys.
fn redact_secrets(text: &str) -> String {
    // 1. URL userinfo.
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(pos) = rest.find("://") {
        let (head, tail) = rest.split_at(pos + 3);
        out.push_str(head);
        let end = tail
            .find(|c: char| c.is_whitespace() || matches!(c, '/' | '"' | '\'' | '?' | '#'))
            .unwrap_or(tail.len());
        match tail[..end].rfind('@') {
            Some(at) => {
                out.push_str("***");
                rest = &tail[at..];
            }
            None => rest = tail,
        }
    }
    out.push_str(rest);

    // 2. Token-like values after known keys (case-insensitive).
    const KEYS: [&str; 10] = [
        "bearer ",
        "basic ",
        "token=",
        "token:",
        "password=",
        "passwd=",
        "api_key=",
        "apikey=",
        "authorization:",
        "secret=",
    ];
    let mut result = String::with_capacity(out.len());
    let mut i = 0;
    let lower = out.to_ascii_lowercase();
    'outer: while i < out.len() {
        for key in KEYS {
            if lower[i..].starts_with(key) {
                result.push_str(&out[i..i + key.len()]);
                let mut j = i + key.len();
                while out[j..].starts_with(' ') {
                    result.push(' ');
                    j += 1;
                }
                // `Authorization: Bearer x`: the scheme word is kept, its value is redacted
                // by the `bearer ` / `basic ` keys on the next iteration.
                if key == "authorization:"
                    && (lower[j..].starts_with("bearer ") || lower[j..].starts_with("basic "))
                {
                    i = j;
                    continue 'outer;
                }
                let end = out[j..]
                    .find(|c: char| c.is_whitespace() || matches!(c, '&' | '"' | '\''))
                    .map_or(out.len(), |e| j + e);
                if end > j {
                    result.push_str("***");
                }
                i = end;
                continue 'outer;
            }
        }
        let ch = out[i..].chars().next().unwrap_or(' ');
        result.push(ch);
        i += ch.len_utf8();
    }
    result
}

fn sanitize_diag_line(raw: &str) -> String {
    let cleaned: String = strip_ansi(raw)
        .chars()
        .filter(|c| !c.is_control() || *c == ' ')
        .collect();
    let redacted = redact_secrets(cleaned.trim());
    let trimmed = redacted.trim();
    if trimmed.chars().count() > 160 {
        let head: String = trimmed.chars().take(160).collect();
        format!("{head}...")
    } else {
        trimmed.to_string()
    }
}

fn first_and_last_sanitized(lines: &[String]) -> (Vec<String>, Vec<String>) {
    let non_empty: Vec<String> = lines
        .iter()
        .map(|l| sanitize_diag_line(l))
        .filter(|l| !l.is_empty())
        .collect();
    let first: Vec<String> = non_empty.iter().take(3).cloned().collect();
    let last: Vec<String> = non_empty
        .iter()
        .rev()
        .take(3)
        .cloned()
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    (first, last)
}

fn uv_sync_command(
    uv: &Path,
    worker_dir: &Path,
    env_dir: &Path,
    cache_dir: &Path,
    python_dir: Option<&Path>,
    managed_python: bool,
    dry_run: bool,
) -> Command {
    let mut cmd = Command::new(uv);
    cmd.args(["sync", "--frozen", "--color", "never", "--no-progress"]);
    if dry_run {
        cmd.arg("--dry-run");
    }
    cmd.arg("--project")
        .arg(worker_dir)
        .env_remove("UV_NO_CACHE")
        .env_remove("UV_QUIET")
        .env_remove("UV_OFFLINE")
        .env_remove("UV_NO_PROGRESS")
        .env_remove("FORCE_COLOR")
        .env_remove("CLICOLOR_FORCE")
        // Inherited settings that would break a first-run sync or the dry-run output parsing
        // (the ones that choose the interpreter are handled by `set_python_preference`).
        .env_remove("UV_NO_SYNC")
        .env_remove("UV_SYSTEM_PYTHON")
        .env_remove("UV_VERBOSE")
        .env_remove("UV_PROJECT")
        .env_remove("UV_FROZEN")
        .env("UV_PROJECT_ENVIRONMENT", env_dir)
        .env("UV_CACHE_DIR", cache_dir)
        .env("UV_HTTP_TIMEOUT", UV_HTTP_TIMEOUT_SECS)
        .env("UV_HTTP_RETRIES", UV_HTTP_RETRIES)
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(py_dir) = python_dir {
        cmd.env("UV_PYTHON_INSTALL_DIR", py_dir);
    }
    environment::set_python_preference(&mut cmd, managed_python);
    queue::job::isolate(&mut cmd);
    cmd
}

/// The plan of the dry run, or else the one of the lock file. The latter does not say that the
/// environment is replaced: every package is then written again, so progress must count it.
fn effective_plan(
    dry_run: Option<UvPlan>,
    baseline: Option<UvPlan>,
    replaces: bool,
) -> Option<UvPlan> {
    let fallback = dry_run.is_none();
    let mut plan = merge_dry_run_with_baseline(dry_run, baseline);
    if fallback && replaces {
        if let Some(p) = &mut plan {
            p.install.iter_mut().for_each(|pkg| pkg.reinstall = true);
        }
    }
    plan
}

/// Whether a sync with managed Python replaces the environment in `env_dir`: it was built from
/// an interpreter outside `python_dir`.
fn replaces_environment(env_dir: &Path, python_dir: Option<&Path>) -> bool {
    let normal = |p: &str| p.replace('\\', "/").to_lowercase();
    let Some(python_dir) = python_dir else {
        return false;
    };
    let Ok(config) = std::fs::read_to_string(env_dir.join("pyvenv.cfg")) else {
        return false;
    };
    let managed = format!("{}/", normal(&python_dir.to_string_lossy()));
    config
        .lines()
        .filter_map(|line| line.split_once('='))
        .find(|(key, _)| key.trim() == "home")
        .is_some_and(|(_, home)| !normal(home.trim()).starts_with(&managed))
}

/// Waits briefly for the interpreter files of `env_dir` to appear after `uv sync` exits, smoothing over
/// transient Windows filesystem or antivirus flush delays.
fn verify_env_ready(env_dir: &Path, cancel: &AtomicBool, timeout: Duration) -> bool {
    let started = Instant::now();
    loop {
        if env_files_present(env_dir) {
            return true;
        }
        if cancel.load(Ordering::SeqCst) || started.elapsed() >= timeout {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[derive(Debug)]
struct UvCaptureOutput {
    exit_code: Option<i32>,
    elapsed: Duration,
    lines: Vec<String>,
}

#[derive(Debug)]
struct UvCaptureFailure {
    reason: String,
    exit_code: Option<i32>,
    elapsed: Duration,
    lines: Vec<String>,
}

/// Runs `uv sync --frozen --dry-run` style commands to completion and returns their output lines.
/// `Ok(None)` means `cancel` was set; errors cover spawn failures, a non-zero exit and `timeout`.
/// While it runs, one progress update per second (stage Planning, or Python when `uv` fetches an
/// interpreter) is sent to `on_progress` with elapsed time measured from `run_started`.
fn run_uv_capture(
    mut cmd: Command,
    timeout: Duration,
    cancel: &Arc<AtomicBool>,
    run_started: Instant,
    mut on_progress: impl FnMut(UvProgressUpdate),
) -> Result<Option<UvCaptureOutput>, UvCaptureFailure> {
    if cancel.load(Ordering::SeqCst) {
        return Ok(None);
    }
    let started = Instant::now();
    let mut child = cmd.spawn().map_err(|e| UvCaptureFailure {
        reason: format!("uv could not be started: {e}"),
        exit_code: None,
        elapsed: started.elapsed(),
        lines: Vec::new(),
    })?;
    let _job = queue::job::attach(&child);
    let (tx, rx) = mpsc::channel::<String>();
    if let Some(stdout) = child.stdout.take() {
        let tx_out = tx.clone();
        std::thread::spawn(move || read_cr_lf_lines(stdout, tx_out));
    }
    if let Some(stderr) = child.stderr.take() {
        std::thread::spawn(move || read_cr_lf_lines(stderr, tx));
    } else {
        drop(tx);
    }
    let mut model = UvProgressModel::for_planning();
    let mut last_tick = Instant::now();
    let mut last_stage = model.stage();
    let mut lines = Vec::new();
    loop {
        if cancel.load(Ordering::SeqCst) {
            queue::job::kill_tree(&mut child);
            return Ok(None);
        }
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(line) => {
                let clean = strip_ansi(&line);
                model.on_line(&clean);
                lines.push(clean);
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
        let ticked = last_tick.elapsed() >= UV_PROGRESS_INTERVAL;
        if ticked || model.stage() != last_stage {
            last_tick = Instant::now();
            last_stage = model.stage();
            on_progress(UvProgressUpdate::from_snapshot(
                model.snapshot(),
                run_started.elapsed().as_secs(),
            ));
        }
        if started.elapsed() > timeout {
            queue::job::kill_tree(&mut child);
            return Err(UvCaptureFailure {
                reason: "uv took too long".to_string(),
                exit_code: None,
                elapsed: started.elapsed(),
                lines,
            });
        }
    }
    let status = child.wait().map_err(|e| UvCaptureFailure {
        reason: e.to_string(),
        exit_code: None,
        elapsed: started.elapsed(),
        lines: lines.clone(),
    })?;
    let elapsed = started.elapsed();
    let exit_code = status.code();
    if status.success() {
        Ok(Some(UvCaptureOutput {
            exit_code,
            elapsed,
            lines,
        }))
    } else {
        Err(UvCaptureFailure {
            reason: format!("uv exited with status {exit_code:?}"),
            exit_code,
            elapsed,
            lines,
        })
    }
}

/// Runs `uv sync --frozen` for the worker, streaming stdout and stderr lines into `on_progress`.
/// Automatically retries up to [`UV_SYNC_MAX_ATTEMPTS`] times with backoff on transient network,
/// file-lock, or incomplete-environment errors, emitting a `"Network error, retrying (N/M)..."`
/// progress message between attempts. Stops the child process tree and returns
/// [`UvSyncOutcome::Cancelled`] when `cancel` is set. Needs the network on the first run.
/// Stopped after two hours.
#[cfg(test)]
pub fn run_uv_sync(
    uv: &Path,
    worker_dir: &Path,
    env_dir: &Path,
    cache_dir: &Path,
    cancel: &Arc<AtomicBool>,
    on_progress: impl FnMut(UvProgressUpdate),
) -> Result<UvSyncOutcome, String> {
    run_uv_sync_with_dirs(
        uv,
        worker_dir,
        env_dir,
        cache_dir,
        None,
        false,
        None,
        cancel,
        on_progress,
    )
}

/// Like [`run_uv_sync`], with an explicit managed Python install directory (`UV_PYTHON_INSTALL_DIR`)
/// and an optional directory where `uv-setup-diag.log` is appended for post-mortem diagnostics.
#[allow(clippy::too_many_arguments)]
pub fn run_uv_sync_with_dirs(
    uv: &Path,
    worker_dir: &Path,
    env_dir: &Path,
    cache_dir: &Path,
    python_dir: Option<&Path>,
    managed_python: bool,
    diag_log_dir: Option<&Path>,
    cancel: &Arc<AtomicBool>,
    on_progress: impl FnMut(UvProgressUpdate),
) -> Result<UvSyncOutcome, String> {
    let started = Instant::now();
    let mut on_progress = on_progress;
    let diag = SetupDiagLog::new(diag_log_dir);
    let baseline = plan_from_uv_lock(worker_dir);
    match &baseline {
        Some(b) => diag.append(&format!(
            "uv-sync start baseline_pkgs={} baseline_download={} expected_bytes={}",
            b.install_count, b.download, b.expected_download_bytes
        )),
        None => diag.append("uv-sync start baseline=none"),
    }

    // No process may run from the environment while it is changed or replaced.
    let lock = environment::env_lock(env_dir);
    let Some(_exclusive) = lock.exclusive(Some(cancel)) else {
        diag.append("uv-sync cancelled while waiting for the environment");
        return Ok(UvSyncOutcome::Cancelled);
    };

    let was_ready = env_ready(env_dir);
    _exclusive.set_updating_ready(was_ready);
    if managed_python && was_ready {
        // Without the interpreter (offline) the working environment is not touched.
        let install =
            environment::python_install_command(uv, worker_dir, python_dir, Some(cache_dir));
        match run_uv_capture(install, ENV_TIMEOUT, cancel, started, &mut on_progress) {
            Ok(Some(_)) => {}
            Ok(None) => return Ok(UvSyncOutcome::Cancelled),
            Err(fail) => {
                let (_, last) = first_and_last_sanitized(&fail.lines);
                let detail = if last.is_empty() {
                    sanitize_diag_line(&fail.reason)
                } else {
                    last.join(" | ")
                };
                let error = format!("could not download Python: {detail}");
                diag.append(&format!("python-install failed {error}"));
                return Err(error);
            }
        }
    }

    // The dry run changes nothing, so the incomplete marker is set only after it.
    let dry_cmd = uv_sync_command(
        uv,
        worker_dir,
        env_dir,
        cache_dir,
        python_dir,
        managed_python,
        true,
    );
    diag.append(&format!("dry-run cmd={}", format_command_line(&dry_cmd)));
    let dry_run_plan = match run_uv_capture(
        dry_cmd,
        UV_DRY_RUN_TIMEOUT,
        cancel,
        started,
        &mut on_progress,
    ) {
        Ok(Some(out)) => {
            let parsed = parse_uv_dry_run(&out.lines.join("\n"));
            if parsed.is_none() {
                let (first, last) = first_and_last_sanitized(&out.lines);
                tracing::warn!(
                    exit_code = ?out.exit_code,
                    elapsed_ms = out.elapsed.as_millis() as u64,
                    first_lines = ?first,
                    last_lines = ?last,
                    "uv sync --dry-run output was unparsable; falling back to uv.lock baseline"
                );
                diag.append(&format!(
                    "dry-run unparsable exit_code={:?} duration_ms={} first={:?} last={:?}",
                    out.exit_code,
                    out.elapsed.as_millis(),
                    first,
                    last
                ));
            } else if let Some(p) = &parsed {
                diag.append(&format!(
                    "dry-run ok exit_code={:?} duration_ms={} download={} install={} uninstall={} no_changes={}",
                    out.exit_code,
                    out.elapsed.as_millis(),
                    p.download,
                    p.install_count,
                    p.uninstall,
                    p.no_changes
                ));
            }
            parsed
        }
        Ok(None) => {
            diag.append("dry-run cancelled");
            return Ok(UvSyncOutcome::Cancelled);
        }
        Err(fail) => {
            let (first, last) = first_and_last_sanitized(&fail.lines);
            tracing::warn!(
                reason = %fail.reason,
                exit_code = ?fail.exit_code,
                elapsed_ms = fail.elapsed.as_millis() as u64,
                first_lines = ?first,
                last_lines = ?last,
                "uv sync --dry-run failed; falling back to uv.lock baseline"
            );
            diag.append(&format!(
                "dry-run failed reason={} exit_code={:?} duration_ms={} first={:?} last={:?}",
                sanitize_diag_line(&fail.reason),
                fail.exit_code,
                fail.elapsed.as_millis(),
                first,
                last
            ));
            None
        }
    };

    let replaces = managed_python && replaces_environment(env_dir, python_dir);
    let plan = effective_plan(dry_run_plan, baseline, replaces);
    if let Some(p) = &plan {
        tracing::info!(
            download = p.download,
            install = p.install_count,
            uninstall = p.uninstall,
            no_changes = p.no_changes,
            expected_download_bytes = p.expected_download_bytes,
            "uv sync plan"
        );
        diag.append(&format!(
            "plan effective download={} install={} uninstall={} no_changes={} expected_bytes={}",
            p.download, p.install_count, p.uninstall, p.no_changes, p.expected_download_bytes
        ));
    } else {
        diag.append("plan effective=none");
    }

    let before = was_ready
        .then(|| environment::installed_files(env_dir))
        .flatten();
    mark_sync_started(env_dir);
    let mut only_downloads = true;
    let mut sampler = FsSampler::with_python_dir(cache_dir, python_dir, env_dir, plan.clone());
    let outcome = run_uv_sync_with_retries_and_verify_diag(
        |_| {
            uv_sync_command(
                uv,
                worker_dir,
                env_dir,
                cache_dir,
                python_dir,
                managed_python,
                false,
            )
        },
        uv,
        UV_SYNC_MAX_ATTEMPTS,
        &UV_SYNC_RETRY_BACKOFF,
        ENV_TIMEOUT,
        started,
        plan,
        &mut sampler,
        &diag,
        || verify_env_ready(env_dir, cancel, ENV_READY_VERIFY_TIMEOUT),
        cancel,
        on_progress,
        &mut only_downloads,
    );
    // An offline or cancelled update that changed nothing must not block processing. Never after
    // a timeout or a file in use; a package whose files were partly removed or added counts as
    // a change.
    if matches!(outcome, Err(_) | Ok(UvSyncOutcome::Cancelled))
        && only_downloads
        && environment::keep_unchanged_environment(env_dir, before.as_ref())
    {
        tracing::warn!("the environment was not updated; the current one stays in use");
        diag.append("uv-sync changed nothing; the current environment stays ready");
    }
    let in_use = matches!(&outcome, Err(e) if environment::environment_in_use(e));
    let outcome = outcome.map_err(|e| {
        if in_use {
            format!("{}: {e}", environment::IN_USE_MESSAGE)
        } else {
            e
        }
    });
    match &outcome {
        Ok(UvSyncOutcome::Done) => {
            mark_sync_finished(env_dir);
            diag.append(&format!(
                "uv-sync done total_duration_ms={}",
                started.elapsed().as_millis()
            ));
        }
        Ok(UvSyncOutcome::Cancelled) => {
            diag.append(&format!(
                "uv-sync cancelled total_duration_ms={}",
                started.elapsed().as_millis()
            ));
        }
        Err(err) => {
            diag.append(&format!(
                "uv-sync failed total_duration_ms={} error={}",
                started.elapsed().as_millis(),
                sanitize_diag_line(err)
            ));
        }
    }
    outcome
}

enum UvSyncAttemptError {
    TimedOut(String),
    Failed(String),
}

impl UvSyncAttemptError {
    fn into_message(self) -> String {
        match self {
            Self::TimedOut(msg) | Self::Failed(msg) => msg,
        }
    }
}

#[cfg(test)]
fn run_uv_sync_with_retries(
    make_cmd: impl FnMut(usize) -> Command,
    program_label: &Path,
    max_attempts: usize,
    backoff: &[Duration],
    cancel: &Arc<AtomicBool>,
    on_progress: impl FnMut(UvProgressUpdate),
) -> Result<UvSyncOutcome, String> {
    run_uv_sync_with_retries_and_verify(
        make_cmd,
        program_label,
        max_attempts,
        backoff,
        ENV_TIMEOUT,
        Instant::now(),
        None,
        &mut NoSampler,
        || true,
        cancel,
        on_progress,
    )
}

#[cfg(test)]
fn run_uv_sync_with_retries_timeout(
    make_cmd: impl FnMut(usize) -> Command,
    program_label: &Path,
    max_attempts: usize,
    backoff: &[Duration],
    timeout: Duration,
    cancel: &Arc<AtomicBool>,
    on_progress: impl FnMut(UvProgressUpdate),
) -> Result<UvSyncOutcome, String> {
    run_uv_sync_with_retries_and_verify(
        make_cmd,
        program_label,
        max_attempts,
        backoff,
        timeout,
        Instant::now(),
        None,
        &mut NoSampler,
        || true,
        cancel,
        on_progress,
    )
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn run_uv_sync_with_retries_and_verify(
    make_cmd: impl FnMut(usize) -> Command,
    program_label: &Path,
    max_attempts: usize,
    backoff: &[Duration],
    timeout: Duration,
    started: Instant,
    plan: Option<UvPlan>,
    sampler: &mut dyn UvSampler,
    verify_ready: impl FnMut() -> bool,
    cancel: &Arc<AtomicBool>,
    on_progress: impl FnMut(UvProgressUpdate),
) -> Result<UvSyncOutcome, String> {
    let diag = SetupDiagLog::disabled();
    run_uv_sync_with_retries_and_verify_diag(
        make_cmd,
        program_label,
        max_attempts,
        backoff,
        timeout,
        started,
        plan,
        sampler,
        &diag,
        verify_ready,
        cancel,
        on_progress,
        &mut true,
    )
}

#[allow(clippy::too_many_arguments)]
fn run_uv_sync_with_retries_and_verify_diag(
    mut make_cmd: impl FnMut(usize) -> Command,
    program_label: &Path,
    max_attempts: usize,
    backoff: &[Duration],
    timeout: Duration,
    started: Instant,
    plan: Option<UvPlan>,
    sampler: &mut dyn UvSampler,
    diag: &SetupDiagLog,
    mut verify_ready: impl FnMut() -> bool,
    cancel: &Arc<AtomicBool>,
    mut on_progress: impl FnMut(UvProgressUpdate),
    // Cleared when any attempt ends otherwise than by a failed download.
    only_downloads: &mut bool,
) -> Result<UvSyncOutcome, String> {
    let attempts = max_attempts.max(1);
    let mut model = UvProgressModel::new(plan);
    for attempt in 1..=attempts {
        if cancel.load(Ordering::SeqCst) {
            return Ok(UvSyncOutcome::Cancelled);
        }
        model.begin_attempt();
        sampler.begin_attempt();
        let cmd = make_cmd(attempt);
        diag.append(&format!(
            "attempt={attempt}/{attempts} cmd={}",
            format_command_line(&cmd)
        ));
        let outcome = run_uv_sync_cmd_since(
            cmd,
            program_label,
            started,
            timeout,
            &mut model,
            sampler,
            diag,
            cancel,
            &mut on_progress,
        )
        .and_then(|res| {
            if res == UvSyncOutcome::Done && !verify_ready() {
                if cancel.load(Ordering::SeqCst) {
                    return Ok(UvSyncOutcome::Cancelled);
                }
                return Err(UvSyncAttemptError::Failed(
                    "creating the environment failed: processing environment was not created"
                        .into(),
                ));
            }
            Ok(res)
        });
        *only_downloads &= match &outcome {
            Ok(_) => true,
            Err(UvSyncAttemptError::TimedOut(_)) => false,
            Err(UvSyncAttemptError::Failed(e)) => environment::download_failed(e),
        };
        match outcome {
            Ok(outcome) => return Ok(outcome),
            Err(UvSyncAttemptError::TimedOut(err)) => return Err(err),
            Err(UvSyncAttemptError::Failed(err))
                if attempt < attempts && is_transient_network_error(&err) =>
            {
                let next = attempt + 1;
                tracing::warn!(
                    attempt,
                    next_attempt = next,
                    max_attempts = attempts,
                    error = %err,
                    "uv sync hit a transient error; retrying"
                );
                let retry_msg = if err.contains("processing environment was not created") {
                    format!("Environment incomplete, retrying ({next}/{attempts})...")
                } else if is_file_lock_error(&err) || environment::environment_in_use(&err) {
                    format!("File in use, retrying ({next}/{attempts})...")
                } else {
                    format!("Network error, retrying ({next}/{attempts})...")
                };
                model.on_retry(&retry_msg);
                on_progress(UvProgressUpdate::from_snapshot(
                    model.snapshot(),
                    started.elapsed().as_secs(),
                ));
                let delay = backoff
                    .get(attempt - 1)
                    .copied()
                    .unwrap_or(Duration::from_secs(5));
                if sleep_cancellable(delay, cancel) {
                    return Ok(UvSyncOutcome::Cancelled);
                }
            }
            Err(err) => return Err(err.into_message()),
        }
    }
    unreachable!("attempts >= 1")
}

#[cfg(test)]
fn run_uv_sync_cmd(
    cmd: Command,
    program_label: &Path,
    cancel: &Arc<AtomicBool>,
    on_progress: impl FnMut(UvProgressUpdate),
) -> Result<UvSyncOutcome, String> {
    let diag = SetupDiagLog::disabled();
    run_uv_sync_cmd_since(
        cmd,
        program_label,
        Instant::now(),
        ENV_TIMEOUT,
        &mut UvProgressModel::new(None),
        &mut NoSampler,
        &diag,
        cancel,
        on_progress,
    )
    .map_err(UvSyncAttemptError::into_message)
}

/// Reads lines split on either `\n` or `\r` so carriage-return progress updates from `uv`
/// are forwarded immediately instead of waiting for a newline.
fn read_cr_lf_lines(reader: impl Read, tx: mpsc::Sender<String>) {
    let mut reader = BufReader::new(reader);
    let mut buf = Vec::with_capacity(256);
    let mut byte = [0u8; 1];
    loop {
        match reader.read(&mut byte) {
            Ok(0) => {
                if !buf.is_empty() {
                    let line = String::from_utf8_lossy(&buf).into_owned();
                    let _ = tx.send(line);
                }
                break;
            }
            Ok(_) => {
                let b = byte[0];
                if b == b'\n' || b == b'\r' {
                    if !buf.is_empty() {
                        let line = String::from_utf8_lossy(&buf).into_owned();
                        buf.clear();
                        if tx.send(line).is_err() {
                            break;
                        }
                    }
                } else if buf.len() < 4096 {
                    buf.push(b);
                }
            }
            Err(_) => break,
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn run_uv_sync_cmd_since(
    mut cmd: Command,
    program_label: &Path,
    started: Instant,
    timeout: Duration,
    model: &mut UvProgressModel,
    sampler: &mut dyn UvSampler,
    diag: &SetupDiagLog,
    cancel: &Arc<AtomicBool>,
    mut on_progress: impl FnMut(UvProgressUpdate),
) -> Result<UvSyncOutcome, UvSyncAttemptError> {
    if cancel.load(Ordering::SeqCst) {
        return Ok(UvSyncOutcome::Cancelled);
    }
    let attempt_started = Instant::now();
    let mut child = cmd.spawn().map_err(|e| {
        UvSyncAttemptError::Failed(format!(
            "uv could not be started ({}): {e}",
            program_label.display()
        ))
    })?;
    let _job = queue::job::attach(&child);
    let (tx, rx) = mpsc::channel::<String>();
    if let Some(stdout) = child.stdout.take() {
        let tx_out = tx.clone();
        std::thread::spawn(move || read_cr_lf_lines(stdout, tx_out));
    }
    if let Some(stderr) = child.stderr.take() {
        std::thread::spawn(move || read_cr_lf_lines(stderr, tx));
    } else {
        drop(tx);
    }
    // Emit an immediate first snapshot so the UI immediately leaves Planning and shows the real stage.
    let first_snap = model.snapshot();
    let mut last_stage = first_snap.stage;
    on_progress(UvProgressUpdate::from_snapshot(
        first_snap,
        started.elapsed().as_secs(),
    ));
    let mut last_tick = Instant::now();
    let mut last_diag = Instant::now();
    let mut last_sample = UvSample::default();
    let mut tail: std::collections::VecDeque<String> = std::collections::VecDeque::new();
    loop {
        if cancel.load(Ordering::SeqCst) {
            queue::job::kill_tree(&mut child);
            return Ok(UvSyncOutcome::Cancelled);
        }
        match rx.recv_timeout(Duration::from_millis(200)) {
            Ok(line) => {
                let raw_clean = strip_ansi(&line).trim().to_string();
                if !raw_clean.is_empty() {
                    if tail.len() == 20 {
                        tail.pop_front();
                    }
                    tail.push_back(raw_clean);
                }
                model.on_line(&line);
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
        // One snapshot per second regardless of what `uv` prints, plus one at every stage change.
        let ticked = last_tick.elapsed() >= UV_PROGRESS_INTERVAL;
        if ticked {
            last_sample = sampler.sample();
            // After the (possibly slow) sample so a long walk never makes the loop spin.
            last_tick = Instant::now();
            model.apply_sample(&last_sample);
        }
        let stage = model.stage();
        if ticked || stage != last_stage {
            last_stage = stage;
            let snap = model.snapshot();
            if last_diag.elapsed() >= UV_DIAG_INTERVAL {
                last_diag = Instant::now();
                diag.append(&format!(
                    "sample elapsed_s={} stage={:?} pct={:?} dl={}/{:?} inst={}/{:?} dl_bytes={} py_bytes={} env_bytes={} total_bytes={:?}",
                    started.elapsed().as_secs(),
                    snap.stage,
                    snap.percent,
                    last_sample.downloads_done,
                    snap.items_total,
                    last_sample.installed_done,
                    snap.items_total,
                    last_sample.downloaded_bytes,
                    last_sample.python_bytes,
                    last_sample.env_bytes,
                    snap.total_bytes
                ));
            }
            on_progress(UvProgressUpdate::from_snapshot(
                snap,
                started.elapsed().as_secs(),
            ));
        }
        if started.elapsed() > timeout {
            queue::job::kill_tree(&mut child);
            diag.append(&format!(
                "attempt timed out after_ms={}",
                attempt_started.elapsed().as_millis()
            ));
            return Err(UvSyncAttemptError::TimedOut(
                "creating the environment took longer than two hours and was stopped; run it again to continue".into(),
            ));
        }
    }
    if cancel.load(Ordering::SeqCst) {
        queue::job::kill_tree(&mut child);
        return Ok(UvSyncOutcome::Cancelled);
    }
    let status = child
        .wait()
        .map_err(|e| UvSyncAttemptError::Failed(e.to_string()))?;
    diag.append(&format!(
        "attempt exit_code={:?} duration_ms={}",
        status.code(),
        attempt_started.elapsed().as_millis()
    ));
    if status.success() {
        model.on_exit_ok();
        on_progress(UvProgressUpdate::from_snapshot(
            model.snapshot(),
            started.elapsed().as_secs(),
        ));
        Ok(UvSyncOutcome::Done)
    } else {
        Err(UvSyncAttemptError::Failed(format!(
            "creating the environment failed: {}",
            tail.into_iter().collect::<Vec<_>>().join(" | ")
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    /// Per-test directory under `target/test-tmp` (never `%TEMP%`), removed on drop.
    fn scratch(name: &str) -> test_tmp::TestDir {
        test_tmp::TestDir::new(&format!("setup-{name}"))
    }

    /// A file that passes the `.exe` checks on Windows.
    fn fake_exe(dir: &Path, name: &str) -> PathBuf {
        let p = dir.join(name);
        fs::create_dir_all(dir).unwrap();
        fs::write(&p, b"MZ fake program").unwrap();
        p
    }

    fn fake_gguf(dir: &Path, name: &str) -> PathBuf {
        let p = dir.join(name);
        fs::create_dir_all(dir).unwrap();
        fs::write(&p, b"GGUF\x03\0\0\0 fake model").unwrap();
        p
    }

    fn exe(stem: &str) -> String {
        exe_name(stem)
    }

    /// A full path to a program that is not there, as this platform writes it.
    fn gone(name: &str) -> String {
        let folder = if cfg!(windows) { r"C:\gone" } else { "/gone" };
        Path::new(folder).join(exe(name)).to_string_lossy().into()
    }

    #[test]
    fn relative_missing_and_wrong_kind_paths_are_refused() {
        let d = scratch("paths");
        let uv = fake_exe(d.path(), &exe("uv"));
        assert_eq!(
            validate_path_in(PathKind::Uv, &uv.to_string_lossy(), None).unwrap(),
            uv
        );
        for (raw, code) in [
            ("", "path_empty"),
            ("tools\\uv.exe", "path_not_absolute"),
            ("..\\uv.exe", "path_not_absolute"),
            ("cmd /c calc", "path_not_absolute"),
        ] {
            assert_eq!(
                validate_path_in(PathKind::Uv, raw, None).unwrap_err().code,
                code,
                "{raw}"
            );
        }
        let missing = d.path().join(exe("nothing"));
        assert_eq!(
            validate_path_in(PathKind::Uv, &missing.to_string_lossy(), None)
                .unwrap_err()
                .code,
            "path_not_found"
        );
        // A folder is not an executable.
        assert_eq!(
            validate_path_in(PathKind::Uv, &d.path().to_string_lossy(), None)
                .unwrap_err()
                .code,
            "path_not_file"
        );
        // Another program than the one asked for.
        let other = fake_exe(d.path(), &exe("notepad"));
        assert_eq!(
            validate_path_in(PathKind::Uv, &other.to_string_lossy(), None)
                .unwrap_err()
                .code,
            "path_wrong_kind"
        );
        assert_eq!(
            validate_path_in(PathKind::LlamaServer, &uv.to_string_lossy(), None)
                .unwrap_err()
                .code,
            "path_wrong_kind"
        );
    }

    #[cfg(windows)]
    #[test]
    fn network_paths_and_files_that_are_not_programs_are_refused_on_windows() {
        assert_eq!(
            validate_path_in(PathKind::Uv, r"\\server\share\uv.exe", None)
                .unwrap_err()
                .code,
            "path_network"
        );
        let d = scratch("notexe");
        let text = d.path().join("uv.exe");
        fs::write(&text, "echo hi").unwrap();
        assert_eq!(
            validate_path_in(PathKind::Uv, &text.to_string_lossy(), None)
                .unwrap_err()
                .code,
            "path_wrong_kind"
        );
        let wrong_ext = d.path().join("uv.bat");
        fs::write(&wrong_ext, "MZ").unwrap();
        assert_eq!(
            validate_path_in(PathKind::Uv, &wrong_ext.to_string_lossy(), None)
                .unwrap_err()
                .code,
            "path_wrong_kind"
        );
    }

    #[test]
    fn a_bare_name_is_looked_up_on_absolute_path_folders_only() {
        let d = scratch("bare");
        let bin = d.path().join("bin");
        let uv = fake_exe(&bin, &exe("uv"));
        let path_var = std::env::join_paths([PathBuf::from("relative-dir"), bin.clone()]).unwrap();
        assert_eq!(
            validate_path_in(PathKind::Uv, "uv", Some(&path_var)).unwrap(),
            uv
        );
        assert_eq!(
            validate_path_in(PathKind::Uv, "uv", None).unwrap_err().code,
            "path_not_found"
        );
        // A relative folder on the path is never searched, even when it holds the file.
        let rel_var = std::env::join_paths([PathBuf::from("bin")]).unwrap();
        assert!(find_on_path(&exe("uv"), Some(&rel_var)).is_none());
        // A bare name of another program is not accepted.
        assert_eq!(
            validate_path_in(PathKind::Uv, "powershell", Some(&path_var))
                .unwrap_err()
                .code,
            "path_wrong_kind"
        );
    }

    #[test]
    fn a_language_model_must_be_a_real_gguf_and_not_a_projector() {
        let d = scratch("gguf");
        let good = fake_gguf(d.path(), "gemma-4-12b-q4_k_m.gguf");
        assert!(validate_path_in(PathKind::LlmModel, &good.to_string_lossy(), None).is_ok());
        let fake = d.path().join("fake.gguf");
        fs::write(&fake, "not a model").unwrap();
        let wrong_ext = d.path().join("model.bin");
        fs::write(&wrong_ext, b"GGUF").unwrap();
        let projector = fake_gguf(d.path(), "mmproj-Qwen3VL-F16.gguf");
        for p in [fake, wrong_ext, projector] {
            assert_eq!(
                validate_path_in(PathKind::LlmModel, &p.to_string_lossy(), None)
                    .unwrap_err()
                    .code,
                "path_wrong_kind",
                "{}",
                p.display()
            );
        }
    }

    #[test]
    fn the_worker_folder_needs_its_project_files_and_the_models_folder_may_be_new() {
        let d = scratch("dirs");
        let worker = d.path().join("worker");
        fs::create_dir_all(&worker).unwrap();
        let raw = worker.to_string_lossy().into_owned();
        assert_eq!(
            validate_path_in(PathKind::WorkerDir, &raw, None)
                .unwrap_err()
                .code,
            "path_wrong_kind"
        );
        fs::write(worker.join("pyproject.toml"), "").unwrap();
        fs::write(worker.join("uv.lock"), "").unwrap();
        assert!(validate_path_in(PathKind::WorkerDir, &raw, None).is_ok());
        let new_models = d.path().join("models-to-be-created");
        assert!(validate_path_in(PathKind::ModelsDir, &new_models.to_string_lossy(), None).is_ok());
        let a_file = d.path().join("file.txt");
        fs::write(&a_file, "x").unwrap();
        assert_eq!(
            validate_path_in(PathKind::ModelsDir, &a_file.to_string_lossy(), None)
                .unwrap_err()
                .code,
            "path_not_dir"
        );
    }

    #[test]
    fn saving_checks_only_the_paths_that_changed() {
        let d = scratch("save");
        let stale = ProcessingSettings {
            llama_server_path: d.path().join(exe("llama-server")).to_string_lossy().into(),
            ..ProcessingSettings::default()
        };
        // The stale path is kept as it is: an unrelated change can be saved.
        let mut next = stale.clone();
        next.gpu_idle_seconds += 1;
        assert!(validate_settings_paths(&next, &stale).is_ok());
        // A new bad value is refused, a new good one is accepted.
        let mut bad = stale.clone();
        bad.uv_path = "C:\\nope\\uv.exe".into();
        assert!(validate_settings_paths(&bad, &stale).is_err());
        let uv = fake_exe(d.path(), &exe("uv"));
        let mut good = stale.clone();
        good.uv_path = uv.to_string_lossy().into();
        assert!(validate_settings_paths(&good, &stale).is_ok());
        // Empty means the default and is always fine.
        let mut empty = stale.clone();
        empty.llama_server_path.clear();
        assert!(validate_settings_paths(&empty, &stale).is_ok());
    }

    #[test]
    fn the_managed_renamed_llama_server_is_accepted_by_the_path_checks() {
        let d = scratch("managed-llm");
        let renamed = fake_exe(d.path(), &exe("blah-blah-bot-llm"));
        let raw = renamed.to_string_lossy().into_owned();
        assert_eq!(
            validate_path_in(PathKind::LlamaServer, &raw, None).unwrap(),
            renamed
        );
        assert!(check_kind(PathKind::LlamaServer, &renamed, &raw).is_ok());
        // An old install that still points at llama-server.exe keeps working.
        let old = fake_exe(&d.path().join("old"), &exe("llama-server"));
        assert!(validate_path_in(PathKind::LlamaServer, &old.to_string_lossy(), None).is_ok());
        // Other programs are still refused, and the managed name is not a uv.
        let other = fake_exe(&d.path().join("x"), &exe("python"));
        assert!(validate_path_in(PathKind::LlamaServer, &other.to_string_lossy(), None).is_err());
        assert!(validate_path_in(PathKind::Uv, &raw, None).is_err());
        // The configured managed path is listed as a candidate.
        let env = DetectEnv::default();
        assert_eq!(detect_llama_candidates(&raw, &env), vec![renamed]);
    }

    #[test]
    fn llama_server_is_detected_in_the_usual_places_and_in_order() {
        let d = scratch("detect");
        let local = d.path().join("local");
        let name = exe("llama-server");
        let winget = fake_exe(
            &local.join("Microsoft/WinGet/Packages/ggml.llamacpp_Microsoft.Winget.Source_8wek"),
            &name,
        );
        let programs = fake_exe(&local.join("Programs/llama.cpp-b9999/bin"), &name);
        let on_path = fake_exe(&d.path().join("tools"), &name);
        let env = DetectEnv {
            path_var: Some(std::env::join_paths([d.path().join("tools")]).unwrap()),
            local_app_data: Some(local.clone()),
            ..DetectEnv::default()
        };
        assert_eq!(
            detect_llama_candidates("", &env),
            vec![on_path.clone(), winget.clone(), programs.clone()]
        );
        // The configured one comes first and is not listed twice.
        let configured = on_path.to_string_lossy().into_owned();
        assert_eq!(
            detect_llama_candidates(&configured, &env)[0],
            on_path,
            "configured first"
        );
        assert_eq!(detect_llama_candidates(&configured, &env).len(), 3);
        // A candidate that is not a program of that name is ignored.
        let junk_dir = local.join("Programs/llama.cpp-old");
        fs::create_dir_all(&junk_dir).unwrap();
        fs::write(junk_dir.join(&name), "text").unwrap();
        let found = detect_llama_candidates("", &env);
        assert!(!found.contains(&junk_dir.join(&name)) || !cfg!(windows));
        // Nothing found.
        assert!(detect_llama_candidates("", &DetectEnv::default()).is_empty());
        assert_eq!(
            resolve_llama("", &DetectEnv::default()),
            LlamaResolution::NotSet
        );
        assert_eq!(resolve_llama("", &env), LlamaResolution::Detected(on_path));
    }

    #[cfg(windows)]
    #[test]
    fn only_absolute_folders_on_a_local_drive_are_accepted() {
        assert!(check_local_folder("Folder", r"C:\Users\me\cycles").is_ok());
        for network in [
            r"\\host\share\repo",
            r"\\?\UNC\host\share\repo",
            r"\\.\pipe\x",
        ] {
            assert_eq!(
                check_local_folder("Folder", network).unwrap_err().code,
                "path_network",
                "{network}"
            );
        }
        assert_eq!(
            check_local_folder("Folder", r"cycles\repo")
                .unwrap_err()
                .code,
            "path_not_absolute"
        );
    }

    #[cfg(not(windows))]
    #[test]
    fn only_absolute_folders_are_accepted() {
        assert!(check_local_folder("Folder", "/home/me/cycles").is_ok());
        for relative in ["cycles/repo", r"\\host\share\repo", r"C:\Users\me\cycles"] {
            let problem = check_local_folder("Folder", relative).unwrap_err();
            assert_eq!(problem.code, "path_not_absolute", "{relative}");
            assert!(problem.message.contains("start with /"), "{problem:?}");
        }
    }

    #[cfg(not(windows))]
    #[test]
    fn linux_install_folders_and_model_stores_are_searched() {
        let d = scratch("linux-places");
        let program = fake_exe(&d.path().join(".local/bin"), "llama-server");
        let store = d.path().join("ollama/models");
        fs::create_dir_all(&store).unwrap();
        let env = DetectEnv {
            llama_dirs: vec![d.path().join(".local/bin")],
            model_dirs: vec![store.clone()],
            ..DetectEnv::default()
        };
        assert_eq!(detect_llama_candidates("", &env), vec![program]);
        assert!(common_model_dirs("", &env).contains(&store));
    }

    #[test]
    fn a_configured_llama_server_that_is_wrong_is_reported_not_replaced() {
        let d = scratch("llama-invalid");
        let name = exe("llama-server");
        let good = fake_exe(&d.path().join("tools"), &name);
        let env = DetectEnv {
            path_var: Some(std::env::join_paths([d.path().join("tools")]).unwrap()),
            ..DetectEnv::default()
        };
        match resolve_llama(&gone("llama-server"), &env) {
            LlamaResolution::Invalid { problem, .. } => assert_eq!(problem.code, "path_not_found"),
            other => panic!("{other:?}"),
        }
        // A path that failed the check is never handed on to be started.
        assert_eq!(resolve_llama(&gone("llama-server"), &env).path(), None);
        assert_eq!(
            resolve_llama(&good.to_string_lossy(), &env),
            LlamaResolution::Configured(good)
        );
    }

    #[test]
    fn uv_comes_from_the_settings_then_the_installation_then_the_path() {
        let d = scratch("uv");
        let name = exe("uv");
        let bundled_dir = d.path().join("app");
        let bundled = fake_exe(&bundled_dir.join("bin"), &name);
        let on_path = fake_exe(&d.path().join("tools"), &name);
        let path_var = std::env::join_paths([d.path().join("tools")]).unwrap();
        // The bundled one wins over the path when nothing is configured.
        assert_eq!(
            resolve_uv("", Some(&bundled_dir), Some(&path_var)).unwrap(),
            bundled
        );
        assert_eq!(resolve_uv("", None, Some(&path_var)).unwrap(), on_path);
        let explicit = fake_exe(&d.path().join("mine"), &name);
        assert_eq!(
            resolve_uv(
                &explicit.to_string_lossy(),
                Some(&bundled_dir),
                Some(&path_var)
            )
            .unwrap(),
            explicit
        );
        assert_eq!(
            resolve_uv("", None, None).unwrap_err().code,
            "tool_not_found"
        );
        // A configured but wrong path is an error, not a silent fallback.
        assert_eq!(
            resolve_uv(&gone("uv"), Some(&bundled_dir), Some(&path_var))
                .unwrap_err()
                .code,
            "path_not_found"
        );
    }

    #[test]
    fn a_draft_model_is_not_a_language_model() {
        let d = scratch("draft");
        let draft = fake_gguf(d.path(), "mtp-gemma-4-12B-it-Q8_0.gguf");
        let upper = fake_gguf(&d.path().join("sub"), "MTP-other.gguf");
        fake_gguf(d.path(), "gemma-4-12b-it-Q4_K_M.gguf");
        for p in [&draft, &upper] {
            let problem =
                validate_path_in(PathKind::LlmModel, &p.to_string_lossy(), None).unwrap_err();
            assert_eq!(problem.code, "path_wrong_kind", "{}", p.display());
            assert!(
                problem.message.contains("helper file for faster summaries"),
                "{}",
                problem.message
            );
        }
        let found = find_gguf(&[d.path().to_path_buf()]);
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].path.ends_with("gemma-4-12b-it-Q4_K_M.gguf"));
    }

    #[test]
    fn gguf_files_are_found_classified_and_checked() {
        let d = scratch("scan");
        fake_gguf(d.path(), "gemma-4-12b-it-Q4_K_M.gguf");
        fake_gguf(d.path(), "qwen2.5-7b-instruct-q4_k_m.gguf");
        fake_gguf(&d.path().join("sub/deeper"), "other-model.GGUF");
        fake_gguf(d.path(), "Qwen3VL-8B-Instruct-Q4_K_M.gguf");
        fake_gguf(d.path(), "Qwen3VL2B-Q4_K_M.gguf");
        fake_gguf(d.path(), "InternVL2-8B-Q4_K_M.gguf");
        fake_gguf(d.path(), "Llama-3.2-11B-Vision-Instruct-Q4_K_M.gguf");
        fake_gguf(d.path(), "mmproj-Qwen3VL-F16.gguf");
        // Hugging Face cache `blobs` directory should be skipped.
        fake_gguf(&d.path().join("blobs"), "ignored-blob.gguf");
        fs::write(d.path().join("broken.gguf"), "not gguf").unwrap();
        fs::write(d.path().join("readme.txt"), "x").unwrap();
        let found = find_gguf(&[d.path().to_path_buf(), d.path().to_path_buf()]);
        let names: Vec<(String, GgufKind)> = found
            .iter()
            .map(|f| {
                (
                    Path::new(&f.path)
                        .file_name()
                        .unwrap()
                        .to_string_lossy()
                        .into_owned(),
                    f.kind,
                )
            })
            .collect();
        // Text language models first, vision models next, projector last; broken/text/blobs out;
        // and a folder given twice lists its files once.
        assert_eq!(
            names,
            vec![
                ("gemma-4-12b-it-Q4_K_M.gguf".to_string(), GgufKind::Llm),
                ("qwen2.5-7b-instruct-q4_k_m.gguf".to_string(), GgufKind::Llm),
                ("other-model.GGUF".to_string(), GgufKind::Llm),
                ("InternVL2-8B-Q4_K_M.gguf".to_string(), GgufKind::Vision),
                (
                    "Llama-3.2-11B-Vision-Instruct-Q4_K_M.gguf".to_string(),
                    GgufKind::Vision
                ),
                (
                    "Qwen3VL-8B-Instruct-Q4_K_M.gguf".to_string(),
                    GgufKind::Vision
                ),
                ("Qwen3VL2B-Q4_K_M.gguf".to_string(), GgufKind::Vision),
                ("mmproj-Qwen3VL-F16.gguf".to_string(), GgufKind::Mmproj),
            ]
        );
        assert!(found.iter().all(|f| f.size > 0));
        assert!(find_gguf(&[d.path().join("missing")]).is_empty());
    }

    #[test]
    fn find_gguf_resets_visited_budget_per_root_directory() {
        let d = scratch("visited-reset");
        let noisy = d.path().join("noisy");
        let models = d.path().join("models");
        fs::create_dir_all(&noisy).unwrap();
        for i in 0..6 {
            fs::write(noisy.join(format!("file-{i}.txt")), "x").unwrap();
        }
        fake_gguf(&models, "gemma-4-12b-it-Q4_K_M.gguf");

        let found = find_gguf_with_limit(&[noisy, models], 3);
        assert_eq!(found.len(), 1);
        assert!(found[0].path.ends_with("gemma-4-12b-it-Q4_K_M.gguf"));
    }

    #[test]
    fn common_model_folders_are_the_ones_that_exist() {
        let d = scratch("common");
        let home = d.path().join("home");
        fs::create_dir_all(home.join(".lmstudio/models")).unwrap();
        fs::create_dir_all(home.join("Downloads")).unwrap();
        let env = DetectEnv {
            user_profile: Some(home.clone()),
            ..DetectEnv::default()
        };
        let dirs = common_model_dirs("", &env);
        assert_eq!(
            dirs,
            vec![
                home.join(".lmstudio/models"),
                home.join("Downloads"),
                home.clone(),
            ]
        );
        let own = d.path().join("my-models");
        fs::create_dir_all(&own).unwrap();
        assert_eq!(
            common_model_dirs(&own.to_string_lossy(), &env)[0],
            own,
            "the models folder of the settings comes first"
        );
    }

    #[test]
    fn common_model_dirs_scans_hf_snapshots_documents_models_and_rejects_network_paths() {
        let d = test_tmp::TestDir::new("setup-b2-common");
        let home = d.path().join("home");
        let hf_gemma_snap = home
            .join(".cache/huggingface/hub/models--bartowski--gemma-4-12B-it-GGUF/snapshots/rev1");
        let hf_qwen_snap =
            home.join(".cache/huggingface/hub/models--Qwen--Qwen3-VL-8B-GGUF/snapshots/rev2");
        let user_models = home.join("Models");
        let user_downloads = home.join("Downloads");
        let user_documents = home.join("Documents");

        fake_gguf(&hf_gemma_snap, "gemma-4-12B-it-Q4_K_M.gguf");
        fake_gguf(&hf_qwen_snap, "Qwen3-VL-8B-Q4_K_M.gguf");
        fake_gguf(&user_models, "local-llm.gguf");
        fake_gguf(&user_downloads, "downloaded-llm.gguf");
        fake_gguf(&user_documents, "doc-llm.gguf");

        let env = DetectEnv {
            user_profile: Some(home.clone()),
            ..DetectEnv::default()
        };
        let dirs = common_model_dirs(r"\\server\share\models", &env);
        assert!(
            dirs.iter().all(|p| !is_network_or_device(p)),
            "network paths must never be scanned: {dirs:?}"
        );
        assert!(
            dirs.contains(&hf_gemma_snap),
            "HF snapshot dir must be scanned: {dirs:?}"
        );
        assert!(
            dirs.contains(&user_documents),
            "Documents folder must be scanned: {dirs:?}"
        );

        let found = find_gguf(&dirs);
        let names: Vec<String> = found
            .iter()
            .map(|f| {
                Path::new(&f.path)
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        for expected in [
            "gemma-4-12B-it-Q4_K_M.gguf",
            "Qwen3-VL-8B-Q4_K_M.gguf",
            "local-llm.gguf",
            "downloaded-llm.gguf",
            "doc-llm.gguf",
        ] {
            assert!(
                names.iter().any(|n| n == expected),
                "expected {expected} in {names:?}"
            );
        }
    }

    #[test]
    fn find_gguf_enforces_depth_time_and_always_finds_priority_app_models() {
        let d = test_tmp::TestDir::new("setup-b2-bounds");
        let app_downloads = d.path().join("app-downloads");
        let user_docs = d.path().join("Documents");

        fake_gguf(&app_downloads, "gemma-4-12B-it-Q4_K_M.gguf");
        // Depth > GGUF_MAX_DEPTH (10) must not be returned.
        let too_deep = user_docs.join("a/b/c/d/e/f/g/h/i/j/k/l");
        fake_gguf(&too_deep, "too-deep.gguf");
        // Ignored heavy dirs must be skipped.
        fake_gguf(&user_docs.join("node_modules/pkg"), "ignored.gguf");
        fake_gguf(&user_docs, "shallow-doc.gguf");

        // Even with a zero time budget for broad user folders, previously downloaded app models
        // in priority_dirs must still be found.
        let found_zero_budget = find_gguf_with_limits(
            std::slice::from_ref(&app_downloads),
            std::slice::from_ref(&user_docs),
            GGUF_MAX_VISITED,
            Some(Duration::ZERO),
        );
        assert_eq!(found_zero_budget.len(), 1);
        assert!(found_zero_budget[0]
            .path
            .ends_with("gemma-4-12B-it-Q4_K_M.gguf"));

        // With normal budget, shallow-doc.gguf is found, but too-deep and node_modules are skipped.
        let found_normal = find_gguf_prioritized(&[app_downloads], &[user_docs]);
        let mut names: Vec<String> = found_normal
            .iter()
            .map(|f| {
                Path::new(&f.path)
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        names.sort();
        assert_eq!(
            names,
            vec![
                "gemma-4-12B-it-Q4_K_M.gguf".to_string(),
                "shallow-doc.gguf".to_string()
            ]
        );
    }

    fn item_of<'a>(s: &'a SetupStatus, key: &str) -> &'a SetupItem {
        s.items.iter().find(|i| i.key == key).unwrap()
    }

    #[test]
    fn a_fresh_machine_is_not_ready_and_each_problem_has_a_code_a_message_and_a_fix() {
        let st = build_status(&ProcessingSettings::default(), &Probe::empty());
        assert!(!st.ready && !st.first_run_done);
        let keys: Vec<&str> = st.items.iter().map(|i| i.key.as_str()).collect();
        assert_eq!(
            keys,
            [
                "workerEnv",
                "model:whisper-turbo",
                "model:diarization",
                "hfToken",
                "llamaServer",
                "llmModel",
                "vision"
            ]
        );
        // The three problems the first run hit: no screenshot model, no llama-server, no
        // language model.
        for (key, code) in [
            ("llamaServer", "setup_llama_server"),
            ("llmModel", "setup_llm_model"),
            ("vision", "setup_vision"),
        ] {
            let i = item_of(&st, key);
            assert_eq!(i.state, ItemState::Missing, "{key}");
            assert_eq!(i.code, Some(code));
            assert!(!i.message.is_empty());
            assert!(
                i.fix_hint.as_deref().is_some_and(|h| !h.is_empty()),
                "{key}"
            );
        }
        assert!(st
            .items
            .iter()
            .all(|i| (i.state == ItemState::Ok) == i.code.is_none()));
    }

    #[test]
    fn only_the_model_being_downloaded_is_reported_as_working() {
        let mut p = Probe::empty();
        p.models_working = true;
        p.models_active_keys = vec!["whisper-turbo".to_string()];
        let st = build_status(&ProcessingSettings::default(), &p);
        let state_of = |key: &str| st.items.iter().find(|i| i.key == key).map(|i| i.state);
        assert_eq!(state_of(KEY_MODEL_WHISPER), Some(ItemState::Working));
        assert_eq!(state_of(KEY_MODEL_DIARIZATION), Some(ItemState::Missing));

        p.models_active_keys.clear();
        let st = build_status(&ProcessingSettings::default(), &p);
        let all = st.items.iter().find(|i| i.key == KEY_MODEL_DIARIZATION);
        assert_eq!(all.map(|i| i.state), Some(ItemState::Working));
    }

    fn ready_probe() -> Probe {
        Probe {
            uv: Ok(PathBuf::from("C:/uv.exe")),
            worker_dir: Ok(PathBuf::from("C:/worker")),
            env_ready: true,
            models: Some(
                [
                    ("whisper-turbo", true),
                    ("diarization", true),
                    ("vision", true),
                ]
                .into_iter()
                .map(|(k, v)| (k.to_string(), v))
                .collect(),
            ),
            hf_token_set: true,
            llama: LlamaResolution::Configured(PathBuf::from("C:/llama/llama-server.exe")),
            llama_version: Some(Ok("version: 4000".into())),
            llm_model: Some(Ok(PathBuf::from("D:/models/gemma.gguf"))),
            ..Probe::empty()
        }
    }

    #[test]
    fn the_draft_model_never_changes_the_report() {
        let settings = ProcessingSettings::default();
        let without = build_status(&settings, &ready_probe());
        for cached in [false, true] {
            let mut probe = ready_probe();
            probe
                .models
                .as_mut()
                .unwrap()
                .insert("gemma-mtp".into(), cached);
            assert_eq!(build_status(&settings, &probe), without, "cached: {cached}");
        }
    }

    #[test]
    fn everything_in_place_is_ready() {
        let st = build_status(&ProcessingSettings::default(), &ready_probe());
        assert!(st.ready, "{st:#?}");
        assert!(st.items.iter().all(|i| i.code.is_none()));
        assert!(item_of(&st, "llmModel").message.contains("gemma.gguf"));
    }

    #[test]
    fn skipping_screenshots_and_reports_makes_the_matching_items_skipped() {
        let mut probe = ready_probe();
        probe
            .models
            .as_mut()
            .unwrap()
            .insert("vision".into(), false);
        probe.llm_model = None;
        probe.llama = LlamaResolution::NotSet;
        let s = ProcessingSettings {
            describe_screenshots: false,
            skip_reports: true,
            ..ProcessingSettings::default()
        };
        let st = build_status(&s, &probe);
        assert_eq!(item_of(&st, "vision").state, ItemState::Skipped);
        assert_eq!(item_of(&st, "llmModel").state, ItemState::Skipped);
        // Nothing local needs llama-server any more.
        assert_eq!(item_of(&st, "llamaServer").state, ItemState::Skipped);
        assert!(st.ready, "{st:#?}");
        // With only the screenshots skipped, the managed model still needs it.
        let s = ProcessingSettings {
            describe_screenshots: false,
            ..ProcessingSettings::default()
        };
        assert_eq!(
            item_of(&build_status(&s, &probe), "llamaServer").state,
            ItemState::Missing
        );
    }

    #[test]
    fn the_report_tells_a_missing_file_from_a_wrong_one_and_runs_nothing_it_cannot_explain() {
        let mut probe = ready_probe();
        probe.llm_model = Some(Err(PathProblem::new(
            "path_not_found",
            "nothing exists at X",
        )));
        probe.llama = LlamaResolution::Invalid {
            path: "C:/x".into(),
            problem: PathProblem::new("path_wrong_kind", "not a program"),
        };
        probe.hf_token_set = false;
        probe
            .models
            .as_mut()
            .unwrap()
            .insert("diarization".into(), false);
        let st = build_status(&ProcessingSettings::default(), &probe);
        assert_eq!(item_of(&st, "llmModel").state, ItemState::Missing);
        assert_eq!(item_of(&st, "llamaServer").state, ItemState::Invalid);
        assert!(item_of(&st, "llamaServer")
            .message
            .contains("not a program"));
        assert_eq!(item_of(&st, "hfToken").code, Some("setup_hf_token"));
        assert_eq!(item_of(&st, "model:diarization").state, ItemState::Missing);
        probe.llama = LlamaResolution::Detected(PathBuf::from("C:/l/llama-server.exe"));
        probe.llama_version = Some(Err("no answer within 5 seconds".into()));
        let st = build_status(&ProcessingSettings::default(), &probe);
        assert_eq!(item_of(&st, "llamaServer").state, ItemState::Invalid);
        assert!(item_of(&st, "llamaServer").message.contains("no answer"));
    }

    #[test]
    fn work_in_progress_is_reported_as_working_and_is_not_ready() {
        let mut probe = ready_probe();
        probe.env_working = true;
        probe.models_working = true;
        probe.llama_working = true;
        probe.llm_working = true;
        let st = build_status(&ProcessingSettings::default(), &probe);
        assert_eq!(item_of(&st, "workerEnv").state, ItemState::Working);
        assert_eq!(
            item_of(&st, "model:whisper-turbo").state,
            ItemState::Working
        );
        assert_eq!(item_of(&st, "llamaServer").state, ItemState::Working);
        assert_eq!(item_of(&st, "llmModel").state, ItemState::Working);
        assert_eq!(item_of(&st, "vision").state, ItemState::Working);
        assert!(!st.ready);
    }

    #[test]
    fn an_external_server_counts_as_a_chosen_language_model() {
        let mut s = ProcessingSettings::default();
        s.llm.default_kind = LlmKind::External;
        let mut probe = ready_probe();
        probe.llm_model = None;
        assert_eq!(
            item_of(&build_status(&s, &probe), "llmModel").state,
            ItemState::Missing
        );
        s.llm.external.base_url = "http://127.0.0.1:11434/v1".into();
        s.llm.external.model = "gemma".into();
        let st = build_status(&s, &probe);
        assert_eq!(item_of(&st, "llmModel").state, ItemState::Ok);
        assert!(item_of(&st, "llmModel").message.contains("127.0.0.1"));
    }

    #[test]
    fn a_job_is_blocked_only_by_what_it_needs() {
        let mut probe = ready_probe();
        probe.llama = LlamaResolution::NotSet;
        probe.llm_model = None;
        probe
            .models
            .as_mut()
            .unwrap()
            .insert("vision".into(), false);
        let st = build_status(&ProcessingSettings::default(), &probe);
        let none = JobNeeds {
            vision: false,
            llm_local: false,
            llm_missing: false,
        };
        // A meeting without screenshots and without a report needs neither.
        assert!(first_blocker(&st, &none).is_none());
        let with_shots = JobNeeds {
            vision: true,
            ..none
        };
        assert_eq!(
            first_blocker(&st, &with_shots).unwrap().code,
            Some("setup_llama_server")
        );
        let report = JobNeeds {
            llm_missing: true,
            ..none
        };
        assert_eq!(
            first_blocker(&st, &report).unwrap().code,
            Some("setup_llm_model")
        );
        // The always-needed pieces come first.
        let mut broken = ready_probe();
        broken.env_ready = false;
        let st = build_status(&ProcessingSettings::default(), &broken);
        assert_eq!(first_blocker(&st, &none).unwrap().key, "workerEnv");
    }

    #[test]
    fn the_report_never_carries_a_token_and_uses_the_camel_case_contract() {
        let st = build_status(&ProcessingSettings::default(), &ready_probe());
        let json = serde_json::to_value(&st).unwrap();
        assert_eq!(json["ready"], true);
        assert_eq!(json["firstRunDone"], false);
        assert!(json["items"][0].get("fixHint").is_none());
        assert_eq!(json["items"][0]["state"], "ok");
        assert!(json["items"][0].get("code").is_none());
        assert!(json.get("llamaCandidates").is_some());
        let text = json.to_string().to_lowercase();
        assert!(!text.contains("hf_"), "no token value");
        let miss = build_status(&ProcessingSettings::default(), &Probe::empty());
        let json = serde_json::to_value(&miss).unwrap();
        assert_eq!(json["items"][0]["code"], "setup_worker_env");
        assert!(json["items"][0]["fixHint"]
            .as_str()
            .is_some_and(|h| !h.is_empty()));
        assert!(json.get("legacyVenvNotice").is_none());

        let mut with_notice = ready_probe();
        with_notice.legacy_venv_notice = Some("old venv notice".to_string());
        let notice_json =
            serde_json::to_value(build_status(&ProcessingSettings::default(), &with_notice))
                .unwrap();
        assert_eq!(notice_json["legacyVenvNotice"], "old venv notice");
    }

    #[test]
    fn the_environment_is_ready_when_the_interpreter_is_there() {
        let d = scratch("env");
        assert!(!env_ready(d.path()));
        fs::write(d.path().join("pyvenv.cfg"), "home = x").unwrap();
        assert!(!env_ready(d.path()));
        fs::create_dir_all(d.path().join("Scripts")).unwrap();
        fs::write(d.path().join("Scripts/python.exe"), "MZ").unwrap();
        assert!(env_ready(d.path()));
    }

    #[test]
    fn a_missing_program_fails_with_a_message_and_not_with_a_panic() {
        let d = scratch("nouv");
        let gone = d.path().join(exe("uv"));
        let cache = d.path().join("uv-cache");
        let cancel = Arc::new(AtomicBool::new(false));
        let env_dir = d.path().join("env");
        let err = run_uv_sync(&gone, d.path(), &env_dir, &cache, &cancel, |_| {}).unwrap_err();
        assert!(err.contains("could not be started"), "{err}");
        assert!(probe_llama_version(&gone, Duration::from_secs(1)).is_err());
    }

    #[test]
    fn a_cancelled_run_never_starts_uv() {
        let pre_cancelled = Arc::new(AtomicBool::new(true));
        let d = scratch("uv-cancel");
        let res = run_uv_sync(
            &d.path().join(exe("uv")),
            d.path(),
            &d.path().join("env"),
            &d.path().join("cache"),
            &pre_cancelled,
            |_| {},
        )
        .unwrap();
        assert_eq!(res, UvSyncOutcome::Cancelled);
    }

    #[test]
    fn run_uv_sync_cmd_cancels_running_child_process() {
        let mut cmd = if cfg!(windows) {
            let mut c = Command::new("ping");
            c.args(["-n", "30", "127.0.0.1"]);
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                c.creation_flags(0x0800_0000);
            }
            c
        } else {
            let mut c = Command::new("sleep");
            c.arg("30");
            c
        };
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_bg = cancel.clone();
        let trigger = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(150));
            cancel_bg.store(true, Ordering::SeqCst);
        });

        let started = Instant::now();
        let outcome = run_uv_sync_cmd(cmd, Path::new("fake-uv"), &cancel, |_| {})
            .expect("cancelled child should return Ok(Cancelled)");
        trigger.join().unwrap();

        assert_eq!(outcome, UvSyncOutcome::Cancelled);
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "child should be terminated promptly on cancel"
        );
    }

    #[test]
    fn setup_progress_event_matches_ui_json_contract() {
        let ev = SetupProgressEvent {
            task: SetupTask::UvSync,
            phase: SetupPhase::Progress,
            downloaded_bytes: Some(1024),
            total_bytes: None,
            elapsed_secs: 12,
            message: "Downloading torch".to_string(),
            ..Default::default()
        };
        let json = serde_json::to_value(&ev).unwrap();
        assert_eq!(json["task"], "uv-sync");
        assert_eq!(json["phase"], "progress");
        assert_eq!(json["downloadedBytes"], 1024);
        assert!(json["totalBytes"].is_null());
        assert_eq!(json["elapsedSecs"], 12);
        assert_eq!(json["message"], "Downloading torch");
        for key in ["stage", "percent", "itemsDone", "itemsTotal", "detail"] {
            assert!(json[key].is_null(), "{key} must be null when unset");
        }
        let structured = SetupProgressEvent {
            stage: Some(UvStage::Downloading),
            percent: Some(42),
            items_done: Some(37),
            items_total: Some(120),
            detail: Some("torch 2.4 GB".to_string()),
            ..ev
        };
        let json = serde_json::to_value(&structured).unwrap();
        assert_eq!(json["stage"], "downloading");
        assert_eq!(json["percent"], 42);
        assert_eq!(json["itemsDone"], 37);
        assert_eq!(json["itemsTotal"], 120);
        assert_eq!(json["detail"], "torch 2.4 GB");
    }

    #[test]
    fn legacy_venv_migration_notice_triggers_once_and_never_deletes_old_folder() {
        let d = scratch("legacy-venv");
        let roaming = d.path().join("roaming");
        let local = d.path().join("local");
        let active_env = local.join("worker-venv");
        fs::create_dir_all(&roaming).unwrap();
        fs::create_dir_all(&local).unwrap();

        // No old folder -> no notice.
        assert_eq!(
            legacy_venv_migration_notice(&roaming, &local, &active_env, false),
            None
        );

        let legacy = roaming.join("worker-venv");
        fs::create_dir_all(&legacy).unwrap();
        let sentinel = legacy.join("pyvenv.cfg");
        fs::write(&sentinel, "home = old").unwrap();

        // Old folder exists and not dismissed -> notice mentions the folder and never deletes it.
        let notice = legacy_venv_migration_notice(&roaming, &local, &active_env, false)
            .expect("expected migration notice");
        assert!(notice.contains(&legacy.display().to_string()), "{notice}");
        assert!(notice.contains("delete"), "{notice}");
        assert!(sentinel.is_file(), "legacy folder must never be deleted");

        // Once dismissed -> no notice.
        assert_eq!(
            legacy_venv_migration_notice(&roaming, &local, &active_env, true),
            None
        );

        // If the user explicitly pointed BBB_WORKER_ENV_DIR at the legacy folder -> no notice.
        assert_eq!(
            legacy_venv_migration_notice(&roaming, &local, &legacy, false),
            None
        );

        // Same roaming and local dir -> no notice.
        assert_eq!(
            legacy_venv_migration_notice(&roaming, &roaming, &active_env, false),
            None
        );
    }

    #[test]
    fn uv_sync_command_sets_project_env_and_local_cache_dir() {
        let cmd = uv_sync_command(
            Path::new("C:/app/bin/uv.exe"),
            Path::new("C:/app/worker"),
            Path::new("C:/local/worker-venv"),
            Path::new("C:/local/uv-cache"),
            Some(Path::new("C:/local/uv-python")),
            true,
            false,
        );
        let args_of = |c: &Command| -> Vec<String> {
            c.get_args()
                .map(|a| a.to_string_lossy().into_owned())
                .collect()
        };
        assert_eq!(
            args_of(&cmd),
            [
                "sync",
                "--frozen",
                "--color",
                "never",
                "--no-progress",
                "--project",
                "C:/app/worker"
            ]
        );
        let env_of = |key: &str| -> Option<Option<String>> {
            cmd.get_envs()
                .find(|(k, _)| *k == OsStr::new(key))
                .map(|(_, v)| v.map(|s| s.to_string_lossy().into_owned()))
        };
        assert_eq!(
            env_of("UV_PROJECT_ENVIRONMENT"),
            Some(Some("C:/local/worker-venv".to_string()))
        );
        assert_eq!(
            env_of("UV_CACHE_DIR"),
            Some(Some("C:/local/uv-cache".to_string()))
        );
        assert_eq!(
            env_of("UV_PYTHON_INSTALL_DIR"),
            Some(Some("C:/local/uv-python".to_string()))
        );
        assert_eq!(
            env_of("UV_HTTP_TIMEOUT"),
            Some(Some(UV_HTTP_TIMEOUT_SECS.to_string()))
        );
        assert_eq!(
            env_of("UV_HTTP_RETRIES"),
            Some(Some(UV_HTTP_RETRIES.to_string()))
        );
        assert_eq!(
            env_of("PYTHONDONTWRITEBYTECODE"),
            Some(Some("1".to_string()))
        );
        assert_eq!(env_of("UV_MANAGED_PYTHON"), Some(Some("1".to_string())));
        for removed in [
            "UV_NO_MANAGED_PYTHON",
            "UV_PYTHON_PREFERENCE",
            "UV_PYTHON",
            "UV_PYTHON_DOWNLOADS",
            "UV_NO_CACHE",
            "UV_QUIET",
            "UV_OFFLINE",
            "UV_NO_PROGRESS",
            "FORCE_COLOR",
            "CLICOLOR_FORCE",
        ] {
            assert_eq!(
                env_of(removed),
                Some(None),
                "{removed} must be explicitly removed"
            );
        }
    }

    #[test]
    fn uv_sync_command_leaves_a_shared_environment_interpreter_alone() {
        let cmd = uv_sync_command(
            Path::new("uv"),
            Path::new("worker"),
            Path::new("env"),
            Path::new("cache"),
            None,
            false,
            false,
        );
        assert!(cmd
            .get_envs()
            .any(|(k, v)| k == OsStr::new("UV_MANAGED_PYTHON") && v.is_none()));
    }

    #[test]
    fn only_an_environment_from_another_python_is_replaced() {
        let d = scratch("replace");
        let python = d.path().join("uv-python");
        let env = d.path().join("env");
        fs::create_dir_all(&env).unwrap();
        assert!(!replaces_environment(&env, Some(&python)));
        let cfg = |home: &Path| {
            fs::write(
                env.join("pyvenv.cfg"),
                format!("home = {}\n", home.display()),
            )
            .unwrap();
        };
        cfg(&d.path().join("WindowsApps"));
        assert!(replaces_environment(&env, Some(&python)));
        cfg(&python.join("cpython-3.11"));
        assert!(!replaces_environment(&env, Some(&python)));
        assert!(is_transient_network_error(
            "error: failed to remove directory `x`: Access is denied. (os error 5)"
        ));
    }

    #[test]
    fn progress_counts_packages_written_again_after_a_replacement() {
        let d = scratch("replace-progress");
        let env = d.path().join("env");
        let dist = env
            .join("Lib")
            .join("site-packages")
            .join("a-1.0.dist-info");
        fs::create_dir_all(&dist).unwrap();
        let lock_plan = parse_uv_dry_run("Would install 1 package\n + a==1.0\n");
        for (replaces, expected) in [(false, 0), (true, 1)] {
            fs::create_dir_all(&dist).unwrap();
            let plan = effective_plan(None, lock_plan.clone(), replaces);
            let mut sampler = FsSampler::with_python_dir(&d.path().join("cache"), None, &env, plan);
            sampler.begin_attempt();
            // uv removes the environment and writes the same version again.
            fs::remove_dir_all(&dist).unwrap();
            fs::create_dir_all(&dist).unwrap();
            assert_eq!(sampler.sample().installed_done, expected, "{replaces}");
        }
    }

    #[test]
    fn an_outdated_environment_is_ok_and_an_update_reports_no_missing_model() {
        let s = ProcessingSettings::default();
        let mut p = Probe::empty();
        p.uv = Ok(PathBuf::from("uv"));
        p.worker_dir = Ok(PathBuf::from("worker"));
        p.env_ready = true;
        p.env_outdated = true;
        let item = worker_env_item(&p);
        assert_eq!(item.state, ItemState::Ok);
        assert_eq!(item.code, Some(CODE_ENV_OUTDATED));
        p.env_ready = false;
        p.env_updating = true;
        // A set-up run doing the update is "updating", not a first run.
        p.env_working = true;
        let s = ProcessingSettings {
            describe_screenshots: true,
            skip_screenshot_analysis: false,
            ..s
        };
        let status = build_status(&s, &p);
        let item = |key: &str| status.items.iter().find(|i| i.key == key).unwrap();
        assert_eq!(item(KEY_WORKER_ENV).state, ItemState::Working);
        assert!(item(KEY_WORKER_ENV).message.contains("being updated"));
        for key in [
            KEY_MODEL_WHISPER,
            KEY_MODEL_DIARIZATION,
            KEY_HF_TOKEN,
            KEY_VISION,
        ] {
            assert_eq!(item(key).state, ItemState::Skipped, "{key}");
        }
    }

    #[test]
    fn a_setup_update_without_python_keeps_the_environment_ready_and_says_why() {
        let d = scratch("offline-update");
        let env = d.path().join("env");
        fs::create_dir_all(env.join("Scripts")).unwrap();
        fs::write(env.join("pyvenv.cfg"), "home = x").unwrap();
        fs::write(env.join("Scripts").join("python.exe"), "x").unwrap();
        let error = run_uv_sync_with_dirs(
            &d.path().join("no-uv-here"),
            d.path(),
            &env,
            &d.path().join("cache"),
            Some(&d.path().join("uv-python")),
            true,
            None,
            &Arc::new(AtomicBool::new(false)),
            |_| {},
        )
        .unwrap_err();
        assert!(
            error.starts_with("could not download Python: uv could not be started"),
            "{error}"
        );
        assert!(env_ready(&env));
    }

    #[test]
    fn uv_dry_run_command_adds_the_flag_and_keeps_the_environment() {
        let real = uv_sync_command(
            Path::new("C:/app/bin/uv.exe"),
            Path::new("C:/app/worker"),
            Path::new("C:/local/worker-venv"),
            Path::new("C:/local/uv-cache"),
            Some(Path::new("C:/local/uv-python")),
            true,
            false,
        );
        let dry = uv_sync_command(
            Path::new("C:/app/bin/uv.exe"),
            Path::new("C:/app/worker"),
            Path::new("C:/local/worker-venv"),
            Path::new("C:/local/uv-cache"),
            Some(Path::new("C:/local/uv-python")),
            true,
            true,
        );
        let args: Vec<String> = dry
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            args,
            [
                "sync",
                "--frozen",
                "--color",
                "never",
                "--no-progress",
                "--dry-run",
                "--project",
                "C:/app/worker"
            ]
        );
        let envs = |c: &Command| -> Vec<(String, Option<String>)> {
            c.get_envs()
                .map(|(k, v)| {
                    (
                        k.to_string_lossy().into_owned(),
                        v.map(|s| s.to_string_lossy().into_owned()),
                    )
                })
                .collect()
        };
        assert_eq!(envs(&real), envs(&dry));
    }

    #[test]
    fn strip_ansi_removes_csi_and_osc_sequences() {
        // CSI sequence
        assert_eq!(
            strip_ansi("\x1b[1;32mWould download\x1b[0m 5"),
            "Would download 5"
        );
        // OSC terminated by BEL
        assert_eq!(
            strip_ansi("\x1b]9;4;1;50\x07Downloading torch"),
            "Downloading torch"
        );
        // OSC terminated by ST (ESC \)
        assert_eq!(
            strip_ansi("\x1b]8;;https://example.com\x1b\\link\x1b]8;;\x1b\\"),
            "link"
        );
    }

    #[test]
    fn diag_sanitizer_redacts_credentials() {
        let l = sanitize_diag_line("error: https://user:pa55@proxy.local:8080/simple failed");
        assert!(!l.contains("pa55") && !l.contains("user:"), "{l}");
        assert!(l.contains("proxy.local:8080"), "{l}");
        let l = sanitize_diag_line("fetch https://tok3n@index.example/simple/x");
        assert!(!l.contains("tok3n"), "{l}");
        let l = sanitize_diag_line("Authorization: Bearer abc123SECRET and more");
        assert!(!l.contains("abc123SECRET"), "{l}");
        assert!(l.contains("and more"), "{l}");
        let l = sanitize_diag_line("url?token=zzz999&x=1");
        assert!(!l.contains("zzz999"), "{l}");
        assert_eq!(sanitize_diag_line("plain line"), "plain line");
    }

    #[test]
    fn setup_diag_log_rotates_when_over_cap() {
        let d = scratch("uv-diag-rotate");
        let path = d.path().join(UV_SETUP_DIAG_LOG_FILE);
        fs::write(
            &path,
            vec![b'x'; (UV_SETUP_DIAG_LOG_MAX_BYTES + 10) as usize],
        )
        .unwrap();
        SetupDiagLog::new(Some(d.path())).append("fresh");
        let fresh = fs::read_to_string(&path).unwrap();
        assert!(fresh.contains("fresh") && fresh.len() < 100, "{fresh}");
        assert!(d.path().join("uv-setup-diag.log.1").is_file());
    }

    #[test]
    fn setup_diag_log_appends_to_log_dir() {
        let d = scratch("uv-diag");
        let log = SetupDiagLog::new(Some(d.path()));
        log.append("uv-sync start baseline_pkgs=113");
        let content = fs::read_to_string(d.path().join(UV_SETUP_DIAG_LOG_FILE)).unwrap();
        assert!(
            content.contains("uv-sync start baseline_pkgs=113"),
            "{content}"
        );
    }

    #[test]
    fn is_transient_network_error_distinguishes_network_from_local_failures() {
        for transient in [
            "creating the environment failed: error: Failed to download `torch==2.5.1` | connection reset by peer",
            "creating the environment failed: request timed out",
            "creating the environment failed: dns error: failed to lookup address information",
            "creating the environment failed: 502 Bad Gateway",
            "creating the environment failed: unexpected EOF while reading body",
        ] {
            assert!(
                is_transient_network_error(transient),
                "expected transient: {transient}"
            );
        }
        for local in [
            "uv could not be started (C:/uv.exe): not found",
            "creating the environment failed: no space left on device",
            "creating the environment failed: Disk full",
            "creating the environment failed: Failed to download `torch==2.5.1` | There is not enough space on the disk. (os error 112)",
            "creating the environment failed: permission denied",
            "creating the environment failed: lockfile out of date",
            "creating the environment failed: Failed to download `foo==1.0` | HTTP status client error (404 Not Found)",
            "creating the environment failed: Failed to fetch package | 401 Unauthorized",
            "creating the environment failed: Failed to fetch package | 403 Forbidden",
            "creating the environment failed: invalid peer certificate: UnknownIssuer (certificate verify failed)",
            "creating the environment failed: Failed to download and build `my-native-pkg==0.1`",
            "creating the environment failed: failed building wheel for dnspython",
            "creating the environment failed: openssl headers missing",
            "creating the environment failed: rustls compile error",
            "creating the environment failed: wheel for async-timeout corrupted",
            "creating the environment took longer than two hours and was stopped; run it again to continue",
        ] {
            assert!(
                !is_transient_network_error(local),
                "expected non-transient: {local}"
            );
        }
    }

    fn fake_shell_cmd(script_win: &str, script_unix: &str) -> Command {
        if cfg!(windows) {
            let mut c = Command::new("cmd");
            c.args(["/C", script_win]);
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                c.creation_flags(0x0800_0000);
            }
            c.stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            c
        } else {
            let mut c = Command::new("sh");
            c.args(["-c", script_unix])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            c
        }
    }

    #[test]
    fn run_uv_sync_with_retries_recovers_from_transient_network_error_and_reports_attempt() {
        let cancel = Arc::new(AtomicBool::new(false));
        let mut calls = 0usize;
        let mut messages = Vec::new();
        let outcome = run_uv_sync_with_retries(
            |attempt| {
                calls += 1;
                if attempt == 1 {
                    fake_shell_cmd(
                        "echo connection reset by peer 1>&2 & exit /B 1",
                        "echo 'connection reset by peer' >&2; exit 1",
                    )
                } else {
                    fake_shell_cmd("echo Installed 10 packages", "echo 'Installed 10 packages'")
                }
            },
            Path::new("fake-uv"),
            3,
            &[Duration::from_millis(5), Duration::from_millis(5)],
            &cancel,
            |u| messages.push(u.message),
        )
        .expect("second attempt should succeed");

        assert_eq!(outcome, UvSyncOutcome::Done);
        assert_eq!(calls, 2);
        assert!(
            messages.iter().any(|m| m.contains("retrying (2/3)")),
            "expected retrying (2/3) message in {messages:?}"
        );
    }

    #[test]
    fn run_uv_sync_with_retries_exhausts_attempts_and_skips_retry_for_local_errors() {
        let cancel = Arc::new(AtomicBool::new(false));
        let mut calls = 0usize;
        let mut messages = Vec::new();
        let err = run_uv_sync_with_retries(
            |_| {
                calls += 1;
                fake_shell_cmd(
                    "echo request timed out 1>&2 & exit /B 1",
                    "echo 'request timed out' >&2; exit 1",
                )
            },
            Path::new("fake-uv"),
            3,
            &[Duration::from_millis(5), Duration::from_millis(5)],
            &cancel,
            |u| messages.push(u.message),
        )
        .unwrap_err();
        assert!(err.contains("timed out"), "{err}");
        assert_eq!(calls, 3);
        assert!(messages.iter().any(|m| m.contains("retrying (2/3)")));
        assert!(messages.iter().any(|m| m.contains("retrying (3/3)")));

        // Non-transient error must not retry.
        let mut local_calls = 0usize;
        let mut local_messages = Vec::new();
        let local_err = run_uv_sync_with_retries(
            |_| {
                local_calls += 1;
                fake_shell_cmd(
                    "echo Disk full 1>&2 & exit /B 1",
                    "echo 'Disk full' >&2; exit 1",
                )
            },
            Path::new("fake-uv"),
            3,
            &[Duration::from_millis(5)],
            &cancel,
            |u| local_messages.push(u.message),
        )
        .unwrap_err();
        assert!(local_err.contains("Disk full"), "{local_err}");
        assert_eq!(local_calls, 1);
        assert!(!local_messages.iter().any(|m| m.contains("retrying")));
    }

    #[test]
    fn run_uv_sync_with_retries_cancels_promptly_during_backoff() {
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_cb = cancel.clone();
        let started = Instant::now();
        let mut calls = 0usize;
        let outcome = run_uv_sync_with_retries(
            |_| {
                calls += 1;
                fake_shell_cmd(
                    "echo connection timed out 1>&2 & exit /B 1",
                    "echo 'connection timed out' >&2; exit 1",
                )
            },
            Path::new("fake-uv"),
            3,
            &[Duration::from_secs(10)],
            &cancel,
            |u| {
                if u.message.contains("retrying") {
                    cancel_cb.store(true, Ordering::SeqCst);
                }
            },
        )
        .expect("cancel during backoff should return Cancelled");

        assert_eq!(outcome, UvSyncOutcome::Cancelled);
        assert_eq!(calls, 1);
        assert!(started.elapsed() < Duration::from_secs(3));
    }

    #[test]
    fn run_uv_sync_with_retries_does_not_retry_after_overall_timeout() {
        let cancel = Arc::new(AtomicBool::new(false));
        let mut calls = 0usize;
        let mut messages = Vec::new();
        let err = run_uv_sync_with_retries_timeout(
            |_| {
                calls += 1;
                fake_shell_cmd("ping -n 6 127.0.0.1 >nul", "sleep 5")
            },
            Path::new("fake-uv"),
            3,
            &[Duration::from_millis(5), Duration::from_millis(5)],
            Duration::from_millis(100),
            &cancel,
            |u| messages.push(u.message),
        )
        .unwrap_err();

        assert!(err.contains("longer than two hours"), "{err}");
        assert_eq!(calls, 1, "timeout must not trigger retry attempts");
        assert!(!messages.iter().any(|m| m.contains("retrying")));
    }

    #[test]
    fn common_model_dirs_covers_desktop_ollama_and_secondary_fixed_drives() {
        let d = test_tmp::TestDir::new("setup-b2-drives");
        let home = d.path().join("home");
        let drive_d = d.path().join("drive-d");
        let desktop = home.join("Desktop");
        let ollama = home.join(".ollama").join("models");
        let d_models = drive_d.join("Models");
        let d_ai = drive_d.join("AI");
        let d_hf_snap = drive_d
            .join("HuggingFace")
            .join("hub")
            .join("models--bartowski--gemma")
            .join("snapshots")
            .join("rev1");

        fake_gguf(&desktop, "desktop-llm.gguf");
        fake_gguf(&ollama, "ollama-llm.gguf");
        fake_gguf(&d_models, "drive-d-llm.gguf");
        fake_gguf(&d_ai, "drive-d-ai.gguf");
        fake_gguf(&d_hf_snap, "drive-d-hf.gguf");

        let env = DetectEnv {
            user_profile: Some(home),
            fixed_drives: vec![drive_d],
            ..DetectEnv::default()
        };
        let dirs = common_model_dirs("", &env);
        for expected_dir in [&desktop, &ollama, &d_models, &d_ai, &d_hf_snap] {
            assert!(
                dirs.contains(expected_dir),
                "expected {} in {dirs:?}",
                expected_dir.display()
            );
        }
        let found = find_gguf(&dirs);
        let names: Vec<String> = found
            .iter()
            .map(|f| {
                Path::new(&f.path)
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        for expected_file in [
            "desktop-llm.gguf",
            "ollama-llm.gguf",
            "drive-d-llm.gguf",
            "drive-d-ai.gguf",
            "drive-d-hf.gguf",
        ] {
            assert!(
                names.iter().any(|n| n == expected_file),
                "expected {expected_file} in {names:?}"
            );
        }
    }

    #[test]
    fn find_gguf_all_drives_walks_drive_roots_skips_system_dirs_and_respects_cancel() {
        let d = test_tmp::TestDir::new("setup-b2-drive-walk");
        let drive_e = d.path().join("drive-e");
        fake_gguf(&drive_e.join("CustomFolder/Sub"), "custom-drive-model.gguf");
        fake_gguf(&drive_e.join("Windows/System32"), "system-ignored.gguf");
        fake_gguf(&drive_e.join("a/b/c/d/e/f"), "too-deep-drive.gguf");

        let cancel = AtomicBool::new(false);
        let mut progress_events = Vec::new();
        let found = find_gguf_all_drives_cancellable(
            &[],
            &[],
            std::slice::from_ref(&drive_e),
            &cancel,
            |p| progress_events.push(p.clone()),
        );
        let names: Vec<String> = found
            .iter()
            .map(|f| {
                Path::new(&f.path)
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        assert_eq!(names, vec!["custom-drive-model.gguf".to_string()]);
        assert!(
            progress_events.iter().any(|p| p.found_count == 1),
            "expected progress event reporting found model: {progress_events:?}"
        );

        // Pre-cancelled scan returns immediately with no results.
        let pre_cancelled = AtomicBool::new(true);
        let empty = find_gguf_in_dir_cancellable(&drive_e, &pre_cancelled, |_| {});
        assert!(empty.is_empty());
    }

    #[test]
    fn ordered_drive_roots_puts_secondary_drives_before_home_drive_and_deduplicates() {
        let d = test_tmp::TestDir::new("setup-ordered-drives");
        let dir_a = d.path().join("drive-a");
        let dir_b = d.path().join("drive-b");
        fs::create_dir_all(&dir_a).unwrap();
        fs::create_dir_all(&dir_b).unwrap();

        // Both fake dirs live on the same OS drive, so test deduplication and ordering when
        // user_profile is None vs present.
        let env_no_home = DetectEnv {
            user_profile: None,
            fixed_drives: vec![dir_a.clone(), dir_a.clone(), dir_b.clone()],
            ..DetectEnv::default()
        };
        assert_eq!(
            ordered_drive_roots(&env_no_home),
            vec![dir_a.clone(), dir_b.clone()]
        );

        if cfg!(windows) {
            let env_with_home = DetectEnv {
                user_profile: Some(PathBuf::from(r"C:\Users\tester")),
                fixed_drives: vec![PathBuf::from(r"C:\"), PathBuf::from(r"C:\")],
                ..DetectEnv::default()
            };
            let roots = ordered_drive_roots(&env_with_home);
            assert_eq!(roots.len(), 1);
            assert_eq!(roots[0], PathBuf::from(r"C:\"));
        }
    }

    #[test]
    fn find_gguf_cancels_mid_scan_via_progress_callback() {
        let d = test_tmp::TestDir::new("setup-mid-cancel");
        fake_gguf(&d.path().join("a-first"), "first.gguf");
        fake_gguf(&d.path().join("b-second"), "second.gguf");
        fake_gguf(&d.path().join("c-third"), "third.gguf");

        let cancel = AtomicBool::new(false);
        let found = find_gguf_in_dir_cancellable(d.path(), &cancel, |p| {
            if p.found_count >= 1 {
                cancel.store(true, Ordering::SeqCst);
            }
        });
        assert_eq!(
            found.len(),
            1,
            "mid-scan cancel should stop after first model: {found:?}"
        );
    }

    #[test]
    fn find_gguf_deduplicates_mixed_separators_between_common_dirs_and_drive_roots() {
        let d = test_tmp::TestDir::new("setup-dedup-sep");
        let drive = d.path().join("drive-d");
        let lm_models = drive.join("LMStudio").join("models");
        fake_gguf(&lm_models, "shared-model.gguf");

        // Deliberately pass a forward-slash path in common_dirs while drive_roots yields native
        // separators via read_dir.
        let common_with_slash = PathBuf::from(format!("{}/LMStudio/models", drive.display()));
        let cancel = AtomicBool::new(false);
        let mut max_reported_found = 0usize;
        let found = find_gguf_all_drives_cancellable(
            &[],
            &[common_with_slash],
            std::slice::from_ref(&drive),
            &cancel,
            |p| {
                max_reported_found = max_reported_found.max(p.found_count);
            },
        );
        assert_eq!(
            found.len(),
            1,
            "duplicate model should be deduplicated: {found:?}"
        );
        assert_eq!(
            max_reported_found, 1,
            "progress found_count must not double-count duplicate paths"
        );
    }

    #[test]
    fn explicit_dir_scans_user_named_folders_while_drive_root_skips_system_and_users() {
        let d = test_tmp::TestDir::new("setup-scan-scopes");
        fake_gguf(&d.path().join("build"), "build-model.gguf");
        fake_gguf(&d.path().join("Users").join("other"), "other-user.gguf");
        fake_gguf(&d.path().join("Windows.old"), "old-win.gguf");
        fake_gguf(&d.path().join("OneDrive"), "cloud-model.gguf");
        fake_gguf(&d.path().join("CustomModels"), "local-model.gguf");

        let cancel = AtomicBool::new(false);
        let drive_found =
            find_gguf_all_drives_cancellable(&[], &[], &[d.path().to_path_buf()], &cancel, |_| {});
        let drive_names: Vec<String> = drive_found
            .iter()
            .map(|f| {
                Path::new(&f.path)
                    .file_name()
                    .unwrap()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        assert_eq!(drive_names, vec!["local-model.gguf".to_string()]);

        // Explicit folder scan must not silently skip `build`.
        let explicit_found = find_gguf_in_dir_cancellable(&d.path().join("build"), &cancel, |_| {});
        assert_eq!(explicit_found.len(), 1);
        assert!(explicit_found[0].path.ends_with("build-model.gguf"));
    }

    #[test]
    fn explicit_dir_finds_deep_model_past_heavy_decoys_and_prioritizes_model_dirs() {
        let d = test_tmp::TestDir::new("setup-bug13-deep-decoy");
        let root = d.path();

        // Build a 7-deep path to a .gguf model (mirroring Desktop/STUDYY/Projekty/repo/benchmarks/data/models/gemma-4-12b).
        let deep_dir = join_segments(
            root,
            &[
                "workspace",
                "projects",
                "repo",
                "benchmarks",
                "data",
                "models",
                "gemma-4-12b",
            ],
        );
        let deep_model = fake_gguf(&deep_dir, "gemma-4-12b-q4.gguf");

        // Build heavy decoy directories that must be skipped even for an explicit folder scan.
        for heavy in [
            &["aaa-repo", "node_modules", "pkg"][..],
            &["aaa-repo", ".git", "objects"][..],
            &["aaa-repo", "target", "debug"][..],
            &["aaa-repo", ".venv", "Lib", "site-packages"][..],
            &["aaa-repo", ".cargo", "registry"][..],
            &["aaa-repo", ".tools", "worktrees", "wt1", "benchmarks"][..],
            &["aaa-repo", "__pycache__"][..],
        ] {
            let dir = join_segments(root, heavy);
            fs::create_dir_all(&dir).unwrap();
            for i in 0..50 {
                fs::write(dir.join(format!("decoy-{i}.txt")), b"x").unwrap();
            }
            // A model inside a skipped heavy dir should not be scanned.
            fake_gguf(&dir, "skipped-decoy.gguf");
        }

        // Also add normal alphabetically-earlier decoy dirs.
        for i in 0..20 {
            let dir = root.join(format!("aaa-normal-{i:02}"));
            fs::create_dir_all(&dir).unwrap();
            for j in 0..25 {
                fs::write(dir.join(format!("note-{j}.txt")), b"note").unwrap();
            }
        }

        let cancel = AtomicBool::new(false);
        let mut reported_found = Vec::new();
        let found = find_gguf_in_dir_cancellable(root, &cancel, |p| {
            if p.found_count > 0 {
                reported_found.push(p.found_count);
            }
        });

        assert_eq!(found.len(), 1, "expected only the deep model: {found:?}");
        assert_eq!(PathBuf::from(&found[0].path), deep_model);
        assert!(
            !reported_found.is_empty(),
            "model discovery must be reported immediately via progress callback"
        );

        // Verify model-hint directories are visited before alphabetically-earlier non-model dirs.
        let prio_root = root.join("prio-check");
        fake_gguf(&prio_root.join("aaa-other"), "other.gguf");
        let hint_model = fake_gguf(&prio_root.join("zzz-models"), "preferred.gguf");
        let cancel_prio = AtomicBool::new(false);
        let first_found = find_gguf_in_dir_cancellable(&prio_root, &cancel_prio, |p| {
            if p.found_count >= 1 {
                cancel_prio.store(true, Ordering::SeqCst);
            }
        });
        assert_eq!(first_found.len(), 1);
        assert_eq!(
            PathBuf::from(&first_found[0].path),
            hint_model,
            "model-suggesting directory should be visited before aaa-other"
        );
    }

    #[test]
    fn reparse_tag_predicate_skips_only_symlinks_and_junctions() {
        const IO_REPARSE_TAG_CLOUD: u32 = 0x9000_001A;
        const IO_REPARSE_TAG_DEDUP: u32 = 0x8000_0013;

        assert!(is_symlink_or_junction_reparse_tag(IO_REPARSE_TAG_SYMLINK));
        assert!(is_symlink_or_junction_reparse_tag(
            IO_REPARSE_TAG_MOUNT_POINT
        ));
        assert!(!is_symlink_or_junction_reparse_tag(IO_REPARSE_TAG_CLOUD));
        assert!(!is_symlink_or_junction_reparse_tag(IO_REPARSE_TAG_DEDUP));
        assert!(!is_symlink_or_junction_reparse_tag(0));

        // A directory with a non-symlink reparse attribute (OneDrive cloud folder, NTFS dedup)
        // must NOT be skipped.
        assert!(!is_skipped_dir_link(false, Some(IO_REPARSE_TAG_CLOUD)));
        assert!(!is_skipped_dir_link(false, Some(IO_REPARSE_TAG_DEDUP)));
        assert!(!is_skipped_dir_link(false, None));
        assert!(is_skipped_dir_link(true, None));
        assert!(is_skipped_dir_link(false, Some(IO_REPARSE_TAG_SYMLINK)));
        assert!(is_skipped_dir_link(false, Some(IO_REPARSE_TAG_MOUNT_POINT)));
    }

    #[test]
    fn find_gguf_handles_directory_junction_loop_without_hanging() {
        let d = test_tmp::TestDir::new("setup-junction-loop");
        let root = d.path();
        let sub = root.join("sub");
        fs::create_dir_all(&sub).unwrap();
        let model = fake_gguf(&root.join("real"), "ok.gguf");
        let loop_link = sub.join("loop_back");

        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            let status = Command::new("cmd")
                .args([
                    "/C",
                    "mklink",
                    "/J",
                    &loop_link.to_string_lossy(),
                    &root.to_string_lossy(),
                ])
                .creation_flags(0x0800_0000)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .expect("mklink /J should run");
            assert!(status.success(), "mklink /J failed: {status}");
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(root, &loop_link).unwrap();
        }

        let cancel = AtomicBool::new(false);
        let started = Instant::now();
        let found = find_gguf_in_dir_cancellable(root, &cancel, |_| {});

        // Clean up the junction before TestDir drops.
        let _ = fs::remove_dir(&loop_link);

        assert!(
            started.elapsed() < Duration::from_secs(5),
            "directory loop must not hang"
        );
        assert_eq!(found.len(), 1, "expected only the real model: {found:?}");
        assert_eq!(PathBuf::from(&found[0].path), model);
    }

    #[test]
    fn find_gguf_follows_symlinked_gguf_file_and_ignores_symlinked_gguf_dir() {
        let d = test_tmp::TestDir::new("setup-gguf-symlinks");
        let root = d.path();
        let blobs = root.join("blobs");
        let snap = root.join("snapshots").join("rev1");
        fs::create_dir_all(&blobs).unwrap();
        fs::create_dir_all(&snap).unwrap();

        let blob_file = blobs.join("sha256-deadbeef");
        fs::write(&blob_file, b"GGUF\x03\x00\x00\x00mock-blob-model").unwrap();

        // A directory junction named *.gguf must be ignored (not reported as a GGUF file).
        let fake_dir_gguf = snap.join("not-a-file.gguf");
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            let status = Command::new("cmd")
                .args([
                    "/C",
                    "mklink",
                    "/J",
                    &fake_dir_gguf.to_string_lossy(),
                    &blobs.to_string_lossy(),
                ])
                .creation_flags(0x0800_0000)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .expect("mklink /J should run");
            assert!(status.success(), "mklink /J failed: {status}");
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&blobs, &fake_dir_gguf).unwrap();
        }

        // A file symlink named *.gguf (Hugging Face cache layout) must be found.
        let linked_gguf = snap.join("linked-model.gguf");
        #[cfg(windows)]
        let file_symlink_created =
            std::os::windows::fs::symlink_file(&blob_file, &linked_gguf).is_ok();
        #[cfg(unix)]
        let file_symlink_created = std::os::unix::fs::symlink(&blob_file, &linked_gguf).is_ok();

        let cancel = AtomicBool::new(false);
        let found = find_gguf_in_dir_cancellable(&snap, &cancel, |_| {});

        let _ = fs::remove_dir(&fake_dir_gguf);

        assert!(
            !found.iter().any(|f| f.path.ends_with("not-a-file.gguf")),
            "directory symlink named *.gguf must be ignored: {found:?}"
        );
        if file_symlink_created {
            assert_eq!(
                found.len(),
                1,
                "symlinked .gguf file must be found: {found:?}"
            );
            assert_eq!(PathBuf::from(&found[0].path), linked_gguf);
        }
    }

    #[test]
    fn bfs_finds_shallow_model_before_exhausting_budget_in_deep_decoy() {
        let d = test_tmp::TestDir::new("setup-bfs-shallow");
        let root = d.path();

        // Deep decoy branch alphabetically first: DFS would exhaust the 60-entry budget inside it.
        let mut deep = root.join("aaa-deep");
        for level in 1..=8 {
            deep = deep.join(format!("l{level}"));
            fs::create_dir_all(&deep).unwrap();
            for i in 0..25 {
                fs::write(deep.join(format!("decoy-{i:02}.txt")), b"x").unwrap();
            }
        }

        // Shallow model at depth 1 in a later folder.
        let shallow_model = fake_gguf(&root.join("zzz-shallow"), "shallow.gguf");

        let found = find_gguf_with_limits(&[], &[root.to_path_buf()], 60, None);
        assert_eq!(
            found.len(),
            1,
            "BFS must find the shallow model before exhausting budget in deep decoy: {found:?}"
        );
        assert_eq!(PathBuf::from(&found[0].path), shallow_model);

        // Heavy dirs (.rustup, .gradle, .m2) are skipped in explicit scans unless explicitly chosen.
        let gradle_models = root.join(".gradle").join("models");
        let gradle_model = fake_gguf(&gradle_models, "inside-gradle.gguf");
        let cancel = AtomicBool::new(false);
        let from_root = find_gguf_in_dir_cancellable(root, &cancel, |_| {});
        assert!(
            !from_root.iter().any(|f| Path::new(&f.path) == gradle_model),
            ".gradle should be skipped when scanning a parent folder"
        );
        let from_gradle = find_gguf_in_dir_cancellable(&gradle_models, &cancel, |_| {});
        assert_eq!(from_gradle.len(), 1);
        assert_eq!(PathBuf::from(&from_gradle[0].path), gradle_model);
    }

    #[test]
    fn worker_env_blocker_matches_first_blocker_for_all_env_failures() {
        let s = ProcessingSettings::default();
        let needs = JobNeeds {
            vision: false,
            llm_local: false,
            llm_missing: false,
        };
        let mut p = ready_probe();
        assert!(worker_env_blocker(&build_status(&s, &p)).is_none());

        p.env_ready = false;
        let st = build_status(&s, &p);
        assert_eq!(worker_env_blocker(&st), first_blocker(&st, &needs));

        p.env_working = true;
        let st = build_status(&s, &p);
        assert_eq!(worker_env_blocker(&st), first_blocker(&st, &needs));
    }

    #[test]
    fn old_settings_files_get_the_new_defaults() {
        let s: ProcessingSettings =
            serde_json::from_str(r#"{"processAfterRecording":"now","uvPath":"uv"}"#).unwrap();
        assert!(s.describe_screenshots);
        assert!(!s.first_run_done);
        assert!(!s.skip_reports);
        let json = serde_json::to_value(&s).unwrap();
        assert_eq!(json["describeScreenshots"], true);
        assert_eq!(json["firstRunDone"], false);
        assert_eq!(json["skipReports"], false);
    }

    #[test]
    fn scan_prioritizes_user_desktop_with_spaces_at_depth_7_past_big_decoy_tree_and_reports_limit()
    {
        let d = test_tmp::TestDir::new("setup-bug22-desktop-depth7");
        let fake_c = d.path();
        let home = fake_c.join("Users").join("alice");
        let desktop = home.join("Desktop");

        // Model at depth 7 under Desktop with spaces in path.
        let gemma_dir = join_segments(
            &desktop,
            &[
                "STUDYY",
                "Projekty moje",
                "blah-blah-bot",
                "benchmarks",
                "data",
                "models",
                "gemma-4-12b",
            ],
        );
        let gemma_model = fake_gguf(&gemma_dir, "gemma-4-12b-it-Q4_K_M.gguf");

        // Worktree copy under .hidden-tool/worktrees must be skipped.
        let wt_dir = join_segments(
            &desktop,
            &[
                "STUDYY",
                "Projekty moje",
                "blah-blah-bot",
                ".hidden-tool",
                "worktrees",
                "w7",
                "benchmarks",
                "data",
                "models",
                "gemma-4-12b",
            ],
        );
        fake_gguf(&wt_dir, "gemma-worktree-copy.gguf");

        // System / OS decoys (Windows, Program Files, AppData\Local\Temp) must be skipped.
        for sys in [
            &["Windows", "WinSxS", "pkg"][..],
            &["Program Files", "BigApp"][..],
            &["Users", "alice", "AppData", "Local", "Temp", "cache"][..],
        ] {
            let dir = join_segments(fake_c, sys);
            fs::create_dir_all(&dir).unwrap();
            for i in 0..40 {
                fs::write(dir.join(format!("sys-{i:02}.bin")), b"x").unwrap();
            }
            fake_gguf(&dir, "sys-ignored.gguf");
        }

        // Large non-system decoy tree alphabetically before Users.
        for i in 0..15 {
            let dir = fake_c.join(format!("aaa-decoy-{i:02}"));
            fs::create_dir_all(&dir).unwrap();
            for j in 0..30 {
                fs::write(dir.join(format!("file-{j:02}.txt")), b"decoy").unwrap();
            }
        }

        let env = DetectEnv {
            user_profile: Some(home.clone()),
            fixed_drives: vec![fake_c.to_path_buf()],
            ..DetectEnv::default()
        };

        // 1. Auto scan (common_model_dirs + drive roots) finds the depth-7 model on Desktop.
        let common = common_model_dirs("", &env);
        let cancel = AtomicBool::new(false);
        let auto_found = find_gguf_all_drives_cancellable(
            &[],
            &common,
            &[fake_c.to_path_buf()],
            &cancel,
            |_| {},
        );
        assert_eq!(
            auto_found.len(),
            1,
            "auto scan must find Gemma at depth 7 under Desktop and skip worktree/system decoys: {auto_found:?}"
        );
        assert_eq!(PathBuf::from(&auto_found[0].path), gemma_model);

        // 2. Explicit scan of drive root C:\ with tight entry limit still finds Gemma first
        //    because Desktop is prioritized, AND emits a clear limit_reached progress notice.
        let mut limit_events = Vec::new();
        let explicit_found = find_gguf_in_dir_with_env_and_limits(
            fake_c,
            &env,
            GGUF_EXPLICIT_MAX_DEPTH,
            120,
            Some(Duration::from_secs(10)),
            &cancel,
            &mut |p| {
                if let Some(reason) = &p.limit_reached {
                    limit_events.push(reason.clone());
                }
            },
        );
        assert_eq!(
            explicit_found.len(),
            1,
            "explicit drive root scan must find Gemma before decoy exhausts budget: {explicit_found:?}"
        );
        assert_eq!(PathBuf::from(&explicit_found[0].path), gemma_model);
        assert!(
            limit_events.iter().any(|r| r == "entry limit"),
            "expected entry limit notice when decoy hits cap, got: {limit_events:?}"
        );
    }

    #[test]
    fn is_transient_network_error_recognizes_windows_socket_and_file_lock_errors() {
        for retryable in [
            "creating the environment failed: An existing connection was forcibly closed (os error 10054)",
            "creating the environment failed: http2 error: stream reset",
            "creating the environment failed: The process cannot access the file because it is being used by another process. (os error 32)",
            "creating the environment failed: processing environment was not created",
        ] {
            assert!(
                is_transient_network_error(retryable),
                "expected retryable: {retryable}"
            );
        }
    }

    #[test]
    fn run_uv_sync_retries_when_exit_zero_leaves_env_not_ready() {
        let cancel = Arc::new(AtomicBool::new(false));
        let mut calls = 0usize;
        let mut verify_calls = 0usize;
        let mut messages = Vec::new();
        let outcome = run_uv_sync_with_retries_and_verify(
            |_| {
                calls += 1;
                fake_shell_cmd("echo Prepared 10 packages", "echo 'Prepared 10 packages'")
            },
            Path::new("fake-uv"),
            3,
            &[Duration::from_millis(5), Duration::from_millis(5)],
            ENV_TIMEOUT,
            Instant::now(),
            None,
            &mut NoSampler,
            || {
                verify_calls += 1;
                verify_calls >= 2
            },
            &cancel,
            |u| messages.push(u.message),
        )
        .expect("should auto-retry when first exit-0 attempt leaves env unready");

        assert_eq!(outcome, UvSyncOutcome::Done);
        assert_eq!(calls, 2);
        assert_eq!(verify_calls, 2);
        assert!(
            messages.iter().any(|m| m.contains("retrying (2/3)")),
            "expected retrying (2/3) message in {messages:?}"
        );
    }

    /// Scripted sampler: returns the next sample on each call and repeats the last one.
    struct ScriptSampler {
        steps: Vec<crate::uv_progress::UvSample>,
        next: usize,
    }

    impl UvSampler for ScriptSampler {
        fn begin_attempt(&mut self) {}
        fn sample(&mut self) -> crate::uv_progress::UvSample {
            let i = self.next.min(self.steps.len().saturating_sub(1));
            self.next += 1;
            self.steps.get(i).cloned().unwrap_or_default()
        }
    }

    #[test]
    fn silent_uv_still_produces_staged_progress_before_the_final_burst() {
        // Regression for the wizard sticking on "Starting environment setup": uv prints nothing
        // for seconds and then everything at once.
        let plan = crate::uv_progress::parse_uv_dry_run(
            "Would use project environment at: C:/work/env\nWould install 3 packages\n + a==1.0\n + b==1.0\n + c==1.0\n",
        )
        .unwrap();
        let sample = |n: usize| crate::uv_progress::UvSample {
            downloads_done: 0,
            installed_done: n,
            installed_names: ["a", "b", "c"]
                .iter()
                .take(n)
                .map(|s| s.to_string())
                .collect(),
            ..Default::default()
        };
        let mut sampler = ScriptSampler {
            steps: vec![sample(0), sample(1), sample(2), sample(3)],
            next: 0,
        };
        let cancel = Arc::new(AtomicBool::new(false));
        let started = Instant::now();
        let mut events: Vec<(Duration, UvProgressUpdate)> = Vec::new();
        let outcome = run_uv_sync_with_retries_and_verify(
            |_| {
                fake_shell_cmd(
                    "ping -n 5 127.0.0.1 >nul & echo Installed 3 packages in 100ms & echo  + a==1.0",
                    "sleep 4; echo 'Installed 3 packages in 100ms'; echo ' + a==1.0'",
                )
            },
            Path::new("fake-uv"),
            1,
            &[],
            ENV_TIMEOUT,
            Instant::now(),
            Some(plan),
            &mut sampler,
            || true,
            &cancel,
            |u| events.push((started.elapsed(), u)),
        )
        .unwrap();
        assert_eq!(outcome, UvSyncOutcome::Done);
        let before_burst: Vec<_> = events
            .iter()
            .filter(|(t, u)| *t < Duration::from_millis(3500) && u.stage.is_some())
            .collect();
        assert!(
            before_burst.len() >= 2,
            "expected staged events before the burst, got {events:?}"
        );
        let percents: Vec<u8> = events.iter().filter_map(|(_, u)| u.percent).collect();
        assert!(percents.windows(2).all(|w| w[0] <= w[1]), "{percents:?}");
        assert!(percents.iter().all(|p| *p <= 99), "{percents:?}");
        assert!(
            before_burst
                .iter()
                .any(|(_, u)| u.stage == Some(UvStage::Installing) && u.percent > Some(2)),
            "installing percent must rise from samples alone: {events:?}"
        );
        assert_eq!(
            events.last().map(|(_, u)| u.stage),
            Some(Some(UvStage::Verifying))
        );
    }

    #[test]
    fn dry_run_capture_returns_lines_and_reports_failures_and_cancel() {
        let cancel = Arc::new(AtomicBool::new(false));
        let capture = |cmd: Command, timeout: Duration, cancel: &Arc<AtomicBool>| {
            run_uv_capture(cmd, timeout, cancel, Instant::now(), |_| {})
        };
        let out = capture(
            fake_shell_cmd(
                "echo Would install 1 package & echo  + a==1.0",
                "echo 'Would install 1 package'; echo ' + a==1.0'",
            ),
            Duration::from_secs(10),
            &cancel,
        )
        .unwrap()
        .unwrap();
        let plan = crate::uv_progress::parse_uv_dry_run(&out.lines.join("\n")).unwrap();
        assert_eq!(plan.install_count, 1);

        let err = capture(
            fake_shell_cmd("echo boom 1>&2 & exit /B 1", "echo boom >&2; exit 1"),
            Duration::from_secs(10),
            &cancel,
        )
        .unwrap_err();
        assert!(err.lines.iter().any(|l| l.contains("boom")), "{err:?}");

        let t = Instant::now();
        let err = capture(
            fake_shell_cmd("ping -n 8 127.0.0.1 >nul", "sleep 7"),
            Duration::from_millis(200),
            &cancel,
        )
        .unwrap_err();
        assert!(err.reason.contains("too long"), "{err:?}");
        assert!(
            t.elapsed() < Duration::from_secs(2),
            "timeout must kill promptly"
        );

        let cancelled = Arc::new(AtomicBool::new(true));
        assert!(capture(
            fake_shell_cmd("echo hi", "echo hi"),
            Duration::from_secs(1),
            &cancelled
        )
        .unwrap()
        .is_none());

        // Cancelled while the child is running.
        let mid = Arc::new(AtomicBool::new(false));
        let mid_bg = mid.clone();
        let trigger = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            mid_bg.store(true, Ordering::SeqCst);
        });
        let t = Instant::now();
        let res = capture(
            fake_shell_cmd("ping -n 8 127.0.0.1 >nul", "sleep 7"),
            Duration::from_secs(30),
            &mid,
        )
        .unwrap();
        trigger.join().unwrap();
        assert!(res.is_none());
        assert!(
            t.elapsed() < Duration::from_secs(2),
            "cancel must kill promptly"
        );
    }

    #[test]
    fn dry_run_capture_reports_progress_with_shared_elapsed_time() {
        let cancel = Arc::new(AtomicBool::new(false));
        let run_started = Instant::now() - Duration::from_secs(10);
        let mut updates = Vec::new();
        run_uv_capture(
            fake_shell_cmd("ping -n 4 127.0.0.1 >nul", "sleep 3"),
            Duration::from_secs(30),
            &cancel,
            run_started,
            |u| updates.push(u),
        )
        .unwrap();
        assert!(updates.len() >= 2, "{updates:?}");
        assert!(updates
            .iter()
            .all(|u| u.stage.is_some() && u.elapsed_secs >= 10));
        assert!(updates.iter().all(|u| u.percent.is_none()));
    }

    #[test]
    fn a_retry_keeps_progress_made_by_the_first_attempt() {
        use crate::uv_progress::FsSampler;
        let d = test_tmp::TestDir::new("setup-retry-sampler");
        let cache = d.path().join("cache");
        let env = d.path().join("env");
        let sp = env.join("Lib").join("site-packages");
        fs::create_dir_all(&sp).unwrap();
        let plan = crate::uv_progress::parse_uv_dry_run(
            "Would use project environment at: x\nWould download 4 packages\nWould install 4 packages\n + a==1.0\n + b==1.0\n + c==1.0\n + d==1.0\n",
        )
        .unwrap();
        let mut sampler = FsSampler::new(&cache, &env, Some(plan.clone()));
        let cancel = Arc::new(AtomicBool::new(false));
        let (cache_bg, sp_bg) = (cache.clone(), sp.clone());
        let mut events: Vec<UvProgressUpdate> = Vec::new();
        let outcome = run_uv_sync_with_retries_and_verify(
            |attempt| {
                if attempt == 1 {
                    // Attempt 1 finishes 3 downloads and 2 installs, then fails transiently.
                    for i in 0..3 {
                        fs::create_dir_all(cache_bg.join("archive-v0").join(format!("h{i}")))
                            .unwrap();
                    }
                    fs::create_dir_all(cache_bg.join("archive-v0").join(".tmpX")).unwrap();
                    fs::create_dir_all(sp_bg.join("a-1.0.dist-info")).unwrap();
                    fs::create_dir_all(sp_bg.join("b-1.0.dist-info")).unwrap();
                    fake_shell_cmd(
                        "ping -n 3 127.0.0.1 >nul & echo connection reset by peer 1>&2 & exit /B 1",
                        "sleep 2; echo 'connection reset by peer' >&2; exit 1",
                    )
                } else {
                    fake_shell_cmd("ping -n 3 127.0.0.1 >nul", "sleep 2")
                }
            },
            Path::new("fake-uv"),
            2,
            &[Duration::from_millis(5)],
            ENV_TIMEOUT,
            Instant::now(),
            Some(plan),
            &mut sampler,
            || true,
            &cancel,
            |u| events.push(u),
        )
        .unwrap();
        assert_eq!(outcome, UvSyncOutcome::Done);
        let retry_at = events
            .iter()
            .position(|u| u.stage == Some(UvStage::Retrying))
            .expect("a retry event");
        let before = events[..retry_at]
            .iter()
            .rfind(|u| u.stage == Some(UvStage::Installing))
            .or_else(|| events[..retry_at].last())
            .unwrap();
        let after: Vec<_> = events[retry_at + 1..]
            .iter()
            .filter(|u| matches!(u.stage, Some(UvStage::Downloading | UvStage::Installing)))
            .collect();
        assert!(!after.is_empty(), "{events:?}");
        let mut last_pct = before.percent.unwrap();
        for u in after {
            assert!(u.percent.unwrap() >= last_pct, "{events:?}");
            last_pct = u.percent.unwrap();
            assert_ne!(u.items_done, Some(0), "counts must not restart: {events:?}");
        }
    }

    #[test]
    fn path_prefix_collisions_do_not_count_as_inside() {
        assert!(key_is_inside(
            "c:\\users\\alice\\desktop",
            "c:\\users\\alice"
        ));
        assert!(key_is_inside("c:\\users", "c:\\"));
        assert!(!key_is_inside("c:\\users\\alice", "c:\\users\\al"));
        assert!(!key_is_inside("c:\\users\\alice", "c:\\users\\alice"));
    }

    #[test]
    fn explicit_folder_does_not_leak_into_a_sibling_with_the_same_name_prefix() {
        let d = test_tmp::TestDir::new("setup-prefix-collision");
        let chosen = d.path().join("al");
        let home = d.path().join("alice");
        fs::create_dir_all(&chosen).unwrap();
        fake_gguf(&home.join("Desktop"), "outside.gguf");
        let env = DetectEnv {
            user_profile: Some(home),
            ..DetectEnv::default()
        };
        assert!(prioritized_subdirs_in(&chosen, &env).is_empty());
        let cancel = AtomicBool::new(false);
        let found = find_gguf_in_dir_with_env_and_limits(
            &chosen,
            &env,
            GGUF_EXPLICIT_MAX_DEPTH,
            GGUF_EXPLICIT_MAX_VISITED,
            None,
            &cancel,
            &mut |_| {},
        );
        assert!(found.is_empty(), "{found:?}");
    }

    #[test]
    fn system_and_vendor_dirs_are_skipped_only_below_a_drive_root() {
        let none = HashSet::new();
        let root = if cfg!(windows) {
            PathBuf::from("C:\\")
        } else {
            PathBuf::from("/")
        };
        for name in [
            "windows",
            "nvidia",
            "amd",
            "intel",
            "drivers",
            "programdata",
        ] {
            assert!(should_skip_scan_dir(
                &root,
                name,
                ScanScope::CommonDirs,
                &none
            ));
            assert!(should_skip_scan_dir(
                &root,
                name,
                ScanScope::DriveRoot,
                &none
            ));
            assert!(should_skip_scan_dir(
                &root,
                name,
                ScanScope::ExplicitDir,
                &none
            ));
            let nested = root.join("Models");
            for scope in [
                ScanScope::CommonDirs,
                ScanScope::DriveRoot,
                ScanScope::ExplicitDir,
            ] {
                assert!(!should_skip_scan_dir(&nested, name, scope, &none), "{name}");
            }
        }
        let profile = root.join("Users").join("alice");
        // A drive root that is not a filesystem root (as in a scan of known drives).
        let fake_drive = root.join("fake-drive");
        let known = HashSet::from([normalize_path_key(&fake_drive)]);
        assert!(should_skip_scan_dir(
            &fake_drive,
            "nvidia",
            ScanScope::CommonDirs,
            &known
        ));
        assert!(should_skip_scan_dir(
            &profile,
            "appdata",
            ScanScope::CommonDirs,
            &none
        ));
        assert!(!should_skip_scan_dir(
            &profile,
            "appdata",
            ScanScope::ExplicitDir,
            &none
        ));
        assert!(!should_skip_scan_dir(
            &root.join("Models"),
            "appdata",
            ScanScope::CommonDirs,
            &none
        ));
    }

    #[test]
    fn explicit_scan_finds_models_in_nvidia_amd_and_windows_folders() {
        let d = test_tmp::TestDir::new("setup-vendor-names");
        let root = d.path().join("Models");
        let a = fake_gguf(&root.join("nvidia"), "a.gguf");
        let b = fake_gguf(&root.join("amd"), "b.gguf");
        let c = fake_gguf(&root.join("windows"), "c.gguf");
        let cancel = AtomicBool::new(false);
        let found = find_gguf_in_dir_with_env_and_limits(
            &root,
            &DetectEnv::default(),
            GGUF_EXPLICIT_MAX_DEPTH,
            GGUF_EXPLICIT_MAX_VISITED,
            None,
            &cancel,
            &mut |_| {},
        );
        let paths: HashSet<PathBuf> = found.iter().map(|f| PathBuf::from(&f.path)).collect();
        assert_eq!(paths, HashSet::from([a, b, c]));
    }

    #[test]
    fn interrupted_sync_is_not_ready_but_older_environments_stay_ready() {
        let d = scratch("interrupted-sync");
        let env_dir = d.path().join("env");
        fs::create_dir_all(env_dir.join("Scripts")).unwrap();
        fs::create_dir_all(env_dir.join("bin")).unwrap();
        fs::write(env_dir.join("pyvenv.cfg"), "home = x").unwrap();
        fs::write(env_dir.join("Scripts/python.exe"), "MZ").unwrap();
        fs::write(env_dir.join("bin/python"), "x").unwrap();
        // No marker (environment made by an earlier version): still ready.
        assert!(env_ready(&env_dir));
        mark_sync_started(&env_dir);
        assert!(!env_ready(&env_dir), "interrupted sync must not be ready");
        mark_sync_finished(&env_dir);
        assert!(env_ready(&env_dir));
    }

    #[test]
    fn a_failed_sync_of_a_ready_environment_keeps_it_only_after_a_harmless_download_failure() {
        #[derive(Debug, Clone, Copy, PartialEq)]
        enum Sync {
            Offline,
            RemovesFiles,
            InUseThenOffline,
            Cancelled,
            CancelledAfterRemoval,
        }
        for case in [
            Sync::Offline,
            Sync::RemovesFiles,
            Sync::InUseThenOffline,
            Sync::Cancelled,
            Sync::CancelledAfterRemoval,
        ] {
            let d = scratch("failed-update");
            let env = d.path().join("env");
            let site = env.join("Lib").join("site-packages");
            fs::create_dir_all(env.join("Scripts")).unwrap();
            fs::create_dir_all(site.join("old")).unwrap();
            fs::create_dir_all(site.join("old-1.0.dist-info")).unwrap();
            fs::write(env.join("pyvenv.cfg"), "home = x").unwrap();
            fs::write(env.join("Scripts").join("python.exe"), "x").unwrap();
            fs::write(site.join("old").join("m.py"), "code").unwrap();
            fs::write(
                site.join("old-1.0.dist-info").join("RECORD"),
                "old/m.py,sha256=x,4\n",
            )
            .unwrap();
            let started = d.path().join("started");
            // Python is there and the dry run works; the sync itself fails.
            #[cfg(windows)]
            let uv = {
                let offline = "echo error: Failed to fetch: dns error 1>&2\r\nexit /b 2";
                let body = match case {
                    Sync::Offline => offline.to_string(),
                    Sync::RemovesFiles => format!(
                        "del \"%UV_PROJECT_ENVIRONMENT%\\Lib\\site-packages\\old\\m.py\"\r\n{offline}"
                    ),
                    Sync::InUseThenOffline => format!(
                        "if exist \"%~dp0started\" goto offline\r\necho x>\"%~dp0started\"\r\n\
                         echo error: failed to remove directory x: denied. (os error 5) 1>&2\r\n\
                         exit /b 2\r\n:offline\r\n{offline}"
                    ),
                    Sync::Cancelled => {
                        "echo x>\"%~dp0started\"\r\nping -n 60 127.0.0.1 >nul".to_string()
                    }
                    Sync::CancelledAfterRemoval => "del \
                        \"%UV_PROJECT_ENVIRONMENT%\\Lib\\site-packages\\old\\m.py\"\r\n\
                        echo x>\"%~dp0started\"\r\nping -n 60 127.0.0.1 >nul"
                        .to_string(),
                };
                let path = d.path().join("uv.cmd");
                let script = format!(
                    "@echo off\r\nif \"%1\"==\"python\" exit /b 0\r\n\
                     echo %* | findstr /C:--dry-run >nul && exit /b 0\r\n{body}\r\n"
                );
                fs::write(&path, script).unwrap();
                path
            };
            #[cfg(not(windows))]
            let uv = {
                let offline = "echo 'error: Failed to fetch: dns error' >&2; exit 2";
                let mark = started.display();
                let body = match case {
                    Sync::Offline => offline.to_string(),
                    Sync::RemovesFiles => format!(
                        "rm \"$UV_PROJECT_ENVIRONMENT/Lib/site-packages/old/m.py\"; {offline}"
                    ),
                    Sync::InUseThenOffline => format!(
                        "if [ ! -f '{mark}' ]; then : > '{mark}'; \
                         echo 'error: failed to remove directory x: denied. (os error 5)' >&2; \
                         exit 2; fi\n{offline}"
                    ),
                    Sync::Cancelled => format!(": > '{mark}'; exec sleep 60"),
                    Sync::CancelledAfterRemoval => format!(
                        "rm \"$UV_PROJECT_ENVIRONMENT/Lib/site-packages/old/m.py\"; \
                         : > '{mark}'; exec sleep 60"
                    ),
                };
                let path = d.path().join("uv.sh");
                let script = format!(
                    "#!/bin/sh\ncase \"$*\" in python*|*--dry-run*) exit 0;; esac\n{body}\n"
                );
                test_tmp::write_script(&path, &script);
                path
            };
            let cancel = Arc::new(AtomicBool::new(false));
            let result = std::thread::scope(|scope| {
                if matches!(case, Sync::Cancelled | Sync::CancelledAfterRemoval) {
                    scope.spawn(|| {
                        for _ in 0..600 {
                            if started.exists() {
                                break;
                            }
                            std::thread::sleep(Duration::from_millis(50));
                        }
                        cancel.store(true, Ordering::SeqCst);
                    });
                }
                run_uv_sync_with_dirs(
                    &uv,
                    d.path(),
                    &env,
                    &d.path().join("cache"),
                    Some(&d.path().join("uv-python")),
                    true,
                    None,
                    &cancel,
                    |_| {},
                )
            });
            match case {
                Sync::Cancelled | Sync::CancelledAfterRemoval => {
                    assert_eq!(result, Ok(UvSyncOutcome::Cancelled))
                }
                // The update itself is still reported as failed.
                _ => assert!(result.is_err(), "{case:?}"),
            }
            let kept = matches!(case, Sync::Offline | Sync::Cancelled);
            assert_eq!(env_ready(&env), kept, "{case:?}");
        }
    }

    #[test]
    fn failed_sync_leaves_the_marker_and_does_not_look_ready() {
        let d = scratch("failed-sync");
        let env_dir = d.path().join("env");
        fs::create_dir_all(env_dir.join("Scripts")).unwrap();
        fs::create_dir_all(env_dir.join("bin")).unwrap();
        fs::write(env_dir.join("pyvenv.cfg"), "home = x").unwrap();
        fs::write(env_dir.join("Scripts/python.exe"), "MZ").unwrap();
        fs::write(env_dir.join("bin/python"), "x").unwrap();
        let cancel = Arc::new(AtomicBool::new(false));
        let missing_uv = d.path().join(exe("uv"));
        // It was not ready before (an earlier sync stopped): nothing makes it ready again.
        mark_sync_started(&env_dir);
        let res = run_uv_sync(
            &missing_uv,
            d.path(),
            &env_dir,
            &d.path().join("cache"),
            &cancel,
            |_| {},
        );
        assert!(res.is_err());
        assert!(!env_ready(&env_dir));
    }

    #[test]
    fn entry_limit_is_not_reported_when_a_folder_has_exactly_the_allowed_entries() {
        let d = test_tmp::TestDir::new("setup-dir-cap");
        let root = d.path().join("exact");
        fs::create_dir_all(&root).unwrap();
        for i in 0..5 {
            fs::write(root.join(format!("f{i}.txt")), b"x").unwrap();
        }
        let cancel = AtomicBool::new(false);
        let mut limits = Vec::new();
        find_gguf_in_dir_with_env_and_limits(
            &root,
            &DetectEnv::default(),
            4,
            5,
            None,
            &cancel,
            &mut |p| limits.extend(p.limit_reached.clone()),
        );
        assert!(limits.is_empty(), "{limits:?}");
        fs::write(root.join("f5.txt"), b"x").unwrap();
        find_gguf_in_dir_with_env_and_limits(
            &root,
            &DetectEnv::default(),
            4,
            5,
            None,
            &cancel,
            &mut |p| limits.extend(p.limit_reached.clone()),
        );
        assert_eq!(limits, vec!["entry limit".to_string()]);
    }

    #[test]
    fn the_whole_profile_is_scanned_after_the_dedicated_model_folders() {
        let d = test_tmp::TestDir::new("setup-home-last");
        let home = d.path().join("home");
        let drive = d.path().join("drive");
        fs::create_dir_all(home.join("Downloads")).unwrap();
        fs::create_dir_all(drive.join("Models")).unwrap();
        let env = DetectEnv {
            user_profile: Some(home.clone()),
            fixed_drives: vec![drive.clone()],
            ..DetectEnv::default()
        };
        let dirs = common_model_dirs("", &env);
        assert_eq!(dirs.last(), Some(&home));
        let pos = |p: &Path| dirs.iter().position(|d| d == p).unwrap();
        assert!(pos(&drive.join("Models")) < pos(&home));
    }

    #[test]
    fn drive_root_budget_alone_does_not_report_a_scan_limit() {
        let d = test_tmp::TestDir::new("setup-drive-limit");
        let drive = d.path().join("drive");
        let models = drive.join("Models");
        fake_gguf(&models, "m.gguf");
        let wide = drive.join("wide");
        fs::create_dir_all(&wide).unwrap();
        for i in 0..(DRIVE_ROOT_MAX_VISITED + 50) {
            fs::write(wide.join(format!("f{i}.txt")), b"x").unwrap();
        }
        let cancel = AtomicBool::new(false);
        let mut limits = Vec::new();
        let found = find_gguf_all_drives_cancellable(&[], &[models], &[drive], &cancel, |p| {
            limits.extend(p.limit_reached.clone())
        });
        assert_eq!(found.len(), 1);
        assert!(limits.is_empty(), "{limits:?}");
    }

    #[test]
    fn file_lock_errors_are_told_apart_from_network_errors() {
        assert!(is_file_lock_error("failed (os error 32)"));
        assert!(is_file_lock_error(
            "The process cannot access the file because it is being used by another process."
        ));
        assert!(!is_file_lock_error("connection reset by peer"));
    }

    #[test]
    fn explicit_scan_shares_one_entry_budget_across_priority_folders_and_the_chosen_folder() {
        let d = test_tmp::TestDir::new("setup-shared-budget");
        let root = d.path().join("root");
        fs::create_dir_all(root.join("Desktop")).unwrap();
        for i in 0..3 {
            fs::write(root.join("Desktop").join(format!("d{i}.txt")), b"x").unwrap();
            fs::write(root.join(format!("f{i}.txt")), b"x").unwrap();
        }
        let env = DetectEnv {
            user_profile: Some(root.clone()),
            ..DetectEnv::default()
        };
        let cancel = AtomicBool::new(false);
        let mut limits = Vec::new();
        find_gguf_in_dir_with_env_and_limits(&root, &env, 4, 4, None, &cancel, &mut |p| {
            limits.extend(p.limit_reached.clone())
        });
        assert_eq!(limits, vec!["entry limit".to_string()]);
    }
}
