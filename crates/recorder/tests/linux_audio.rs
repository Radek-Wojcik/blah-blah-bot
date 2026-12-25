//! Capture and session listing against a real PulseAudio or PipeWire server.
//!
//! The tests are silent and private: every one loads its own null sink, plays tones only into
//! it and unloads it again. Run them with `--ignored`.
//!
//! [`SessionMonitor`] measures the loudness of every playing application, so run them against
//! a server of their own rather than in a desktop session (see docs/LINUX.md).
//!
//! Tones are played by this test binary started again as a "player" process (see
//! [`player_process`]), on a schedule of absolute times on the monotonic clock.
#![cfg(target_os = "linux")]

use std::cell::RefCell;
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::thread::{sleep, JoinHandle};
use std::time::{Duration, Instant};

use libpulse_binding as pulse;
use pulse::callbacks::ListResult;
use pulse::context::{Context, FlagSet as ContextFlags, State as ContextState};
use pulse::def::BufferAttr;
use pulse::mainloop::standard::Mainloop;
use pulse::operation::{Operation, State as OperationState};
use pulse::sample::{Format, Spec};
use pulse::stream::{FlagSet as StreamFlags, SeekMode, State as StreamState, Stream};
use pulse::time::MicroSeconds;

use recorder::capture::{run_track, CaptureContext, SharedState, Source, TrackStatus};
use recorder::detect::{AppSession, Flow, Level, SessionState};
use recorder::journal::{Journal, JOURNAL_FILE_NAME};
use recorder::recovery::recover;
use recorder::sessions::{list_sessions, list_sessions_with_capture, SessionMonitor};
use recorder::sysutil::monotonic_hns;
use recorder::timeline::SAMPLE_RATE;
use recorder::wav::read_samples;

const PLAYER_ENV: &str = "BBB_TEST_PLAYER";
const AMPLITUDE: f64 = 8_000.0;
/// One millisecond in 100 ns units.
const MS: u64 = 10_000;
/// Time a player gets to start before its schedule begins.
const LEAD_MS: u64 = 500;

fn ms(n: u64) {
    sleep(Duration::from_millis(n));
}

fn sleep_until(hns: u64) {
    let now = monotonic_hns();
    sleep(Duration::from_nanos(hns.saturating_sub(now) * 100));
}

// A minimal client of the audio server.

struct Server {
    context: Context,
    mainloop: Mainloop,
}

impl Server {
    fn connect() -> Self {
        let mainloop = Mainloop::new().unwrap();
        let context = Context::new(&mainloop, "bbb-test").unwrap();
        let mut server = Self { context, mainloop };
        server
            .context
            .connect(None, ContextFlags::NOAUTOSPAWN, None)
            .unwrap();
        while server.context.get_state() != ContextState::Ready {
            assert!(server.context.get_state().is_good(), "no audio server");
            server.turn();
        }
        server
    }

    fn turn(&mut self) {
        self.mainloop.prepare(Some(MicroSeconds(2_000))).unwrap();
        self.mainloop.poll().unwrap();
        self.mainloop.dispatch().unwrap();
    }

    fn wait<C: ?Sized>(&mut self, operation: Operation<C>) {
        let deadline = Instant::now() + Duration::from_secs(3);
        while operation.get_state() == OperationState::Running {
            assert!(
                Instant::now() < deadline,
                "the audio server does not answer"
            );
            self.turn();
        }
    }

    /// Playback streams on the sink of this name.
    fn inputs_on(&mut self, sink: &str) -> Vec<u32> {
        let index = Rc::new(RefCell::new(None));
        let found = Rc::clone(&index);
        let operation = self
            .context
            .introspect()
            .get_sink_info_by_name(sink, move |result| {
                if let ListResult::Item(sink) = result {
                    *found.borrow_mut() = Some(sink.index);
                }
            });
        self.wait(operation);
        let sink = index.borrow().expect("the sink exists");
        let inputs = Rc::new(RefCell::new(Vec::new()));
        let found = Rc::clone(&inputs);
        let operation = self
            .context
            .introspect()
            .get_sink_input_info_list(move |result| {
                if let ListResult::Item(input) = result {
                    if input.sink == sink {
                        found.borrow_mut().push(input.index);
                    }
                }
            });
        self.wait(operation);
        inputs.take()
    }

    /// Level meters of this process on these playback streams. PipeWire names the stream
    /// that a meter records in `target.object`; PulseAudio names none, so all count there.
    fn own_meters(&mut self, inputs: &[u32]) -> usize {
        let own = std::process::id().to_string();
        let targets: Vec<String> = inputs.iter().map(ToString::to_string).collect();
        let count = Rc::new(RefCell::new(0));
        let found = Rc::clone(&count);
        let operation = self
            .context
            .introspect()
            .get_source_output_info_list(move |result| {
                let ListResult::Item(output) = result else {
                    return;
                };
                let value = |key| output.proplist.get_str(key);
                let on_pipewire = value("stream.monitor").as_deref() == Some("true")
                    && value("target.object").is_some_and(|t| targets.contains(&t));
                let on_pulseaudio = output.resample_method.as_deref() == Some("peaks");
                if value("application.process.id").as_ref() == Some(&own)
                    && (on_pipewire || on_pulseaudio)
                {
                    *found.borrow_mut() += 1;
                }
            });
        self.wait(operation);
        let n = *count.borrow();
        n
    }
}

/// A sink that plays into nothing, removed when dropped.
struct NullSink {
    name: String,
    module: u32,
}

impl NullSink {
    fn load(label: &str) -> Self {
        let name = format!("bbb_test_{label}_{}", std::process::id());
        let mut server = Server::connect();
        let module = Rc::new(RefCell::new(None));
        let loaded = Rc::clone(&module);
        // Without `norewinds` the null sink of PulseAudio plays about a second late.
        let arguments = format!("sink_name={name} norewinds=1");
        let operation =
            server
                .context
                .introspect()
                .load_module("module-null-sink", &arguments, move |index| {
                    *loaded.borrow_mut() = Some(index)
                });
        server.wait(operation);
        let module = module.borrow().expect("module-null-sink loaded");
        assert_ne!(module, u32::MAX, "module-null-sink refused");
        // The sink and its monitor appear shortly after the module.
        ms(200);
        Self { name, module }
    }
}

impl Drop for NullSink {
    fn drop(&mut self) {
        let mut server = Server::connect();
        let operation = server
            .context
            .introspect()
            .unload_module(self.module, |_| {});
        server.wait(operation);
    }
}

// The player process.

/// One stretch of tone: when it starts after the base time, how long it lasts and its pitch
/// (0 plays silence). `resume` continues the previous stream, which stays paused in between.
#[derive(Debug, Clone, Copy)]
struct Note {
    at_ms: u64,
    len_ms: u64,
    hz: u32,
    resume: bool,
}

fn note(at_ms: u64, len_ms: u64, hz: u32) -> Note {
    Note {
        at_ms,
        len_ms,
        hz,
        resume: false,
    }
}

fn playback_stream(server: &mut Server, sink: &str) -> Stream {
    let spec = Spec {
        format: Format::S16le,
        channels: 1,
        rate: SAMPLE_RATE,
    };
    let mut stream = Stream::new(&mut server.context, "tone", &spec, None).unwrap();
    // 20 ms of buffer: what is written is heard almost at once.
    let buffer = BufferAttr {
        maxlength: u32::MAX,
        tlength: 640,
        prebuf: 0,
        minreq: 320,
        fragsize: u32::MAX,
    };
    // Never moved: if the null sink goes away the tone must not reach a real device.
    let flags = StreamFlags::DONT_MOVE | StreamFlags::ADJUST_LATENCY;
    stream
        .connect_playback(Some(sink), Some(&buffer), flags, None, None)
        .unwrap();
    while stream.get_state() != StreamState::Ready {
        assert!(stream.get_state().is_good(), "playback stream refused");
        server.turn();
    }
    stream
}

fn set_corked(server: &mut Server, stream: &mut Stream, corked: bool) {
    let operation = stream.set_corked_state(corked, None);
    server.wait(operation);
}

/// Write the samples of one note as the server asks for them, then wait until they are heard.
fn play(server: &mut Server, stream: &mut Stream, note: Note) {
    let total = note.len_ms as usize * SAMPLE_RATE as usize / 1000;
    let step = std::f64::consts::TAU * f64::from(note.hz) / f64::from(SAMPLE_RATE);
    let mut written = 0;
    while written < total {
        server.turn();
        assert!(stream.get_state() == StreamState::Ready, "stream lost");
        let room = stream.writable_size().unwrap_or(0) / 2;
        let now = room.min(total - written);
        if now == 0 {
            continue;
        }
        let bytes: Vec<u8> = (written..written + now)
            .flat_map(|i| ((AMPLITUDE * (step * i as f64).sin()) as i16).to_le_bytes())
            .collect();
        stream.write_copy(&bytes, 0, SeekMode::Relative).unwrap();
        written += now;
    }
    let operation = stream.drain(None);
    server.wait(operation);
}

/// `sink|base_hns|at:len:hz:resume,...`
fn run_player(order: &str) {
    let mut parts = order.split('|');
    let sink = parts.next().unwrap();
    let base: u64 = parts.next().unwrap().parse().unwrap();
    let notes = parts.next().unwrap().split(',').map(|text| {
        let n: Vec<u64> = text.split(':').map(|v| v.parse().unwrap()).collect();
        Note {
            at_ms: n[0],
            len_ms: n[1],
            hz: n[2] as u32,
            resume: n[3] == 1,
        }
    });
    let mut server = Server::connect();
    let mut stream: Option<Stream> = None;
    for note in notes {
        let start = base + note.at_ms * MS;
        if !note.resume {
            if let Some(mut old) = stream.take() {
                old.disconnect().unwrap();
                server.turn();
            }
        } else if let Some(paused) = stream.as_mut() {
            set_corked(&mut server, paused, true);
        }
        sleep_until(start);
        match stream.as_mut() {
            Some(paused) => set_corked(&mut server, paused, false),
            None => stream = Some(playback_stream(&mut server, sink)),
        }
        play(&mut server, stream.as_mut().unwrap(), note);
    }
    if let Some(mut last) = stream {
        last.disconnect().unwrap();
        server.turn();
    }
}

/// Not a test: the body of the player processes. Without an order it does nothing.
#[test]
#[ignore = "needs an audio server"]
fn player_process() {
    if let Ok(order) = std::env::var(PLAYER_ENV) {
        run_player(&order);
    }
}

/// A shell with a player as its child, so that the player is a descendant of the process we
/// know. Its process group is killed when dropped.
struct Player(Child);

impl Player {
    fn spawn(sink: &NullSink, base_hns: u64, notes: &[Note]) -> Self {
        let notes: Vec<String> = notes
            .iter()
            .map(|n| format!("{}:{}:{}:{}", n.at_ms, n.len_ms, n.hz, u8::from(n.resume)))
            .collect();
        let order = format!("{}|{base_hns}|{}", sink.name, notes.join(","));
        let child = Command::new("sh")
            // The `:` keeps the shell from replacing itself with the player.
            .args(["-c", r#""$0" "$@"; :"#])
            .arg(std::env::current_exe().unwrap())
            .args(["--exact", "player_process", "--ignored"])
            .env(PLAYER_ENV, order)
            .stdout(Stdio::null())
            .process_group(0)
            .spawn()
            .unwrap();
        Self(child)
    }

    fn pid(&self) -> u32 {
        self.0.id()
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        if let Some(group) = rustix::process::Pid::from_raw(self.0.id() as i32) {
            // Fails when the whole group has already ended.
            let _ = rustix::process::kill_process_group(group, rustix::process::Signal::KILL);
        }
        let _ = self.0.wait();
    }
}

// Recording a track and reading it back.

/// A capture thread as the session runs it.
struct Recorded {
    dir: test_tmp::TestDir,
    context: Arc<CaptureContext>,
    state: SharedState,
    thread: Option<JoinHandle<()>>,
}

/// A finished track.
struct Track {
    samples: Vec<i16>,
    /// Time of the first sample on the monotonic clock.
    start_hns: u64,
}

impl Recorded {
    fn start(label: &str, source: Source) -> Self {
        let dir = test_tmp::TestDir::new(&format!("linux-audio-{label}"));
        let journal = Journal::create(&dir.path().join(JOURNAL_FILE_NAME)).unwrap();
        let context = Arc::new(CaptureContext::new(
            monotonic_hns(),
            Arc::new(Mutex::new(journal)),
            dir.path().to_path_buf(),
            u64::from(SAMPLE_RATE),
            true,
        ));
        let state = SharedState::default();
        let (shared, live) = (context.clone(), state.clone());
        let thread = std::thread::spawn(move || run_track(source, "track".into(), shared, live));
        Self {
            dir,
            context,
            state,
            thread: Some(thread),
        }
    }

    fn status(&self) -> (TrackStatus, Option<String>, Vec<String>) {
        let s = self.state.lock().unwrap();
        (s.status, s.error.clone(), s.init_log.clone())
    }

    /// Stop the thread, check how fast it reacted and read the track.
    fn finish(mut self) -> Track {
        let asked = Instant::now();
        self.context.stop.store(true, Ordering::Relaxed);
        self.thread.take().unwrap().join().unwrap();
        let took = asked.elapsed();
        assert!(took < Duration::from_millis(300), "stop took {took:?}");
        let (status, error, log) = self.status();
        assert_eq!(status, TrackStatus::Stopped, "{error:?} {log:?}");
        assert!(!log.is_empty());
        let manifest = recover(self.dir.path()).unwrap();
        let track = &manifest.tracks[0];
        let mut samples = Vec::new();
        for segment in &track.segments {
            let (_, part) = read_samples(&self.dir.path().join(&segment.file)).unwrap();
            samples.extend(part);
        }
        Track {
            samples,
            start_hns: self.context.clock_start_hns + (track.offset_ms * MS as f64) as u64,
        }
    }
}

impl Drop for Recorded {
    fn drop(&mut self) {
        self.context.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Amplitude of the sine of `hz` in `samples`.
fn amplitude(samples: &[i16], hz: u32) -> f64 {
    let w = std::f64::consts::TAU * f64::from(hz) / f64::from(SAMPLE_RATE);
    let (mut re, mut im) = (0.0, 0.0);
    for (i, &s) in samples.iter().enumerate() {
        re += f64::from(s) * (w * i as f64).cos();
        im += f64::from(s) * (w * i as f64).sin();
    }
    2.0 * (re * re + im * im).sqrt() / samples.len().max(1) as f64
}

/// Stretches of sound, as sample ranges; pauses under 50 ms do not split one.
fn bursts(samples: &[i16]) -> Vec<(usize, usize)> {
    let mut out: Vec<(usize, usize)> = Vec::new();
    let loud = samples
        .iter()
        .enumerate()
        .filter(|(_, s)| s.unsigned_abs() > 1_000);
    for (i, _) in loud {
        match out.last_mut() {
            Some((_, end)) if i - *end < SAMPLE_RATE as usize / 20 => *end = i,
            _ => out.push((i, i)),
        }
    }
    out
}

/// Check that the track holds exactly these notes at their times.
fn assert_notes(track: &Track, base_hns: u64, notes: &[Note]) {
    let found = bursts(&track.samples);
    let time_ms = |index: usize| {
        let hns = track.start_hns + index as u64 * MS * 1000 / u64::from(SAMPLE_RATE);
        (hns as f64 - base_hns as f64) / MS as f64
    };
    let heard: Vec<(f64, f64)> = found
        .iter()
        .map(|&(a, b)| (time_ms(a), time_ms(b)))
        .collect();
    println!("notes {notes:?}\nheard (ms after base) {heard:?}");
    assert_eq!(found.len(), notes.len(), "{heard:?}");
    for ((&(a, b), note), (start, end)) in found.iter().zip(notes).zip(&heard) {
        let late = start - note.at_ms as f64;
        assert!(
            (-100.0..100.0).contains(&late),
            "{note:?} starts at {start}"
        );
        let length = end - start;
        let missing = note.len_ms as f64 - length;
        assert!((-50.0..150.0).contains(&missing), "{note:?} lasts {length}");
        let level = amplitude(&track.samples[a..b], note.hz);
        assert!(level > AMPLITUDE * 0.6, "{note:?} has amplitude {level}");
    }
}

/// Length of the track against the time it was recorded.
fn assert_length(track: &Track, recorded_ms: u64) {
    let length = track.samples.len() as f64 * 1000.0 / f64::from(SAMPLE_RATE);
    let off = length - recorded_ms as f64;
    assert!(
        (-150.0..250.0).contains(&off),
        "{length} ms for {recorded_ms}"
    );
}

#[test]
#[ignore = "needs an audio server"]
fn a_process_track_holds_only_its_descendants() {
    let sink = NullSink::load("only");
    let base = monotonic_hns() + LEAD_MS * MS;
    let wanted = [note(400, 1_200, 440)];
    let target = Player::spawn(&sink, base, &wanted);
    let _other = Player::spawn(&sink, base, &[note(200, 1_600, 1_500)]);
    let started = Instant::now();
    let recording = Recorded::start(
        "only",
        Source::Process {
            pid: target.pid(),
            tree: true,
        },
    );
    sleep_until(base + 2_000 * MS);
    let recorded = started.elapsed().as_millis() as u64;
    let track = recording.finish();

    assert_notes(&track, base, &wanted);
    let foreign = amplitude(&track.samples, 1_500);
    assert!(foreign < 30.0, "the other player leaked in: {foreign}");
    assert_length(&track, recorded);
}

#[test]
#[ignore = "needs an audio server"]
fn streams_that_start_stop_and_resume_land_at_their_time() {
    let sink = NullSink::load("timing");
    let base = monotonic_hns() + LEAD_MS * MS;
    // A stream that starts late, its replacement, and the replacement again after a pause.
    let notes = [
        note(1_000, 600, 440),
        note(2_200, 600, 1_000),
        Note {
            resume: true,
            ..note(3_600, 600, 660)
        },
    ];
    let player = Player::spawn(&sink, base, &notes);
    let started = Instant::now();
    let recording = Recorded::start(
        "timing",
        Source::Process {
            pid: player.pid(),
            tree: true,
        },
    );
    sleep_until(base + 4_600 * MS);
    let recorded = started.elapsed().as_millis() as u64;
    let track = recording.finish();

    assert_notes(&track, base, &notes);
    assert_length(&track, recorded);
}

#[test]
#[ignore = "needs an audio server"]
fn a_microphone_and_a_system_track_record_a_named_device() {
    let sink = NullSink::load("mic");
    let base = monotonic_hns() + LEAD_MS * MS;
    let notes = [note(500, 1_000, 440)];
    let _player = Player::spawn(&sink, base, &notes);
    let started = Instant::now();
    let mic = Recorded::start("mic", Source::Mic(Some(sink.name.clone())));
    let system = Recorded::start("system", Source::System(Some(sink.name.to_uppercase())));
    sleep_until(base + 1_000 * MS);
    // The recorder's own streams must not look like a call.
    let own = std::process::id();
    let listed = list_sessions_with_capture().unwrap();
    assert!(!listed
        .iter()
        .any(|s| s.pid == own && s.flow == Flow::Capture));
    sleep_until(base + 1_900 * MS);
    let recorded = started.elapsed().as_millis() as u64;
    for track in [mic.finish(), system.finish()] {
        assert_notes(&track, base, &notes);
        assert_length(&track, recorded);
    }
}

#[test]
#[ignore = "needs an audio server"]
fn a_lost_device_is_opened_again_and_the_gap_is_kept() {
    let sink = NullSink::load("lost");
    let base = monotonic_hns() + LEAD_MS * MS;
    let notes = [note(200, 500, 440), note(2_700, 500, 1_000)];
    let _first = Player::spawn(&sink, base, &notes[..1]);
    let recording = Recorded::start("lost", Source::Mic(Some(sink.name.clone())));
    sleep_until(base + 1_000 * MS);
    // The device goes away and comes back under the same name, as headsets do.
    drop(sink);
    ms(300);
    let sink = NullSink::load("lost");
    let _second = Player::spawn(&sink, base, &notes[1..]);
    sleep_until(base + 3_500 * MS);
    let (status, error, log) = recording.status();
    assert_eq!(status, TrackStatus::Running, "{error:?}");
    assert!(log.iter().any(|l| l == "opened again: ok"), "{log:?}");
    assert_notes(&recording.finish(), base, &notes);
}

#[test]
#[ignore = "needs an audio server"]
fn an_unknown_device_fails_and_an_ended_process_records_silence() {
    let missing = Recorded::start("missing", Source::Mic(Some("bbb-no-such-device".into())));
    let mut ended = Command::new("true").spawn().unwrap();
    ended.wait().unwrap();
    let silent = Recorded::start(
        "ended",
        Source::Process {
            pid: ended.id(),
            tree: true,
        },
    );
    ms(700);
    let (status, error, log) = missing.status();
    assert_eq!(status, TrackStatus::Failed);
    assert!(error.unwrap().contains("no device"));
    assert_eq!(log.len(), 1, "{log:?}");

    let track = silent.finish();
    assert!(track.samples.iter().all(|&s| s == 0));
    assert_length(&track, 700);
}

/// Poll the monitor and keep the sessions of `pid`; a poll must be quick.
fn poll(monitor: &mut SessionMonitor, pid: u32) -> Vec<AppSession> {
    let asked = Instant::now();
    let sessions = monitor.poll().unwrap();
    let took = asked.elapsed();
    assert!(took < Duration::from_millis(100), "poll took {took:?}");
    sessions.into_iter().filter(|s| s.pid == pid).collect()
}

/// The pid of the player under the shell `wrapper`, once its stream is listed.
fn listed_player(wrapper: u32) -> u32 {
    let sessions = list_sessions().unwrap();
    let found = sessions.iter().find(|s| s.parent_pid == Some(wrapper));
    let session = found.expect("the player is listed");
    assert_eq!(session.state, "active");
    assert_eq!(session.flow, Flow::Render);
    assert!(session.process.starts_with("linux_audio"), "{session:?}");
    assert!(!session.device.is_empty() && !session.display_name.is_empty());
    assert_eq!(session.muted, Some(false));
    assert!(session.volume.is_some_and(|v| v > 0.0));
    session.pid
}

#[test]
#[ignore = "needs an audio server"]
fn sessions_name_the_playing_process_and_tell_sound_from_silence() {
    let sink = NullSink::load("sessions");
    let base = monotonic_hns() + LEAD_MS * MS;
    let loud = Player::spawn(&sink, base, &[note(0, 2_500, 440)]);
    let quiet = Player::spawn(&sink, base, &[note(0, 2_500, 0)]);
    let mut monitor = SessionMonitor::new(Vec::new()).unwrap();
    sleep_until(base + 500 * MS);
    let loud_pid = listed_player(loud.pid());
    let quiet_pid = listed_player(quiet.pid());

    // The first poll places the level meters, the next one reads them.
    poll(&mut monitor, loud_pid);
    ms(400);
    for (pid, level) in [(loud_pid, Level::High), (quiet_pid, Level::None)] {
        let found = poll(&mut monitor, pid);
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].flow, Flow::Render);
        assert_eq!(found[0].state, SessionState::Active);
        assert_eq!(found[0].peak, level, "{found:?}");
        ms(200);
    }
    let mut server = Server::connect();
    let inputs = server.inputs_on(&sink.name);
    assert_eq!(inputs.len(), 2);
    assert_eq!(server.own_meters(&inputs), 2);

    // Both players end; their sessions and meters go with them.
    sleep_until(base + 3_100 * MS);
    assert!(poll(&mut monitor, loud_pid).is_empty());
    ms(100);
    poll(&mut monitor, quiet_pid);
    ms(100);
    assert_eq!(server.own_meters(&inputs), 0);
}
