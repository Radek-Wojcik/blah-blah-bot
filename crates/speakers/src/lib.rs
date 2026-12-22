//! Voice recognition logic that needs no model, database or audio: similarity between
//! embeddings, matching against profiles, profile updates and the choice of sample clips.
//!
//! Biometric data handled here never leaves the machine: this crate has no I/O at all.

mod clips;
mod matching;
mod profile;

pub use clips::{select_clips, select_clips_with, ClipParams, ClipSpan, Turn};
pub use matching::{
    assign_unique, classify, cosine, match_continuation_voices, normalize, Candidate, Decision,
    ProfileRef, Thresholds, TrackVoice, DEFAULT_AUTO_ACCEPT_THRESHOLD,
    DEFAULT_CONTINUATION_MATCH_MARGIN, DEFAULT_CONTINUATION_MATCH_THRESHOLD,
};
pub use profile::{
    centroid, is_manual_source_key, AddOutcome, Sample, SampleSet, DEFAULT_MAX_SAMPLES,
    MANUAL_ENROLL_SOURCE_PREFIX, MAX_MAX_SAMPLES, MAX_SAMPLES, MIN_MAX_SAMPLES, MIN_SAMPLE_MS,
};
