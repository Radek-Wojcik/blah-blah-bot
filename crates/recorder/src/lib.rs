//! Recorder core: capture of the microphone and of individual applications, segmented
//! writing of every track, and an append-only session journal that survives crashes.
//!
//! Every track is stored as 16 kHz mono 16-bit PCM in fixed-length WAVE segments
//! (`seg-NNNNN.wav`). All tracks share one session clock, so a track that starts later only
//! needs a start offset on that clock.
//!
//! Everything that talks to the operating system lives in one folder per platform (`windows`,
//! `linux`) with the same modules and signatures; [`platform`] is the one of this build. The
//! modules outside those folders are shared and re-export what the platform provides.

pub mod capture;
pub mod convert;
pub mod detect;
pub mod detect_trace;
pub mod drift;
pub mod error;
pub mod journal;
pub mod mic_tuning;
pub mod push;
pub mod recovery;
pub mod screenshot;
pub mod session;
pub mod sessions;
pub mod source_list;
pub mod source_state;
pub mod sysutil;
pub mod timeline;
pub mod track;
pub mod tracker;
pub mod wav;

#[cfg(target_os = "linux")]
#[path = "linux/mod.rs"]
mod platform;
#[cfg(windows)]
#[path = "windows/mod.rs"]
mod platform;

#[cfg(test)]
mod test_util;

pub use capture::{AudioLevels, LEVEL_BARS};
pub use error::{RecorderError, Result};
pub use platform::power::SystemWakeLock;
pub use session::RecordingSession;
