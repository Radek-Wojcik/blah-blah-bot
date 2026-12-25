//! Audio sessions, the same on every platform: what a session is and how sessions are tied to
//! their applications. Listing and polling them belongs to the platform.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::detect::{resolve_app, AppSession, Flow, Level, ResolvedApp, SessionState};

pub use crate::platform::sessions::{list_sessions, list_sessions_with_capture, SessionMonitor};

/// One audio session.
#[derive(Debug, Clone, Serialize)]
pub struct SessionInfo {
    /// Process that owns the session (0 for the system sounds session).
    pub pid: u32,
    /// Parent of that process, when known. Record the topmost process of an application
    /// (the one whose parent is not the same program) to include its helper processes.
    pub parent_pid: Option<u32>,
    /// Executable name of the process.
    pub process: String,
    /// Display name set by the application.
    pub display_name: String,
    /// Session state (active, inactive, expired).
    pub state: String,
    /// Playback device the session lives on.
    pub device: String,
    /// Session volume 0.0 to 1.0 (process loopback is captured after this volume).
    pub volume: Option<f32>,
    pub muted: Option<bool>,
    /// Current peak level of the session, 0.0 to 1.0.
    pub peak: Option<f32>,
    /// Playback or microphone session.
    pub flow: Flow,
}

/// One session as the audio system reports it, before it is tied to an application.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct RawSession {
    pub pid: u32,
    pub flow: Flow,
    pub state: SessionState,
    pub peak: Level,
}

/// Longest parent chain whose processes are refreshed.
const CHAIN: usize = 8;
/// The application of a process is looked up again this often.
const APPS_EVERY: Duration = Duration::from_secs(300);

/// Ties sessions to applications. The application of a process is looked up once when its
/// session first appears, from a refresh of that process and its parents only; the answer is
/// kept until the session is gone.
pub(crate) struct AppResolver {
    sys: sysinfo::System,
    known: Vec<String>,
    own_pid: u32,
    apps: HashMap<u32, Option<ResolvedApp>>,
    apps_at: Instant,
}

impl AppResolver {
    pub fn new(known: Vec<String>) -> Self {
        Self {
            sys: sysinfo::System::new(),
            known,
            own_pid: std::process::id(),
            apps: HashMap::new(),
            apps_at: Instant::now(),
        }
    }

    /// Change the applications that session owners are mapped to.
    pub fn set_known(&mut self, known: Vec<String>) {
        if known != self.known {
            self.known = known;
            self.apps.clear();
        }
    }

    /// The sessions of one poll with their applications, without those of this process and
    /// the system sounds session.
    pub fn tie(&mut self, mut raw: Vec<RawSession>) -> Vec<AppSession> {
        raw.retain(|s| s.pid != 0 && s.pid != self.own_pid);
        if self.apps_at.elapsed() >= APPS_EVERY {
            self.apps.clear();
            self.apps_at = Instant::now();
        }
        let mut missing: Vec<u32> = raw
            .iter()
            .map(|s| s.pid)
            .filter(|p| !self.apps.contains_key(p))
            .collect();
        missing.sort_unstable();
        missing.dedup();
        if !missing.is_empty() {
            self.resolve(&missing);
        }
        // A pid that has no session now is looked up again when it comes back.
        self.apps.retain(|pid, _| raw.iter().any(|s| s.pid == *pid));

        let mut out: Vec<AppSession> = raw
            .iter()
            .filter_map(|s| {
                let app = self.apps.get(&s.pid)?.as_ref()?;
                Some(AppSession {
                    app: app.app.clone(),
                    pid: app.top_pid,
                    flow: s.flow,
                    state: s.state,
                    peak: s.peak,
                })
            })
            .collect();
        out.sort_by(|a, b| (&a.app, a.pid, a.flow).cmp(&(&b.app, b.pid, b.flow)));
        out
    }

    /// Refresh `pids` and, one level at a time, their parents; then map each pid.
    fn resolve(&mut self, pids: &[u32]) {
        let mut frontier: Vec<sysinfo::Pid> =
            pids.iter().map(|p| sysinfo::Pid::from_u32(*p)).collect();
        for _ in 0..CHAIN {
            if frontier.is_empty() {
                break;
            }
            self.sys.refresh_processes_specifics(
                sysinfo::ProcessesToUpdate::Some(&frontier),
                true,
                sysinfo::ProcessRefreshKind::nothing(),
            );
            let mut parents: Vec<sysinfo::Pid> = frontier
                .iter()
                .filter_map(|p| self.sys.process(*p).and_then(sysinfo::Process::parent))
                .collect();
            parents.sort();
            parents.dedup();
            frontier = parents;
        }
        let sys = &self.sys;
        let lookup = |pid: u32| {
            sys.process(sysinfo::Pid::from_u32(pid)).map(|p| {
                (
                    p.name().to_string_lossy().into_owned(),
                    p.parent().map(sysinfo::Pid::as_u32),
                )
            })
        };
        for pid in pids {
            let resolved = resolve_app(*pid, &self.known, lookup)
                .filter(|r| !crate::source_list::is_system_audio_host(&r.app));
            self.apps.insert(*pid, resolved);
        }
    }
}
