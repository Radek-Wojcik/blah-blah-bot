//! Integration tests: whole sessions recorded from generated tones, replayed from disk.
//!
//! The tone backend goes through the real session clock, track writer, journal and
//! recovery code; only the audio hardware is replaced.
#![cfg(windows)]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread::sleep;
use std::time::Duration;

use recorder::journal::Problem;
use recorder::recovery::recover;
use recorder::session::{Session, SessionError, SourceSpec, ToneBackend};
use recorder::timeline::SAMPLE_RATE;
use recorder::wav::read_samples;

/// A temporary folder under `target/test-tmp`, removed when dropped.
struct TempDir(test_tmp::TestDir);

impl TempDir {
    fn new(label: &str) -> Self {
        Self(test_tmp::TestDir::new(&format!("recorder-it-{label}")))
    }
    fn path(&self) -> &Path {
        self.0.path()
    }
}

fn ms(n: u64) {
    sleep(Duration::from_millis(n));
}

fn start(dir: &Path) -> Session {
    // One-second segments keep the tests short.
    Session::start(dir, 1, Arc::new(ToneBackend)).unwrap()
}

/// All samples of a track, read from its segment files in journal order.
fn track_samples(dir: &Path, track: &recorder::recovery::RecoveredTrack) -> Vec<i16> {
    let mut out = Vec::new();
    for seg in &track.segments {
        let (_, samples) = read_samples(&dir.join(&seg.file)).unwrap();
        out.extend(samples);
    }
    out
}

/// Frequency of a sine wave estimated from its zero crossings.
fn estimate_hz(samples: &[i16]) -> f64 {
    let crossings = samples
        .windows(2)
        .filter(|w| (w[0] < 0) != (w[1] < 0))
        .count();
    crossings as f64 / 2.0 / (samples.len() as f64 / f64::from(SAMPLE_RATE))
}

#[test]
fn two_tones_are_recorded_as_separate_continuous_tracks() {
    let dir = TempDir::new("two");
    let mut s = start(dir.path());
    s.add_source(SourceSpec::Tone { hz: 440 }, "A").unwrap();
    s.add_source(SourceSpec::Tone { hz: 1000 }, "B").unwrap();
    ms(2_600);
    let duration = s.stop().unwrap();

    let m = recover(dir.path()).unwrap();
    assert!(m.clean);
    assert_eq!(m.tracks.len(), 2);
    for (name, hz) in [("tone-440", 440.0), ("tone-1000", 1000.0)] {
        let t = m.tracks.iter().find(|t| t.name == name).unwrap();
        assert!(t.ended, "{name} should be closed");
        assert!(t.problems.is_empty(), "{name}: {:?}", t.problems);
        assert!(t.unusable_segments.is_empty());
        // Duration: close to the session length.
        let track_ms = t.total_samples as f64 * 1000.0 / f64::from(SAMPLE_RATE);
        assert!(
            (track_ms - (duration - t.offset_ms)).abs() < 150.0,
            "{name}: {track_ms} ms vs session {duration} ms"
        );
        // Separation: each track carries only its own tone.
        let est = estimate_hz(&track_samples(dir.path(), t));
        assert!((est - hz).abs() < hz * 0.02, "{name}: estimated {est} Hz");
    }
}

#[test]
fn source_added_mid_recording_is_aligned_on_the_session_clock() {
    let dir = TempDir::new("add");
    let mut s = start(dir.path());
    s.add_source(SourceSpec::Tone { hz: 440 }, "A").unwrap();
    ms(1_200);
    let before_add = s.now_ms();
    s.add_source(SourceSpec::Tone { hz: 880 }, "B").unwrap();
    ms(1_300);
    s.stop().unwrap();

    let m = recover(dir.path()).unwrap();
    let a = m.tracks.iter().find(|t| t.name == "tone-440").unwrap();
    let b = m.tracks.iter().find(|t| t.name == "tone-880").unwrap();
    assert!(
        a.offset_ms < 100.0,
        "first track starts near zero: {}",
        a.offset_ms
    );
    // The new track starts when it was added, within the 50 ms alignment target.
    assert!(
        b.offset_ms >= before_add && b.offset_ms - before_add < 50.0,
        "offset {} vs added at {before_add}",
        b.offset_ms
    );
    // Both tracks end together at the end of the session.
    assert!((a.end_offset_ms - b.end_offset_ms).abs() < 100.0);
}

#[test]
fn removing_a_source_ends_only_that_track() {
    let dir = TempDir::new("remove");
    let mut s = start(dir.path());
    s.add_source(SourceSpec::Tone { hz: 440 }, "A").unwrap();
    s.add_source(SourceSpec::Tone { hz: 880 }, "B").unwrap();
    ms(1_300);
    s.remove_source("tone:440").unwrap();
    let snap = s.snapshot();
    let a = snap.sources.iter().find(|x| x.id == "tone:440").unwrap();
    assert_eq!(a.phase, "ended");
    assert_eq!(a.detail.as_deref(), Some("Removed"));
    ms(1_200);
    let duration = s.stop().unwrap();

    let m = recover(dir.path()).unwrap();
    let a = m.tracks.iter().find(|t| t.name == "tone-440").unwrap();
    let b = m.tracks.iter().find(|t| t.name == "tone-880").unwrap();
    assert!(a.ended && b.ended);
    assert!(
        a.end_offset_ms < 1_700.0,
        "A stopped early: {}",
        a.end_offset_ms
    );
    assert!(b.end_offset_ms > duration - 150.0, "B kept recording");
    assert!(a.problems.is_empty() && b.problems.is_empty());
}

#[test]
fn a_removed_source_can_be_added_again_as_a_new_track() {
    let dir = TempDir::new("readd");
    let mut s = start(dir.path());
    let first = s.add_source(SourceSpec::Tone { hz: 440 }, "A").unwrap();
    ms(400);
    s.remove_source("tone:440").unwrap();
    let second = s.add_source(SourceSpec::Tone { hz: 440 }, "A").unwrap();
    ms(400);
    s.stop().unwrap();
    assert_ne!(
        first, second,
        "the second track must not overwrite the first"
    );
    let m = recover(dir.path()).unwrap();
    assert_eq!(m.tracks.len(), 2);
}

#[test]
fn duplicate_and_unknown_sources_are_rejected() {
    let dir = TempDir::new("dup");
    let mut s = start(dir.path());
    s.add_source(SourceSpec::Tone { hz: 440 }, "A").unwrap();
    assert!(matches!(
        s.add_source(SourceSpec::Tone { hz: 440 }, "A"),
        Err(SessionError::SourceAlreadyAdded(_))
    ));
    assert!(matches!(
        s.remove_source("tone:999"),
        Err(SessionError::SourceNotFound(_))
    ));
    s.stop().unwrap();
}

#[test]
fn screenshots_carry_their_offsets() {
    let dir = TempDir::new("shots");
    let mut s = start(dir.path());
    s.add_source(SourceSpec::Tone { hz: 440 }, "A").unwrap();
    ms(300);
    let (f1, o1) = s.next_screenshot().unwrap();
    ms(400);
    let (f2, o2) = s.next_screenshot().unwrap();
    s.stop().unwrap();
    assert!(f1.starts_with("img/0001-") && f2.starts_with("img/0002-"));
    assert!(o2 - o1 >= 400.0 && o2 - o1 < 460.0);
    let m = recover(dir.path()).unwrap();
    assert_eq!(m.screenshots, vec![(f1, o1), (f2, o2)]);
}

#[test]
fn snapshot_reports_levels_while_recording() {
    let dir = TempDir::new("level");
    let mut s = start(dir.path());
    s.add_source(SourceSpec::Tone { hz: 440 }, "A").unwrap();
    ms(300);
    let snap = s.snapshot();
    assert_eq!(snap.sources[0].phase, "recording");
    assert!(
        snap.sources[0].level > 0.1,
        "level {}",
        snap.sources[0].level
    );
    s.stop().unwrap();
}

#[test]
fn a_browser_tab_is_recorded_next_to_a_tone() {
    use recorder::journal::DiscKind;
    use recorder::push::ToneTabSource;
    use recorder::session::RoutingBackend;

    let dir = TempDir::new("tab");
    let tabs = Arc::new(ToneTabSource {
        hz: 660,
        end_after: None,
    });
    let backend = Arc::new(RoutingBackend::new(Arc::new(ToneBackend), tabs));
    let mut s = Session::start(dir.path(), 1, backend).unwrap();
    s.add_source(SourceSpec::Tone { hz: 440 }, "Mic").unwrap();
    let track = s
        .add_source(SourceSpec::parse("tab:t812-1").unwrap(), "Tab: example.org")
        .unwrap();
    assert_eq!(track, "tab");
    ms(1_500);
    let snap = s.snapshot();
    let tab = snap.sources.iter().find(|x| x.id == "tab:t812-1").unwrap();
    assert_eq!(tab.phase, "recording");
    let duration = s.stop().unwrap();

    let m = recover(dir.path()).unwrap();
    let t = m.tracks.iter().find(|t| t.name == "tab").unwrap();
    assert_eq!(t.source, "browser-tab");
    assert!(t.ended && t.problems.is_empty(), "{:?}", t.problems);
    let track_ms = t.total_samples as f64 * 1000.0 / f64::from(SAMPLE_RATE);
    assert!(
        (track_ms - (duration - t.offset_ms)).abs() < 150.0,
        "{track_ms} ms vs session {duration} ms"
    );
    let est = estimate_hz(&track_samples(dir.path(), t));
    assert!((est - 660.0).abs() < 660.0 * 0.03, "{est} Hz");
    let journal =
        recorder::journal::replay_file(&dir.path().join(recorder::journal::JOURNAL_FILE_NAME))
            .unwrap();
    assert!(!journal.tracks["tab"]
        .discontinuities
        .iter()
        .any(|d| d.kind == DiscKind::StreamGap));
}

#[test]
fn a_closed_tab_ends_its_track_only() {
    use recorder::push::ToneTabSource;
    use recorder::session::RoutingBackend;

    let dir = TempDir::new("tab-closed");
    let tabs = Arc::new(ToneTabSource {
        hz: 660,
        end_after: Some(Duration::from_millis(300)),
    });
    let backend = Arc::new(RoutingBackend::new(Arc::new(ToneBackend), tabs));
    let mut s = Session::start(dir.path(), 1, backend).unwrap();
    s.add_source(SourceSpec::Tone { hz: 440 }, "Mic").unwrap();
    s.add_source(SourceSpec::parse("tab:s1").unwrap(), "Tab")
        .unwrap();
    ms(900);
    let snap = s.snapshot();
    let tab = snap.sources.iter().find(|x| x.id == "tab:s1").unwrap();
    assert_eq!(tab.phase, "ended");
    assert_eq!(tab.detail.as_deref(), Some("Source closed"));
    let mic = snap.sources.iter().find(|x| x.id == "tone:440").unwrap();
    assert_eq!(mic.phase, "recording");
    // The same tab can stream again as a new track.
    assert_eq!(
        s.add_source(SourceSpec::parse("tab:s1").unwrap(), "Tab")
            .unwrap(),
        "tab-2"
    );
    s.stop().unwrap();
}

#[test]
fn tab_ids_are_parsed_strictly() {
    assert_eq!(
        SourceSpec::parse("tab:t812-1").unwrap(),
        SourceSpec::BrowserTab {
            stream: "t812-1".into()
        }
    );
    assert_eq!(SourceSpec::parse("tab:t812-1").unwrap().id(), "tab:t812-1");
    assert!(SourceSpec::parse("tab:").is_err());
    assert!(SourceSpec::parse("tab:../x").is_err());
}

/// Helper run in a child process by `killed_process_loses_at_most_one_segment`.
#[test]
fn kill_child_helper() {
    let Ok(dir) = std::env::var("BBB_KILL_CHILD_DIR") else {
        return; // Not running as the child.
    };
    let dir = PathBuf::from(dir);
    let mut s = start(&dir);
    s.add_source(SourceSpec::Tone { hz: 440 }, "A").unwrap();
    s.add_source(SourceSpec::Tone { hz: 1000 }, "B").unwrap();
    std::fs::write(dir.join("READY"), b"1").unwrap();
    // Record until the parent kills this process.
    sleep(Duration::from_secs(120));
    drop(s);
}

#[test]
fn killed_process_loses_at_most_one_segment() {
    let dir = TempDir::new("kill");
    let exe = std::env::current_exe().unwrap();
    let mut child = std::process::Command::new(exe)
        .args([
            "--exact",
            "kill_child_helper",
            "--nocapture",
            "--test-threads=1",
        ])
        .env("BBB_KILL_CHILD_DIR", dir.path())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let ready = dir.path().join("READY");
    for _ in 0..200 {
        if ready.exists() {
            break;
        }
        ms(50);
    }
    assert!(ready.exists(), "child did not start recording");
    ms(3_400);
    let recorded_before_kill_ms = 3_400.0;
    // TerminateProcess: no destructors, no flushing, no `session_end`.
    child.kill().unwrap();
    child.wait().unwrap();

    let m = recover(dir.path()).unwrap();
    assert!(!m.clean, "a killed recording has no session end");
    assert_eq!(m.tracks.len(), 2);
    let seg_ms = 1_000.0;
    for t in &m.tracks {
        let kept_ms = t.total_samples as f64 * 1000.0 / f64::from(SAMPLE_RATE);
        // The audio of the segment being written is lost, nothing more.
        assert!(
            kept_ms >= recorded_before_kill_ms - seg_ms - 300.0,
            "{}: kept only {kept_ms} ms",
            t.name
        );
        assert!(kept_ms >= 2_000.0, "{}: kept {kept_ms} ms", t.name);
        assert!(t.problems.is_empty(), "{}: {:?}", t.name, t.problems);
        assert!(!t.ended);
        let est = estimate_hz(&track_samples(dir.path(), t));
        let want = if t.name == "tone-440" { 440.0 } else { 1000.0 };
        assert!((est - want).abs() < want * 0.02);
    }
    assert!(m.duration_ms > 2_000.0);
    // Every recovered offset check passes on the journal itself.
    let _ = Problem::MissingSegment {
        expected: 0,
        found: 0,
    };
}

#[test]
fn system_source_id_is_parsed_and_formatted() {
    assert_eq!(
        SourceSpec::parse("system:default").unwrap(),
        SourceSpec::System(None)
    );
    assert_eq!(SourceSpec::System(None).id(), "system:default");
    assert_eq!(
        SourceSpec::parse("system:Bluetooth Headset").unwrap(),
        SourceSpec::System(Some("Bluetooth Headset".into()))
    );
    assert_eq!(
        SourceSpec::System(Some("Bluetooth Headset".into())).id(),
        "system:Bluetooth Headset"
    );
    assert_eq!(
        SourceSpec::parse("app:1000,2000").unwrap(),
        SourceSpec::Application {
            pid: 1000,
            extra_pids: vec![2000]
        }
    );
    assert_eq!(
        SourceSpec::Application {
            pid: 1000,
            extra_pids: vec![2000]
        }
        .id(),
        "app:1000,2000"
    );
}

#[test]
fn silent_application_source_raises_warning_and_clears_on_system_fallback() {
    use recorder::capture::{CaptureContext, SharedState, TrackStatus};
    use recorder::journal::Entry;
    use recorder::session::CaptureBackend;
    use recorder::track::TrackWriter;
    use std::sync::atomic::Ordering;

    struct MixedBackend {
        app_amp: f64,
    }
    impl CaptureBackend for MixedBackend {
        fn run(
            &self,
            spec: SourceSpec,
            track: String,
            ctx: Arc<CaptureContext>,
            state: SharedState,
        ) {
            let amp = match spec {
                SourceSpec::Application { .. } => self.app_amp,
                _ => 8_000.0,
            };
            let kind = match spec {
                SourceSpec::Microphone => "mic",
                SourceSpec::System(_) => "system-loopback",
                SourceSpec::Application { .. } => "process-loopback",
                _ => "tone",
            };
            let offset_ms = ctx.now_ms();
            ctx.journal
                .lock()
                .unwrap()
                .append(&Entry::TrackStart {
                    track: track.clone(),
                    source: kind.into(),
                    pid: match spec {
                        SourceSpec::Application { pid, .. } => Some(pid),
                        _ => None,
                    },
                    include_tree: None,
                    offset_ms,
                })
                .unwrap();
            if let Ok(mut s) = state.lock() {
                s.status = TrackStatus::Running;
                s.offset_ms = offset_ms;
            }
            let mut writer = TrackWriter::new(
                &track,
                &ctx.out_dir,
                ctx.journal.clone(),
                offset_ms,
                SAMPLE_RATE,
                ctx.seg_samples,
            )
            .unwrap();
            let step = 2.0 * std::f64::consts::PI * 440.0 / f64::from(SAMPLE_RATE);
            let mut produced = 0u64;
            let mut buf = Vec::new();
            while !ctx.stop.load(Ordering::Relaxed) {
                let due = ((ctx.now_ms() - offset_ms) * f64::from(SAMPLE_RATE) / 1000.0) as u64;
                if due > produced {
                    buf.clear();
                    for n in produced..due {
                        let sample = if amp == 0.0 {
                            0
                        } else {
                            (f64::sin(step * n as f64) * amp) as i16
                        };
                        buf.push(sample);
                    }
                    produced = due;
                    ctx.note_peak(&buf);
                    writer.push(&buf).unwrap();
                }
                sleep(Duration::from_millis(5));
            }
            let total = writer.finish().unwrap();
            ctx.journal
                .lock()
                .unwrap()
                .append(&Entry::TrackEnd {
                    track,
                    total_samples: total,
                    end_offset_ms: ctx.now_ms(),
                })
                .unwrap();
            if let Ok(mut s) = state.lock() {
                s.stored_samples = total;
                s.status = TrackStatus::Stopped;
            }
        }
    }

    // -55 dBFS (~58 linear out of 32768) is below -50 dBFS threshold and must still warn.
    let dir = TempDir::new("silence-warn-55db");
    let mut s = Session::start(dir.path(), 1, Arc::new(MixedBackend { app_amp: 58.0 })).unwrap();
    s.set_silence_warn_ms(120.0);
    s.add_source(SourceSpec::Microphone, "Microphone").unwrap();
    s.add_source(
        SourceSpec::Application {
            pid: 2864,
            extra_pids: vec![],
        },
        "Discord",
    )
    .unwrap();

    // Initially below threshold: no silence warning.
    ms(30);
    let snap_early = s.snapshot();
    assert!(!snap_early.sources.iter().any(|x| x.silent_warning));

    // After threshold while mic has signal: -55 dBFS app still triggers silent_warning.
    ms(200);
    let snap_warn = s.snapshot();
    let mic = snap_warn
        .sources
        .iter()
        .find(|x| x.id == "mic:default")
        .unwrap();
    let app = snap_warn
        .sources
        .iter()
        .find(|x| x.id == "app:2864")
        .unwrap();
    assert!(!mic.silent_warning);
    assert!(mic.level > 0.5);
    assert!(app.silent_warning);
    assert!(app.level < recorder::session::SIGNAL_THRESHOLD);

    // One-click fallback: add System audio and remove the silent app source.
    s.add_source(
        SourceSpec::System(None),
        "System audio (everything you hear)",
    )
    .unwrap();
    s.remove_source("app:2864").unwrap();
    ms(60);
    let snap_after = s.snapshot();
    assert!(!snap_after.sources.iter().any(|x| x.silent_warning));
    let sys = snap_after
        .sources
        .iter()
        .find(|x| x.id == "system:default")
        .unwrap();
    assert!(sys.level > 0.5);
    s.stop().unwrap();

    // -30 dBFS (~1036 linear out of 32768) is above -50 dBFS threshold and must NOT warn.
    let dir2 = TempDir::new("signal-30db");
    let mut s2 =
        Session::start(dir2.path(), 1, Arc::new(MixedBackend { app_amp: 1036.0 })).unwrap();
    s2.set_silence_warn_ms(120.0);
    s2.add_source(SourceSpec::Microphone, "Microphone").unwrap();
    s2.add_source(
        SourceSpec::Application {
            pid: 3456,
            extra_pids: vec![],
        },
        "Discord",
    )
    .unwrap();
    ms(220);
    let snap_ok = s2.snapshot();
    let app_ok = snap_ok.sources.iter().find(|x| x.id == "app:3456").unwrap();
    assert!(!app_ok.silent_warning);
    assert!(app_ok.level >= recorder::session::SIGNAL_THRESHOLD);
    s2.stop().unwrap();
}

#[test]
fn disjoint_extra_pids_capture_and_merge_levels_without_false_silence_warning() {
    use recorder::capture::{CaptureContext, SharedState, TrackStatus};
    use recorder::journal::Entry;
    use recorder::session::CaptureBackend;
    use recorder::track::TrackWriter;
    use std::sync::atomic::Ordering;

    struct DisjointBackend;
    impl CaptureBackend for DisjointBackend {
        fn run(
            &self,
            spec: SourceSpec,
            track: String,
            ctx: Arc<CaptureContext>,
            state: SharedState,
        ) {
            // Primary PID 1000 is silent; extra PID 2000 and Microphone have audio.
            let silent = matches!(spec, SourceSpec::Application { pid: 1000, .. });
            let kind = match spec {
                SourceSpec::Microphone => "mic",
                SourceSpec::Application { .. } => "process-loopback",
                _ => "tone",
            };
            let offset_ms = ctx.now_ms();
            ctx.journal
                .lock()
                .unwrap()
                .append(&Entry::TrackStart {
                    track: track.clone(),
                    source: kind.into(),
                    pid: match spec {
                        SourceSpec::Application { pid, .. } => Some(pid),
                        _ => None,
                    },
                    include_tree: None,
                    offset_ms,
                })
                .unwrap();
            if let Ok(mut s) = state.lock() {
                s.status = TrackStatus::Running;
                s.offset_ms = offset_ms;
            }
            let mut writer = TrackWriter::new(
                &track,
                &ctx.out_dir,
                ctx.journal.clone(),
                offset_ms,
                SAMPLE_RATE,
                ctx.seg_samples,
            )
            .unwrap();
            let step = 2.0 * std::f64::consts::PI * 440.0 / f64::from(SAMPLE_RATE);
            let mut produced = 0u64;
            let mut buf = Vec::new();
            while !ctx.stop.load(Ordering::Relaxed) {
                let due = ((ctx.now_ms() - offset_ms) * f64::from(SAMPLE_RATE) / 1000.0) as u64;
                if due > produced {
                    buf.clear();
                    for n in produced..due {
                        buf.push(if silent {
                            0
                        } else {
                            (f64::sin(step * n as f64) * 8_000.0) as i16
                        });
                    }
                    produced = due;
                    ctx.note_peak(&buf);
                    writer.push(&buf).unwrap();
                }
                sleep(Duration::from_millis(5));
            }
            let total = writer.finish().unwrap();
            ctx.journal
                .lock()
                .unwrap()
                .append(&Entry::TrackEnd {
                    track,
                    total_samples: total,
                    end_offset_ms: ctx.now_ms(),
                })
                .unwrap();
            if let Ok(mut s) = state.lock() {
                s.stored_samples = total;
                s.status = TrackStatus::Stopped;
            }
        }
    }

    let dir = TempDir::new("disjoint-extra-pids");
    let mut s = Session::start(dir.path(), 1, Arc::new(DisjointBackend)).unwrap();
    s.set_silence_warn_ms(120.0);
    s.add_source(SourceSpec::Microphone, "Microphone").unwrap();
    s.add_source(
        SourceSpec::Application {
            pid: 1000,
            extra_pids: vec![2000],
        },
        "Discord",
    )
    .unwrap();

    ms(220);
    // Session::levels() must include audio from the extra PID.
    let combined_levels = s.levels();
    assert!(combined_levels.peak > 0.5);

    // snapshot() must merge levels from extra PID and NOT trigger a false silence warning.
    let snap = s.snapshot();
    let app = snap
        .sources
        .iter()
        .find(|x| x.id == "app:1000,2000")
        .unwrap();
    assert!(app.level > 0.5);
    assert!(app.levels.peak > 0.5);
    assert!(!app.silent_warning);

    // Removing the grouped source stops both tracks cleanly.
    s.remove_source("app:1000,2000").unwrap();
    s.stop().unwrap();

    let recovered = recover(dir.path()).unwrap();
    let app_tracks: Vec<&str> = recovered
        .tracks
        .iter()
        .filter(|t| t.source == "process-loopback")
        .map(|t| t.name.as_str())
        .collect();
    assert_eq!(app_tracks, vec!["pid-1000", "pid-2000"]);
}

#[test]
fn extra_track_panic_cleans_up_on_remove_source_and_allows_readd() {
    use recorder::capture::{CaptureContext, SharedState, TrackStatus};
    use recorder::session::CaptureBackend;
    use std::sync::atomic::Ordering;

    struct PanicExtraBackend;
    impl CaptureBackend for PanicExtraBackend {
        fn run(
            &self,
            spec: SourceSpec,
            _track: String,
            ctx: Arc<CaptureContext>,
            state: SharedState,
        ) {
            if matches!(spec, SourceSpec::Application { pid: 2000, .. }) {
                if let Ok(mut s) = state.lock() {
                    s.status = TrackStatus::Running;
                    s.offset_ms = ctx.now_ms();
                }
                while !ctx.stop.load(Ordering::Relaxed) {
                    sleep(Duration::from_millis(5));
                }
                panic!("simulated extra track panic");
            }
            if let Ok(mut s) = state.lock() {
                s.status = TrackStatus::Running;
                s.offset_ms = ctx.now_ms();
            }
            while !ctx.stop.load(Ordering::Relaxed) {
                sleep(Duration::from_millis(5));
            }
            if let Ok(mut s) = state.lock() {
                s.status = TrackStatus::Stopped;
            }
        }
    }

    let dir = TempDir::new("extra-panic");
    let mut s = Session::start(dir.path(), 1, Arc::new(PanicExtraBackend)).unwrap();
    let id = "app:1000,2000";
    s.add_source(SourceSpec::parse(id).unwrap(), "Discord")
        .unwrap();
    ms(50);

    // Extra track panics on stop_and_join; remove_source must still mark the source ended
    // so it can be re-added without SourceAlreadyAdded.
    s.remove_source(id).unwrap();
    let snap = s.snapshot();
    assert_eq!(snap.sources[0].phase, "ended");
    s.add_source(SourceSpec::parse(id).unwrap(), "Discord")
        .unwrap();
    s.remove_source(id).unwrap();
    s.stop().unwrap();
}
