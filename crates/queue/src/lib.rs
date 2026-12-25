//! Persistent processing queue.
//!
//! One job per meeting, split into resumable stages (see [`stage`]). The [`Supervisor`]
//! runs at most one stage at a time, asks a [`GpuGate`] before every stage that needs the
//! GPU, and records every transition in the store, so a crash resumes from the stage that
//! was interrupted.

pub mod cleanup;
pub mod context;
pub mod draft;
pub mod environment;
pub mod gpu;
pub mod job;
pub mod runner;
pub mod stage;
mod supervisor;
#[cfg(test)]
mod test_util;
pub mod transcript;
pub mod voices;
pub mod worker;

pub use stage::{
    audio_is_expendable, next_step, progress, progress_with_live, stage_weight, Next, Stage,
    AUDIO_DEPENDENT, STAGES,
};
pub use supervisor::{
    now_ms, DriveOptions, GateDecision, GpuGate, QueueError, QueueEvent, RunError, StageRunner,
    StepOutcome, Supervisor,
};
