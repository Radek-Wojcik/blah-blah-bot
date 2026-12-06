//! Runs stages one at a time and records every transition.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;
use store::{JobRow, LlmKind, StageStatus, Store};

use crate::stage::{next_step, Next, Stage, STAGES};
use crate::worker::{confirmed_for_run, JobOptions};

/// Milliseconds since the Unix epoch.
pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[derive(Debug, thiserror::Error)]
pub enum QueueError {
    #[error(transparent)]
    Store(#[from] store::StoreError),
    #[error("internal lock poisoned")]
    Poisoned,
    #[error("no job for meeting {0}")]
    NoJob(String),
}

/// A stage ended in an error.
#[derive(Debug, Clone, thiserror::Error)]
#[error("{message}")]
pub struct RunError {
    pub message: String,
    /// The stage was stopped on request before it finished (not a failure of the stage).
    pub cancelled: bool,
}

impl RunError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            cancelled: false,
        }
    }

    /// The stage was interrupted through its cancel flag and left its work unfinished.
    pub fn cancelled() -> Self {
        Self {
            message: "the stage was stopped before it finished".into(),
            cancelled: true,
        }
    }
}

/// Executes one stage of one meeting. The implementation spawns the worker process and
/// returns when it has exited; it must leave no model process behind.
pub trait StageRunner: Send + Sync {
    fn run(&self, meeting_id: &str, stage: Stage) -> Result<(), RunError>;

    /// Run one stage with a cancellation flag. Implementations that spawn external processes
    /// should stop them cleanly when `cancel` becomes `true`.
    fn run_cancellable(
        &self,
        meeting_id: &str,
        stage: Stage,
        _cancel: &AtomicBool,
    ) -> Result<(), RunError> {
        self.run(meeting_id, stage)
    }
}

/// Clears the registered cancel flag when a step ends, on every path.
struct ActiveCancel<'a>(&'a Mutex<Option<(String, Arc<AtomicBool>)>>);

impl Drop for ActiveCancel<'_> {
    fn drop(&mut self) {
        if let Ok(mut active) = self.0.lock() {
            *active = None;
        }
    }
}

/// Marks a job as starting its step (between planning and taking the run lock), so a preempt
/// that arrives in that window is not lost. On drop it clears the mark and any preempt entry
/// of that job that nobody consumed, so a stale request cannot hit a later stage.
struct StartingMark<'a> {
    starting: &'a Mutex<Option<String>>,
    preempt: &'a Mutex<HashSet<String>>,
    meeting_id: &'a str,
    handed_off: bool,
}

impl StartingMark<'_> {
    /// Marks that ownership of cancellation/preemption tracking has been handed off to
    /// `active_cancel` (and `starting` was already cleared under `active_cancel`).
    fn mark_handed_off(&mut self) {
        self.handed_off = true;
    }
}

impl Drop for StartingMark<'_> {
    fn drop(&mut self) {
        if self.handed_off {
            return;
        }
        if let Ok(mut s) = self.starting.lock() {
            if s.as_deref() == Some(self.meeting_id) {
                *s = None;
            }
        }
        if let Ok(mut p) = self.preempt.lock() {
            p.remove(self.meeting_id);
        }
    }
}

/// Answer of the GPU gate for one stage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GateDecision {
    Go,
    /// The stage must wait; the text is shown to the user.
    Wait(String),
    /// The stage waits for a short idle period that counts down (shown with a live counter).
    /// The driver polls more often while a job is in this state.
    Countdown(String),
}

/// Decides whether a GPU stage may start now. Evaluated between stages, never during one.
pub trait GpuGate: Send + Sync {
    fn check(&self, stage: Stage) -> GateDecision;
}

/// Options for stepping or driving a job.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DriveOptions {
    /// When true, bypass any future `scheduled_unix_ms` and the `GpuGate` check so the user's
    /// "Force process" action starts the job immediately even when the GPU is busy.
    pub force_gpu: bool,
    /// Current timestamp (Unix ms) to compare against `scheduled_unix_ms`; `None` uses
    /// [`now_ms`].
    pub now_unix_ms: Option<i64>,
}

/// Result of one [`Supervisor::step`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum StepOutcome {
    /// A stage ran to completion.
    Ran { stage: Stage },
    /// A stage ran and failed; the job is blocked until retried.
    Failed { stage: Stage, error: String },
    /// The GPU is not available for this stage yet. `countdown` is true while a short idle
    /// period counts down; the driver then polls every second.
    Waiting {
        stage: Stage,
        reason: String,
        countdown: bool,
    },
    /// The job is scheduled for a future timestamp and will not start yet.
    Scheduled {
        meeting_id: String,
        scheduled_unix_ms: i64,
    },
    /// A running stage was cleanly interrupted so a forced job can run immediately; the
    /// interrupted stage was reset to `Pending` and will resume later without data loss.
    Preempted { stage: Stage },
    /// The job is paused by the user; completed stages are preserved and the interrupted stage
    /// (if any) was reset to `Pending` until resumed.
    Paused { stage: Stage },
    /// Another stage is running; only one model process may exist.
    Busy,
    /// The job is blocked by an earlier failure.
    Blocked { stage: Stage },
    /// Every stage is done.
    Finished,
}

/// Notification for the UI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum QueueEvent {
    StageStarted {
        meeting_id: String,
        stage: Stage,
    },
    StageDone {
        meeting_id: String,
        stage: Stage,
    },
    StageFailed {
        meeting_id: String,
        stage: Stage,
        error: String,
    },
    Waiting {
        meeting_id: String,
        stage: Stage,
        reason: String,
    },
    Finished {
        meeting_id: String,
    },
}

type Listener = Box<dyn Fn(&QueueEvent) + Send + Sync>;

/// What to do with a stage before it is started, decided from the store.
enum Plan {
    /// Run it; the kind is the language-model backend of the job, which decides whether the
    /// stage needs the GPU.
    Run(Option<LlmKind>),
    /// Nothing to do for this meeting: mark the stage done with this note.
    Skip(String),
    /// Must not run: fail the stage with this message.
    Refuse(String),
}

pub struct Supervisor {
    store: Arc<Mutex<Store>>,
    runner: Arc<dyn StageRunner>,
    gate: Arc<dyn GpuGate>,
    /// Held while a stage runs: at most one worker, hence one model process, at a time.
    running: Mutex<()>,
    /// Cancel flag of the currently executing `(meeting_id, cancel)` stage, if any.
    active_cancel: Mutex<Option<(String, Arc<AtomicBool>)>>,
    /// Meetings whose abort was requested; a stage about to start checks it before running.
    cancel_requested: Mutex<HashSet<String>>,
    /// Meetings whose currently running stage was preempted by a forced job and should be
    /// cleanly re-queued (reset to `Pending`) instead of aborted.
    preempt_requested: Mutex<HashSet<String>>,
    /// Meetings whose currently running stage was paused by the user and should be cleanly
    /// interrupted (reset to `Pending`) while keeping finished stages intact.
    pause_requested: Mutex<HashSet<String>>,
    /// Meeting whose step is starting but does not hold the run lock yet.
    starting: Mutex<Option<String>>,
    /// Per-meeting locks serializing `pause_job` and `resume_job` so concurrent requests on
    /// the same meeting cannot interleave across the `running` wait.
    meeting_ops: Mutex<HashMap<String, Arc<Mutex<()>>>>,
    /// Why each job is waiting, for the queue screen.
    waiting: Mutex<HashMap<String, String>>,
    /// Jobs explicitly forced by the user to bypass schedule and GPU guard checks, mapped to a
    /// monotonic priority sequence (higher = forced more recently).
    forced: Mutex<HashMap<String, u64>>,
    force_seq: AtomicU64,
    listener: Mutex<Option<Listener>>,
    /// A stage that crashed this many times in a row is marked failed instead of retried.
    max_attempts: u32,
}

impl Supervisor {
    pub fn new(
        store: Arc<Mutex<Store>>,
        runner: Arc<dyn StageRunner>,
        gate: Arc<dyn GpuGate>,
        max_attempts: u32,
    ) -> Self {
        Self {
            store,
            runner,
            gate,
            running: Mutex::new(()),
            active_cancel: Mutex::new(None),
            cancel_requested: Mutex::new(HashSet::new()),
            preempt_requested: Mutex::new(HashSet::new()),
            pause_requested: Mutex::new(HashSet::new()),
            starting: Mutex::new(None),
            meeting_ops: Mutex::new(HashMap::new()),
            waiting: Mutex::new(HashMap::new()),
            forced: Mutex::new(HashMap::new()),
            force_seq: AtomicU64::new(1),
            listener: Mutex::new(None),
            max_attempts,
        }
    }

    pub fn set_listener(&self, listener: impl Fn(&QueueEvent) + Send + Sync + 'static) {
        if let Ok(mut l) = self.listener.lock() {
            *l = Some(Box::new(listener));
        }
    }

    fn emit(&self, event: QueueEvent) {
        if let Ok(l) = self.listener.lock() {
            if let Some(f) = l.as_ref() {
                f(&event);
            }
        }
    }

    fn store(&self) -> Result<MutexGuard<'_, Store>, QueueError> {
        self.store.lock().map_err(|_| QueueError::Poisoned)
    }

    fn meeting_op_lock(&self, meeting_id: &str) -> Result<Arc<Mutex<()>>, QueueError> {
        let mut map = self.meeting_ops.lock().map_err(|_| QueueError::Poisoned)?;
        Ok(map
            .entry(meeting_id.to_string())
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone())
    }

    /// Whether a stage for `meeting_id` is currently executing and has not been signalled to
    /// stop (used to drop trailing progress lines after cancel/pause).
    pub fn is_stage_active(&self, meeting_id: &str) -> bool {
        self.active_cancel.lock().ok().is_some_and(|active| {
            active
                .as_ref()
                .is_some_and(|(id, flag)| id == meeting_id && !flag.load(Ordering::SeqCst))
        })
    }

    /// Create a job for a meeting. Returns whether a new job was created (an existing job
    /// is left alone).
    pub fn enqueue(&self, meeting_id: &str, options: &str) -> Result<bool, QueueError> {
        let names: Vec<&str> = STAGES.iter().map(|s| s.as_str()).collect();
        Ok(self
            .store()?
            .create_job(meeting_id, &names, options, now_ms())?)
    }

    /// Create or update a job's schedule timestamp (Unix ms).
    pub fn set_schedule(
        &self,
        meeting_id: &str,
        scheduled_unix_ms: Option<i64>,
    ) -> Result<bool, QueueError> {
        if scheduled_unix_ms.is_some() {
            self.clear_force(meeting_id);
        }
        Ok(self
            .store()?
            .set_job_schedule(meeting_id, scheduled_unix_ms)?)
    }

    /// Mark a job as forced so it bypasses any future `scheduled_unix_ms` and the `GpuGate`.
    pub fn force_job(&self, meeting_id: &str) {
        let seq = self.force_seq.fetch_add(1, Ordering::SeqCst);
        if let Ok(mut f) = self.forced.lock() {
            f.insert(meeting_id.to_string(), seq);
        }
        if let Ok(store) = self.store() {
            let _ = store.set_job_schedule(meeting_id, None);
        }
    }

    /// Interrupt any currently running stage belonging to a different meeting so that
    /// `target_meeting_id` can start immediately. The interrupted stage is cleanly reset to
    /// `Pending` once its worker exits, preserving all completed stages and partial work.
    /// Returns the meeting id that was signalled, if any.
    pub fn preempt_other(&self, target_meeting_id: &str) -> Option<String> {
        let active = self.active_cancel.lock().ok()?;
        let Some((active_id, flag)) = active.as_ref() else {
            // No stage runs yet. A step of another meeting may be starting (planning, before
            // the run lock): remember the request, the step honours it before it runs.
            let starting = self.starting.lock().ok()?.clone()?;
            if starting == target_meeting_id {
                return None;
            }
            self.preempt_requested.lock().ok()?.insert(starting.clone());
            return Some(starting);
        };
        if active_id == target_meeting_id {
            return None;
        }
        let preempted = active_id.clone();
        if let Ok(mut p) = self.preempt_requested.lock() {
            p.insert(preempted.clone());
        }
        flag.store(true, Ordering::SeqCst);
        Some(preempted)
    }

    /// Force `meeting_id` to the front of the queue and immediately preempt any other meeting
    /// currently running a stage. Returns the preempted meeting id, if any.
    pub fn force_and_preempt(&self, meeting_id: &str) -> Option<String> {
        self.force_job(meeting_id);
        self.preempt_other(meeting_id)
    }

    /// Clear the forced flag for a job.
    pub fn clear_force(&self, meeting_id: &str) {
        if let Ok(mut f) = self.forced.lock() {
            f.remove(meeting_id);
        }
    }

    /// Monotonic force priority for `meeting_id` (`0` = not forced; higher = forced more
    /// recently).
    pub fn force_priority(&self, meeting_id: &str) -> u64 {
        self.forced
            .lock()
            .ok()
            .and_then(|f| f.get(meeting_id).copied())
            .unwrap_or(0)
    }

    /// Whether a job is currently marked as forced.
    pub fn is_forced(&self, meeting_id: &str) -> bool {
        self.force_priority(meeting_id) > 0
    }

    /// Remove a queued job that has not started any stage yet. Returns `Ok(true)` if removed,
    /// `Ok(false)` if no job existed or if any stage has already started/finished.
    pub fn remove_queued_job(&self, meeting_id: &str) -> Result<bool, QueueError> {
        let store = self.store()?;
        let Some(job) = store.get_job(meeting_id)? else {
            return Ok(false);
        };
        let started = job.stages.iter().any(|s| s.status != StageStatus::Pending);
        if started {
            return Ok(false);
        }
        let deleted = store.delete_job(meeting_id)?;
        drop(store);
        self.set_waiting(meeting_id, None);
        self.clear_force(meeting_id);
        Ok(deleted)
    }

    /// Safely abort a job (running, waiting, or queued) and remove it from the queue.
    /// If a stage of `meeting_id` is currently running, signals cancellation and waits until
    /// the stage exits cleanly before removing the job from the store.
    pub fn abort_job(&self, meeting_id: &str) -> Result<bool, QueueError> {
        // Record the request first: a stage that is just starting (it holds `running` but has
        // not registered its cancel flag yet) sees it and does not run.
        if let Ok(mut requested) = self.cancel_requested.lock() {
            requested.insert(meeting_id.to_string());
        }
        let stage_of_this_meeting = {
            let active = self
                .active_cancel
                .lock()
                .map_err(|_| QueueError::Poisoned)?;
            if let Some((active_id, flag)) = active.as_ref() {
                if active_id == meeting_id {
                    flag.store(true, Ordering::SeqCst);
                    true
                } else {
                    false
                }
            } else {
                self.starting.lock().ok().and_then(|s| s.clone()).as_deref() == Some(meeting_id)
            }
        };
        // Only a stage of this very meeting is waited for; a stage of another meeting must
        // not block the abort.
        let deleted = if stage_of_this_meeting {
            let _guard = self.running.lock().map_err(|_| QueueError::Poisoned)?;
            self.store()?.delete_job(meeting_id)?
        } else {
            self.store()?.delete_job(meeting_id)?
        };
        if let Ok(mut requested) = self.cancel_requested.lock() {
            requested.remove(meeting_id);
        }
        if let Ok(mut preempted) = self.preempt_requested.lock() {
            preempted.remove(meeting_id);
        }
        if let Ok(mut paused) = self.pause_requested.lock() {
            paused.remove(meeting_id);
        }
        self.set_waiting(meeting_id, None);
        self.clear_force(meeting_id);
        if let Ok(mut ops) = self.meeting_ops.lock() {
            if ops
                .get(meeting_id)
                .is_some_and(|l| Arc::strong_count(l) == 1)
            {
                ops.remove(meeting_id);
            }
        }
        Ok(deleted)
    }

    /// Pause a job (running, waiting, or queued). If a stage of `meeting_id` is currently
    /// running, signals cooperative cancellation (reusing the cancel path) and waits until the
    /// worker exits cleanly; completed stages stay `Done` and the interrupted stage is reset to
    /// `Pending` without consuming an attempt. Returns `Err(QueueError::NoJob)` when no job
    /// exists (including if cancelled while waiting), and `Ok(false)` when the job is already
    /// finished or failed.
    pub fn pause_job(&self, meeting_id: &str) -> Result<bool, QueueError> {
        let op_lock = self.meeting_op_lock(meeting_id)?;
        let _op_guard = op_lock.lock().map_err(|_| QueueError::Poisoned)?;
        {
            let store = self.store()?;
            let job = store
                .get_job(meeting_id)?
                .ok_or_else(|| QueueError::NoJob(meeting_id.to_string()))?;
            if matches!(next_step(&job), Next::Finished | Next::Failed { .. }) {
                return Ok(false);
            }
            store.set_job_paused(meeting_id, true, now_ms())?;
        }
        if let Ok(mut requested) = self.pause_requested.lock() {
            requested.insert(meeting_id.to_string());
        }
        let stage_of_this_meeting = {
            let active = self
                .active_cancel
                .lock()
                .map_err(|_| QueueError::Poisoned)?;
            if let Some((active_id, flag)) = active.as_ref() {
                if active_id == meeting_id {
                    flag.store(true, Ordering::SeqCst);
                    true
                } else {
                    false
                }
            } else {
                self.starting.lock().ok().and_then(|s| s.clone()).as_deref() == Some(meeting_id)
            }
        };
        if stage_of_this_meeting {
            let _guard = self.running.lock().map_err(|_| QueueError::Poisoned)?;
        }
        if let Ok(mut requested) = self.pause_requested.lock() {
            requested.remove(meeting_id);
        }
        if let Ok(mut preempted) = self.preempt_requested.lock() {
            preempted.remove(meeting_id);
        }
        self.set_waiting(meeting_id, None);
        self.clear_force(meeting_id);
        // Re-verify the job after releasing `running`: it may have been cancelled, finished, or
        // failed while we were waiting for the worker to exit.
        let store = self.store()?;
        let job = store
            .get_job(meeting_id)?
            .ok_or_else(|| QueueError::NoJob(meeting_id.to_string()))?;
        if matches!(next_step(&job), Next::Finished | Next::Failed { .. }) {
            if job.paused {
                store.set_job_paused(meeting_id, false, now_ms())?;
            }
            return Ok(false);
        }
        Ok(true)
    }

    /// Resume a paused job so it re-enters the active queue, continuing from its first
    /// unfinished stage. Returns `Err(QueueError::NoJob)` when no job exists, and `Ok(false)`
    /// when the job is not paused or is already finished/failed.
    pub fn resume_job(&self, meeting_id: &str) -> Result<bool, QueueError> {
        let op_lock = self.meeting_op_lock(meeting_id)?;
        let _op_guard = op_lock.lock().map_err(|_| QueueError::Poisoned)?;
        let store = self.store()?;
        let job = store
            .get_job(meeting_id)?
            .ok_or_else(|| QueueError::NoJob(meeting_id.to_string()))?;
        if !job.paused || matches!(next_step(&job), Next::Finished | Next::Failed { .. }) {
            return Ok(false);
        }
        store.set_job_paused(meeting_id, false, now_ms())?;
        store.set_job_schedule(meeting_id, None)?;
        Ok(true)
    }

    /// Run after a start: stages left `running` by a crash go back to pending, unless they
    /// already crashed `max_attempts` times, in which case they are marked failed so a
    /// crash loop cannot run forever. Returns the affected `(meeting, stage)` pairs.
    pub fn recover(&self) -> Result<Vec<(String, Stage)>, QueueError> {
        let store = self.store()?;
        let mut out = Vec::new();
        for (meeting_id, name) in store.reset_running_stages()? {
            let Some(stage) = Stage::parse(&name) else {
                continue;
            };
            let attempts = store
                .get_job(&meeting_id)?
                .and_then(|j| j.stages.into_iter().find(|s| s.stage == name))
                .map(|s| s.attempts)
                .unwrap_or(0);
            if attempts >= self.max_attempts {
                store.set_stage_status(
                    &meeting_id,
                    &name,
                    StageStatus::Failed,
                    Some("the worker stopped unexpectedly too many times"),
                    now_ms(),
                )?;
            }
            out.push((meeting_id, stage));
        }
        Ok(out)
    }

    /// Put a failed stage back to pending so the job can continue from it.
    pub fn retry(&self, meeting_id: &str) -> Result<(), QueueError> {
        let store = self.store()?;
        let job = store
            .get_job(meeting_id)?
            .ok_or_else(|| QueueError::NoJob(meeting_id.to_string()))?;
        for s in job
            .stages
            .iter()
            .filter(|s| s.status == StageStatus::Failed)
        {
            store.set_stage_status(meeting_id, &s.stage, StageStatus::Pending, None, now_ms())?;
        }
        Ok(())
    }

    /// Reason the job is waiting, when it is.
    pub fn waiting_reason(&self, meeting_id: &str) -> Option<String> {
        self.waiting.lock().ok()?.get(meeting_id).cloned()
    }

    /// Clear any recorded waiting reason for a job (used when a job is queued behind the head).
    pub fn clear_waiting(&self, meeting_id: &str) {
        self.set_waiting(meeting_id, None);
    }

    fn set_waiting(&self, meeting_id: &str, reason: Option<String>) {
        if let Ok(mut w) = self.waiting.lock() {
            match reason {
                Some(r) => w.insert(meeting_id.to_string(), r),
                None => w.remove(meeting_id),
            };
        }
    }

    /// Decide what to do with `stage`. The language-model stages (`extract`, `reduce`) need a
    /// backend chosen in the job options and a cycle on the meeting; without either they are
    /// skipped, so old jobs and meetings without a cycle still finish. A cloud backend runs
    /// only when the store holds the user's confirmation for it (the worker refuses too).
    fn plan(&self, meeting_id: &str, job: &JobRow, stage: Stage) -> Result<Plan, QueueError> {
        let options = JobOptions::from_json(&job.options);
        let kind = options.llm.as_ref().map(|l| l.kind);
        if stage == Stage::Vision && options.skip_vision {
            return Ok(Plan::Skip("screenshot analysis is turned off".into()));
        }
        if !stage.uses_llm() {
            return Ok(Plan::Run(kind));
        }
        let Some(llm) = options.llm.as_ref() else {
            return Ok(Plan::Skip(
                "no language model backend was chosen for this meeting".into(),
            ));
        };
        let store = self.store()?;
        let settings = store.get_report_settings(meeting_id)?.unwrap_or_default();
        if settings.cycle_id.is_none() {
            return Ok(Plan::Skip("the meeting has no project".into()));
        }
        if llm.kind == LlmKind::Cloud
            && !confirmed_for_run(llm, store.get_llm_choice(meeting_id)?.as_ref())
        {
            return Ok(Plan::Refuse(
                "the cloud language model was not confirmed for this meeting".into(),
            ));
        }
        Ok(Plan::Run(kind))
    }

    /// Run at most one stage of the job.
    pub fn step(&self, meeting_id: &str) -> Result<StepOutcome, QueueError> {
        self.step_with(meeting_id, DriveOptions::default())
    }

    /// Run at most one stage of the job with explicit [`DriveOptions`].
    pub fn step_with(
        &self,
        meeting_id: &str,
        opts: DriveOptions,
    ) -> Result<StepOutcome, QueueError> {
        let job = self
            .store()?
            .get_job(meeting_id)?
            .ok_or_else(|| QueueError::NoJob(meeting_id.to_string()))?;
        let stage = match next_step(&job) {
            Next::Finished => {
                self.set_waiting(meeting_id, None);
                self.clear_force(meeting_id);
                return Ok(StepOutcome::Finished);
            }
            Next::Failed { stage } => return Ok(StepOutcome::Blocked { stage }),
            Next::Run { stage } => stage,
        };

        if job.paused {
            self.set_waiting(meeting_id, None);
            return Ok(StepOutcome::Paused { stage });
        }

        let forced = opts.force_gpu || self.is_forced(meeting_id);
        let now = opts.now_unix_ms.unwrap_or_else(now_ms);
        let clear_schedule = if let Some(scheduled_unix_ms) = job.scheduled_unix_ms {
            if scheduled_unix_ms > now && !forced {
                self.set_waiting(meeting_id, None);
                return Ok(StepOutcome::Scheduled {
                    meeting_id: meeting_id.to_string(),
                    scheduled_unix_ms,
                });
            }
            true
        } else {
            false
        };

        if let Ok(mut s) = self.starting.lock() {
            *s = Some(meeting_id.to_string());
        }
        let mut starting_mark = StartingMark {
            starting: &self.starting,
            preempt: &self.preempt_requested,
            meeting_id,
            handed_off: false,
        };
        let kind = match self.plan(meeting_id, &job, stage)? {
            Plan::Run(kind) => kind,
            Plan::Skip(note) => {
                self.set_waiting(meeting_id, None);
                let store = self.store()?;
                if clear_schedule {
                    store.set_job_schedule(meeting_id, None)?;
                }
                store.mark_stage_skipped(meeting_id, stage.as_str(), &note, now_ms())?;
                drop(store);
                self.emit(QueueEvent::StageDone {
                    meeting_id: meeting_id.to_string(),
                    stage,
                });
                return Ok(StepOutcome::Ran { stage });
            }
            Plan::Refuse(error) => {
                self.set_waiting(meeting_id, None);
                self.store()?.set_stage_status(
                    meeting_id,
                    stage.as_str(),
                    StageStatus::Failed,
                    Some(&error),
                    now_ms(),
                )?;
                self.emit(QueueEvent::StageFailed {
                    meeting_id: meeting_id.to_string(),
                    stage,
                    error: error.clone(),
                });
                return Ok(StepOutcome::Failed { stage, error });
            }
        };

        let Ok(_guard) = self.running.try_lock() else {
            return Ok(StepOutcome::Busy);
        };
        // Register the cancel flag before clearing `starting` and before checking any pending
        // cancel/pause/preempt state, so no concurrent request can slip through the hand-off.
        let cancel = Arc::new(AtomicBool::new(false));
        {
            let mut active = self
                .active_cancel
                .lock()
                .map_err(|_| QueueError::Poisoned)?;
            *active = Some((meeting_id.to_string(), cancel.clone()));
            if let Ok(mut s) = self.starting.lock() {
                if s.as_deref() == Some(meeting_id) {
                    *s = None;
                }
            }
            starting_mark.mark_handed_off();
        }
        let _active = ActiveCancel(&self.active_cancel);
        let abort_pending = self
            .cancel_requested
            .lock()
            .map(|r| r.contains(meeting_id))
            .unwrap_or(false);
        if abort_pending {
            return Ok(StepOutcome::Waiting {
                stage,
                reason: "Aborted".into(),
                countdown: false,
            });
        }
        let pause_pending = self
            .pause_requested
            .lock()
            .map(|mut p| p.remove(meeting_id))
            .unwrap_or(false);
        if pause_pending {
            return Ok(StepOutcome::Paused { stage });
        }
        let preempt_pending = self
            .preempt_requested
            .lock()
            .map(|mut p| p.remove(meeting_id))
            .unwrap_or(false);
        if preempt_pending {
            return Ok(StepOutcome::Preempted { stage });
        }

        // Re-check persisted job state after taking `running` and installing `active_cancel`,
        // closing the TOCTOU window where pause/cancel completed before `starting` was set.
        {
            let store = self.store()?;
            let Some(fresh_job) = store.get_job(meeting_id)? else {
                return Ok(StepOutcome::Waiting {
                    stage,
                    reason: "Aborted".into(),
                    countdown: false,
                });
            };
            match next_step(&fresh_job) {
                Next::Finished => {
                    drop(store);
                    self.set_waiting(meeting_id, None);
                    self.clear_force(meeting_id);
                    return Ok(StepOutcome::Finished);
                }
                Next::Failed { stage } => return Ok(StepOutcome::Blocked { stage }),
                Next::Run { .. } => {}
            }
            if fresh_job.paused {
                drop(store);
                self.set_waiting(meeting_id, None);
                return Ok(StepOutcome::Paused { stage });
            }
        }

        if !forced && stage.needs_gpu(kind) {
            let blocked = match self.gate.check(stage) {
                GateDecision::Go => None,
                GateDecision::Wait(reason) => Some((reason, false)),
                GateDecision::Countdown(reason) => Some((reason, true)),
            };
            if let Some((reason, countdown)) = blocked {
                self.set_waiting(meeting_id, Some(reason.clone()));
                self.emit(QueueEvent::Waiting {
                    meeting_id: meeting_id.to_string(),
                    stage,
                    reason: reason.clone(),
                });
                return Ok(StepOutcome::Waiting {
                    stage,
                    reason,
                    countdown,
                });
            }
        }

        // A cancel/pause/preempt may have arrived while we checked the store or GPU gate.
        if cancel.load(Ordering::SeqCst) {
            let was_aborted = self
                .cancel_requested
                .lock()
                .map(|r| r.contains(meeting_id))
                .unwrap_or(false);
            if was_aborted {
                return Ok(StepOutcome::Waiting {
                    stage,
                    reason: "Aborted".into(),
                    countdown: false,
                });
            }
            let was_paused = self
                .pause_requested
                .lock()
                .map(|mut p| p.remove(meeting_id))
                .unwrap_or(false);
            if was_paused {
                self.set_waiting(meeting_id, None);
                return Ok(StepOutcome::Paused { stage });
            }
            let was_preempted = self
                .preempt_requested
                .lock()
                .map(|mut p| p.remove(meeting_id))
                .unwrap_or(false);
            if was_preempted {
                self.set_waiting(meeting_id, None);
                return Ok(StepOutcome::Preempted { stage });
            }
            return Ok(StepOutcome::Waiting {
                stage,
                reason: "Aborted".into(),
                countdown: false,
            });
        }
        self.set_waiting(meeting_id, None);

        {
            let store = self.store()?;
            if clear_schedule {
                store.set_job_schedule(meeting_id, None)?;
            }
            store.set_stage_status(
                meeting_id,
                stage.as_str(),
                StageStatus::Running,
                None,
                now_ms(),
            )?;
        }
        self.emit(QueueEvent::StageStarted {
            meeting_id: meeting_id.to_string(),
            stage,
        });

        tracing::info!(
            meeting = meeting_id,
            stage = stage.as_str(),
            "stage started"
        );
        // A panic in the runner must not leave the stage `running` for good: it ends the
        // stage as failed. Its text can hold anything the stage was handling, so only the
        // fact is recorded (the panic hook logs where it happened).
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.runner.run_cancellable(meeting_id, stage, &cancel)
        }))
        .unwrap_or_else(|_| {
            Err(RunError::new(
                "an internal error stopped this stage; retry it, and report it if it keeps happening",
            ))
        });
        if cancel.load(Ordering::SeqCst) {
            let was_preempted = self
                .preempt_requested
                .lock()
                .map(|mut p| p.remove(meeting_id))
                .unwrap_or(false);
            let was_paused = self
                .pause_requested
                .lock()
                .map(|mut p| p.remove(meeting_id))
                .unwrap_or(false);
            let was_aborted = self
                .cancel_requested
                .lock()
                .map(|r| r.contains(meeting_id))
                .unwrap_or(false);
            if (was_preempted || was_paused) && !was_aborted {
                let outcome = if was_paused {
                    StepOutcome::Paused { stage }
                } else {
                    StepOutcome::Preempted { stage }
                };
                if result.is_ok() {
                    // The stage finished just as the request landed: keep the finished work.
                    let finished = {
                        let store = self.store()?;
                        store.set_stage_status(
                            meeting_id,
                            stage.as_str(),
                            StageStatus::Done,
                            None,
                            now_ms(),
                        )?;
                        let is_done = store
                            .get_job(meeting_id)?
                            .is_some_and(|j| matches!(next_step(&j), Next::Finished));
                        if is_done {
                            store.set_job_paused(meeting_id, false, now_ms())?;
                        }
                        is_done
                    };
                    self.emit(QueueEvent::StageDone {
                        meeting_id: meeting_id.to_string(),
                        stage,
                    });
                    if finished {
                        self.set_waiting(meeting_id, None);
                        self.clear_force(meeting_id);
                        return Ok(StepOutcome::Ran { stage });
                    }
                    return Ok(outcome);
                }
                tracing::info!(
                    meeting = meeting_id,
                    stage = stage.as_str(),
                    paused = was_paused,
                    "stage interrupted cleanly; resetting stage to pending"
                );
                let store = self.store()?;
                store.set_stage_status(
                    meeting_id,
                    stage.as_str(),
                    StageStatus::Pending,
                    None,
                    now_ms(),
                )?;
                // An interruption on purpose is not a crash: give the attempt back.
                store.release_attempt(meeting_id, stage.as_str())?;
                drop(store);
                self.set_waiting(meeting_id, None);
                return Ok(outcome);
            }
            tracing::info!(
                meeting = meeting_id,
                stage = stage.as_str(),
                "stage aborted by request"
            );
            return Ok(StepOutcome::Waiting {
                stage,
                reason: "Aborted".into(),
                countdown: false,
            });
        }
        match result {
            Ok(()) => {
                self.store()?.set_stage_status(
                    meeting_id,
                    stage.as_str(),
                    StageStatus::Done,
                    None,
                    now_ms(),
                )?;
                self.emit(QueueEvent::StageDone {
                    meeting_id: meeting_id.to_string(),
                    stage,
                });
                Ok(StepOutcome::Ran { stage })
            }
            Err(e) => {
                self.store()?.set_stage_status(
                    meeting_id,
                    stage.as_str(),
                    StageStatus::Failed,
                    Some(&e.message),
                    now_ms(),
                )?;
                self.emit(QueueEvent::StageFailed {
                    meeting_id: meeting_id.to_string(),
                    stage,
                    error: e.message.clone(),
                });
                Ok(StepOutcome::Failed {
                    stage,
                    error: e.message,
                })
            }
        }
    }

    /// Step until the job finishes, fails or has to wait. The caller decides when to try
    /// again after a wait.
    pub fn drive(&self, meeting_id: &str) -> Result<StepOutcome, QueueError> {
        self.drive_with(meeting_id, DriveOptions::default())
    }

    /// Step with [`DriveOptions`] until the job finishes, fails, is scheduled or has to wait.
    pub fn drive_with(
        &self,
        meeting_id: &str,
        opts: DriveOptions,
    ) -> Result<StepOutcome, QueueError> {
        loop {
            match self.step_with(meeting_id, opts)? {
                StepOutcome::Ran { .. } => continue,
                StepOutcome::Finished => {
                    self.emit(QueueEvent::Finished {
                        meeting_id: meeting_id.to_string(),
                    });
                    return Ok(StepOutcome::Finished);
                }
                other => return Ok(other),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::worker::LlmOptions;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use store::{Meeting, MeetingState};

    struct Recording {
        calls: Mutex<Vec<Stage>>,
        fail_on: Mutex<Option<Stage>>,
    }

    impl Recording {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                calls: Mutex::new(Vec::new()),
                fail_on: Mutex::new(None),
            })
        }
    }

    impl StageRunner for Recording {
        fn run(&self, _meeting_id: &str, stage: Stage) -> Result<(), RunError> {
            self.calls.lock().unwrap().push(stage);
            if *self.fail_on.lock().unwrap() == Some(stage) {
                return Err(RunError::new("boom"));
            }
            Ok(())
        }
    }

    struct Gate(AtomicBool);

    impl GpuGate for Gate {
        fn check(&self, _stage: Stage) -> GateDecision {
            if self.0.load(Ordering::SeqCst) {
                GateDecision::Go
            } else {
                GateDecision::Wait("GPU busy".into())
            }
        }
    }

    /// Options that choose a backend for the language-model stages.
    fn llm_options(kind: LlmKind) -> String {
        serde_json::to_string(&JobOptions {
            llm: Some(LlmOptions {
                kind,
                model_path: None,
                ctx: None,
                base_url: Some("https://api.example.com/v1".into()),
                model: None,
                // A claim in the stored options counts for nothing.
                cloud_confirmed: true,
            }),
            ..JobOptions::default()
        })
        .unwrap()
    }

    /// A gate that records which stages it was asked about.
    struct Spy(Mutex<Vec<Stage>>);

    impl GpuGate for Spy {
        fn check(&self, stage: Stage) -> GateDecision {
            self.0.lock().unwrap().push(stage);
            GateDecision::Go
        }
    }

    fn setup_with(options: &str, cycle: Option<&str>) -> (Supervisor, Arc<Recording>, Arc<Spy>) {
        let store = Store::open_in_memory().unwrap();
        store
            .create_meeting(&Meeting {
                id: "m1".into(),
                title: "t".into(),
                started_unix_ms: 1,
                duration_ms: None,
                state: MeetingState::Stopped,
                dir: "m1".into(),
            })
            .unwrap();
        store
            .set_report_settings(
                "m1",
                &store::ReportSettings {
                    cycle_id: cycle.map(str::to_string),
                    ..Default::default()
                },
            )
            .unwrap();
        let runner = Recording::new();
        let gate = Arc::new(Spy(Mutex::new(Vec::new())));
        let sup = Supervisor::new(Arc::new(Mutex::new(store)), runner.clone(), gate.clone(), 3);
        sup.enqueue("m1", options).unwrap();
        (sup, runner, gate)
    }

    fn stage_row(sup: &Supervisor, stage: Stage) -> store::StageRow {
        let job = sup.store().unwrap().get_job("m1").unwrap().unwrap();
        job.stages
            .into_iter()
            .find(|s| s.stage == stage.as_str())
            .unwrap()
    }

    /// Every stage a job runs when the language-model stages are skipped.
    fn without_llm_stages() -> Vec<Stage> {
        STAGES.iter().copied().filter(|s| !s.uses_llm()).collect()
    }

    fn setup(gpu_free: bool) -> (Supervisor, Arc<Recording>, Arc<Gate>) {
        let store = Store::open_in_memory().unwrap();
        store
            .create_meeting(&Meeting {
                id: "m1".into(),
                title: "t".into(),
                started_unix_ms: 1,
                duration_ms: None,
                state: MeetingState::Stopped,
                dir: "m1".into(),
            })
            .unwrap();
        let runner = Recording::new();
        let gate = Arc::new(Gate(AtomicBool::new(gpu_free)));
        let sup = Supervisor::new(Arc::new(Mutex::new(store)), runner.clone(), gate.clone(), 3);
        sup.enqueue("m1", "{}").unwrap();
        (sup, runner, gate)
    }

    struct Panicking;

    impl StageRunner for Panicking {
        fn run(&self, _meeting_id: &str, _stage: Stage) -> Result<(), RunError> {
            panic!("secret-token-123 in the panic text");
        }
    }

    #[test]
    fn a_panic_in_the_runner_fails_the_stage_instead_of_leaving_it_running() {
        let (sup, _, gate) = setup(true);
        let sup = Supervisor::new(sup.store.clone(), Arc::new(Panicking), gate, 3);
        let outcome = sup.step("m1").unwrap();
        let StepOutcome::Failed { stage, error } = outcome else {
            panic!("expected a failed stage, got {outcome:?}");
        };
        assert_eq!(stage, Stage::Asr);
        assert!(!error.contains("secret-token"), "the panic text leaked");
        let row = stage_row(&sup, Stage::Asr);
        assert_eq!(row.status, StageStatus::Failed);
        assert_eq!(row.error.as_deref(), Some(error.as_str()));
        // The stage can be retried like any failed one, and the runner lock was released.
        sup.retry("m1").unwrap();
        assert_eq!(stage_row(&sup, Stage::Asr).status, StageStatus::Pending);
        assert!(sup.running.try_lock().is_ok());
    }

    #[test]
    fn drive_runs_every_stage_in_order() {
        let (sup, runner, _) = setup_with(&llm_options(LlmKind::Managed), Some("TEAM"));
        assert_eq!(sup.drive("m1").unwrap(), StepOutcome::Finished);
        assert_eq!(*runner.calls.lock().unwrap(), STAGES.to_vec());
        assert_eq!(stage_row(&sup, Stage::Extract).note, None);
    }

    #[test]
    fn a_job_without_a_backend_skips_the_language_model_stages_and_finishes() {
        // The shape of every job made before cycles existed.
        let (sup, runner, _) = setup(true);
        assert_eq!(sup.drive("m1").unwrap(), StepOutcome::Finished);
        assert_eq!(*runner.calls.lock().unwrap(), without_llm_stages());
        for stage in [Stage::Extract, Stage::Reduce] {
            let row = stage_row(&sup, stage);
            assert_eq!(row.status, StageStatus::Done);
            assert!(row.note.as_deref().unwrap().contains("backend"));
            assert_eq!(row.error, None);
            assert_eq!(row.attempts, 0);
        }
    }

    #[test]
    fn turning_screenshot_analysis_off_skips_only_the_vision_stage_and_the_job_finishes() {
        let options = serde_json::to_string(&JobOptions {
            skip_vision: true,
            ..JobOptions::default()
        })
        .unwrap();
        let (sup, runner, gate) = setup_with(&options, None);
        assert_eq!(sup.drive("m1").unwrap(), StepOutcome::Finished);
        let ran = runner.calls.lock().unwrap().clone();
        assert!(!ran.contains(&Stage::Vision), "{ran:?}");
        // Every other stage before the language-model ones still ran.
        assert_eq!(
            ran,
            without_llm_stages()
                .into_iter()
                .filter(|s| *s != Stage::Vision)
                .collect::<Vec<_>>()
        );
        let row = stage_row(&sup, Stage::Vision);
        assert_eq!(row.status, StageStatus::Done);
        assert_eq!(
            row.note.as_deref(),
            Some("screenshot analysis is turned off")
        );
        assert_eq!((row.error, row.attempts), (None, 0));
        // A skipped stage never waits for the GPU.
        assert!(!gate.0.lock().unwrap().contains(&Stage::Vision));
    }

    #[test]
    fn the_vision_stage_runs_unless_it_was_turned_off_and_old_options_still_load() {
        let (sup, runner, _) = setup_with("{}", None);
        assert_eq!(sup.drive("m1").unwrap(), StepOutcome::Finished);
        assert!(runner.calls.lock().unwrap().contains(&Stage::Vision));
        assert!(!JobOptions::from_json(r#"{"language":"pl"}"#).skip_vision);
        // The flag is left out of the manifest options while it is off.
        let json = serde_json::to_value(JobOptions::default()).unwrap();
        assert!(json.get("skip_vision").is_none());
        let json = serde_json::to_value(JobOptions {
            skip_vision: true,
            ..JobOptions::default()
        })
        .unwrap();
        assert_eq!(json["skip_vision"], true);
    }

    #[test]
    fn a_meeting_without_a_cycle_skips_the_language_model_stages() {
        let (sup, runner, gate) = setup_with(&llm_options(LlmKind::Managed), None);
        assert_eq!(sup.drive("m1").unwrap(), StepOutcome::Finished);
        assert_eq!(*runner.calls.lock().unwrap(), without_llm_stages());
        assert_eq!(
            stage_row(&sup, Stage::Reduce).note.as_deref(),
            Some("the meeting has no project")
        );
        // A skipped stage never waits for the GPU.
        assert!(!gate.0.lock().unwrap().contains(&Stage::Extract));
    }

    #[test]
    fn only_the_managed_backend_goes_through_the_gpu_gate() {
        for (kind, gated) in [(LlmKind::Managed, true), (LlmKind::External, false)] {
            let (sup, runner, gate) = setup_with(&llm_options(kind), Some("TEAM"));
            assert_eq!(sup.drive("m1").unwrap(), StepOutcome::Finished);
            assert_eq!(*runner.calls.lock().unwrap(), STAGES.to_vec());
            let asked = gate.0.lock().unwrap().clone();
            assert_eq!(asked.contains(&Stage::Extract), gated, "{kind:?}");
            assert_eq!(asked.contains(&Stage::Reduce), gated, "{kind:?}");
            // The speech stages are gated whatever the language-model backend.
            assert!(asked.contains(&Stage::Asr));
        }
    }

    #[test]
    fn an_external_backend_runs_while_the_gpu_is_busy() {
        let store = Store::open_in_memory().unwrap();
        store
            .create_meeting(&Meeting {
                id: "m1".into(),
                title: "t".into(),
                started_unix_ms: 1,
                duration_ms: None,
                state: MeetingState::Stopped,
                dir: "m1".into(),
            })
            .unwrap();
        store
            .set_report_settings(
                "m1",
                &store::ReportSettings {
                    cycle_id: Some("TEAM".into()),
                    ..Default::default()
                },
            )
            .unwrap();
        let runner = Recording::new();
        let gate = Arc::new(Gate(AtomicBool::new(false)));
        let sup = Supervisor::new(Arc::new(Mutex::new(store)), runner.clone(), gate, 3);
        sup.enqueue("m1", &llm_options(LlmKind::External)).unwrap();
        for stage in &STAGES[..6] {
            sup.store()
                .unwrap()
                .set_stage_status("m1", stage.as_str(), StageStatus::Done, None, 1)
                .unwrap();
        }
        assert_eq!(sup.drive("m1").unwrap(), StepOutcome::Finished);
        assert_eq!(
            *runner.calls.lock().unwrap(),
            vec![Stage::Extract, Stage::Reduce, Stage::AudioCleanup]
        );
    }

    #[test]
    fn the_cloud_runs_only_after_the_store_holds_a_confirmation() {
        let (sup, runner, _) = setup_with(&llm_options(LlmKind::Cloud), Some("TEAM"));
        for stage in &STAGES[..6] {
            sup.store()
                .unwrap()
                .set_stage_status("m1", stage.as_str(), StageStatus::Done, None, 1)
                .unwrap();
        }
        // The stored options claim `cloud_confirmed`, the store says nothing: refused.
        let out = sup.drive("m1").unwrap();
        assert!(
            matches!(&out, StepOutcome::Failed { stage: Stage::Extract, error } if error.contains("not confirmed")),
            "{out:?}"
        );
        assert!(runner.calls.lock().unwrap().is_empty());

        // A choice that is not confirmed is refused as well.
        sup.store()
            .unwrap()
            .set_llm_choice("m1", LlmKind::Cloud, Some("api.example.com"))
            .unwrap();
        sup.retry("m1").unwrap();
        assert!(matches!(
            sup.drive("m1").unwrap(),
            StepOutcome::Failed { .. }
        ));
        assert!(runner.calls.lock().unwrap().is_empty());

        // Confirmed for another host than the options name: refused.
        sup.store()
            .unwrap()
            .set_llm_choice("m1", LlmKind::Cloud, Some("evil.example.net"))
            .unwrap();
        sup.store().unwrap().confirm_cloud("m1", 5).unwrap();
        sup.retry("m1").unwrap();
        assert!(matches!(
            sup.drive("m1").unwrap(),
            StepOutcome::Failed { .. }
        ));
        assert!(runner.calls.lock().unwrap().is_empty());

        // Confirmed for the endpoint of the job: runs.
        sup.store()
            .unwrap()
            .set_llm_choice("m1", LlmKind::Cloud, Some("api.example.com"))
            .unwrap();
        sup.store().unwrap().confirm_cloud("m1", 6).unwrap();
        sup.retry("m1").unwrap();
        assert_eq!(sup.drive("m1").unwrap(), StepOutcome::Finished);
        assert_eq!(
            *runner.calls.lock().unwrap(),
            vec![Stage::Extract, Stage::Reduce, Stage::AudioCleanup]
        );
    }

    #[test]
    fn busy_gpu_keeps_the_job_waiting_until_it_is_free() {
        let (sup, runner, gate) = setup(false);
        let out = sup.drive("m1").unwrap();
        assert_eq!(
            out,
            StepOutcome::Waiting {
                stage: Stage::Asr,
                reason: "GPU busy".into(),
                countdown: false,
            }
        );
        assert!(runner.calls.lock().unwrap().is_empty());
        assert_eq!(sup.waiting_reason("m1").as_deref(), Some("GPU busy"));
        gate.0.store(true, Ordering::SeqCst);
        assert_eq!(sup.drive("m1").unwrap(), StepOutcome::Finished);
        assert_eq!(sup.waiting_reason("m1"), None);
    }

    #[test]
    fn failure_blocks_the_job_and_retry_resumes_from_that_stage() {
        let (sup, runner, _) = setup(true);
        *runner.fail_on.lock().unwrap() = Some(Stage::Diarize);
        assert!(matches!(
            sup.drive("m1").unwrap(),
            StepOutcome::Failed {
                stage: Stage::Diarize,
                ..
            }
        ));
        assert_eq!(
            sup.step("m1").unwrap(),
            StepOutcome::Blocked {
                stage: Stage::Diarize
            }
        );
        *runner.fail_on.lock().unwrap() = None;
        sup.retry("m1").unwrap();
        runner.calls.lock().unwrap().clear();
        assert_eq!(sup.drive("m1").unwrap(), StepOutcome::Finished);
        // ASR was already done and is not run again.
        assert_eq!(runner.calls.lock().unwrap()[0], Stage::Diarize);
    }

    #[test]
    fn recover_resumes_an_interrupted_stage() {
        let (sup, _, _) = setup(true);
        sup.store()
            .unwrap()
            .set_stage_status("m1", "asr", StageStatus::Running, None, 5)
            .unwrap();
        assert_eq!(sup.recover().unwrap(), vec![("m1".to_string(), Stage::Asr)]);
        let job = sup.store().unwrap().get_job("m1").unwrap().unwrap();
        assert_eq!(job.stages[0].status, StageStatus::Pending);
    }

    #[test]
    fn crash_loop_ends_in_a_failed_stage() {
        let (sup, _, _) = setup(true);
        for _ in 0..3 {
            sup.store()
                .unwrap()
                .set_stage_status("m1", "asr", StageStatus::Running, None, 5)
                .unwrap();
            sup.recover().unwrap();
        }
        let job = sup.store().unwrap().get_job("m1").unwrap().unwrap();
        assert_eq!(job.stages[0].status, StageStatus::Failed);
    }

    #[test]
    fn only_one_stage_runs_at_a_time() {
        struct Slow {
            peak: AtomicUsize,
            now: AtomicUsize,
            sup: Mutex<Option<Arc<Supervisor>>>,
            nested: Mutex<Vec<StepOutcome>>,
        }
        impl StageRunner for Slow {
            fn run(&self, _m: &str, _s: Stage) -> Result<(), RunError> {
                let n = self.now.fetch_add(1, Ordering::SeqCst) + 1;
                self.peak.fetch_max(n, Ordering::SeqCst);
                // While this stage runs, a second request must be refused.
                if let Some(sup) = self.sup.lock().unwrap().clone() {
                    self.nested.lock().unwrap().push(sup.step("m2").unwrap());
                }
                self.now.fetch_sub(1, Ordering::SeqCst);
                Ok(())
            }
        }
        let store = Store::open_in_memory().unwrap();
        for id in ["m1", "m2"] {
            store
                .create_meeting(&Meeting {
                    id: id.into(),
                    title: "t".into(),
                    started_unix_ms: 1,
                    duration_ms: None,
                    state: MeetingState::Stopped,
                    dir: id.into(),
                })
                .unwrap();
        }
        let runner = Arc::new(Slow {
            peak: AtomicUsize::new(0),
            now: AtomicUsize::new(0),
            sup: Mutex::new(None),
            nested: Mutex::new(Vec::new()),
        });
        let sup = Arc::new(Supervisor::new(
            Arc::new(Mutex::new(store)),
            runner.clone(),
            Arc::new(Gate(AtomicBool::new(true))),
            3,
        ));
        sup.enqueue("m1", "{}").unwrap();
        sup.enqueue("m2", "{}").unwrap();
        *runner.sup.lock().unwrap() = Some(sup.clone());
        sup.step("m1").unwrap();
        assert_eq!(runner.peak.load(Ordering::SeqCst), 1);
        assert_eq!(runner.nested.lock().unwrap()[0], StepOutcome::Busy);
    }

    #[test]
    fn scheduled_job_waits_until_its_time_or_until_forced() {
        let (sup, runner, _) = setup(true);
        sup.set_schedule("m1", Some(20_000)).unwrap();

        let out = sup
            .drive_with(
                "m1",
                DriveOptions {
                    force_gpu: false,
                    now_unix_ms: Some(10_000),
                },
            )
            .unwrap();
        assert_eq!(
            out,
            StepOutcome::Scheduled {
                meeting_id: "m1".into(),
                scheduled_unix_ms: 20_000
            }
        );
        assert!(runner.calls.lock().unwrap().is_empty());

        // Once the scheduled timestamp is reached, the job runs normally.
        let out = sup
            .drive_with(
                "m1",
                DriveOptions {
                    force_gpu: false,
                    now_unix_ms: Some(20_000),
                },
            )
            .unwrap();
        assert_eq!(out, StepOutcome::Finished);
        assert_eq!(*runner.calls.lock().unwrap(), without_llm_stages());
    }

    #[test]
    fn force_gpu_bypasses_busy_gpu_gate_and_future_schedule() {
        let (sup, runner, _) = setup(false);
        sup.set_schedule("m1", Some(99_999_999)).unwrap();

        // Without force, it is held back by the future schedule.
        assert!(matches!(
            sup.step_with(
                "m1",
                DriveOptions {
                    force_gpu: false,
                    now_unix_ms: Some(1_000),
                }
            )
            .unwrap(),
            StepOutcome::Scheduled { .. }
        ));

        // With `force_gpu: true` in DriveOptions, it runs even though the GPU gate returns Wait.
        let out = sup
            .step_with(
                "m1",
                DriveOptions {
                    force_gpu: true,
                    now_unix_ms: Some(1_000),
                },
            )
            .unwrap();
        assert_eq!(out, StepOutcome::Ran { stage: Stage::Asr });
        assert_eq!(
            sup.store()
                .unwrap()
                .get_job("m1")
                .unwrap()
                .unwrap()
                .scheduled_unix_ms,
            None
        );

        // And per-job `force_job` on the supervisor drives the rest to completion on a busy GPU.
        sup.force_job("m1");
        assert!(sup.is_forced("m1"));
        assert_eq!(sup.drive("m1").unwrap(), StepOutcome::Finished);
        assert!(!sup.is_forced("m1"));
        assert_eq!(*runner.calls.lock().unwrap(), without_llm_stages());
    }

    #[test]
    fn remove_queued_job_removes_unstarted_and_rejects_started() {
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        store
            .lock()
            .unwrap()
            .create_meeting(&Meeting {
                id: "m1".into(),
                title: "t".into(),
                started_unix_ms: 1,
                duration_ms: None,
                state: MeetingState::Stopped,
                dir: "m1".into(),
            })
            .unwrap();
        let runner = Recording::new();
        let sup = Supervisor::new(
            store.clone(),
            runner,
            Arc::new(Gate(AtomicBool::new(true))),
            3,
        );
        sup.enqueue("m1", "{}").unwrap();
        assert!(sup.remove_queued_job("m1").unwrap());
        assert!(store.lock().unwrap().get_job("m1").unwrap().is_none());

        // Re-enqueue and run one stage: remove_queued_job must now return false.
        sup.enqueue("m1", "{}").unwrap();
        assert_eq!(
            sup.step("m1").unwrap(),
            StepOutcome::Ran { stage: Stage::Asr }
        );
        assert!(!sup.remove_queued_job("m1").unwrap());
        assert!(store.lock().unwrap().get_job("m1").unwrap().is_some());
    }

    #[test]
    fn abort_job_cancels_running_stage_and_deletes_job_cleanly() {
        struct BlockingRunner {
            started: Arc<AtomicBool>,
            saw_cancel: Arc<AtomicBool>,
        }
        impl StageRunner for BlockingRunner {
            fn run(&self, _meeting_id: &str, _stage: Stage) -> Result<(), RunError> {
                Ok(())
            }
            fn run_cancellable(
                &self,
                _meeting_id: &str,
                _stage: Stage,
                cancel: &AtomicBool,
            ) -> Result<(), RunError> {
                self.started.store(true, Ordering::SeqCst);
                while !cancel.load(Ordering::SeqCst) {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                self.saw_cancel.store(true, Ordering::SeqCst);
                Ok(())
            }
        }

        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        store
            .lock()
            .unwrap()
            .create_meeting(&Meeting {
                id: "m1".into(),
                title: "t".into(),
                started_unix_ms: 1,
                duration_ms: None,
                state: MeetingState::Stopped,
                dir: "m1".into(),
            })
            .unwrap();
        let started = Arc::new(AtomicBool::new(false));
        let saw_cancel = Arc::new(AtomicBool::new(false));
        let runner = Arc::new(BlockingRunner {
            started: started.clone(),
            saw_cancel: saw_cancel.clone(),
        });
        let sup = Arc::new(Supervisor::new(
            store.clone(),
            runner,
            Arc::new(Gate(AtomicBool::new(true))),
            3,
        ));
        sup.enqueue("m1", "{}").unwrap();

        let sup_bg = sup.clone();
        let handle = std::thread::spawn(move || sup_bg.step("m1"));
        while !started.load(Ordering::SeqCst) {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }

        assert!(sup.abort_job("m1").unwrap());
        let step_result = handle.join().unwrap().unwrap();
        assert!(saw_cancel.load(Ordering::SeqCst));
        assert!(matches!(step_result, StepOutcome::Waiting { .. }));
        assert!(store.lock().unwrap().get_job("m1").unwrap().is_none());
    }

    #[test]
    fn abort_job_does_not_wait_for_a_stage_of_another_meeting() {
        struct BlockingRunner(Arc<AtomicBool>);
        impl StageRunner for BlockingRunner {
            fn run(&self, _m: &str, _s: Stage) -> Result<(), RunError> {
                Ok(())
            }
            fn run_cancellable(
                &self,
                _m: &str,
                _s: Stage,
                cancel: &AtomicBool,
            ) -> Result<(), RunError> {
                self.0.store(true, Ordering::SeqCst);
                while !cancel.load(Ordering::SeqCst) {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                Ok(())
            }
        }
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        for id in ["m1", "m2"] {
            store
                .lock()
                .unwrap()
                .create_meeting(&Meeting {
                    id: id.into(),
                    title: "t".into(),
                    started_unix_ms: 1,
                    duration_ms: None,
                    state: MeetingState::Stopped,
                    dir: id.into(),
                })
                .unwrap();
        }
        let started = Arc::new(AtomicBool::new(false));
        let sup = Arc::new(Supervisor::new(
            store.clone(),
            Arc::new(BlockingRunner(started.clone())),
            Arc::new(Gate(AtomicBool::new(true))),
            3,
        ));
        sup.enqueue("m1", "{}").unwrap();
        sup.enqueue("m2", "{}").unwrap();
        let sup_bg = sup.clone();
        let handle = std::thread::spawn(move || sup_bg.step("m1"));
        while !started.load(Ordering::SeqCst) {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        // m1 is running; aborting m2 must return at once and leave m1 running.
        assert!(sup.abort_job("m2").unwrap());
        assert!(store.lock().unwrap().get_job("m2").unwrap().is_none());
        assert!(!handle.is_finished());
        assert!(sup.abort_job("m1").unwrap());
        handle.join().unwrap().unwrap();
    }

    /// Blocks until cancelled, then answers with `on_cancel`; counts the starts.
    struct Interruptible {
        starts: AtomicUsize,
        finish_ok_on_cancel: bool,
    }

    impl StageRunner for Interruptible {
        fn run(&self, _m: &str, _s: Stage) -> Result<(), RunError> {
            Ok(())
        }
        fn run_cancellable(
            &self,
            _m: &str,
            _s: Stage,
            cancel: &AtomicBool,
        ) -> Result<(), RunError> {
            self.starts.fetch_add(1, Ordering::SeqCst);
            while !cancel.load(Ordering::SeqCst) {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            if self.finish_ok_on_cancel {
                Ok(())
            } else {
                Err(RunError::cancelled())
            }
        }
    }

    fn preempt_lab(finish_ok_on_cancel: bool) -> (Arc<Supervisor>, Arc<Interruptible>) {
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        for id in ["m1", "m2"] {
            store
                .lock()
                .unwrap()
                .create_meeting(&Meeting {
                    id: id.into(),
                    title: "t".into(),
                    started_unix_ms: 1,
                    duration_ms: None,
                    state: MeetingState::Stopped,
                    dir: id.into(),
                })
                .unwrap();
        }
        let runner = Arc::new(Interruptible {
            starts: AtomicUsize::new(0),
            finish_ok_on_cancel,
        });
        let sup = Arc::new(Supervisor::new(
            store,
            runner.clone(),
            Arc::new(Gate(AtomicBool::new(true))),
            3,
        ));
        sup.enqueue("m1", "{}").unwrap();
        sup.enqueue("m2", "{}").unwrap();
        (sup, runner)
    }

    /// Starts `step("m1")` in a thread, waits until the stage runs, preempts it and joins.
    fn preempt_m1_once(sup: &Arc<Supervisor>, runner: &Arc<Interruptible>) -> StepOutcome {
        let before = runner.starts.load(Ordering::SeqCst);
        let bg = sup.clone();
        let handle = std::thread::spawn(move || bg.step("m1"));
        while runner.starts.load(Ordering::SeqCst) == before {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(sup.preempt_other("m2").as_deref(), Some("m1"));
        handle.join().unwrap().unwrap()
    }

    #[test]
    fn a_stage_that_finished_as_the_preempt_landed_keeps_its_work() {
        let (sup, runner) = preempt_lab(true);
        assert_eq!(
            preempt_m1_once(&sup, &runner),
            StepOutcome::Preempted { stage: Stage::Asr }
        );
        let job = sup.store().unwrap().get_job("m1").unwrap().unwrap();
        assert_eq!(job.stages[0].status, StageStatus::Done);
        assert!(sup.preempt_requested.lock().unwrap().is_empty());
    }

    #[test]
    fn preemptions_do_not_use_up_the_crash_budget() {
        let (sup, runner) = preempt_lab(false);
        for _ in 0..4 {
            assert_eq!(
                preempt_m1_once(&sup, &runner),
                StepOutcome::Preempted { stage: Stage::Asr }
            );
        }
        let job = sup.store().unwrap().get_job("m1").unwrap().unwrap();
        assert_eq!(job.stages[0].status, StageStatus::Pending);
        assert_eq!(job.stages[0].attempts, 0);
        // A real crash after the preemptions is still retried, not failed.
        sup.store()
            .unwrap()
            .set_stage_status("m1", "asr", StageStatus::Running, None, 5)
            .unwrap();
        sup.recover().unwrap();
        let job = sup.store().unwrap().get_job("m1").unwrap().unwrap();
        assert_eq!(job.stages[0].status, StageStatus::Pending);
    }

    #[test]
    fn a_preempt_during_the_start_up_window_is_not_lost() {
        let (sup, runner) = preempt_lab(false);
        // m1 is between planning and taking the run lock.
        *sup.starting.lock().unwrap() = Some("m1".into());
        assert_eq!(sup.preempt_other("m2").as_deref(), Some("m1"));
        assert_eq!(sup.preempt_other("m1"), None);
        *sup.starting.lock().unwrap() = None;
        assert_eq!(
            sup.step("m1").unwrap(),
            StepOutcome::Preempted { stage: Stage::Asr }
        );
        assert_eq!(runner.starts.load(Ordering::SeqCst), 0);
        assert!(sup.preempt_requested.lock().unwrap().is_empty());
    }

    #[test]
    fn an_abort_requested_before_the_stage_registers_stops_it_from_running() {
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        store
            .lock()
            .unwrap()
            .create_meeting(&Meeting {
                id: "m1".into(),
                title: "t".into(),
                started_unix_ms: 1,
                duration_ms: None,
                state: MeetingState::Stopped,
                dir: "m1".into(),
            })
            .unwrap();
        let runner = Recording::new();
        let sup = Supervisor::new(
            store.clone(),
            runner.clone(),
            Arc::new(Gate(AtomicBool::new(true))),
            3,
        );
        sup.enqueue("m1", "{}").unwrap();
        sup.cancel_requested.lock().unwrap().insert("m1".into());
        let out = sup.step("m1").unwrap();
        assert!(matches!(out, StepOutcome::Waiting { .. }), "{out:?}");
        assert!(runner.calls.lock().unwrap().is_empty());
    }

    #[test]
    fn past_scheduled_job_runs_immediately_and_clears_schedule() {
        let (sup, runner, _) = setup(true);
        sup.set_schedule("m1", Some(10_000)).unwrap();

        // Scheduled time (10_000) is strictly in the past relative to now (50_000).
        let out = sup
            .step_with(
                "m1",
                DriveOptions {
                    force_gpu: false,
                    now_unix_ms: Some(50_000),
                },
            )
            .unwrap();
        assert_eq!(out, StepOutcome::Ran { stage: Stage::Asr });
        assert_eq!(
            sup.store()
                .unwrap()
                .get_job("m1")
                .unwrap()
                .unwrap()
                .scheduled_unix_ms,
            None
        );
        assert_eq!(*runner.calls.lock().unwrap(), vec![Stage::Asr]);
    }

    #[test]
    fn pausing_a_running_job_stops_worker_keeps_finished_stages_and_resumes_cleanly() {
        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        store
            .lock()
            .unwrap()
            .create_meeting(&Meeting {
                id: "m1".into(),
                title: "t".into(),
                started_unix_ms: 1,
                duration_ms: None,
                state: MeetingState::Stopped,
                dir: "m1".into(),
            })
            .unwrap();

        struct PauseLabRunner {
            diarize_entered: Arc<AtomicBool>,
            pause_on_diarize: Arc<AtomicBool>,
            calls: Arc<Mutex<Vec<Stage>>>,
        }
        impl StageRunner for PauseLabRunner {
            fn run(&self, _meeting_id: &str, stage: Stage) -> Result<(), RunError> {
                self.calls.lock().unwrap().push(stage);
                Ok(())
            }
            fn run_cancellable(
                &self,
                _meeting_id: &str,
                stage: Stage,
                cancel: &AtomicBool,
            ) -> Result<(), RunError> {
                self.calls.lock().unwrap().push(stage);
                if stage == Stage::Diarize && self.pause_on_diarize.load(Ordering::SeqCst) {
                    self.diarize_entered.store(true, Ordering::SeqCst);
                    while !cancel.load(Ordering::SeqCst) {
                        std::thread::sleep(std::time::Duration::from_millis(5));
                    }
                    return Err(RunError::cancelled());
                }
                Ok(())
            }
        }

        let diarize_entered = Arc::new(AtomicBool::new(false));
        let pause_on_diarize = Arc::new(AtomicBool::new(true));
        let calls = Arc::new(Mutex::new(Vec::new()));
        let runner = Arc::new(PauseLabRunner {
            diarize_entered: diarize_entered.clone(),
            pause_on_diarize: pause_on_diarize.clone(),
            calls: calls.clone(),
        });
        let sup = Arc::new(Supervisor::new(
            store.clone(),
            runner,
            Arc::new(Gate(AtomicBool::new(true))),
            3,
        ));
        sup.enqueue("m1", "{}").unwrap();

        // Finish stage 1 (Asr) before starting stage 2 (Diarize).
        assert_eq!(
            sup.step("m1").unwrap(),
            StepOutcome::Ran { stage: Stage::Asr }
        );

        let sup_step = sup.clone();
        let handle = std::thread::spawn(move || sup_step.step("m1").unwrap());
        while !diarize_entered.load(Ordering::SeqCst) {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(sup.pause_job("m1").unwrap());
        let outcome = handle.join().unwrap();
        assert_eq!(
            outcome,
            StepOutcome::Paused {
                stage: Stage::Diarize
            }
        );

        let job = store.lock().unwrap().get_job("m1").unwrap().unwrap();
        assert!(job.paused);
        assert_eq!(job.stages[0].status, StageStatus::Done);
        assert_eq!(job.stages[1].status, StageStatus::Pending);
        assert_eq!(job.stages[1].attempts, 0);

        // Stepping while paused does not run any stage.
        assert_eq!(
            sup.step("m1").unwrap(),
            StepOutcome::Paused {
                stage: Stage::Diarize
            }
        );

        // Resuming continues from Diarize without redoing Asr.
        pause_on_diarize.store(false, Ordering::SeqCst);
        assert!(sup.resume_job("m1").unwrap());
        assert_eq!(sup.drive("m1").unwrap(), StepOutcome::Finished);
        let ran = calls.lock().unwrap().clone();
        assert_eq!(
            ran.iter().filter(|&&s| s == Stage::Asr).count(),
            1,
            "finished Asr stage must not be redone after resume"
        );
        assert_eq!(
            ran.iter().filter(|&&s| s == Stage::Diarize).count(),
            2,
            "interrupted Diarize stage runs again on resume"
        );
    }

    #[test]
    fn pause_and_resume_reject_terminal_and_non_paused_states() {
        let (sup, _, _) = setup(true);
        // Resume on a non-paused queued job returns Ok(false).
        assert!(!sup.resume_job("m1").unwrap());
        // Missing job returns QueueError::NoJob.
        assert!(matches!(
            sup.pause_job("missing"),
            Err(QueueError::NoJob(_))
        ));
        assert!(matches!(
            sup.resume_job("missing"),
            Err(QueueError::NoJob(_))
        ));
        // Drive to Done: pause and resume both return Ok(false).
        assert_eq!(sup.drive("m1").unwrap(), StepOutcome::Finished);
        assert!(!sup.pause_job("m1").unwrap());
        assert!(!sup.resume_job("m1").unwrap());
        assert!(!sup.store().unwrap().get_job("m1").unwrap().unwrap().paused);

        // Failed job: pause and resume both return Ok(false).
        let (sup_fail, runner_fail, _) = setup(true);
        *runner_fail.fail_on.lock().unwrap() = Some(Stage::Asr);
        assert!(matches!(
            sup_fail.step("m1").unwrap(),
            StepOutcome::Failed {
                stage: Stage::Asr,
                ..
            }
        ));
        assert!(!sup_fail.pause_job("m1").unwrap());
        assert!(!sup_fail.resume_job("m1").unwrap());
        assert!(
            !sup_fail
                .store()
                .unwrap()
                .get_job("m1")
                .unwrap()
                .unwrap()
                .paused
        );
    }

    #[test]
    fn last_stage_finishing_during_pause_clears_paused_and_returns_ran() {
        struct FinishLastStageOnCancel {
            entered: Arc<AtomicBool>,
        }
        impl StageRunner for FinishLastStageOnCancel {
            fn run(&self, _meeting_id: &str, _stage: Stage) -> Result<(), RunError> {
                Ok(())
            }
            fn run_cancellable(
                &self,
                _meeting_id: &str,
                stage: Stage,
                cancel: &AtomicBool,
            ) -> Result<(), RunError> {
                if stage == Stage::AudioCleanup {
                    self.entered.store(true, Ordering::SeqCst);
                    while !cancel.load(Ordering::SeqCst) {
                        std::thread::sleep(std::time::Duration::from_millis(5));
                    }
                    // Simulate the last stage completing right as pause arrives.
                    return Ok(());
                }
                Ok(())
            }
        }

        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        store
            .lock()
            .unwrap()
            .create_meeting(&Meeting {
                id: "m1".into(),
                title: "t".into(),
                started_unix_ms: 1,
                duration_ms: None,
                state: MeetingState::Stopped,
                dir: "m1".into(),
            })
            .unwrap();
        let entered = Arc::new(AtomicBool::new(false));
        let sup = Arc::new(Supervisor::new(
            store.clone(),
            Arc::new(FinishLastStageOnCancel {
                entered: entered.clone(),
            }),
            Arc::new(Gate(AtomicBool::new(true))),
            3,
        ));
        sup.enqueue("m1", "{}").unwrap();
        // Run all stages before Cleanup (the final stage).
        for stage in STAGES {
            if stage == Stage::AudioCleanup {
                break;
            }
            assert_eq!(sup.step("m1").unwrap(), StepOutcome::Ran { stage });
        }

        let sup_bg = sup.clone();
        let handle = std::thread::spawn(move || sup_bg.step("m1").unwrap());
        while !entered.load(Ordering::SeqCst) {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }

        // pause_job sees the job finished after releasing `running`, clears paused, returns false.
        assert!(!sup.pause_job("m1").unwrap());
        let outcome = handle.join().unwrap();
        assert_eq!(
            outcome,
            StepOutcome::Ran {
                stage: Stage::AudioCleanup
            }
        );
        let job = store.lock().unwrap().get_job("m1").unwrap().unwrap();
        assert!(!job.paused, "finished job must not remain paused");
        assert!(matches!(next_step(&job), Next::Finished));
    }

    #[test]
    fn pause_and_cancel_race_on_running_stage_leaves_job_deleted_and_pause_returns_no_job() {
        struct HoldRunner {
            entered: Arc<AtomicBool>,
            release: Arc<AtomicBool>,
        }
        impl StageRunner for HoldRunner {
            fn run(&self, _meeting_id: &str, _stage: Stage) -> Result<(), RunError> {
                Ok(())
            }
            fn run_cancellable(
                &self,
                _meeting_id: &str,
                _stage: Stage,
                cancel: &AtomicBool,
            ) -> Result<(), RunError> {
                self.entered.store(true, Ordering::SeqCst);
                while !(cancel.load(Ordering::SeqCst) && self.release.load(Ordering::SeqCst)) {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                Err(RunError::cancelled())
            }
        }

        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        store
            .lock()
            .unwrap()
            .create_meeting(&Meeting {
                id: "m1".into(),
                title: "t".into(),
                started_unix_ms: 1,
                duration_ms: None,
                state: MeetingState::Stopped,
                dir: "m1".into(),
            })
            .unwrap();
        let entered = Arc::new(AtomicBool::new(false));
        let release = Arc::new(AtomicBool::new(false));
        let sup = Arc::new(Supervisor::new(
            store.clone(),
            Arc::new(HoldRunner {
                entered: entered.clone(),
                release: release.clone(),
            }),
            Arc::new(Gate(AtomicBool::new(true))),
            3,
        ));
        sup.enqueue("m1", "{}").unwrap();

        let sup_step = sup.clone();
        let step_handle = std::thread::spawn(move || sup_step.step("m1").unwrap());
        while !entered.load(Ordering::SeqCst) {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }

        let sup_pause = sup.clone();
        let pause_handle = std::thread::spawn(move || sup_pause.pause_job("m1"));
        // Wait until pause_job has set paused=true in DB and signalled cancel.
        while !store.lock().unwrap().get_job("m1").unwrap().unwrap().paused {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let sup_abort = sup.clone();
        let abort_handle = std::thread::spawn(move || sup_abort.abort_job("m1"));
        std::thread::sleep(std::time::Duration::from_millis(15));
        release.store(true, Ordering::SeqCst);

        let _ = step_handle.join().unwrap();
        assert!(abort_handle.join().unwrap().unwrap());
        let pause_res = pause_handle.join().unwrap();
        // pause_job either observed NoJob after abort deleted the row, or completed before abort.
        assert!(
            matches!(pause_res, Err(QueueError::NoJob(_)) | Ok(true)),
            "unexpected pause_job result: {pause_res:?}"
        );
        assert!(store.lock().unwrap().get_job("m1").unwrap().is_none());
    }

    #[test]
    fn pause_and_resume_are_serialized_per_meeting() {
        struct HoldRunner {
            entered: Arc<AtomicBool>,
            release: Arc<AtomicBool>,
        }
        impl StageRunner for HoldRunner {
            fn run(&self, _meeting_id: &str, _stage: Stage) -> Result<(), RunError> {
                Ok(())
            }
            fn run_cancellable(
                &self,
                _meeting_id: &str,
                _stage: Stage,
                cancel: &AtomicBool,
            ) -> Result<(), RunError> {
                self.entered.store(true, Ordering::SeqCst);
                while !(cancel.load(Ordering::SeqCst) && self.release.load(Ordering::SeqCst)) {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                Err(RunError::cancelled())
            }
        }

        let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
        store
            .lock()
            .unwrap()
            .create_meeting(&Meeting {
                id: "m1".into(),
                title: "t".into(),
                started_unix_ms: 1,
                duration_ms: None,
                state: MeetingState::Stopped,
                dir: "m1".into(),
            })
            .unwrap();
        let entered = Arc::new(AtomicBool::new(false));
        let release = Arc::new(AtomicBool::new(false));
        let sup = Arc::new(Supervisor::new(
            store.clone(),
            Arc::new(HoldRunner {
                entered: entered.clone(),
                release: release.clone(),
            }),
            Arc::new(Gate(AtomicBool::new(true))),
            3,
        ));
        sup.enqueue("m1", "{}").unwrap();

        let sup_step = sup.clone();
        let step_handle = std::thread::spawn(move || sup_step.step("m1").unwrap());
        while !entered.load(Ordering::SeqCst) {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }

        let sup_pause = sup.clone();
        let pause_handle = std::thread::spawn(move || sup_pause.pause_job("m1").unwrap());
        while !store.lock().unwrap().get_job("m1").unwrap().unwrap().paused {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        // Resume starts while pause_job is still waiting on `running`; per-meeting serialization
        // ensures resume waits for pause_job to complete and then cleanly unpauses.
        let sup_resume = sup.clone();
        let resume_handle = std::thread::spawn(move || sup_resume.resume_job("m1").unwrap());
        std::thread::sleep(std::time::Duration::from_millis(20));
        release.store(true, Ordering::SeqCst);

        assert_eq!(
            step_handle.join().unwrap(),
            StepOutcome::Paused { stage: Stage::Asr }
        );
        assert!(pause_handle.join().unwrap());
        assert!(resume_handle.join().unwrap());
        assert!(!store.lock().unwrap().get_job("m1").unwrap().unwrap().paused);
    }

    #[test]
    fn forced_step_does_not_clear_future_schedule_when_queue_is_busy() {
        let (sup, _runner, _) = setup(true);
        sup.set_schedule("m1", Some(99_999_999)).unwrap();
        let _hold = sup.running.lock().unwrap();
        let out = sup
            .step_with(
                "m1",
                DriveOptions {
                    force_gpu: true,
                    now_unix_ms: Some(1_000),
                },
            )
            .unwrap();
        assert_eq!(out, StepOutcome::Busy);
        drop(_hold);
        assert_eq!(
            sup.store()
                .unwrap()
                .get_job("m1")
                .unwrap()
                .unwrap()
                .scheduled_unix_ms,
            Some(99_999_999)
        );
    }
}
