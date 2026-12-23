//! One scan per project: start, cancel, resume and progress.
//!
//! A scan never competes with a recording, a processing job or an update of the processing
//! environment: it is refused while one of them is on and stopped when one begins. The worker
//! keeps what it has written, so starting the scan again resumes it.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Words,
    Meaning,
    Brief,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Progress {
    pub phase: Phase,
    pub done: u64,
    pub total: u64,
}

/// Why a knowledge operation has to make way.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Block {
    Recording,
    Processing,
    EnvironmentUpdate,
    /// The knowledge base is being deleted.
    Removal,
}

impl Block {
    /// The code of `queue::worker::KB_ERROR_CODES` that tells the user.
    pub fn code(self) -> &'static str {
        match self {
            Self::Recording | Self::Processing => "gpu_busy",
            Self::EnvironmentUpdate => "environment_not_ready",
            Self::Removal => "no_knowledge_base",
        }
    }
}

struct Running {
    cancel: Arc<AtomicBool>,
    progress: Option<Progress>,
}

#[derive(Default)]
struct Shared {
    running: Mutex<HashMap<String, Running>>,
    released: Condvar,
}

impl Shared {
    fn running(&self) -> MutexGuard<'_, HashMap<String, Running>> {
        self.running.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Project folders differ only by case on Windows, so their keys must not.
pub(crate) fn key(cycle_id: &str) -> String {
    cycle_id.to_ascii_lowercase()
}

/// The running scans (and, in a second registry, the previews): one per project.
#[derive(Default)]
pub struct Scans(Arc<Shared>);

impl std::fmt::Debug for Scans {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Scans").finish_non_exhaustive()
    }
}

/// The right to work on the index of one project, held until dropped.
pub struct Slot {
    shared: Arc<Shared>,
    cycle_id: String,
    cancel: Arc<AtomicBool>,
}

impl Slot {
    pub fn cancel_flag(&self) -> &AtomicBool {
        &self.cancel
    }

    pub fn set_progress(&self, progress: Progress) {
        if let Some(r) = self.shared.running().get_mut(&self.cycle_id) {
            r.progress = Some(progress);
        }
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.shared.running().remove(&self.cycle_id);
        self.shared.released.notify_all();
    }
}

impl Scans {
    fn claim(&self, running: &mut HashMap<String, Running>, cycle_id: &str) -> Slot {
        let cancel = Arc::new(AtomicBool::new(false));
        running.insert(
            key(cycle_id),
            Running {
                cancel: cancel.clone(),
                progress: None,
            },
        );
        Slot {
            shared: self.0.clone(),
            cycle_id: key(cycle_id),
            cancel,
        }
    }

    /// `None` while the project already has a scan.
    pub fn begin(&self, cycle_id: &str) -> Option<Slot> {
        let mut running = self.0.running();
        if running.contains_key(&key(cycle_id)) {
            return None;
        }
        Some(self.claim(&mut running, cycle_id))
    }

    /// Stops the scan of the project, waits until it has ended and keeps the next one out
    /// for as long as the slot is held.
    pub fn stop_and_claim(&self, cycle_id: &str) -> Slot {
        let mut running = self.0.running();
        while let Some(r) = running.get(&key(cycle_id)) {
            r.cancel.store(true, Ordering::SeqCst);
            running = self
                .0
                .released
                .wait(running)
                .unwrap_or_else(PoisonError::into_inner);
        }
        self.claim(&mut running, cycle_id)
    }

    pub fn cancel(&self, cycle_id: &str) {
        if let Some(r) = self.0.running().get(&key(cycle_id)) {
            r.cancel.store(true, Ordering::SeqCst);
        }
    }

    pub fn progress(&self, cycle_id: &str) -> Option<Progress> {
        self.0
            .running()
            .get(&key(cycle_id))
            .and_then(|r| r.progress)
    }
}

/// The graphics card, for one knowledge operation (summary, question) at a time.
#[derive(Debug, Default)]
pub struct Card {
    /// The cancel flag of the operation that has it.
    holder: Mutex<Option<Arc<AtomicBool>>>,
    released: Condvar,
}

/// The card, held until dropped.
#[derive(Debug)]
pub struct CardSlot<'a>(&'a Card);

impl Drop for CardSlot<'_> {
    fn drop(&mut self) {
        *self.0.holder() = None;
        self.0.released.notify_all();
    }
}

impl Card {
    fn holder(&self) -> MutexGuard<'_, Option<Arc<AtomicBool>>> {
        self.holder.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `None` while another operation has the card. `cancel` stops the one that gets it.
    pub fn try_claim(&self, cancel: &Arc<AtomicBool>) -> Option<CardSlot<'_>> {
        let mut holder = self.holder();
        if holder.is_some() {
            return None;
        }
        *holder = Some(cancel.clone());
        Some(CardSlot(self))
    }

    /// Stops whoever has the card and waits for it: a question the owner is waiting for goes
    /// before a summary or an older question. `None` when `cancel` is set meanwhile.
    pub fn take_over(&self, cancel: &Arc<AtomicBool>) -> Option<CardSlot<'_>> {
        let mut holder = self.holder();
        loop {
            if cancel.load(Ordering::SeqCst) {
                return None;
            }
            let Some(other) = holder.as_ref() else {
                break;
            };
            other.store(true, Ordering::SeqCst);
            holder = self
                .released
                .wait_timeout(holder, Duration::from_millis(50))
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        *holder = Some(cancel.clone());
        Some(CardSlot(self))
    }
}

/// Runs `run` while looking every `every` whether it has to make way; if so, sets `cancel`
/// and returns the reason along with the result.
pub fn watched<T>(
    cancel: &AtomicBool,
    blocked: impl Fn() -> Option<Block> + Send,
    every: Duration,
    run: impl FnOnce() -> T,
) -> (T, Option<Block>) {
    std::thread::scope(|scope| {
        let (done, finished) = mpsc::channel::<()>();
        let watcher = scope.spawn(move || loop {
            if let Some(block) = blocked() {
                cancel.store(true, Ordering::SeqCst);
                return Some(block);
            }
            if finished.recv_timeout(every) != Err(mpsc::RecvTimeoutError::Timeout) {
                return None;
            }
        });
        let result = run();
        drop(done);
        (result, watcher.join().unwrap_or(None))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wait_for(flag: &AtomicBool) {
        let started = std::time::Instant::now();
        while !flag.load(Ordering::SeqCst) {
            assert!(started.elapsed() < Duration::from_secs(10), "not cancelled");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn a_project_has_one_scan_at_a_time() {
        let scans = Scans::default();
        let slot = scans.begin("a").unwrap();
        assert!(scans.begin("a").is_none());
        assert!(scans.begin("A").is_none());
        assert!(scans.begin("b").is_some());
        assert_eq!(scans.progress("a"), None);
        let progress = Progress {
            phase: Phase::Words,
            done: 1,
            total: 2,
        };
        slot.set_progress(progress);
        assert_eq!(scans.progress("a"), Some(progress));
        scans.cancel("a");
        assert!(slot.cancel_flag().load(Ordering::SeqCst));
        drop(slot);
        // Resuming starts with a clear flag.
        let again = scans.begin("a").unwrap();
        assert!(!again.cancel_flag().load(Ordering::SeqCst));
    }

    #[test]
    fn claiming_stops_the_running_scan_and_waits_for_it() {
        let scans = Scans::default();
        let slot = scans.begin("a").unwrap();
        let ended = AtomicBool::new(false);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                wait_for(slot.cancel_flag());
                ended.store(true, Ordering::SeqCst);
                drop(slot);
            });
            let _claimed = scans.stop_and_claim("a");
            assert!(ended.load(Ordering::SeqCst));
            assert!(scans.begin("a").is_none());
        });
    }

    #[test]
    fn one_operation_has_the_card_and_a_question_takes_it_over() {
        let card = Card::default();
        let flag = || Arc::new(AtomicBool::new(false));
        let (summary, question) = (flag(), flag());
        let slot = card.try_claim(&summary).unwrap();
        assert!(card.try_claim(&flag()).is_none());

        let cancelled = flag();
        cancelled.store(true, Ordering::SeqCst);
        assert!(card.take_over(&cancelled).is_none());
        assert!(!summary.load(Ordering::SeqCst));

        std::thread::scope(|scope| {
            scope.spawn(|| {
                wait_for(&summary);
                drop(slot);
            });
            let taken = card.take_over(&question);
            assert!(taken.is_some());
            assert!(card.try_claim(&flag()).is_none());
        });
        assert!(card.try_claim(&flag()).is_some());
    }

    #[test]
    fn work_is_cancelled_when_it_has_to_make_way() {
        let cancel = AtomicBool::new(false);
        let recording = AtomicBool::new(false);
        let ((), block) = watched(
            &cancel,
            || recording.load(Ordering::SeqCst).then_some(Block::Recording),
            Duration::from_millis(5),
            || {
                recording.store(true, Ordering::SeqCst);
                wait_for(&cancel);
            },
        );
        assert_eq!(block, Some(Block::Recording));

        let cancel = AtomicBool::new(false);
        let (value, block) = watched(&cancel, || None, Duration::from_secs(60), || 7);
        assert_eq!((value, block), (7, None));
        assert!(!cancel.load(Ordering::SeqCst));
    }
}
