//! Ties the processes the app starts (the worker and, through it, `llama-server`) to the
//! lifetime of the app, and ends them together with everything they started.
//!
//! On Windows every child that goes through [`attach`] joins one Job Object created with
//! `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`. The app owns the only handle, so when the app exits
//! (even after a crash or a kill) Windows ends the whole job and no worker or `llama-server`
//! is left running. Grandchildren inherit the job. The app process itself is not put in the
//! job, so programs it opens for the user (the browser, the file manager) are never affected.
//!
//! On Linux [`isolate`] gives every child a process group of its own, which its descendants
//! inherit. [`attach`] starts a small watchdog that holds the reading end of a pipe: when the
//! app goes away without dropping the guard, the pipe closes and the watchdog kills the group.
//! Every failure is logged and ignored.

use std::process::{Child, Command};

pub use imp::JobGuard;

/// Prepares `cmd` so that [`kill_tree`] and [`attach`] reach everything it starts, and so that
/// no console window opens. Call it before `spawn`.
pub fn isolate(cmd: &mut Command) {
    imp::isolate(cmd);
}

/// Ties a child started from an [`isolate`]d command to the app: it ends when the app does.
/// Never fails the caller. Keep the guard until the child has ended.
#[must_use = "the child is only tied to the app while the guard lives"]
pub fn attach(child: &Child) -> JobGuard {
    imp::attach(child)
}

/// Kills a child started from an [`isolate`]d command and everything it started, then waits
/// for the child.
pub fn kill_tree(child: &mut Child) {
    imp::kill_tree(child);
    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(windows)]
mod imp {
    use std::os::windows::io::AsRawHandle;
    use std::os::windows::process::CommandExt;
    use std::process::{Child, Command, Stdio};
    use std::sync::OnceLock;

    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
        SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    /// The job itself lives as long as the app, so there is nothing to hold per child.
    #[derive(Debug)]
    pub struct JobGuard;

    pub(super) fn isolate(cmd: &mut Command) {
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    pub(super) fn kill_tree(child: &Child) {
        let _ = Command::new("taskkill")
            .args(["/PID", &child.id().to_string(), "/T", "/F"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .status();
    }

    /// The job handle as an integer so it can live in a `static`. Never closed on purpose: it
    /// lives as long as the app, and closing it is what ends the children.
    static JOB: OnceLock<Option<isize>> = OnceLock::new();

    fn create() -> Option<isize> {
        // SAFETY: plain Win32 calls with a valid, locally owned structure and handle.
        unsafe {
            let job = match CreateJobObjectW(None, None) {
                Ok(h) => h,
                Err(e) => {
                    tracing::warn!(error = %e, "could not create the process job");
                    return None;
                }
            };
            let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let set = SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                std::ptr::addr_of!(info).cast(),
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            );
            if let Err(e) = set {
                tracing::warn!(error = %e, "could not configure the process job");
                return None;
            }
            Some(job.0 as isize)
        }
    }

    /// The job handle, for tests that check membership.
    #[cfg(test)]
    pub(super) fn job_handle() -> Option<HANDLE> {
        (*JOB.get_or_init(create)).map(|j| HANDLE(j as *mut core::ffi::c_void))
    }

    pub(super) fn attach(child: &Child) -> JobGuard {
        let Some(job) = *JOB.get_or_init(create) else {
            return JobGuard;
        };
        // SAFETY: both handles are valid; the child handle is owned by `child`.
        let res = unsafe {
            AssignProcessToJobObject(
                HANDLE(job as *mut core::ffi::c_void),
                HANDLE(child.as_raw_handle()),
            )
        };
        if let Err(e) = res {
            tracing::warn!(error = %e, "could not add a child process to the process job");
        }
        JobGuard
    }
}

#[cfg(unix)]
mod imp {
    use std::io::Write;
    use std::os::unix::process::CommandExt;
    use std::process::{Child, Command, Stdio};

    use rustix::process::{kill_process_group, Pid, Signal};

    /// Waits for a line. The guard writes one when the child is done; the end of the pipe
    /// without one means that the app is gone.
    const WATCHDOG: &str = r#"read -r _ || kill -KILL -- "-$1""#;

    /// Holds the watchdog of one child; dropping it stands the watchdog down.
    #[derive(Debug)]
    pub struct JobGuard(Option<Child>);

    #[cfg(test)]
    impl JobGuard {
        pub(super) fn close_pipe(&mut self) {
            drop(self.0.as_mut().and_then(|w| w.stdin.take()));
        }
    }

    impl Drop for JobGuard {
        fn drop(&mut self) {
            let Some(mut watchdog) = self.0.take() else {
                return;
            };
            let told = watchdog
                .stdin
                .take()
                .is_some_and(|mut pipe| pipe.write_all(b"done\n").is_ok());
            if !told {
                let _ = watchdog.kill();
            }
            let _ = watchdog.wait();
        }
    }

    pub(super) fn isolate(cmd: &mut Command) {
        cmd.process_group(0);
    }

    pub(super) fn attach(child: &Child) -> JobGuard {
        let watchdog = Command::new("/bin/sh")
            .args(["-c", WATCHDOG, "sh", &child.id().to_string()])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            // Out of the group of the app, so a signal to that group does not end it first.
            .process_group(0)
            .spawn();
        if let Err(e) = &watchdog {
            tracing::warn!(error = %e, "could not start the watchdog of a child process");
        }
        JobGuard(watchdog.ok())
    }

    pub(super) fn kill_tree(child: &Child) {
        let Some(group) = i32::try_from(child.id()).ok().and_then(Pid::from_raw) else {
            return;
        };
        // Fails when the child was not isolated or has ended; the caller kills it alone then.
        if let Err(e) = kill_process_group(group, Signal::KILL) {
            tracing::debug!(error = %e, "could not kill a process group");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attach_puts_a_running_child_in_the_job() {
        #[cfg(windows)]
        let mut cmd = {
            let mut c = std::process::Command::new("ping");
            c.args(["-n", "30", "127.0.0.1"]);
            c
        };
        #[cfg(not(windows))]
        let mut cmd = {
            let mut c = std::process::Command::new("sleep");
            c.arg("30");
            c
        };
        cmd.stdout(std::process::Stdio::null());
        isolate(&mut cmd);
        let mut child = cmd.spawn().expect("spawn");
        let _guard = attach(&child);
        let _second = attach(&child);
        #[cfg(windows)]
        {
            use std::os::windows::io::AsRawHandle;
            use windows::Win32::Foundation::HANDLE;
            use windows::Win32::System::JobObjects::IsProcessInJob;
            let job = imp::job_handle().expect("job created");
            let mut inside = Default::default();
            // SAFETY: both handles are valid for the duration of the call.
            unsafe {
                IsProcessInJob(HANDLE(child.as_raw_handle()), Some(job), &mut inside)
                    .expect("IsProcessInJob");
            }
            let in_job: bool = inside.as_bool();
            let _ = child.kill();
            let _ = child.wait();
            assert!(in_job, "the child must be in the app job");
        }
        #[cfg(not(windows))]
        {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    /// A shell that starts a grandchild, prints its pid and waits.
    #[cfg(unix)]
    fn family() -> (Child, String) {
        use std::io::BufRead;
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "sleep 30 & echo $!; wait"])
            .stdout(std::process::Stdio::piped());
        isolate(&mut cmd);
        let mut child = cmd.spawn().expect("spawn");
        let mut pid = String::new();
        std::io::BufReader::new(child.stdout.take().expect("piped"))
            .read_line(&mut pid)
            .expect("pid of the grandchild");
        (child, pid.trim().to_string())
    }

    /// Whether the process ends (or is a zombie nobody waits for) within two seconds.
    #[cfg(unix)]
    fn ends(pid: &str) -> bool {
        (0..100).any(|_| {
            std::thread::sleep(std::time::Duration::from_millis(20));
            std::fs::read_to_string(format!("/proc/{pid}/stat"))
                .map_or(true, |stat| stat.contains(") Z "))
        })
    }

    #[cfg(unix)]
    #[test]
    fn kill_tree_ends_the_grandchildren_too() {
        let (mut child, grandchild) = family();
        kill_tree(&mut child);
        assert!(ends(&grandchild));
    }

    #[cfg(unix)]
    #[test]
    fn the_watchdog_kills_the_group_when_the_app_goes_away() {
        let (mut child, grandchild) = family();
        let mut guard = attach(&child);
        // What the system does with the pipe when the app dies.
        guard.close_pipe();
        let _ = child.wait();
        assert!(ends(&grandchild));
    }

    #[cfg(unix)]
    #[test]
    fn a_dropped_guard_leaves_the_child_alone() {
        let (mut child, _) = family();
        drop(attach(&child));
        std::thread::sleep(std::time::Duration::from_millis(100));
        assert!(child.try_wait().expect("state").is_none());
        kill_tree(&mut child);
    }
}
