//! The Python environment of the worker, shared by everything that runs `uv`.
//!
//! Only `uv sync` may create, change or replace it (`uv run` is always started with
//! `--no-sync`). A sync holds the environment exclusively, every process that runs from it holds
//! it shared, so a rebuild never removes files under a running process. A marker next to the
//! folder records an unfinished sync.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

/// Shown when the environment cannot be replaced because one of its files is open.
pub const IN_USE_MESSAGE: &str = "the Python environment is in use by another program; close it \
     or restart the application, then try again";

/// Network settings of the `uv` commands that download: a slow connection gets time and retries.
pub const UV_HTTP_TIMEOUT_SECS: &str = "300";
pub const UV_HTTP_RETRIES: &str = "5";

/// Removes inherited settings that would stop a download, hide the output or colour it (the
/// output is matched as text), and sets the network settings.
pub fn set_uv_defaults(cmd: &mut Command) {
    for key in [
        "UV_OFFLINE",
        "UV_NO_CACHE",
        "UV_QUIET",
        "UV_NO_PROGRESS",
        "UV_PROJECT",
        "FORCE_COLOR",
        "CLICOLOR_FORCE",
    ] {
        cmd.env_remove(key);
    }
    cmd.env("UV_HTTP_TIMEOUT", UV_HTTP_TIMEOUT_SECS)
        .env("UV_HTTP_RETRIES", UV_HTTP_RETRIES);
}

/// Sets which Python a `uv` command may use. With `managed` the environment is built only from
/// the CPython that `uv` manages: an interpreter installed on the machine (for example from the
/// Microsoft Store) makes Windows list the worker outside the application, and `uv` replaces an
/// environment built from one. Without it (a shared development environment, tests) the
/// environment is left as it is.
pub fn set_python_preference(cmd: &mut Command, managed: bool) {
    // A shell set up for another Python (ROS, conda) would put its packages in front of ours.
    cmd.env_remove("PYTHONPATH").env_remove("PYTHONHOME");
    // Inherited settings must not override the choice made here.
    for key in [
        "UV_NO_MANAGED_PYTHON",
        "UV_PYTHON_PREFERENCE",
        "UV_PYTHON",
        "UV_PYTHON_DOWNLOADS",
    ] {
        cmd.env_remove(key);
    }
    if managed {
        cmd.env("UV_MANAGED_PYTHON", "1");
    } else {
        cmd.env_remove("UV_MANAGED_PYTHON");
    }
}

/// Path of the "sync in progress" marker for `env_dir`. It lives next to the environment (not in
/// it) because `uv sync` refuses to reuse a non-empty folder that is not yet a virtual environment.
fn sync_marker_path(env_dir: &Path) -> Option<PathBuf> {
    let mut marker = env_dir.file_name()?.to_os_string();
    marker.push(".sync-incomplete");
    Some(env_dir.parent()?.join(marker))
}

/// Records that a `uv sync` into `env_dir` has started. The marker stays until a sync finishes
/// successfully, so a cancelled, failed or killed sync never leaves a half-installed environment
/// that looks ready (`uv` creates `pyvenv.cfg` and the interpreter before installing packages).
/// Environments created earlier have no marker and keep counting as ready.
pub fn mark_sync_started(env_dir: &Path) {
    if let Some(marker) = sync_marker_path(env_dir) {
        if let Some(parent) = marker.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(marker, b"uv sync started\n");
    }
}

pub fn mark_sync_finished(env_dir: &Path) {
    if let Some(marker) = sync_marker_path(env_dir) {
        let _ = std::fs::remove_file(marker);
    }
}

/// Whether the interpreter files of an environment are there.
pub fn env_files_present(env_dir: &Path) -> bool {
    env_dir.join("pyvenv.cfg").is_file()
        && (env_dir.join("Scripts").join("python.exe").is_file()
            || env_dir.join("bin").join("python").is_file())
}

/// Whether a complete Python environment exists in `env_dir`: the interpreter is there and the
/// last `uv sync` into it did not stop half way.
pub fn env_ready(env_dir: &Path) -> bool {
    !sync_marker_path(env_dir).is_some_and(|m| m.exists()) && env_files_present(env_dir)
}

/// The installed packages of an environment: every file their `RECORD` lists, with its length
/// (`None` when it is not there), every `*.dist-info` folder and every other entry of the
/// package folder (a sync stopped half way leaves files no `RECORD` lists yet).
pub type InstalledFiles = BTreeMap<PathBuf, Option<u64>>;

/// Reads [`InstalledFiles`]. `None` when that cannot be told: a package without a readable
/// `RECORD`, or a file that cannot be looked at.
pub fn installed_files(env_dir: &Path) -> Option<InstalledFiles> {
    // `Lib/site-packages` on Windows, `lib/python3.x/site-packages` elsewhere.
    let mut sites = vec![env_dir.join("Lib").join("site-packages")];
    if let Ok(versions) = std::fs::read_dir(env_dir.join("lib")) {
        sites.extend(versions.flatten().map(|v| v.path().join("site-packages")));
    }
    let mut found = InstalledFiles::new();
    for site in sites {
        let entries = match std::fs::read_dir(&site) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => return None,
        };
        for entry in entries {
            let entry = entry.ok()?;
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if !name.ends_with(".dist-info") {
                if name != "__pycache__" {
                    found.entry(entry.path()).or_insert(None);
                }
                continue;
            }
            let record = std::fs::read_to_string(entry.path().join("RECORD")).ok()?;
            found.insert(entry.path(), None);
            for line in record.lines().filter(|l| !l.is_empty()) {
                let file = site.join(record_path(line)?);
                let length = match std::fs::metadata(&file) {
                    Ok(meta) => Some(meta.len()),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
                    Err(_) => return None,
                };
                found.insert(file, length);
            }
        }
    }
    Some(found)
}

/// The path of a `RECORD` line (`path,hash,size`, the path quoted when it holds a comma).
fn record_path(line: &str) -> Option<String> {
    let path = line.rsplitn(3, ',').nth(2)?;
    Some(
        match path.strip_prefix('"').and_then(|p| p.strip_suffix('"')) {
            Some(quoted) => quoted.replace("\"\"", "\""),
            None => path.to_string(),
        },
    )
}

/// For a sync of a ready environment that failed to download or was cancelled while it had
/// changed nothing: when every installed file is as
/// it was `before`, the environment counts as ready again, so that it stays usable. Returns
/// whether it does. `before` is `None` for an environment that was not ready.
pub fn keep_unchanged_environment(env_dir: &Path, before: Option<&InstalledFiles>) -> bool {
    let unchanged = before.is_some()
        && env_files_present(env_dir)
        && installed_files(env_dir).as_ref() == before;
    if unchanged {
        mark_sync_finished(env_dir);
    }
    unchanged && env_ready(env_dir)
}

/// Whether a `uv` error is a failed download and nothing else. Anything that points at the
/// files of this computer (in use, no space, access) is not one.
pub fn download_failed(message: &str) -> bool {
    const LOCAL: [&str; 9] = [
        "failed to remove",
        "failed to install",
        "failed to download and build",
        "(os error 5)",
        "(os error 32)",
        "(os error 112)",
        "used by another process",
        "access is denied",
        "no space left",
    ];
    const NETWORK: [&str; 19] = [
        "failed to download",
        "failed to fetch",
        "error sending request",
        "dns error",
        "client error (connect)",
        "tcp connect error",
        "request failed after",
        "could not connect",
        "network timeout",
        "operation timed out",
        "network is unreachable",
        "host is unreachable",
        "failed to lookup address",
        "connection reset",
        "os error 10051",
        "os error 10054",
        "os error 10060",
        "os error 10065",
        "os error 11001",
    ];
    let lower = message.to_lowercase();
    !LOCAL.iter().any(|p| lower.contains(p)) && NETWORK.iter().any(|p| lower.contains(p))
}

/// Whether a `uv` error says it could not remove files of the environment because they are open.
/// The text of the system error is localized, so only the codes are compared.
pub fn environment_in_use(message: &str) -> bool {
    let lower = message.to_lowercase();
    lower.contains("failed to remove")
        && (lower.contains("(os error 5)") || lower.contains("(os error 32)"))
}

#[derive(Default)]
struct LockState {
    shared: usize,
    exclusive: bool,
    /// New shared holders wait while a sync is waiting, so that it gets its turn.
    exclusive_waiting: usize,
    /// The running sync changes an environment that was ready before it.
    updating_ready: bool,
}

/// The lock of one environment folder.
#[derive(Default)]
pub struct EnvLock {
    state: Mutex<LockState>,
    changed: Condvar,
}

/// Holds an [`EnvLock`] until dropped.
pub struct EnvGuard {
    lock: Arc<EnvLock>,
    exclusive: bool,
}

/// The lock of `env_dir`, the same for every caller in this process.
pub fn env_lock(env_dir: &Path) -> Arc<EnvLock> {
    static LOCKS: OnceLock<Mutex<HashMap<PathBuf, Arc<EnvLock>>>> = OnceLock::new();
    let mut locks = LOCKS
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    locks.entry(env_dir.to_path_buf()).or_default().clone()
}

/// Whether a sync is running or waiting to change an environment that is (or was, before the
/// sync) ready. Work that would wait for it can be accepted meanwhile.
pub fn env_updating(env_dir: &Path) -> bool {
    let lock = env_lock(env_dir);
    let (syncing, was_ready) = {
        let s = lock.state();
        (s.exclusive || s.exclusive_waiting > 0, s.updating_ready)
    };
    syncing && (was_ready || env_ready(env_dir))
}

/// `uv python install` for the interpreter the worker project asks for. It is run before an
/// environment is replaced, so that nothing is removed while the interpreter cannot be had.
/// It adds no command to the `PATH` and no registry entry.
pub fn python_install_command(
    uv: &Path,
    worker_dir: &Path,
    python_dir: Option<&Path>,
    cache_dir: Option<&Path>,
) -> Command {
    let mut cmd = Command::new(uv);
    cmd.args(["python", "install", "--color", "never", "--no-progress"])
        .args(["--no-bin", "--no-registry", "--project"])
        .arg(worker_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    set_python_preference(&mut cmd, true);
    set_uv_defaults(&mut cmd);
    if let Some(dir) = python_dir {
        cmd.env("UV_PYTHON_INSTALL_DIR", dir);
    }
    if let Some(dir) = cache_dir {
        cmd.env("UV_CACHE_DIR", dir);
    }
    crate::job::isolate(&mut cmd);
    cmd
}

/// Runs `look` (which reads the state of the environment, `updating` telling whether a sync is
/// changing it). A sync that ends meanwhile would leave a half-old answer, so it is looked at
/// once more. Returns the answer and whether an update is still running.
pub fn settled<T>(mut updating: impl FnMut() -> bool, mut look: impl FnMut() -> T) -> (T, bool) {
    let before = updating();
    let seen = look();
    let after = updating();
    if before && !after {
        let again = look();
        return (again, updating());
    }
    (seen, after)
}

/// How often a waiting caller looks at its cancel flag.
const CANCEL_POLL: Duration = Duration::from_millis(100);

impl EnvLock {
    fn state(&self) -> MutexGuard<'_, LockState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn guard(self: &Arc<Self>, exclusive: bool) -> EnvGuard {
        EnvGuard {
            lock: self.clone(),
            exclusive,
        }
    }

    /// Shared use without waiting; `None` while a sync runs or waits.
    pub fn try_shared(self: &Arc<Self>) -> Option<EnvGuard> {
        let mut s = self.state();
        if s.exclusive || s.exclusive_waiting > 0 {
            return None;
        }
        s.shared += 1;
        Some(self.guard(false))
    }

    /// Shared use; `None` when `cancel` was set while waiting.
    pub fn shared(self: &Arc<Self>, cancel: Option<&AtomicBool>) -> Option<EnvGuard> {
        let mut s = self.state();
        while s.exclusive || s.exclusive_waiting > 0 {
            if cancel.is_some_and(|c| c.load(Ordering::SeqCst)) {
                return None;
            }
            s = self
                .changed
                .wait_timeout(s, CANCEL_POLL)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        s.shared += 1;
        Some(self.guard(false))
    }

    /// Exclusive use (a sync); `None` when `cancel` was set while waiting.
    pub fn exclusive(self: &Arc<Self>, cancel: Option<&AtomicBool>) -> Option<EnvGuard> {
        let mut s = self.state();
        s.exclusive_waiting += 1;
        while s.exclusive || s.shared > 0 {
            if cancel.is_some_and(|c| c.load(Ordering::SeqCst)) {
                s.exclusive_waiting -= 1;
                self.changed.notify_all();
                return None;
            }
            s = self
                .changed
                .wait_timeout(s, CANCEL_POLL)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        s.exclusive_waiting -= 1;
        s.exclusive = true;
        Some(self.guard(true))
    }
}

impl EnvGuard {
    /// Told by a sync (exclusive holder) whether the environment it changes was ready.
    pub fn set_updating_ready(&self, ready: bool) {
        if self.exclusive {
            self.lock.state().updating_ready = ready;
        }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        let mut s = self.lock.state();
        if self.exclusive {
            s.exclusive = false;
            s.updating_ready = false;
        } else {
            s.shared -= 1;
        }
        drop(s);
        self.lock.changed.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_environment_is_kept_only_while_every_recorded_file_is_as_before() {
        let dir = crate::test_util::TestDir::new("env-record");
        let env = dir.join("env");
        let site = env.join("Lib").join("site-packages");
        std::fs::create_dir_all(env.join("Scripts")).unwrap();
        std::fs::create_dir_all(site.join("a,b")).unwrap();
        std::fs::create_dir_all(site.join("a-1.0.dist-info")).unwrap();
        std::fs::write(env.join("pyvenv.cfg"), "home = x").unwrap();
        std::fs::write(env.join("Scripts").join("python.exe"), "x").unwrap();
        let file = site.join("a,b").join("m.py");
        std::fs::write(&file, "code").unwrap();
        let record = site.join("a-1.0.dist-info").join("RECORD");
        std::fs::write(
            &record,
            "\"a,b/m.py\",sha256=x,4\r\na-1.0.dist-info/RECORD,,\r\n",
        )
        .unwrap();
        let before = installed_files(&env).unwrap();
        assert_eq!(before.get(&site.join("a,b/m.py")), Some(&Some(4)));
        mark_sync_started(&env);
        assert!(keep_unchanged_environment(&env, Some(&before)));

        // The files are gone, the folder of the package is left.
        std::fs::remove_file(&file).unwrap();
        mark_sync_started(&env);
        assert!(!keep_unchanged_environment(&env, Some(&before)));
        assert!(!env_ready(&env));

        std::fs::write(&file, "code").unwrap();
        std::fs::remove_file(&record).unwrap();
        assert_eq!(installed_files(&env), None);
        assert!(!keep_unchanged_environment(&env, Some(&before)));
    }

    #[test]
    fn only_a_failed_download_counts_as_one() {
        assert!(download_failed(
            "error: Failed to fetch: `https://x` | dns error"
        ));
        assert!(download_failed("error: Request failed after 5 retries"));
        for offline in [
            "Failed to download distribution due to network timeout.",
            "Caused by: operation timed out",
            "Caused by: A socket operation was attempted to an unreachable network. (os error 10051)",
            "Caused by: No such host is known. (os error 11001)",
        ] {
            assert!(download_failed(offline), "{offline}");
        }
        for other in [
            "error: failed to remove directory x (os error 5)",
            "error: Failed to download `a` | No space left on device",
            "error: Failed to download and build `a`",
            "error: The lockfile needs to be updated",
            "uv could not be started (uv): not found",
        ] {
            assert!(!download_failed(other), "{other}");
        }
    }

    fn env_of(cmd: &Command, key: &str) -> Option<Option<String>> {
        cmd.get_envs()
            .find(|(k, _)| *k == std::ffi::OsStr::new(key))
            .map(|(_, v)| v.map(|s| s.to_string_lossy().into_owned()))
    }

    #[test]
    fn python_preference_covers_both_values() {
        for (managed, expected) in [(true, Some("1".to_string())), (false, None)] {
            let mut cmd = Command::new("uv");
            set_python_preference(&mut cmd, managed);
            assert_eq!(env_of(&cmd, "UV_MANAGED_PYTHON"), Some(expected));
            for removed in [
                "UV_NO_MANAGED_PYTHON",
                "UV_PYTHON_PREFERENCE",
                "UV_PYTHON",
                "UV_PYTHON_DOWNLOADS",
            ] {
                assert_eq!(env_of(&cmd, removed), Some(None), "{removed}");
            }
        }
    }

    #[test]
    fn the_marker_makes_the_environment_not_ready() {
        let dir = crate::test_util::TestDir::new("env-marker");
        let env = dir.join("env");
        std::fs::create_dir_all(env.join("Scripts")).unwrap();
        std::fs::write(env.join("pyvenv.cfg"), "x").unwrap();
        std::fs::write(env.join("Scripts").join("python.exe"), "x").unwrap();
        assert!(env_ready(&env));
        mark_sync_started(&env);
        assert!(!env_ready(&env));
        mark_sync_finished(&env);
        assert!(env_ready(&env));
    }

    #[test]
    fn a_sync_waits_for_running_processes_and_blocks_new_ones() {
        let lock = Arc::new(EnvLock::default());
        let running = lock.try_shared().unwrap();
        let second = lock.try_shared().unwrap();
        let cancel = AtomicBool::new(true);
        assert!(lock.exclusive(Some(&cancel)).is_none(), "in use");
        // A cancelled wait leaves no trace.
        assert!(lock.try_shared().is_some());

        let waiter = {
            let lock = lock.clone();
            std::thread::spawn(move || lock.exclusive(None))
        };
        while lock.state().exclusive_waiting == 0 {
            std::thread::yield_now();
        }
        assert!(lock.try_shared().is_none(), "a waiting sync goes first");
        drop((running, second));
        let sync = waiter.join().unwrap().unwrap();
        assert!(lock.try_shared().is_none());
        assert!(lock.shared(Some(&cancel)).is_none());
        drop(sync);
        assert!(lock.try_shared().is_some());
    }

    #[test]
    fn only_a_failed_removal_counts_as_in_use() {
        assert!(environment_in_use(
            "error: failed to remove directory `C:/x/Scripts`: Odmowa dostępu. (os error 5)"
        ));
        assert!(environment_in_use(
            "failed to remove file `a.pyd`: used by another process. (os error 32)"
        ));
        assert!(!environment_in_use("Access is denied. (os error 5)"));
        assert!(!environment_in_use(
            "failed to remove directory: (os error 145)"
        ));
    }

    #[test]
    fn an_update_of_a_ready_environment_is_reported_until_the_sync_ends() {
        let env = Path::new("lock-test/updating");
        assert!(!env_updating(env));
        let sync = env_lock(env).exclusive(None).unwrap();
        // Nothing was there before: this is a first set-up, not an update.
        assert!(!env_updating(env));
        sync.set_updating_ready(true);
        assert!(env_updating(env));
        drop(sync);
        let next = env_lock(env).exclusive(None).unwrap();
        assert!(!env_updating(env));
        drop(next);
    }

    #[test]
    fn python_install_takes_the_project_pin_and_ignores_inherited_settings() {
        let cmd = python_install_command(
            Path::new("uv"),
            Path::new("worker"),
            Some(Path::new("py")),
            Some(Path::new("cache")),
        );
        let args: Vec<_> = cmd.get_args().map(|a| a.to_string_lossy()).collect();
        assert_eq!(
            args.join(" "),
            "python install --color never --no-progress --no-bin --no-registry --project worker"
        );
        for removed in ["UV_OFFLINE", "FORCE_COLOR", "CLICOLOR_FORCE", "UV_PYTHON"] {
            assert_eq!(env_of(&cmd, removed), Some(None), "{removed}");
        }
        assert_eq!(
            env_of(&cmd, "UV_HTTP_TIMEOUT"),
            Some(Some(UV_HTTP_TIMEOUT_SECS.to_string()))
        );
    }

    #[test]
    fn a_sync_ending_during_a_look_is_looked_at_again() {
        for (answers, looks, still) in [
            (vec![false, false], 1, false),
            (vec![true, true], 1, true),
            (vec![true, false, false], 2, false),
        ] {
            let mut answers = answers.into_iter();
            let mut count = 0;
            let (seen, updating) = settled(
                || answers.next().unwrap(),
                || {
                    count += 1;
                    count
                },
            );
            assert_eq!((seen, updating), (looks, still));
        }
    }

    #[test]
    fn each_folder_has_one_lock() {
        let a = env_lock(Path::new("lock-test/a"));
        assert!(Arc::ptr_eq(&a, &env_lock(Path::new("lock-test/a"))));
        assert!(!Arc::ptr_eq(&a, &env_lock(Path::new("lock-test/b"))));
    }
}
