//! The Python environment of the worker, shared by everything that runs `uv`.
//!
//! Only `uv sync` may create, change or replace it (`uv run` is always started with
//! `--no-sync`). A sync holds the environment exclusively, every process that runs from it holds
//! it shared, so a rebuild never removes files under a running process. A marker next to the
//! folder records an unfinished sync.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

/// Shown when the environment cannot be replaced because one of its files is open.
pub const IN_USE_MESSAGE: &str = "the Python environment is in use by another program; close it \
     or restart the application, then try again";

/// Sets which Python a `uv` command may use. With `managed` the environment is built only from
/// the CPython that `uv` manages: an interpreter installed on the machine (for example from the
/// Microsoft Store) makes Windows list the worker outside the application, and `uv` replaces an
/// environment built from one. Without it (a shared development environment, tests) the
/// environment is left as it is.
pub fn set_python_preference(cmd: &mut Command, managed: bool) {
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
    cmd.args([
        "python",
        "install",
        "--no-bin",
        "--no-registry",
        "--project",
    ])
    .arg(worker_dir)
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
    set_python_preference(&mut cmd, true);
    if let Some(dir) = python_dir {
        cmd.env("UV_PYTHON_INSTALL_DIR", dir);
    }
    if let Some(dir) = cache_dir {
        cmd.env("UV_CACHE_DIR", dir);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    cmd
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
    fn each_folder_has_one_lock() {
        let a = env_lock(Path::new("lock-test/a"));
        assert!(Arc::ptr_eq(&a, &env_lock(Path::new("lock-test/a"))));
        assert!(!Arc::ptr_eq(&a, &env_lock(Path::new("lock-test/b"))));
    }
}
