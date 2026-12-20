//! The local cycle repository: a Git working tree (a clone, or a repository the
//! application initialised itself) with the layout described in `docs/CYCLES.md`.
//!
//! Git is driven through the `git` command line. The application only writes to the
//! working tree; committing and pushing belong to the publishers. Pull state and the open
//! issues cache live inside the `.git` directory, so they never show up as changes.

use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, OnceLock};

use serde::{Deserialize, Serialize};

use crate::cycle::Cycle;
use crate::error::{CycleError, Result, ValidationIssue};
use crate::fsutil::write_atomic;
use crate::git;
use crate::schema::is_identifier;
use crate::template::{self, Template};
use crate::time::{format_utc_date, format_utc_minute, now_unix_ms};
use crate::topics::{self, Topic};

const STATE_FILE: &str = "bbb-cache.json";
pub(crate) const FETCH_TIMEOUT_CONFIG: [&str; 6] = [
    "-c",
    "http.lowSpeedLimit=1000",
    "-c",
    "http.lowSpeedTime=30",
    // The `ext::` transport runs arbitrary commands; this application never needs it.
    "-c",
    "protocol.ext.allow=never",
];

/// One lock per repository (by its folder), shared by every `Repo` value that points at it.
/// It serialises the application's own writes to the working tree with pulls, so a pull
/// never runs while a cycle file is being saved and two pulls never overlap.
fn repo_lock(root: &Path) -> &'static Mutex<()> {
    static LOCKS: OnceLock<Mutex<HashMap<PathBuf, &'static Mutex<()>>>> = OnceLock::new();
    let key = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let mut map = LOCKS
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    // A handful of repositories exist per run; the locks are leaked on purpose.
    map.entry(key)
        .or_insert_with(|| Box::leak(Box::new(Mutex::new(()))))
}

/// Whether a repository address is fit to hand to `git clone` and to store: not empty, not
/// an option for git, not a remote-helper transport (`ext::`, `fd::`, ...), and without
/// credentials in it. For `http(s)://` any user info is refused (a token is often put there
/// as the user name); for other schemes a password is refused (`ssh://git@host/...` is
/// fine). Credentials belong to the Git credential helper.
pub fn check_remote_url(url: &str) -> std::result::Result<(), String> {
    let url = url.trim();
    if url.is_empty() || url.starts_with('-') {
        return Err("enter the address of the repository".into());
    }
    let lower = url.to_ascii_lowercase();
    if let Some((scheme, _)) = lower.split_once("::") {
        if !scheme.contains(['/', '\\', ':']) {
            return Err("this kind of address (a remote helper) is not allowed".into());
        }
    }
    if let Some((scheme, rest)) = lower.split_once("://") {
        let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
        if let Some((userinfo, _)) = authority.rsplit_once('@') {
            let web = scheme == "http" || scheme == "https";
            if web || userinfo.contains(':') {
                return Err(
                    "do not put a user name, password or token into the address; use the Git credential manager"
                        .into(),
                );
            }
        }
    }
    Ok(())
}

fn rebase_in_progress(git_dir: &Path) -> bool {
    git_dir.join("rebase-merge").exists() || git_dir.join("rebase-apply").exists()
}

/// Converts a Windows verbatim path (`\\?\C:\..`, `\\?\UNC\srv\share\..`) to its plain
/// form so `git.exe` (e.g. `GIT_INDEX_FILE`) accepts it. Other prefixes (device paths,
/// `\\?\Volume{..}`) are returned unchanged.
#[cfg(windows)]
fn strip_verbatim(canon: &Path) -> PathBuf {
    use std::ffi::OsString;
    use std::path::{Component, Prefix};
    let mut comps = canon.components();
    let Some(Component::Prefix(p)) = comps.next() else {
        return canon.to_path_buf();
    };
    let mut out = match p.kind() {
        Prefix::VerbatimDisk(d) => OsString::from(format!("{}:", char::from(d))),
        Prefix::VerbatimUNC(srv, share) => {
            let mut o = OsString::from(r"\\");
            o.push(srv);
            o.push(r"\");
            o.push(share);
            o
        }
        _ => return canon.to_path_buf(),
    };
    let mut rest = PathBuf::new();
    for c in comps {
        match c {
            Component::RootDir => {}
            other => rest.push(other.as_os_str()),
        }
    }
    out.push(r"\");
    out.push(rest.as_os_str());
    PathBuf::from(out)
}

/// Returns an absolute path without a Windows verbatim prefix.
fn clean_abs_path(path: &Path) -> PathBuf {
    if let Ok(canon) = fs::canonicalize(path) {
        #[cfg(windows)]
        {
            return strip_verbatim(&canon);
        }
        #[cfg(not(windows))]
        return canon;
    }
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
    }
}

/// Fast-path `.git` resolution without spawning `git.exe`. Returns `None` (caller uses git)
/// whenever the result could differ from `git rev-parse --absolute-git-dir`.
fn resolve_git_dir_fast(root: &Path) -> Option<PathBuf> {
    if std::env::var_os("GIT_DIR").is_some() {
        return None;
    }
    let dot_git = root.join(".git");
    let dir = if dot_git.is_dir() {
        dot_git
    } else if dot_git.is_file() {
        let content = fs::read_to_string(&dot_git).ok()?;
        let first_line = content.lines().next()?.trim_end_matches(['\r', '\n']);
        let raw = first_line
            .strip_prefix("gitdir:")?
            .trim_start_matches([' ', '\t']);
        if raw.is_empty() {
            return None;
        }
        let target = Path::new(raw);
        let resolved = if target.is_absolute() {
            target.to_path_buf()
        } else {
            root.join(target)
        };
        if !resolved.is_dir() {
            return None;
        }
        resolved
    } else {
        return None;
    };
    if !dir.join("HEAD").is_file() {
        return None;
    }
    Some(clean_abs_path(&dir))
}

/// Whether a file of a cycle contains the lines Git writes around a merge conflict.
fn has_conflict_markers(text: &str) -> bool {
    text.lines()
        .any(|l| l.starts_with("<<<<<<< ") || l.starts_with(">>>>>>> "))
}

/// What is known about the last attempts to update the clone. Stored in
/// `<git dir>/bbb-cache.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoState {
    /// When the last successful pull (or the clone) finished.
    #[serde(default)]
    pub last_pull_ok_unix_ms: Option<u64>,
    /// Why the last attempt failed; cleared by the next success.
    #[serde(default)]
    pub last_pull_error: Option<String>,
    #[serde(default)]
    pub last_pull_attempt_unix_ms: Option<u64>,
}

impl RepoState {
    /// The "state as of" date (UTC, `YYYY-MM-DD`) of the data in the clone.
    pub fn as_of_date(&self) -> Option<String> {
        self.last_pull_ok_unix_ms.map(format_utc_date)
    }

    /// The same moment with the time, `YYYY-MM-DD HH:MM UTC`.
    pub fn as_of(&self) -> Option<String> {
        self.last_pull_ok_unix_ms.map(format_utc_minute)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PullOutcome {
    /// New commits were fetched and local work was rebased on them.
    Updated,
    UpToDate,
    /// A local-only repository: nothing to pull.
    NoRemote,
    /// The pull failed (offline, conflict, no upstream); the clone is untouched and usable.
    Failed(String),
    /// Nothing was pulled because the working tree has uncommitted changes to tracked files
    /// (the application writes cycle edits there and never commits them). Nothing was
    /// touched and "state as of" stays.
    SkippedDirty,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PullReport {
    pub outcome: PullOutcome,
    pub state: RepoState,
    /// Problems found in the files after a successful update (a cycle that no longer
    /// parses, for example). The update itself stays.
    pub warnings: Vec<String>,
}

impl PullReport {
    fn new(outcome: PullOutcome, state: RepoState) -> Self {
        Self {
            outcome,
            state,
            warnings: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RepoStatus {
    pub branch: Option<String>,
    /// Abbreviated hash of `HEAD`; `None` before the first commit.
    pub head: Option<String>,
    pub has_remote: bool,
    pub ahead: u32,
    pub behind: u32,
    /// Paths with uncommitted changes, as reported by `git status --porcelain`.
    pub changed_files: Vec<String>,
    pub state: RepoState,
}

impl RepoStatus {
    pub fn is_dirty(&self) -> bool {
        !self.changed_files.is_empty()
    }
}

/// A directory under `cycles/` that holds a `cycle.yaml`.
#[derive(Debug, Clone, PartialEq)]
pub struct CycleEntry {
    /// Directory name.
    pub dir_name: String,
    /// The parsed cycle when the file has the right shape (it may still have issues).
    pub cycle: Option<Cycle>,
    /// Everything wrong with the cycle; empty for a valid one.
    pub issues: Vec<ValidationIssue>,
}

impl CycleEntry {
    pub fn is_valid(&self) -> bool {
        self.cycle.is_some() && self.issues.is_empty()
    }
}

#[derive(Debug)]
pub struct Repo {
    root: PathBuf,
}

impl Repo {
    /// Opens an existing directory as a repository. The directory must exist; it does not
    /// have to be a Git repository for the file operations.
    pub fn open(root: impl Into<PathBuf>) -> Result<Repo> {
        let root = root.into();
        if !root.is_dir() {
            return Err(CycleError::Other(format!(
                "{} is not a directory",
                root.display()
            )));
        }
        Ok(Repo { root })
    }

    /// Creates a local-only repository (no remote) with `main` as its branch. A directory
    /// that is already a repository is opened as it is.
    pub fn init_local(root: impl Into<PathBuf>) -> Result<Repo> {
        let root = root.into();
        fs::create_dir_all(&root).map_err(|e| CycleError::io(&root, e))?;
        let repo = Repo { root };
        if !repo.is_git_repo() {
            git::run_ok(Some(&repo.root), ["init", "--quiet"])?;
            git::run_ok(
                Some(&repo.root),
                ["symbolic-ref", "HEAD", "refs/heads/main"],
            )?;
        }
        fs::create_dir_all(repo.cycles_dir()).map_err(|e| CycleError::io(&repo.cycles_dir(), e))?;
        Ok(repo)
    }

    /// Clones `url` (a URL or a local path) into `dest`, which must not exist or be an
    /// empty directory. The clone counts as a successful pull for "state as of".
    pub fn clone(url: &str, dest: impl Into<PathBuf>) -> Result<Repo> {
        let dest = dest.into();
        if let Err(why) = check_remote_url(url) {
            return Err(CycleError::Other(format!("invalid repository URL: {why}")));
        }
        if dest.exists() {
            let empty = dest.is_dir()
                && fs::read_dir(&dest)
                    .map_err(|e| CycleError::io(&dest, e))?
                    .next()
                    .is_none();
            if !empty {
                return Err(CycleError::Other(format!(
                    "{} exists and is not an empty directory",
                    dest.display()
                )));
            }
        }
        let mut args: Vec<std::ffi::OsString> = vec![];
        args.extend(FETCH_TIMEOUT_CONFIG.iter().map(Into::into));
        args.extend(["clone", "--quiet", "--"].iter().map(Into::into));
        args.push(url.into());
        args.push(dest.clone().into());
        git::run_ok(None, args)?;
        let repo = Repo { root: dest };
        let now = now_unix_ms();
        repo.write_state(&RepoState {
            last_pull_ok_unix_ms: Some(now),
            last_pull_error: None,
            last_pull_attempt_unix_ms: Some(now),
        });
        Ok(repo)
    }

    /// Adds the remote `name` (for example `origin`) with address `url` to this repository:
    /// the address is checked like a clone address, a remote of that name must not exist yet,
    /// and nothing is fetched or pushed.
    pub fn add_remote(&self, name: &str, url: &str) -> Result<()> {
        if let Err(why) = check_remote_url(url) {
            return Err(CycleError::Other(format!("invalid repository URL: {why}")));
        }
        if name.is_empty() || name.starts_with('-') || name.contains(char::is_whitespace) {
            return Err(CycleError::Other("invalid remote name".into()));
        }
        git::run_ok(Some(&self.root), ["remote", "add", "--", name, url.trim()])?;
        Ok(())
    }

    /// Adds the remote `name` with `url`, or updates its address when it already exists.
    pub fn set_remote(&self, name: &str, url: &str) -> Result<()> {
        if let Err(why) = check_remote_url(url) {
            return Err(CycleError::Other(format!("invalid repository URL: {why}")));
        }
        if name.is_empty() || name.starts_with('-') || name.contains(char::is_whitespace) {
            return Err(CycleError::Other("invalid remote name".into()));
        }
        let existing = git::run(Some(&self.root), ["remote", "get-url", "--", name])?;
        if existing.ok {
            git::run_ok(
                Some(&self.root),
                ["remote", "set-url", "--", name, url.trim()],
            )?;
        } else {
            git::run_ok(Some(&self.root), ["remote", "add", "--", name, url.trim()])?;
        }
        Ok(())
    }

    /// Removes the remote `name` if it exists; does nothing if it is absent.
    pub fn remove_remote(&self, name: &str) -> Result<()> {
        if name.is_empty() || name.starts_with('-') || name.contains(char::is_whitespace) {
            return Err(CycleError::Other("invalid remote name".into()));
        }
        if git::run(Some(&self.root), ["remote", "get-url", "--", name])?.ok {
            git::run_ok(Some(&self.root), ["remote", "remove", "--", name])?;
        }
        Ok(())
    }

    /// Returns the configured URL of remote `name`, or `None` when it does not exist.
    pub fn remote_url(&self, name: &str) -> Result<Option<String>> {
        if name.is_empty() || name.starts_with('-') || name.contains(char::is_whitespace) {
            return Err(CycleError::Other("invalid remote name".into()));
        }
        let out = git::run(Some(&self.root), ["remote", "get-url", "--", name])?;
        if out.ok {
            let trimmed = out.stdout.trim();
            Ok((!trimmed.is_empty()).then(|| trimmed.to_string()))
        } else {
            Ok(None)
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn cycles_dir(&self) -> PathBuf {
        self.root.join("cycles")
    }

    pub fn cycle_dir(&self, id: &str) -> Result<PathBuf> {
        if !is_identifier(id) {
            return Err(CycleError::InvalidName(id.to_string()));
        }
        Ok(self.cycles_dir().join(id))
    }

    /// `<base>/<ID>/topics.yaml`, where `<base>` is `targets.github.path` (default `meetings`).
    pub fn topics_file(&self, id: &str) -> Result<PathBuf> {
        let base = self
            .load_cycle(id)
            .ok()
            .and_then(|c| c.targets.github.map(|g| g.path))
            .unwrap_or_else(|| crate::cycle::DEFAULT_MEETINGS_PATH.to_string());
        Ok(self.meetings_dir_at(&base, id)?.join("topics.yaml"))
    }

    /// Legacy `cycles/<ID>/topics.yaml` path, read as a fallback for already-published projects.
    pub fn legacy_topics_file(&self, id: &str) -> Result<PathBuf> {
        Ok(self.cycle_dir(id)?.join("topics.yaml"))
    }

    /// `meetings/<ID>`, the folder holding one `<date>/meeting.json` per meeting.
    pub fn meetings_dir(&self, id: &str) -> Result<PathBuf> {
        self.meetings_dir_at(crate::cycle::DEFAULT_MEETINGS_PATH, id)
    }

    /// `<base>/<ID>` for a cycle that sets `targets.github.path`. A `base` that is not a safe
    /// folder inside the repository is refused.
    pub fn meetings_dir_at(&self, base: &str, id: &str) -> Result<PathBuf> {
        if !is_identifier(id) {
            return Err(CycleError::InvalidName(id.to_string()));
        }
        if let Some(problem) = crate::cycle::repo_path_problem(base) {
            return Err(CycleError::Other(format!(
                "the folder for meeting reports {base:?} is not usable: {problem}"
            )));
        }
        Ok(base
            .split('/')
            .fold(self.root.clone(), |dir, name| dir.join(name))
            .join(id))
    }

    // ----- Git -----

    pub fn is_git_repo(&self) -> bool {
        self.root.join(".git").exists()
    }

    fn require_git(&self) -> Result<()> {
        if self.is_git_repo() {
            Ok(())
        } else {
            Err(CycleError::Other(format!(
                "{} is not a Git repository",
                self.root.display()
            )))
        }
    }

    /// The `.git` directory. Resolves standard `.git/` directories and `gitdir:` pointer files
    /// (worktrees, submodules) directly without spawning `git`, falling back to
    /// `git rev-parse --absolute-git-dir` only when the fast path cannot resolve it.
    pub fn git_dir(&self) -> Result<PathBuf> {
        self.require_git()?;
        if let Some(dir) = resolve_git_dir_fast(&self.root) {
            return Ok(dir);
        }
        let dir = git::run_ok(Some(&self.root), ["rev-parse", "--absolute-git-dir"])?;
        Ok(PathBuf::from(dir))
    }

    fn has_remote(&self) -> Result<bool> {
        Ok(!git::run_ok(Some(&self.root), ["remote"])?.is_empty())
    }

    /// The remote to pull from for the current branch: the branch's configured remote, else
    /// `origin`, else the first remote.
    fn default_remote(&self, branch: Option<&str>) -> Result<Option<String>> {
        let remotes_raw = git::run_ok(Some(&self.root), ["remote"])?;
        let remotes: Vec<&str> = remotes_raw
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .collect();
        if remotes.is_empty() {
            return Ok(None);
        }
        if let Some(b) = branch {
            let configured = git::run(
                Some(&self.root),
                ["config", "--get", &format!("branch.{b}.remote")],
            )?;
            let name = configured.stdout.trim();
            if configured.ok && remotes.contains(&name) && name != "." {
                return Ok(Some(name.to_string()));
            }
        }
        if remotes.contains(&"origin") {
            Ok(Some("origin".to_string()))
        } else {
            Ok(Some(remotes[0].to_string()))
        }
    }

    fn current_branch(&self) -> Option<String> {
        let out = git::run(Some(&self.root), ["symbolic-ref", "--short", "-q", "HEAD"]).ok()?;
        let name = out.stdout.trim();
        (out.ok && !name.is_empty()).then(|| name.to_string())
    }

    fn has_upstream(&self) -> bool {
        git::run(
            Some(&self.root),
            [
                "rev-parse",
                "--abbrev-ref",
                "--symbolic-full-name",
                "@{upstream}",
            ],
        )
        .map(|o| o.ok)
        .unwrap_or(false)
    }

    /// Finds the remote branch that `branch` should track when no upstream is configured yet:
    /// prefers `<remote>/<branch>`, then `<remote>/HEAD`'s target, then a `main`/`master`
    /// counterpart if present. Returns `None` when the remote has no matching branch (e.g. an
    /// empty remote).
    fn resolve_remote_branch(&self, remote: &str, branch: &str) -> Result<Option<String>> {
        let exact = format!("refs/remotes/{remote}/{branch}");
        if git::run(Some(&self.root), ["rev-parse", "--verify", "-q", &exact])?.ok {
            return Ok(Some(branch.to_string()));
        }
        let head_ref = format!("refs/remotes/{remote}/HEAD");
        let sym = git::run(
            Some(&self.root),
            ["symbolic-ref", "--short", "-q", &head_ref],
        )?;
        if sym.ok {
            let trimmed = sym.stdout.trim();
            if let Some(name) = trimmed.strip_prefix(&format!("{remote}/")) {
                let candidate = format!("refs/remotes/{remote}/{name}");
                if git::run(
                    Some(&self.root),
                    ["rev-parse", "--verify", "-q", &candidate],
                )?
                .ok
                {
                    return Ok(Some(name.to_string()));
                }
            }
        }
        let fallback = match branch {
            "main" => Some("master"),
            "master" => Some("main"),
            _ => None,
        };
        if let Some(alt) = fallback {
            let alt_ref = format!("refs/remotes/{remote}/{alt}");
            if git::run(Some(&self.root), ["rev-parse", "--verify", "-q", &alt_ref])?.ok {
                return Ok(Some(alt.to_string()));
            }
        }
        let prefix = format!("{remote}/");
        let refs_out = git::run(
            Some(&self.root),
            [
                "for-each-ref",
                "--format=%(refname:short)",
                &format!("refs/remotes/{remote}"),
            ],
        )?;
        if refs_out.ok {
            let branches: Vec<&str> = refs_out
                .stdout
                .lines()
                .map(str::trim)
                .filter_map(|line| line.strip_prefix(&prefix))
                .filter(|name| !name.is_empty() && *name != "HEAD")
                .collect();
            if branches.len() == 1 {
                return Ok(Some(branches[0].to_string()));
            }
        }
        Ok(None)
    }

    fn head(&self) -> Option<String> {
        let out = git::run(Some(&self.root), ["rev-parse", "--short", "HEAD"]).ok()?;
        out.ok.then(|| out.stdout.trim().to_string())
    }

    /// Pull state; a missing or unreadable file is the empty state.
    pub fn state(&self) -> RepoState {
        self.git_dir()
            .ok()
            .and_then(|d| fs::read_to_string(d.join(STATE_FILE)).ok())
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default()
    }

    fn write_state(&self, state: &RepoState) {
        let result = self.git_dir().and_then(|dir| {
            let text = serde_json::to_string_pretty(state)
                .map_err(|e| CycleError::Other(e.to_string()))?;
            write_atomic(&dir.join(STATE_FILE), text.as_bytes())
        });
        if let Err(e) = result {
            tracing::warn!("cannot record the pull state: {e}");
        }
    }

    /// Path of the open issues cache of a cycle (inside the `.git` directory).
    pub fn issue_cache_path(&self, cycle_id: &str) -> Result<PathBuf> {
        if !is_identifier(cycle_id) {
            return Err(CycleError::InvalidName(cycle_id.to_string()));
        }
        Ok(self.git_dir()?.join(format!("bbb-issues-{cycle_id}.json")))
    }

    /// Takes the repository lock. Hold it for the whole of a write to the working tree or
    /// of a pull; do not call another method that locks while holding it.
    pub fn lock(&self) -> MutexGuard<'static, ()> {
        repo_lock(&self.root)
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    /// Paths with uncommitted changes to tracked files (untracked files are not counted:
    /// a pull leaves them alone).
    pub fn tracked_changes(&self) -> Result<Vec<String>> {
        let text = git::run_ok(
            Some(&self.root),
            ["status", "--porcelain=v1", "--untracked-files=no"],
        )?;
        Ok(text
            .lines()
            .filter(|l| l.len() > 3)
            .map(|l| l[3..].trim().to_string())
            .collect())
    }

    fn unmerged_paths(&self) -> bool {
        git::run(Some(&self.root), ["diff", "--name-only", "--diff-filter=U"])
            .map(|o| !o.stdout.trim().is_empty())
            .unwrap_or(false)
    }

    fn valid_cycle_ids(&self) -> BTreeSet<String> {
        self.list_cycles()
            .unwrap_or_default()
            .into_iter()
            .filter(CycleEntry::is_valid)
            .map(|e| e.dir_name)
            .collect()
    }

    /// Files of the cycles that hold Git conflict markers.
    fn files_with_conflict_markers(&self) -> Vec<String> {
        let mut found = Vec::new();
        let Ok(cycles) = fs::read_dir(self.cycles_dir()) else {
            return found;
        };
        for cycle in cycles.flatten() {
            let dir = cycle.path();
            let mut files = vec![dir.join("cycle.yaml"), dir.join("topics.yaml")];
            if let Some(id) = dir.file_name().and_then(|n| n.to_str()) {
                if let Ok(topics) = self.topics_file(id) {
                    files.push(topics);
                }
            }
            if let Ok(templates) = fs::read_dir(dir.join("templates")) {
                files.extend(templates.flatten().map(|t| t.path()));
            }
            for file in files {
                if fs::read_to_string(&file).is_ok_and(|t| has_conflict_markers(&t)) {
                    if let Ok(rel) = file.strip_prefix(&self.root) {
                        found.push(rel.to_string_lossy().replace('\\', "/"));
                    }
                }
            }
        }
        found.sort();
        found
    }

    /// `git pull --rebase` (a fetch, then a rebase onto the upstream branch) that never
    /// touches uncommitted work. The fetch runs without the repository lock, the rebase under
    /// it.
    ///
    /// - With uncommitted changes to tracked files nothing is pulled
    ///   ([`PullOutcome::SkippedDirty`]); there is no stash and no autostash.
    /// - A rebase or merge that was already in progress is never touched.
    /// - A rebase this pull started and could not finish is aborted; a pull that leaves
    ///   unmerged paths or conflict markers in the working tree is undone.
    /// - After an update the cycle files are checked again; what no longer parses is
    ///   listed in [`PullReport::warnings`].
    ///
    /// A failure (no network, a conflict, no upstream branch) is not an error: the clone
    /// stays as it was, the failure is recorded in the state and returned as
    /// [`PullOutcome::Failed`].
    pub fn pull_rebase(&self) -> Result<PullReport> {
        self.require_git()?;
        let branch = self.current_branch();
        let Some(remote) = self.default_remote(branch.as_deref())? else {
            return Ok(PullReport::new(PullOutcome::NoRemote, self.state()));
        };
        let git_dir = self.git_dir()?;
        let attempt = now_unix_ms();

        // The network part first, without the repository lock: a fetch does not touch the
        // working tree, and a slow remote must not hold up the application's own saves.
        let mut fetch: Vec<String> = FETCH_TIMEOUT_CONFIG
            .iter()
            .map(ToString::to_string)
            .collect();
        fetch.extend(
            ["fetch", "--quiet", &remote]
                .iter()
                .map(ToString::to_string),
        );
        let fetched = git::run(Some(&self.root), &fetch)?;
        if !fetched.ok {
            return self.record_failure(fetched.message(), attempt);
        }

        // For manually attached remotes without `<remote>/HEAD` and no upstream yet, ask the
        // remote for its default branch before taking the repository lock (best-effort).
        if branch.is_some() && !self.has_upstream() {
            let head_ref = format!("refs/remotes/{remote}/HEAD");
            let has_remote_head =
                git::run(Some(&self.root), ["rev-parse", "--verify", "-q", &head_ref])
                    .map(|o| o.ok)
                    .unwrap_or(false);
            if !has_remote_head {
                let mut set_head: Vec<String> = FETCH_TIMEOUT_CONFIG
                    .iter()
                    .map(ToString::to_string)
                    .collect();
                set_head.extend(
                    ["remote", "set-head", &remote, "--auto"]
                        .iter()
                        .map(ToString::to_string),
                );
                let _ = git::run(Some(&self.root), &set_head);
            }
        }

        // The local part under the lock: nothing else writes the working tree meanwhile.
        let _guard = self.lock();
        if rebase_in_progress(&git_dir) || git_dir.join("MERGE_HEAD").exists() {
            // Somebody else's operation: leave it exactly as it is.
            return self.record_failure(
                "a rebase or merge is in progress in this repository; finish it with Git first"
                    .to_string(),
                attempt,
            );
        }
        if !self.tracked_changes()?.is_empty() {
            return Ok(PullReport::new(PullOutcome::SkippedDirty, self.state()));
        }

        let before = self.head();
        let valid_before = self.valid_cycle_ids();

        // Defensively configure upstream when missing (e.g. a local repo whose first push
        // did not set tracking, an unborn local repo attached to a non-empty remote, or a
        // main/master branch name mismatch). If the remote truly has no branch yet (empty
        // remote), treat the fetch as up to date instead of failing with "no upstream
        // configured".
        let mut checked_out_initial = false;
        if let Some(ref b) = branch {
            if !self.has_upstream() {
                let Some(remote_branch) = self.resolve_remote_branch(&remote, b)? else {
                    let mut state = self.state();
                    state.last_pull_attempt_unix_ms = Some(attempt);
                    state.last_pull_ok_unix_ms = Some(attempt);
                    state.last_pull_error = None;
                    self.write_state(&state);
                    return Ok(PullReport::new(PullOutcome::UpToDate, state));
                };
                let tracking = format!("{remote}/{remote_branch}");
                if before.is_none() {
                    let out = git::run(
                        Some(&self.root),
                        ["checkout", "--quiet", "-B", b, "--track", &tracking],
                    )?;
                    if !out.ok {
                        return self.record_failure(out.message(), attempt);
                    }
                    checked_out_initial = true;
                } else if !git::run(
                    Some(&self.root),
                    ["branch", "--set-upstream-to", &tracking, b],
                )?
                .ok
                {
                    git::run_ok(
                        Some(&self.root),
                        ["config", &format!("branch.{b}.remote"), &remote],
                    )?;
                    git::run_ok(
                        Some(&self.root),
                        [
                            "config",
                            &format!("branch.{b}.merge"),
                            &format!("refs/heads/{remote_branch}"),
                        ],
                    )?;
                }
            }
        }

        if !checked_out_initial {
            let mut args: Vec<String> = Vec::new();
            // Rebasing creates commits and needs an identity; supply a neutral one only when
            // the user has none configured.
            if !git::run(Some(&self.root), ["config", "--get", "user.email"])?.ok {
                args.extend(
                    [
                        "-c",
                        "user.name=Blah Blah Bot",
                        "-c",
                        "user.email=noreply@localhost.invalid",
                    ]
                    .iter()
                    .map(ToString::to_string),
                );
            }
            args.extend(
                ["rebase", "--no-autostash", "--quiet", "@{upstream}"]
                    .iter()
                    .map(ToString::to_string),
            );
            let out = git::run(Some(&self.root), &args)?;

            // Our own pull started any rebase that is in progress now (none was before).
            let stuck_rebase = rebase_in_progress(&git_dir);
            let unmerged = self.unmerged_paths();
            if stuck_rebase || unmerged || !out.ok {
                if stuck_rebase {
                    let _ = git::run(Some(&self.root), ["rebase", "--abort"]);
                } else if unmerged {
                    let _ = git::run(Some(&self.root), ["reset", "--merge"]);
                }
                let message = if out.ok {
                    "the update left conflicts in the working tree and was undone".to_string()
                } else {
                    out.message()
                };
                return self.record_failure(message, attempt);
            }

            let marked = self.files_with_conflict_markers();
            if !marked.is_empty() {
                // The tree was clean before the pull, so going back loses nothing.
                if let Some(head) = &before {
                    let _ = git::run(Some(&self.root), ["reset", "--hard", "--quiet", head]);
                }
                return self.record_failure(
                    format!(
                        "the update brought conflict markers into {} and was undone",
                        marked.join(", ")
                    ),
                    attempt,
                );
            }
        }

        let mut state = self.state();
        state.last_pull_attempt_unix_ms = Some(attempt);
        state.last_pull_ok_unix_ms = Some(attempt);
        state.last_pull_error = None;
        self.write_state(&state);
        let outcome = if self.head() == before {
            PullOutcome::UpToDate
        } else {
            PullOutcome::Updated
        };
        let mut report = PullReport::new(outcome, state);
        if report.outcome == PullOutcome::Updated {
            for entry in self.list_cycles().unwrap_or_default() {
                if !entry.is_valid() && valid_before.contains(&entry.dir_name) {
                    let first = entry
                        .issues
                        .first()
                        .map(ToString::to_string)
                        .unwrap_or_else(|| "it cannot be read".to_string());
                    report.warnings.push(format!(
                        "the project {} no longer parses after the update: {first}",
                        entry.dir_name
                    ));
                }
            }
        }
        Ok(report)
    }

    fn record_failure(&self, message: String, attempt: u64) -> Result<PullReport> {
        let mut state = self.state();
        state.last_pull_attempt_unix_ms = Some(attempt);
        state.last_pull_error = Some(message.clone());
        self.write_state(&state);
        Ok(PullReport::new(PullOutcome::Failed(message), state))
    }

    /// Branch, head, remote tracking and uncommitted changes, with the pull state.
    pub fn status(&self) -> Result<RepoStatus> {
        self.require_git()?;
        let text = git::run_ok(Some(&self.root), ["status", "--porcelain=v1", "--branch"])?;
        let mut status = RepoStatus {
            head: self.head(),
            has_remote: self.has_remote()?,
            state: self.state(),
            ..RepoStatus::default()
        };
        for line in text.lines() {
            if let Some(branch_line) = line.strip_prefix("## ") {
                parse_branch_line(branch_line, &mut status);
            } else if line.len() > 3 {
                status.changed_files.push(line[3..].trim().to_string());
            }
        }
        Ok(status)
    }

    // ----- Cycles -----

    /// All directories under `cycles/` that contain a `cycle.yaml`, sorted by name. A
    /// broken cycle is listed with its issues; it never fails the listing.
    pub fn list_cycles(&self) -> Result<Vec<CycleEntry>> {
        let dir = self.cycles_dir();
        let entries = match fs::read_dir(&dir) {
            Ok(e) => e,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(CycleError::io(&dir, e)),
        };
        let mut out = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|e| CycleError::io(&dir, e))?;
            let path = entry.path();
            if !path.join("cycle.yaml").is_file() {
                continue;
            }
            let Some(dir_name) = path.file_name().and_then(|n| n.to_str()).map(String::from) else {
                continue;
            };
            let (cycle, issues) = self.inspect_cycle(&dir_name, &path);
            out.push(CycleEntry {
                dir_name,
                cycle,
                issues,
            });
        }
        out.sort_by(|a, b| a.dir_name.cmp(&b.dir_name));
        Ok(out)
    }

    fn inspect_cycle(&self, dir_name: &str, path: &Path) -> (Option<Cycle>, Vec<ValidationIssue>) {
        let file = path.join("cycle.yaml");
        let text = match fs::read_to_string(&file) {
            Ok(t) => t,
            Err(e) => {
                return (
                    None,
                    vec![ValidationIssue::new(
                        "",
                        format!("cannot read cycle.yaml: {e}"),
                    )],
                )
            }
        };
        let (cycle, mut issues) = Cycle::parse(&text);
        if !is_identifier(dir_name) {
            issues.push(ValidationIssue::new(
                "",
                format!("directory name \"{dir_name}\" is not a valid project id"),
            ));
        }
        if let Some(c) = &cycle {
            if c.id != dir_name {
                issues.push(ValidationIssue::new(
                    "id",
                    format!(
                        "id \"{}\" does not match the directory name \"{dir_name}\"",
                        c.id
                    ),
                ));
            }
            let templates = template::list_templates(&path.join("templates")).unwrap_or_default();
            issues.extend(c.template_issues(&templates));
        }
        (cycle, issues)
    }

    /// Loads one cycle; any issue (including template references and an id that differs
    /// from the directory name) is an error.
    pub fn load_cycle(&self, id: &str) -> Result<Cycle> {
        let dir = self.cycle_dir(id)?;
        if !dir.join("cycle.yaml").is_file() {
            return Err(CycleError::CycleNotFound(id.to_string()));
        }
        match self.inspect_cycle(id, &dir) {
            (Some(cycle), issues) if issues.is_empty() => Ok(cycle),
            (_, issues) => Err(CycleError::invalid(format!("project {id}"), issues)),
        }
    }

    /// Writes `cycle.yaml` of an existing cycle after validating it against the schema, the
    /// participant rules and the templates that exist.
    pub fn save_cycle(&self, cycle: &Cycle) -> Result<()> {
        let _guard = self.lock();
        let dir = self.cycle_dir(&cycle.id)?;
        if !dir.is_dir() {
            return Err(CycleError::CycleNotFound(cycle.id.clone()));
        }
        let templates = template::list_templates(&dir.join("templates"))?;
        let issues = cycle.validate(&templates);
        if !issues.is_empty() {
            return Err(CycleError::invalid(format!("project {}", cycle.id), issues));
        }
        write_atomic(&dir.join("cycle.yaml"), cycle.to_yaml()?.as_bytes())
    }

    /// Creates a cycle: `cycle.yaml`, an empty `topics.yaml` and `templates/default.md`.
    /// Nothing is written when the cycle is invalid or already exists.
    pub fn create_cycle(&self, cycle: &Cycle) -> Result<()> {
        let _guard = self.lock();
        let dir = self.cycle_dir(&cycle.id)?;
        if dir.join("cycle.yaml").exists() {
            return Err(CycleError::CycleExists(cycle.id.clone()));
        }
        let templates_dir = dir.join("templates");
        let mut templates = template::list_templates(&templates_dir)?;
        if !templates
            .iter()
            .any(|t| t == crate::cycle::DEFAULT_TEMPLATE_NAME)
        {
            templates.push(crate::cycle::DEFAULT_TEMPLATE_NAME.to_string());
        }
        let issues = cycle.validate(&templates);
        if !issues.is_empty() {
            return Err(CycleError::invalid(format!("project {}", cycle.id), issues));
        }
        let yaml = cycle.to_yaml()?;
        template::create_default_template(&templates_dir)?;
        let base = cycle
            .targets
            .github
            .as_ref()
            .map_or(crate::cycle::DEFAULT_MEETINGS_PATH, |g| g.path.as_str());
        let topics_file = self.meetings_dir_at(base, &cycle.id)?.join("topics.yaml");
        let legacy_topics_file = dir.join("topics.yaml");
        if !topics_file.exists() && !legacy_topics_file.exists() {
            write_atomic(&topics_file, topics::topics_to_yaml(&[])?.as_bytes())?;
        }
        write_atomic(&dir.join("cycle.yaml"), yaml.as_bytes())
    }

    // ----- Topics -----

    /// The topics of a cycle; reads `<base>/<ID>/topics.yaml` first, falling back to legacy
    /// `cycles/<ID>/topics.yaml` for already-published projects. A missing file is an empty list.
    pub fn load_topics(&self, id: &str) -> Result<Vec<Topic>> {
        let primary = self.topics_file(id)?;
        let text = match fs::read_to_string(&primary) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let legacy = self.legacy_topics_file(id)?;
                match fs::read_to_string(&legacy) {
                    Ok(t) => t,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
                    Err(e) => return Err(CycleError::io(&legacy, e)),
                }
            }
            Err(e) => return Err(CycleError::io(&primary, e)),
        };
        topics::parse_topics(&text)
            .map_err(|issues| CycleError::invalid(format!("topics of {id}"), issues))
    }

    /// Writes topics to `<base>/<ID>/topics.yaml`. Never moves or deletes a legacy
    /// `cycles/<ID>/topics.yaml`.
    pub fn save_topics(&self, id: &str, list: &[Topic]) -> Result<()> {
        let _guard = self.lock();
        let dir = self.cycle_dir(id)?;
        if !dir.is_dir() {
            return Err(CycleError::CycleNotFound(id.to_string()));
        }
        let target = self.topics_file(id)?;
        write_atomic(&target, topics::topics_to_yaml(list)?.as_bytes())
    }

    // ----- Templates -----

    pub fn list_templates(&self, id: &str) -> Result<Vec<String>> {
        template::list_templates(&self.cycle_dir(id)?.join("templates"))
    }

    pub fn read_template(&self, id: &str, name: &str) -> Result<Template> {
        template::read_template(&self.cycle_dir(id)?.join("templates"), name)
    }

    pub fn write_template(&self, id: &str, template: &Template) -> Result<()> {
        let _guard = self.lock();
        let dir = self.cycle_dir(id)?;
        if !dir.is_dir() {
            return Err(CycleError::CycleNotFound(id.to_string()));
        }
        template::write_template(&dir.join("templates"), template)
    }
}

/// `main...origin/main [ahead 1, behind 2]`, `No commits yet on main`, `HEAD (no branch)`.
fn parse_branch_line(line: &str, status: &mut RepoStatus) {
    if let Some(rest) = line.strip_prefix("No commits yet on ") {
        status.branch = Some(rest.trim().to_string());
        return;
    }
    if line.starts_with("HEAD (no branch)") {
        return;
    }
    let (names, counters) = match line.split_once(" [") {
        Some((n, c)) => (n, c.trim_end_matches(']')),
        None => (line, ""),
    };
    status.branch = names.split("...").next().map(|b| b.trim().to_string());
    for part in counters.split(',') {
        let part = part.trim();
        if let Some(n) = part.strip_prefix("ahead ") {
            status.ahead = n.parse().unwrap_or(0);
        } else if let Some(n) = part.strip_prefix("behind ") {
            status.behind = n.parse().unwrap_or(0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::topics::TopicStatus;

    /// Runs git in `dir` with a fixed identity, for fixtures that commit.
    fn g(dir: &Path, args: &[&str]) -> String {
        let mut full = vec![
            "-c",
            "user.name=Test User",
            "-c",
            "user.email=test@example.com",
            "-c",
            "commit.gpgsign=false",
        ];
        full.extend_from_slice(args);
        git::run_ok(Some(dir), full).unwrap()
    }

    fn set_identity(dir: &Path) {
        g(dir, &["config", "user.name", "Test User"]);
        g(dir, &["config", "user.email", "test@example.com"]);
    }

    #[test]
    fn the_meetings_folder_is_inside_the_repository_or_refused() {
        let dir = test_tmp::TestDir::new("repo");
        let repo = Repo::init_local(dir.path().join("r")).unwrap();
        assert_eq!(
            repo.meetings_dir("NOMAD").unwrap(),
            repo.root().join("meetings").join("NOMAD")
        );
        assert_eq!(
            repo.meetings_dir_at("docs/team", "NOMAD").unwrap(),
            repo.root().join("docs").join("team").join("NOMAD")
        );
        for bad in ["..", "a/../..", "/abs", "C:/x", ".git"] {
            assert!(repo.meetings_dir_at(bad, "NOMAD").is_err(), "{bad}");
        }
        assert!(repo.meetings_dir_at("docs", "../x").is_err());
    }

    fn commit_all(dir: &Path, message: &str) {
        g(dir, &["add", "-A"]);
        g(dir, &["commit", "--quiet", "-m", message]);
    }

    fn cycle(id: &str) -> Cycle {
        let mut c = Cycle::new(id, format!("Cycle {id}"));
        c.participants.push(crate::cycle::Participant {
            id: "alex".into(),
            name: "Alex Example".into(),
            github: None,
            discord: None,
        });
        c
    }

    fn new_origin(root: &Path) -> Repo {
        let origin = Repo::init_local(root.join("origin")).unwrap();
        set_identity(origin.root());
        origin.create_cycle(&cycle("NOMAD")).unwrap();
        commit_all(origin.root(), "add NOMAD");
        origin
    }

    #[test]
    fn init_local_makes_a_clean_repo_on_main() {
        let tmp = test_tmp::TestDir::new("repo");
        let repo = Repo::init_local(tmp.path().join("repo")).unwrap();
        assert!(repo.is_git_repo());
        let status = repo.status().unwrap();
        assert_eq!(status.branch.as_deref(), Some("main"));
        assert_eq!(status.head, None);
        assert!(!status.has_remote);
        assert!(!status.is_dirty());
        // Idempotent.
        Repo::init_local(repo.root()).unwrap();
        // A local-only repository has nothing to pull and records no error.
        let report = repo.pull_rebase().unwrap();
        assert_eq!(report.outcome, PullOutcome::NoRemote);
        assert_eq!(report.state.last_pull_error, None);
    }

    #[test]
    fn add_remote_sets_an_origin_without_contacting_it() {
        let tmp = test_tmp::TestDir::new("repo-remote");
        let repo = Repo::init_local(tmp.path().join("repo")).unwrap();
        repo.add_remote("origin", "https://github.com/owner/rover.git")
            .unwrap();
        let out = git::run_ok(Some(repo.root()), ["remote", "get-url", "origin"]).unwrap();
        assert_eq!(out, "https://github.com/owner/rover.git");
        assert!(repo.status().unwrap().has_remote);
        // The same name twice, an address with a token in it and a bad name are refused.
        assert!(repo
            .add_remote("origin", "https://github.com/o/x.git")
            .is_err());
        assert!(repo
            .add_remote("second", "https://token@github.com/o/x.git")
            .is_err());
        assert!(repo
            .add_remote("-bad", "https://github.com/o/x.git")
            .is_err());
    }

    #[test]
    fn create_list_load_save_cycles() {
        let tmp = test_tmp::TestDir::new("repo");
        let repo = Repo::init_local(tmp.path().join("repo")).unwrap();
        assert!(repo.list_cycles().unwrap().is_empty());

        let mut c = cycle("NOMAD");
        repo.create_cycle(&c).unwrap();
        let dir = repo.cycle_dir("NOMAD").unwrap();
        assert!(dir.join("cycle.yaml").is_file());
        assert_eq!(
            fs::read_to_string(repo.topics_file("NOMAD").unwrap())
                .unwrap()
                .trim(),
            "[]"
        );
        assert!(
            !dir.join("topics.yaml").exists(),
            "new projects must not write topics.yaml under cycles/"
        );
        assert_eq!(
            fs::read_to_string(dir.join("templates").join("default.md")).unwrap(),
            crate::template::DEFAULT_TEMPLATE_TEXT
        );
        assert!(matches!(
            repo.create_cycle(&c),
            Err(CycleError::CycleExists(_))
        ));

        assert_eq!(repo.load_cycle("NOMAD").unwrap(), c);
        c.name = "Renamed".into();
        c.glossary.push(crate::cycle::GlossaryEntry {
            term: "GNSS".into(),
            hint: Some("positioning".into()),
        });
        repo.save_cycle(&c).unwrap();
        assert_eq!(repo.load_cycle("NOMAD").unwrap(), c);

        // Creating a cycle writes only untracked new files, saving only changes cycle.yaml.
        let entries = repo.list_cycles().unwrap();
        assert_eq!(entries.len(), 1);
        assert!(entries[0].is_valid());

        assert!(matches!(
            repo.load_cycle("MISSING"),
            Err(CycleError::CycleNotFound(_))
        ));
        assert!(matches!(
            repo.load_cycle("../x"),
            Err(CycleError::InvalidName(_))
        ));
        assert!(matches!(
            repo.save_cycle(&cycle("OTHER")),
            Err(CycleError::CycleNotFound(_))
        ));
    }

    #[test]
    fn invalid_cycles_are_listed_with_issues_and_not_fatal() {
        let tmp = test_tmp::TestDir::new("repo");
        let repo = Repo::init_local(tmp.path().join("repo")).unwrap();
        repo.create_cycle(&cycle("GOOD")).unwrap();
        let cycles = repo.cycles_dir();
        fs::create_dir_all(cycles.join("BROKEN")).unwrap();
        fs::write(cycles.join("BROKEN").join("cycle.yaml"), "id: [\n").unwrap();
        fs::create_dir_all(cycles.join("WRONG")).unwrap();
        fs::write(
            cycles.join("WRONG").join("cycle.yaml"),
            "id: OTHER\nname: x\nreport: { default_mode: template }\n",
        )
        .unwrap();
        fs::create_dir_all(cycles.join("EMPTYDIR")).unwrap();

        let entries = repo.list_cycles().unwrap();
        let names: Vec<_> = entries.iter().map(|e| e.dir_name.as_str()).collect();
        assert_eq!(names, ["BROKEN", "GOOD", "WRONG"]);
        assert!(entries[0].cycle.is_none() && !entries[0].issues.is_empty());
        assert!(entries[1].is_valid());
        let wrong = &entries[2];
        assert!(wrong.cycle.is_some() && !wrong.is_valid());
        assert!(wrong
            .issues
            .iter()
            .any(|i| i.path == "id" && i.message.contains("directory")));
        assert!(wrong
            .issues
            .iter()
            .any(|i| i.path == "report.default_template"));
        assert!(matches!(
            repo.load_cycle("WRONG"),
            Err(CycleError::Invalid { .. })
        ));
    }

    #[test]
    fn create_cycle_refuses_invalid_input_without_writing() {
        let tmp = test_tmp::TestDir::new("repo");
        let repo = Repo::init_local(tmp.path().join("repo")).unwrap();
        let mut c = cycle("NOMAD");
        c.report
            .by_type
            .insert("budget".into(), "budget-review".into());
        assert!(matches!(
            repo.create_cycle(&c),
            Err(CycleError::Invalid { .. })
        ));
        assert!(!repo.cycle_dir("NOMAD").unwrap().exists());
        assert!(matches!(
            repo.create_cycle(&cycle("a b")),
            Err(CycleError::InvalidName(_))
        ));
    }

    #[test]
    fn topics_and_templates_round_trip() {
        let tmp = test_tmp::TestDir::new("repo");
        let repo = Repo::init_local(tmp.path().join("repo")).unwrap();
        repo.create_cycle(&cycle("NOMAD")).unwrap();
        assert!(repo.load_topics("NOMAD").unwrap().is_empty());
        let list = vec![Topic {
            id: "t-1".into(),
            text: "Wheel size".into(),
            status: TopicStatus::Open,
            opened_in: "2026-11-06".into(),
            closed_in: None,
        }];
        repo.save_topics("NOMAD", &list).unwrap();
        assert_eq!(repo.load_topics("NOMAD").unwrap(), list);

        assert_eq!(repo.list_templates("NOMAD").unwrap(), ["default"]);
        let t = crate::template::parse_template(
            "budget-review",
            "---\nsections:\n  - { id: costs, title: Costs }\n---\n# {title}\n{section:costs}\n",
        )
        .unwrap();
        repo.write_template("NOMAD", &t).unwrap();
        assert_eq!(repo.read_template("NOMAD", "budget-review").unwrap(), t);
        assert_eq!(
            repo.list_templates("NOMAD").unwrap(),
            ["budget-review", "default"]
        );
        // by_type may now point to it.
        let mut c = cycle("NOMAD");
        c.report
            .by_type
            .insert("budget".into(), "budget-review".into());
        repo.save_cycle(&c).unwrap();
        assert!(repo.save_topics("NOPE", &[]).is_err());
    }

    #[test]
    fn clone_pull_and_offline_failure_keep_the_clone() {
        let tmp = test_tmp::TestDir::new("repo");
        let origin = new_origin(tmp.path());

        let clone = Repo::clone(origin.root().to_str().unwrap(), tmp.path().join("clone")).unwrap();
        set_identity(clone.root());
        assert_eq!(clone.list_cycles().unwrap().len(), 1);
        let status = clone.status().unwrap();
        assert!(status.has_remote && !status.is_dirty());
        assert_eq!(status.branch.as_deref(), Some("main"));
        assert!(status.state.last_pull_ok_unix_ms.is_some());
        assert!(status.state.as_of_date().unwrap().starts_with("20"));

        // Nothing new.
        assert_eq!(clone.pull_rebase().unwrap().outcome, PullOutcome::UpToDate);

        // The remote gets a new cycle; the clone has an uncommitted edit that must survive.
        origin.create_cycle(&cycle("ROVER")).unwrap();
        commit_all(origin.root(), "add ROVER");
        let mut edited = clone.load_cycle("NOMAD").unwrap();
        edited.name = "Edited locally".into();
        clone.save_cycle(&edited).unwrap();
        // Uncommitted edits are never stashed: the pull is skipped and nothing changes.
        let state_before = clone.state();
        let report = clone.pull_rebase().unwrap();
        assert_eq!(report.outcome, PullOutcome::SkippedDirty);
        assert_eq!(clone.state(), state_before);
        assert_eq!(clone.list_cycles().unwrap().len(), 1);
        assert_eq!(clone.load_cycle("NOMAD").unwrap().name, "Edited locally");
        let stashes = g(clone.root(), &["stash", "list"]);
        assert!(stashes.is_empty(), "{stashes}");
        // Once the edit is committed the pull goes through and keeps it.
        commit_all(clone.root(), "edit NOMAD");
        let report = clone.pull_rebase().unwrap();
        assert_eq!(report.outcome, PullOutcome::Updated);
        assert!(report.warnings.is_empty(), "{:?}", report.warnings);
        assert_eq!(clone.list_cycles().unwrap().len(), 2);
        assert_eq!(clone.load_cycle("NOMAD").unwrap().name, "Edited locally");
        assert_eq!(report.state.last_pull_error, None);

        // The cache file is not part of the working tree.
        assert!(clone.status().unwrap().changed_files.is_empty());
        assert!(clone.git_dir().unwrap().join(STATE_FILE).is_file());
        assert!(!clone.root().join(STATE_FILE).exists());

        // The remote disappears: the pull fails, the clone and the last good date stay.
        let ok_before = clone.state().last_pull_ok_unix_ms;
        let gone = tmp.path().join("origin-moved");
        fs::rename(origin.root(), &gone).unwrap();
        let report = clone.pull_rebase().unwrap();
        let PullOutcome::Failed(message) = &report.outcome else {
            panic!("{:?}", report.outcome)
        };
        assert!(!message.is_empty());
        assert_eq!(report.state.last_pull_ok_unix_ms, ok_before);
        assert_eq!(
            clone.state().last_pull_error.as_deref(),
            Some(message.as_str())
        );
        assert_eq!(clone.list_cycles().unwrap().len(), 2);
        assert_eq!(clone.load_cycle("NOMAD").unwrap().name, "Edited locally");

        // It comes back: the next pull succeeds and clears the error.
        fs::rename(&gone, origin.root()).unwrap();
        let report = clone.pull_rebase().unwrap();
        assert_eq!(report.outcome, PullOutcome::UpToDate);
        assert_eq!(clone.state().last_pull_error, None);
        assert!(clone.state().last_pull_ok_unix_ms >= ok_before);
    }

    fn set_name(repo: &Repo, name: &str) {
        let mut c = repo.load_cycle("NOMAD").unwrap();
        c.name = name.into();
        repo.save_cycle(&c).unwrap();
    }

    fn clone_of(origin: &Repo, tmp: &Path) -> Repo {
        let clone = Repo::clone(origin.root().to_str().unwrap(), tmp.join("clone")).unwrap();
        set_identity(clone.root());
        clone
    }

    #[test]
    fn a_dirty_tree_is_never_pulled_into_or_stashed() {
        let tmp = test_tmp::TestDir::new("repo");
        let origin = new_origin(tmp.path());
        let clone = clone_of(&origin, tmp.path());
        // Both sides change the same file; the local change is not committed.
        set_name(&origin, "Upstream name");
        commit_all(origin.root(), "rename upstream");
        set_name(&clone, "Local name");
        let before =
            fs::read_to_string(clone.cycle_dir("NOMAD").unwrap().join("cycle.yaml")).unwrap();

        let report = clone.pull_rebase().unwrap();
        assert_eq!(report.outcome, PullOutcome::SkippedDirty);
        let after =
            fs::read_to_string(clone.cycle_dir("NOMAD").unwrap().join("cycle.yaml")).unwrap();
        assert_eq!(before, after);
        assert!(!after.contains("<<<<<<<"));
        assert!(g(clone.root(), &["stash", "list"]).is_empty());
        assert!(clone.status().unwrap().is_dirty());
        assert_eq!(clone.load_cycle("NOMAD").unwrap().name, "Local name");
    }

    #[test]
    fn a_conflicting_committed_edit_is_aborted_and_leaves_valid_files() {
        let tmp = test_tmp::TestDir::new("repo");
        let origin = new_origin(tmp.path());
        let clone = clone_of(&origin, tmp.path());
        set_name(&origin, "Upstream name");
        commit_all(origin.root(), "rename upstream");
        set_name(&clone, "Local name");
        commit_all(clone.root(), "rename locally");

        let report = clone.pull_rebase().unwrap();
        let PullOutcome::Failed(message) = &report.outcome else {
            panic!("{:?}", report.outcome)
        };
        assert!(!message.is_empty());
        let git_dir = clone.git_dir().unwrap();
        assert!(!git_dir.join("rebase-merge").exists());
        assert!(!git_dir.join("rebase-apply").exists());
        assert!(!clone.status().unwrap().is_dirty());
        assert_eq!(clone.load_cycle("NOMAD").unwrap().name, "Local name");
        assert!(g(clone.root(), &["stash", "list"]).is_empty());
        assert_eq!(
            clone.state().last_pull_error.as_deref(),
            Some(message.as_str())
        );
    }

    #[test]
    fn a_rebase_the_user_started_is_not_aborted() {
        let tmp = test_tmp::TestDir::new("repo");
        let origin = new_origin(tmp.path());
        let clone = clone_of(&origin, tmp.path());
        set_name(&origin, "Upstream name");
        commit_all(origin.root(), "rename upstream");
        set_name(&clone, "Local name");
        commit_all(clone.root(), "rename locally");
        // The user runs a rebase by hand and stops at the conflict.
        g(clone.root(), &["fetch", "--quiet"]);
        let out = git::run(
            Some(clone.root()),
            [
                "-c",
                "user.name=Test User",
                "-c",
                "user.email=test@example.com",
                "rebase",
                "origin/main",
            ],
        )
        .unwrap();
        assert!(!out.ok);
        let git_dir = clone.git_dir().unwrap();
        assert!(git_dir.join("rebase-merge").exists() || git_dir.join("rebase-apply").exists());

        let report = clone.pull_rebase().unwrap();
        assert!(matches!(report.outcome, PullOutcome::Failed(_)));
        assert!(
            git_dir.join("rebase-merge").exists() || git_dir.join("rebase-apply").exists(),
            "the user's rebase must stay"
        );
    }

    #[test]
    fn conflict_markers_that_arrive_are_undone() {
        let tmp = test_tmp::TestDir::new("repo");
        let origin = new_origin(tmp.path());
        let clone = clone_of(&origin, tmp.path());
        let head = g(clone.root(), &["rev-parse", "HEAD"]);
        let file = origin.cycle_dir("NOMAD").unwrap().join("cycle.yaml");
        let text = fs::read_to_string(&file).unwrap();
        fs::write(
            &file,
            format!("<<<<<<< Updated upstream\n{text}=======\n{text}>>>>>>> Stashed changes\n"),
        )
        .unwrap();
        commit_all(origin.root(), "commit markers");

        let report = clone.pull_rebase().unwrap();
        let PullOutcome::Failed(message) = &report.outcome else {
            panic!("{:?}", report.outcome)
        };
        assert!(message.contains("conflict markers"), "{message}");
        assert_eq!(g(clone.root(), &["rev-parse", "HEAD"]), head);
        assert_eq!(clone.load_cycle("NOMAD").unwrap().id, "NOMAD");
    }

    #[test]
    fn an_update_that_breaks_a_cycle_is_reported() {
        let tmp = test_tmp::TestDir::new("repo");
        let origin = new_origin(tmp.path());
        let clone = clone_of(&origin, tmp.path());
        let file = origin.cycle_dir("NOMAD").unwrap().join("cycle.yaml");
        fs::write(&file, "id: [\n").unwrap();
        commit_all(origin.root(), "break the cycle");

        let report = clone.pull_rebase().unwrap();
        assert_eq!(report.outcome, PullOutcome::Updated);
        assert_eq!(report.warnings.len(), 1, "{:?}", report.warnings);
        assert!(report.warnings[0].contains("NOMAD"));
    }

    #[test]
    fn every_handle_of_a_repository_shares_one_lock() {
        let tmp = test_tmp::TestDir::new("repo");
        let a = Repo::init_local(tmp.path().join("one")).unwrap();
        let b = Repo::open(a.root()).unwrap();
        let other = Repo::init_local(tmp.path().join("two")).unwrap();
        assert!(std::ptr::eq(repo_lock(a.root()), repo_lock(b.root())));
        assert!(!std::ptr::eq(repo_lock(a.root()), repo_lock(other.root())));
        // Writing while the lock is held elsewhere waits instead of racing.
        let guard = a.lock();
        let writer = std::thread::spawn({
            let b = Repo::open(a.root()).unwrap();
            move || b.create_cycle(&cycle("NOMAD")).unwrap()
        });
        std::thread::sleep(std::time::Duration::from_millis(150));
        assert!(!a.cycle_dir("NOMAD").unwrap().exists());
        drop(guard);
        writer.join().unwrap();
        assert!(a.cycle_dir("NOMAD").unwrap().join("cycle.yaml").is_file());
    }

    #[test]
    fn remote_urls_with_credentials_or_helpers_are_refused() {
        for bad in [
            "",
            "-oProxyCommand=x",
            "--upload-pack=evil",
            "ext::sh -c touch% /tmp/x",
            "EXT::sh -c id",
            "fd::3",
            "https://user:pass@example.com/r.git",
            "https://ghp_token@github.com/org/repo.git",
            "ssh://user:secret@example.com/r.git",
        ] {
            assert!(check_remote_url(bad).is_err(), "{bad}");
        }
        for good in [
            "https://github.com/org/repo.git",
            "ssh://git@github.com/org/repo.git",
            "git@github.com:org/repo.git",
            "C:\\Users\\me\\repo",
            "/srv/git/repo.git",
            "https://[::1]:8080/r.git",
        ] {
            assert!(check_remote_url(good).is_ok(), "{good}");
        }
    }

    #[test]
    fn clone_rejects_bad_destinations_and_urls() {
        let tmp = test_tmp::TestDir::new("repo");
        let origin = new_origin(tmp.path());
        let busy = tmp.path().join("busy");
        fs::create_dir_all(&busy).unwrap();
        fs::write(busy.join("file.txt"), "x").unwrap();
        assert!(Repo::clone(origin.root().to_str().unwrap(), &busy).is_err());
        assert!(Repo::clone("--upload-pack=evil", tmp.path().join("x")).is_err());
        assert!(Repo::clone("", tmp.path().join("y")).is_err());
        // An empty existing directory is fine.
        let empty = tmp.path().join("empty");
        fs::create_dir_all(&empty).unwrap();
        assert!(Repo::clone(origin.root().to_str().unwrap(), &empty).is_ok());
        // A missing repository is an error and leaves nothing to open.
        assert!(Repo::clone(
            tmp.path().join("nothing").to_str().unwrap(),
            tmp.path().join("z")
        )
        .is_err());
    }

    #[test]
    fn status_reports_uncommitted_work() {
        let tmp = test_tmp::TestDir::new("repo");
        let origin = new_origin(tmp.path());
        assert!(!origin.status().unwrap().is_dirty());
        origin.create_cycle(&cycle("ROVER")).unwrap();
        let status = origin.status().unwrap();
        assert!(status.is_dirty());
        assert!(status.head.is_some());
        assert!(
            status
                .changed_files
                .iter()
                .any(|f| f.contains("cycles/ROVER")),
            "{:?}",
            status.changed_files
        );
    }

    #[test]
    fn issue_cache_path_is_inside_the_git_dir() {
        let tmp = test_tmp::TestDir::new("repo");
        let repo = Repo::init_local(tmp.path().join("repo")).unwrap();
        let path = repo.issue_cache_path("NOMAD").unwrap();
        assert!(path.starts_with(repo.git_dir().unwrap()));
        assert!(repo.issue_cache_path("../x").is_err());
        assert!(Repo::open(tmp.path().join("nope")).is_err());
    }

    #[test]
    fn branch_line_parsing() {
        let mut s = RepoStatus::default();
        parse_branch_line("main...origin/main [ahead 2, behind 1]", &mut s);
        assert_eq!(
            (s.branch.as_deref(), s.ahead, s.behind),
            (Some("main"), 2, 1)
        );
        let mut s = RepoStatus::default();
        parse_branch_line("No commits yet on main", &mut s);
        assert_eq!(s.branch.as_deref(), Some("main"));
        let mut s = RepoStatus::default();
        parse_branch_line("feature", &mut s);
        assert_eq!(s.branch.as_deref(), Some("feature"));
    }

    #[test]
    fn pull_rebase_defensively_sets_upstream_and_handles_empty_remote() {
        let tmp = test_tmp::TestDir::new("repo-upstream");
        let bare = tmp.path().join("remote.git");
        fs::create_dir(&bare).unwrap();
        g(&bare, &["init", "--bare", "--quiet"]);
        g(&bare, &["symbolic-ref", "HEAD", "refs/heads/main"]);

        // 1. Local repo linked to an empty remote: pull must not fail with "no upstream".
        let local_path = tmp.path().join("local");
        let repo = Repo::init_local(&local_path).unwrap();
        repo.set_remote("origin", &bare.to_string_lossy()).unwrap();
        let report = repo.pull_rebase().unwrap();
        assert_eq!(report.outcome, PullOutcome::UpToDate, "{report:?}");
        assert!(report.state.last_pull_error.is_none());
        assert!(report.state.last_pull_ok_unix_ms.is_some());

        // 2. Push a commit without `-u` (simulating an existing repo whose upstream was unset),
        // then add a second commit on the remote from a colleague and pull.
        fs::write(local_path.join("a.txt"), "one\n").unwrap();
        g(&local_path, &["add", "a.txt"]);
        g(&local_path, &["commit", "--quiet", "-m", "first"]);
        g(
            &local_path,
            &["push", "--quiet", "origin", "main:refs/heads/main"],
        );
        assert!(
            !repo.has_upstream(),
            "precondition: upstream is not configured yet"
        );

        let colleague = tmp.path().join("colleague");
        g(
            tmp.path(),
            &[
                "clone",
                "--quiet",
                &bare.to_string_lossy(),
                &colleague.to_string_lossy(),
            ],
        );
        fs::write(colleague.join("b.txt"), "two\n").unwrap();
        g(&colleague, &["add", "b.txt"]);
        g(&colleague, &["commit", "--quiet", "-m", "second"]);
        g(&colleague, &["push", "--quiet", "origin", "main"]);

        let report = repo.pull_rebase().unwrap();
        assert_eq!(report.outcome, PullOutcome::Updated, "{report:?}");
        assert!(report.state.last_pull_error.is_none());
        assert!(repo.has_upstream(), "upstream was configured defensively");
        assert!(local_path.join("b.txt").is_file());
    }

    #[test]
    fn pull_rebase_handles_unborn_local_on_non_empty_remote_and_branch_mismatch() {
        let tmp = test_tmp::TestDir::new("repo-unborn-mismatch");

        // 1. Unborn local repo (no commits yet) attached to a non-empty remote (README on main).
        let bare_main = tmp.path().join("remote-main.git");
        fs::create_dir(&bare_main).unwrap();
        g(&bare_main, &["init", "--bare", "--quiet"]);
        g(&bare_main, &["symbolic-ref", "HEAD", "refs/heads/main"]);
        let seed = tmp.path().join("seed-main");
        g(
            tmp.path(),
            &[
                "clone",
                "--quiet",
                &bare_main.to_string_lossy(),
                &seed.to_string_lossy(),
            ],
        );
        g(&seed, &["symbolic-ref", "HEAD", "refs/heads/main"]);
        fs::write(seed.join("README.md"), "# Remote\n").unwrap();
        g(&seed, &["add", "README.md"]);
        g(&seed, &["commit", "--quiet", "-m", "init readme"]);
        g(&seed, &["push", "--quiet", "origin", "main"]);

        let unborn_path = tmp.path().join("unborn-local");
        let unborn = Repo::init_local(&unborn_path).unwrap();
        assert!(unborn.head().is_none());
        unborn
            .set_remote("origin", &bare_main.to_string_lossy())
            .unwrap();
        let report = unborn.pull_rebase().unwrap();
        assert_eq!(report.outcome, PullOutcome::Updated, "{report:?}");
        assert!(unborn.head().is_some());
        assert!(unborn.has_upstream());
        assert!(unborn_path.join("README.md").is_file());

        // 2. Local repo on `main` attached to a remote whose branch is `master`.
        let bare_master = tmp.path().join("remote-master.git");
        fs::create_dir(&bare_master).unwrap();
        g(&bare_master, &["init", "--bare", "--quiet"]);
        g(&bare_master, &["symbolic-ref", "HEAD", "refs/heads/master"]);
        let seed_m = tmp.path().join("seed-master");
        g(
            tmp.path(),
            &[
                "clone",
                "--quiet",
                &bare_master.to_string_lossy(),
                &seed_m.to_string_lossy(),
            ],
        );
        g(&seed_m, &["symbolic-ref", "HEAD", "refs/heads/master"]);
        fs::write(seed_m.join("master.txt"), "from master\n").unwrap();
        g(&seed_m, &["add", "master.txt"]);
        g(&seed_m, &["commit", "--quiet", "-m", "init master"]);
        g(&seed_m, &["push", "--quiet", "origin", "master"]);

        let mismatch_path = tmp.path().join("mismatch-local");
        let mismatch = Repo::init_local(&mismatch_path).unwrap();
        mismatch
            .set_remote("origin", &bare_master.to_string_lossy())
            .unwrap();
        let report = mismatch.pull_rebase().unwrap();
        assert_eq!(report.outcome, PullOutcome::Updated, "{report:?}");
        assert!(mismatch.has_upstream());
        assert!(mismatch_path.join("master.txt").is_file());
    }

    #[test]
    fn load_topics_reads_legacy_cycles_path_without_moving_or_deleting_it() {
        let tmp = test_tmp::TestDir::new("repo-legacy-topics");
        let repo = Repo::init_local(tmp.path().join("repo")).unwrap();
        repo.create_cycle(&cycle("NOMAD")).unwrap();
        let new_path = repo.topics_file("NOMAD").unwrap();
        fs::remove_file(&new_path).unwrap();
        let legacy_path = repo.legacy_topics_file("NOMAD").unwrap();
        let legacy_yaml =
            "- id: t-legacy\n  text: Legacy topic\n  status: open\n  opened_in: \"2026-11-01\"\n";
        fs::write(&legacy_path, legacy_yaml).unwrap();

        let loaded = repo.load_topics("NOMAD").unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].id, "t-legacy");
        assert!(legacy_path.is_file(), "legacy file is not deleted on read");
        assert!(!new_path.exists(), "read does not move legacy file");

        let mut updated = loaded;
        updated.push(Topic {
            id: "t-new".into(),
            text: "New topic".into(),
            status: TopicStatus::Open,
            opened_in: "2026-11-28".into(),
            closed_in: None,
        });
        repo.save_topics("NOMAD", &updated).unwrap();
        assert!(new_path.is_file());
        assert!(
            legacy_path.is_file(),
            "legacy file must not be deleted on save"
        );
        let reloaded = repo.load_topics("NOMAD").unwrap();
        assert_eq!(reloaded.len(), 2);
    }

    #[test]
    fn pull_rebase_handles_manually_attached_custom_default_branch() {
        let tmp = test_tmp::TestDir::new("repo-custom-default-branch");
        let bare = tmp.path().join("bare-trunk.git");
        fs::create_dir_all(&bare).unwrap();
        g(&bare, &["init", "--bare", "--quiet"]);
        g(&bare, &["symbolic-ref", "HEAD", "refs/heads/trunk"]);

        let seed = tmp.path().join("seed");
        fs::create_dir_all(&seed).unwrap();
        g(&seed, &["init", "--quiet"]);
        g(&seed, &["config", "user.name", "Test"]);
        g(&seed, &["config", "user.email", "t@example.com"]);
        g(&seed, &["remote", "add", "origin", &bare.to_string_lossy()]);
        g(&seed, &["symbolic-ref", "HEAD", "refs/heads/trunk"]);
        fs::write(seed.join("trunk.txt"), "from trunk\n").unwrap();
        g(&seed, &["add", "trunk.txt"]);
        g(&seed, &["commit", "--quiet", "-m", "init trunk"]);
        g(&seed, &["push", "--quiet", "origin", "trunk"]);
        g(&seed, &["checkout", "--quiet", "-b", "feature"]);
        fs::write(seed.join("feature.txt"), "from feature\n").unwrap();
        g(&seed, &["add", "feature.txt"]);
        g(&seed, &["commit", "--quiet", "-m", "init feature"]);
        g(&seed, &["push", "--quiet", "origin", "feature"]);

        let local_path = tmp.path().join("local-main");
        let local = Repo::init_local(&local_path).unwrap();
        local.set_remote("origin", &bare.to_string_lossy()).unwrap();
        let report = local.pull_rebase().unwrap();
        assert_eq!(report.outcome, PullOutcome::Updated, "{report:?}");
        assert!(local.has_upstream());
        assert!(local_path.join("trunk.txt").is_file());
        assert!(!local_path.join("feature.txt").exists());
    }

    #[test]
    fn git_dir_fast_path_parses_normal_repo_and_worktree_without_spawning_git() {
        let tmp = test_tmp::TestDir::new("repo-git-dir-fast");
        let main_path = tmp.path().join("main-repo");
        fs::create_dir_all(&main_path).unwrap();
        g(&main_path, &["init", "--quiet"]);
        g(&main_path, &["config", "user.name", "Test"]);
        g(&main_path, &["config", "user.email", "t@example.com"]);
        fs::write(main_path.join("README.md"), "hello\n").unwrap();
        g(&main_path, &["add", "README.md"]);
        g(&main_path, &["commit", "--quiet", "-m", "initial"]);

        let wt_path = tmp.path().join("wt-repo");
        g(
            &main_path,
            &[
                "worktree",
                "add",
                "--quiet",
                "-b",
                "wt-branch",
                wt_path.to_str().unwrap(),
            ],
        );

        assert!(main_path.join(".git").is_dir());
        assert!(wt_path.join(".git").is_file());

        let expected_main =
            fs::canonicalize(g(&main_path, &["rev-parse", "--absolute-git-dir"])).unwrap();
        let expected_wt =
            fs::canonicalize(g(&wt_path, &["rev-parse", "--absolute-git-dir"])).unwrap();

        let main_repo = Repo::open(&main_path).unwrap();
        let wt_repo = Repo::open(&wt_path).unwrap();

        // Call the resolver directly: no process-global counters shared with other tests.
        // GIT_DIR in the environment legitimately disables the fast path.
        if std::env::var_os("GIT_DIR").is_none() {
            assert!(
                resolve_git_dir_fast(&main_path).is_some(),
                "normal .git dir must resolve without git"
            );
            assert!(
                resolve_git_dir_fast(&wt_path).is_some(),
                "worktree gitdir file must resolve without git"
            );
        }
        let got_main = main_repo.git_dir().unwrap();
        let got_wt = wt_repo.git_dir().unwrap();
        assert_eq!(fs::canonicalize(&got_main).unwrap(), expected_main);
        assert_eq!(fs::canonicalize(&got_wt).unwrap(), expected_wt);
    }

    #[test]
    fn git_dir_fast_path_matches_git_edge_cases() {
        let tmp = test_tmp::TestDir::new("repo-git-dir-edge");
        let root = tmp.path().join("r");
        fs::create_dir_all(root.join(".git")).unwrap();
        // Empty .git directory (no HEAD) is not a git dir: defer to git.
        assert!(resolve_git_dir_fast(&root).is_none());
        fs::write(root.join(".git").join("HEAD"), "ref: refs/heads/main\n").unwrap();
        if std::env::var_os("GIT_DIR").is_none() {
            assert!(resolve_git_dir_fast(&root).is_some());
        }
        // Pointer file: indented `gitdir:` is rejected, plain one accepted.
        let real = tmp.path().join("real");
        fs::create_dir_all(&real).unwrap();
        fs::write(real.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        let ptr = tmp.path().join("p");
        fs::create_dir_all(&ptr).unwrap();
        fs::write(ptr.join(".git"), format!("  gitdir: {}\n", real.display())).unwrap();
        assert!(resolve_git_dir_fast(&ptr).is_none());
        fs::write(ptr.join(".git"), format!("gitdir: {}\r\n", real.display())).unwrap();
        if std::env::var_os("GIT_DIR").is_none() {
            assert!(resolve_git_dir_fast(&ptr).is_some());
        }
        // Pointer to a directory that is not a git dir (no HEAD).
        let plain = tmp.path().join("plain");
        fs::create_dir_all(&plain).unwrap();
        fs::write(ptr.join(".git"), format!("gitdir: {}\n", plain.display())).unwrap();
        assert!(resolve_git_dir_fast(&ptr).is_none());
    }

    #[cfg(windows)]
    #[test]
    fn strip_verbatim_handles_disk_unc_and_volume_prefixes() {
        assert_eq!(
            strip_verbatim(Path::new(r"\\?\C:\a\b")),
            PathBuf::from(r"C:\a\b")
        );
        assert_eq!(
            strip_verbatim(Path::new(r"\\?\UNC\srv\share\a\b")),
            PathBuf::from(r"\\srv\share\a\b")
        );
        assert_eq!(
            strip_verbatim(Path::new(r"\\?\Volume{1234}\a\b")),
            PathBuf::from(r"\\?\Volume{1234}\a\b")
        );
        assert_eq!(
            strip_verbatim(Path::new("\\\\?\\C:\\")),
            PathBuf::from("C:\\")
        );
    }
}
