//! Keeps the computer awake while a recording or a background processing job is running,
//! through a `systemd-logind` inhibitor lock.
//!
//! Only `sleep` is inhibited, never `idle`, so the display can still turn off normally: KDE's
//! PowerDevil, for example, treats an `idle` inhibitor as a request to keep the screen on.
//! A `block` lock on `sleep` also stops the suspend that logind starts itself when the
//! session is idle (`IdleAction`).

use std::os::fd::OwnedFd;
use std::sync::{mpsc, Once};
use std::time::Duration;

/// Operations the lock holds back (colon-separated, as logind expects them).
const WHAT: &str = "sleep";
/// Application name shown by `systemd-inhibit --list`.
const WHO: &str = "Blah Blah Bot";
/// Reason shown by `systemd-inhibit --list`.
const WHY: &str = "Recording or processing a meeting";
/// The lock forbids the operation instead of only delaying it.
const MODE: &str = "block";
/// Longest time to wait for the system bus and logind.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(3);

/// RAII guard that keeps the system from sleeping; the display may still turn off.
#[derive(Debug)]
pub struct SystemWakeLock {
    /// The lock lasts as long as this descriptor is open.
    lock: Option<OwnedFd>,
}

impl SystemWakeLock {
    /// Request that the system stays awake until this guard is dropped.
    pub fn acquire() -> Self {
        Self::from_request(inhibit, ANSWER_TIMEOUT)
    }

    /// True when the system accepted the request.
    pub fn is_active(&self) -> bool {
        self.lock.is_some()
    }

    /// Run `request` on its own thread and give up after `timeout`. A descriptor that arrives
    /// later is dropped with the channel, which releases that lock again.
    fn from_request<F>(request: F, timeout: Duration) -> Self
    where
        F: FnOnce() -> zbus::Result<OwnedFd> + Send + 'static,
    {
        let (sender, receiver) = mpsc::sync_channel(1);
        let spawned = std::thread::Builder::new()
            .name("wake-lock".into())
            .spawn(move || {
                // Fails only when the caller stopped waiting.
                let _ = sender.send(request());
            });
        if let Err(e) = spawned {
            report_missing(&e);
            return Self { lock: None };
        }
        let lock = match receiver.recv_timeout(timeout) {
            Ok(Ok(fd)) => Some(fd),
            Ok(Err(e)) => {
                report_missing(&e);
                None
            }
            Err(e) => {
                report_missing(&format!("no answer from logind: {e}"));
                None
            }
        };
        Self { lock }
    }
}

/// Log a refused lock, once per run: the queue asks again every second, and on a system
/// without logind the answer never changes.
fn report_missing(error: &dyn std::fmt::Display) {
    static REPORTED: Once = Once::new();
    REPORTED.call_once(|| tracing::warn!(%error, "system wake lock not acquired"));
}

impl Default for SystemWakeLock {
    fn default() -> Self {
        Self::acquire()
    }
}

/// Ask logind for an inhibitor lock. The lock belongs to the returned descriptor, not to the
/// bus connection, which is closed on return.
fn inhibit() -> zbus::Result<OwnedFd> {
    let connection = zbus::blocking::Connection::system()?;
    let reply = connection.call_method(
        Some("org.freedesktop.login1"),
        "/org/freedesktop/login1",
        Some("org.freedesktop.login1.Manager"),
        "Inhibit",
        &(WHAT, WHO, WHY, MODE),
    )?;
    let fd: zbus::zvariant::OwnedFd = reply.body().deserialize()?;
    Ok(fd.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn some_fd() -> OwnedFd {
        std::fs::File::open("/dev/null").unwrap().into()
    }

    /// Lines of `systemd-inhibit --list` that show a lock of this process.
    fn own_locks() -> Vec<String> {
        let output = std::process::Command::new("systemd-inhibit")
            .args(["--list", "--no-pager", "--no-legend"])
            .output()
            .expect("run systemd-inhibit");
        assert!(output.status.success(), "{output:?}");
        let pid = std::process::id().to_string();
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter(|line| line.contains(WHY) && line.split_whitespace().any(|w| w == pid))
            .map(str::to_owned)
            .collect()
    }

    #[test]
    fn a_granted_request_is_active() {
        let lock = SystemWakeLock::from_request(|| Ok(some_fd()), ANSWER_TIMEOUT);
        assert!(lock.is_active());
    }

    #[test]
    fn a_refused_request_is_inactive() {
        let lock = SystemWakeLock::from_request(
            || Err(zbus::Error::Failure("no system bus".into())),
            ANSWER_TIMEOUT,
        );
        assert!(!lock.is_active());
    }

    #[test]
    fn a_silent_system_is_not_waited_for() {
        let (release, blocked) = mpsc::channel::<()>();
        let lock = SystemWakeLock::from_request(
            move || {
                let _ = blocked.recv();
                Ok(some_fd())
            },
            Duration::from_millis(20),
        );
        assert!(!lock.is_active());
        drop(release);
    }

    #[test]
    #[ignore = "needs logind"]
    fn the_lock_is_listed_while_the_guard_lives() {
        let lock = SystemWakeLock::acquire();
        assert!(lock.is_active());
        let locks = own_locks();
        assert_eq!(locks.len(), 1, "{locks:?}");
        println!("{}", locks[0]);
        assert!(locks[0].contains(WHAT) && locks[0].contains(MODE));
        assert!(!locks[0].contains("idle"), "{}", locks[0]);
        drop(lock);
        assert_eq!(own_locks(), Vec::<String>::new());
    }
}
