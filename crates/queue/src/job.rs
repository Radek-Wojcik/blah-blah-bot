//! Ties the processes the app starts (the worker and, through it, `llama-server`) to the
//! lifetime of the app.
//!
//! On Windows every child that goes through [`attach`] joins one Job Object created with
//! `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`. The app owns the only handle, so when the app exits
//! (even after a crash or a kill) Windows ends the whole job and no worker or `llama-server`
//! is left running. Grandchildren inherit the job. The app process itself is not put in the
//! job, so programs it opens for the user (the browser, the file manager) are never affected.
//! Every failure is logged and ignored. Elsewhere this module does nothing.

use std::process::Child;

/// Adds `child` to the app job. Never fails the caller.
pub fn attach(child: &Child) {
    #[cfg(windows)]
    imp::attach(child);
    #[cfg(not(windows))]
    let _ = child;
}

#[cfg(windows)]
mod imp {
    use std::os::windows::io::AsRawHandle;
    use std::process::Child;
    use std::sync::OnceLock;

    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
        SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };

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

    pub(super) fn attach(child: &Child) {
        let Some(job) = *JOB.get_or_init(create) else {
            return;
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
        let mut child = cmd.spawn().expect("spawn");
        attach(&child);
        attach(&child);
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
}
