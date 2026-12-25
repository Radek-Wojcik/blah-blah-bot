//! PulseAudio capture threads: microphone, system sound and single applications.
//!
//! The microphone and the system sound are one record stream each, on a source or on the
//! monitor of a sink. An application is all playback streams of its process tree, each
//! recorded through its own monitor stream and mixed here on one timeline.
//!
//! The mix is fed to the track without pauses, with silence where nothing plays. The tracker
//! would fill a pause only when the next packet or the end of the track arrives: until then
//! no segment would grow (a crash would lose the pause) and every pause of the application
//! would be journaled as an irregularity.

use std::cell::Cell;
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::thread::sleep;
use std::time::{Duration, Instant};

use libpulse_binding::stream::FlagSet as StreamFlags;

use super::pulse::{self, Connection, Devices, Recording, StreamInfo, Target};
use crate::capture::{
    report_result, set_state, CaptureContext, SharedState, Source, TrackRecorder,
};
use crate::convert::Format;
use crate::error::{RecorderError, Result};
use crate::sysutil::monotonic_hns;
use crate::timeline::SAMPLE_RATE;
use crate::tracker::PacketFlags;

/// Block size asked of the server: 20 ms of 16-bit samples.
const FRAGMENT_BYTES: u32 = SAMPLE_RATE / 50 * 2;
/// Longest wait for audio in one turn of a capture loop, so that `stop` is seen quickly.
const TURN: Duration = Duration::from_millis(20);
/// Default devices and playback streams are looked at again this often ...
const CHECK_EVERY: Duration = Duration::from_millis(500);
/// ... and playback streams also after a change the server reports, but not more often than
/// this.
const CHECK_AFTER_CHANGE: Duration = Duration::from_millis(50);
/// A lost device or server is tried again this often ...
const RETRY_EVERY: Duration = Duration::from_millis(500);
/// ... and the track fails when it has not come back after this long.
const GIVE_UP_AFTER: Duration = Duration::from_secs(10);
/// A vanished playback stream is still read this long, for the blocks on their way.
const LINGER: Duration = Duration::from_millis(300);
/// Lines kept in the log of open attempts; browsers open a stream per tab and video.
const LOG_LINES: usize = 64;

/// A latency above this is not believed for a device (Bluetooth stays well below).
const MAX_DEVICE_LATENCY_HNS: u64 = 5_000_000;
/// The same for the monitor of one playback stream, which is live. After a pause the server
/// reports the length of the pause as latency and corrects it only over seconds.
const MAX_STREAM_LATENCY_HNS: u64 = 1_000_000;

/// Duration of one stored sample in the 100 ns units of the monotonic clock.
const HNS_PER_SAMPLE: u64 = 10_000_000 / SAMPLE_RATE as u64;
/// A measured timestamp this close to the expected one is used as it is.
const STAMP_JITTER_HNS: u64 = 200_000;
/// A measured timestamp further off is believed only after it stayed off this long.
const STAMP_PERSIST_HNS: u64 = 5_000_000;

/// The mix is stored this far behind the clock, so that late blocks of any stream fit in.
const HOLD_BACK: i64 = SAMPLE_RATE as i64 / 4;
/// A stream stays where its previous block ended while its measured position is this close.
const ANCHOR_TOLERANCE: i64 = SAMPLE_RATE as i64 * 80 / 1000;
/// Samples a stream must deliver at another position before it is moved there.
const REANCHOR_AFTER: usize = SAMPLE_RATE as usize / 2;
/// Longest block handed to the track at once, in samples.
const MAX_BLOCK: i64 = SAMPLE_RATE as i64 / 10;

fn duration_hns(samples: usize) -> u64 {
    samples as u64 * HNS_PER_SAMPLE
}

/// Add one line to the log of open attempts.
fn note(state: &SharedState, line: String) {
    tracing::debug!(line, "audio source");
    set_state(state, |s| {
        if s.init_log.len() < LOG_LINES {
            s.init_log.push(line);
        }
    });
}

/// Thread body for one track: opens the source, captures until `shared.stop` is set (or an
/// error occurs) and finishes the track. Progress and failure are reported through `state`.
pub fn run_track(source: Source, name: String, shared: Arc<CaptureContext>, state: SharedState) {
    tracing::info!(track = %name, "capture thread started");
    let result = match source {
        Source::Mic(_) | Source::System(_) => capture_device(&source, &name, &shared, &state),
        Source::Process { pid, tree: true } => {
            capture_process(&source, pid, &name, &shared, &state)
        }
        Source::Process { tree: false, .. } => Err(RecorderError::audio(
            "open audio source",
            "recording everything except a process tree is not supported on Linux",
        )),
    };
    report_result(&name, &state, result);
}

// Microphone and system sound.

fn contains(text: &str, wanted: &str) -> bool {
    text.to_lowercase().contains(&wanted.to_lowercase())
}

/// Name of the source that a microphone or system-sound track records from.
fn choose_source(source: &Source, devices: &Devices) -> Option<String> {
    let monitor_of_sink = |wanted: &dyn Fn(&pulse::Sink) -> bool| {
        let sink = devices.sinks.iter().find(|s| wanted(s))?;
        Some(sink.monitor.clone())
    };
    match source {
        Source::Mic(None) => devices.default_source.clone(),
        Source::Mic(Some(text)) => {
            let matching = |monitors: bool| {
                devices.sources.iter().find(|s| {
                    s.is_monitor == monitors
                        && (contains(&s.name, text) || contains(&s.description, text))
                })
            };
            let found = matching(false).or_else(|| matching(true))?;
            Some(found.name.clone())
        }
        Source::System(None) => {
            let default = devices.default_sink.as_deref()?;
            monitor_of_sink(&|s| s.name == default)
        }
        Source::System(Some(text)) => {
            monitor_of_sink(&|s| contains(&s.name, text) || contains(&s.description, text))
        }
        Source::Process { .. } => None,
    }
}

/// Turns arrival times and latencies of one stream into packet timestamps.
#[derive(Debug, Default)]
struct Stamper {
    /// Timestamp the next block has if nothing was lost.
    expected: Option<u64>,
    /// Since when the measurements disagree with `expected`.
    off_since: Option<u64>,
}

impl Stamper {
    /// Timestamp of a block of `samples` read at `arrival`, whose first sample was then
    /// `latency` old. `None` when the measurement cannot be trusted.
    fn stamp(&mut self, arrival: u64, latency: Option<u64>, samples: usize) -> Option<u64> {
        let length = duration_hns(samples);
        let measured = latency.map(|l| arrival.saturating_sub(l));
        let Some(expected) = self.expected else {
            // The first block places the stream on the clock; without a latency its own
            // length is the least it can be old.
            let start = measured.unwrap_or_else(|| arrival.saturating_sub(length));
            self.expected = Some(start + length);
            return Some(start);
        };
        let trusted = measured.filter(|m| {
            if m.abs_diff(expected) <= STAMP_JITTER_HNS {
                return true;
            }
            let since = *self.off_since.get_or_insert(arrival);
            arrival.saturating_sub(since) >= STAMP_PERSIST_HNS
        });
        if trusted.is_some() {
            self.off_since = None;
        }
        self.expected = Some(trusted.unwrap_or(expected) + length);
        trusted
    }
}

/// The record stream of a microphone or system-sound track.
struct DeviceStream {
    // Declared before the connection: it must be dropped first.
    recording: Recording,
    connection: Connection,
    stamper: Stamper,
    device: String,
    checked: Instant,
}

impl DeviceStream {
    fn open(source: &Source) -> Result<Self> {
        let mut connection = Connection::open()?;
        let devices = connection.devices()?;
        let device = choose_source(source, &devices).ok_or_else(|| {
            RecorderError::audio("open audio source", format!("no device for {source:?}"))
        })?;
        let timing = StreamFlags::AUTO_TIMING_UPDATE | StreamFlags::INTERPOLATE_TIMING;
        let target = Target::Source(&device);
        let recording = connection.record(target, SAMPLE_RATE, FRAGMENT_BYTES, timing)?;
        connection.wait_ready(&recording)?;
        Ok(Self {
            recording,
            connection,
            stamper: Stamper::default(),
            device,
            checked: Instant::now(),
        })
    }

    /// True when the default device that the track follows is now another one.
    fn default_changed(&mut self, source: &Source) -> Result<bool> {
        let follows = matches!(source, Source::Mic(None) | Source::System(None));
        if !follows || self.checked.elapsed() < CHECK_EVERY {
            return Ok(false);
        }
        self.checked = Instant::now();
        let devices = self.connection.devices()?;
        Ok(choose_source(source, &devices).is_some_and(|d| d != self.device))
    }

    /// Store every block that has arrived. `Ok(false)` when the stream is lost.
    fn store(&mut self, recorder: &mut TrackRecorder) -> Result<bool> {
        loop {
            let packet = match self.recording.read() {
                Ok(Some(packet)) => packet,
                Ok(None) => return Ok(self.recording.is_alive()),
                Err(e) => {
                    tracing::warn!(error = %e, "audio stream lost");
                    return Ok(false);
                }
            };
            let latency = packet.latency.filter(|l| *l <= MAX_DEVICE_LATENCY_HNS);
            let stamp = self
                .stamper
                .stamp(monotonic_hns(), latency, packet.samples.len());
            let flags = PacketFlags {
                discontinuity: packet.lost,
                ..PacketFlags::default()
            };
            recorder.packet(stamp, &packet.samples, flags)?;
        }
    }
}

/// A source that is being opened again after it was lost.
struct Outage {
    since: Instant,
    tried: Option<Instant>,
}

impl Outage {
    fn new() -> Self {
        Self {
            since: Instant::now(),
            tried: None,
        }
    }

    /// Open again when it is time to; an error once that failed for too long.
    fn retry<T>(
        &mut self,
        state: &SharedState,
        open: impl FnOnce() -> Result<T>,
    ) -> Result<Option<T>> {
        if self.tried.is_some_and(|t| t.elapsed() < RETRY_EVERY) {
            return Ok(None);
        }
        self.tried = Some(Instant::now());
        match open() {
            Ok(opened) => {
                note(state, "opened again: ok".into());
                Ok(Some(opened))
            }
            Err(e) if self.since.elapsed() >= GIVE_UP_AFTER => Err(e),
            Err(e) => {
                note(state, format!("open again: {e}"));
                Ok(None)
            }
        }
    }
}

/// One turn with an open stream. `Ok(false)` when it has to be opened again, either because
/// it is lost or because the default device changed.
fn device_turn(
    stream: &mut DeviceStream,
    source: &Source,
    recorder: &mut TrackRecorder,
) -> Result<bool> {
    let turned = stream
        .connection
        .turn(TURN)
        .and_then(|()| stream.default_changed(source));
    // What has arrived is stored in any case, also from a stream that is given up.
    let alive = stream.store(recorder)?;
    match turned {
        Ok(changed) => Ok(alive && !changed),
        Err(e) => {
            tracing::warn!(error = %e, "audio server connection lost");
            Ok(false)
        }
    }
}

fn capture_device(
    source: &Source,
    name: &str,
    shared: &Arc<CaptureContext>,
    state: &SharedState,
) -> Result<()> {
    let label = Format::Pcm16Mono16k.label();
    let opened = DeviceStream::open(source);
    match &opened {
        Ok(stream) => note(state, format!("{label}, {}: ok", stream.device)),
        Err(e) => note(state, format!("{label}: {e}")),
    }
    let mut stream = Some(opened?);
    let mut recorder = TrackRecorder::start(source, label, name, shared, state)?;
    let mut outage = Outage::new();
    while !shared.stop.load(Ordering::Relaxed) {
        recorder.tick();
        if let Some(open) = stream.as_mut() {
            if !device_turn(open, source, &mut recorder)? {
                stream = None;
                outage = Outage::new();
            }
        } else {
            stream = outage.retry(state, || DeviceStream::open(source))?;
            sleep(TURN);
        }
    }
    if let Some(open) = stream.as_mut() {
        // A lost connection has nothing more to deliver; what it did deliver is stored.
        let _ = open.connection.drain();
        open.store(&mut recorder)?;
    }
    recorder.finish()
}

// One application.

/// Where the next block of one playback stream goes, in samples of the mix.
#[derive(Debug, Default)]
struct Cursor {
    next: Option<i64>,
    /// Samples delivered since the measured position left `next`.
    off: usize,
}

impl Cursor {
    /// Position of a block of `len` samples that was measured to start at `measured`.
    /// Blocks follow each other exactly. A measurement far ahead is a pause of the stream and
    /// is taken at once (holding back would put new audio into the part already stored); one
    /// far behind would make the stream overlap itself and is believed only when it stays.
    fn place(&mut self, measured: i64, len: usize) -> i64 {
        let position = match self.next {
            Some(next) if next - measured > ANCHOR_TOLERANCE => {
                self.off += len;
                if self.off >= REANCHOR_AFTER {
                    measured
                } else {
                    next
                }
            }
            Some(next) if measured - next <= ANCHOR_TOLERANCE => {
                self.off = 0;
                next
            }
            _ => measured,
        };
        if position == measured {
            self.off = 0;
        }
        self.next = Some(position + len as i64);
        position
    }
}

/// The sum of all streams of an application on the timeline of its track.
#[derive(Debug)]
struct Mixer {
    /// Monotonic time of sample 0.
    origin: u64,
    /// Samples handed to the track so far.
    taken: i64,
    /// The sum from sample `taken` on; wider than a sample so that the order of adding does
    /// not matter.
    pending: VecDeque<i32>,
    /// Audio was lost since the last block was taken.
    lost: bool,
}

impl Mixer {
    fn new(origin: u64) -> Self {
        Self {
            origin,
            taken: 0,
            pending: VecDeque::new(),
            lost: false,
        }
    }

    fn position(&self, hns: u64) -> i64 {
        (hns as i64 - self.origin as i64) / HNS_PER_SAMPLE as i64
    }

    /// Add one block of a stream whose first sample was measured at time `start`. Whatever
    /// lies before the part already taken cannot be added any more.
    fn add(&mut self, cursor: &mut Cursor, start: u64, samples: &[i16]) {
        let position = cursor.place(self.position(start), samples.len());
        let late = (self.taken - position).max(0) as usize;
        if late >= samples.len() {
            // Audio from before the track began is not a loss.
            self.lost |= self.taken > 0;
            return;
        }
        let from = (position + late as i64 - self.taken) as usize;
        let end = from + samples.len() - late;
        if self.pending.len() < end {
            self.pending.resize(end, 0);
        }
        for (sum, &sample) in self.pending.range_mut(from..end).zip(&samples[late..]) {
            *sum += i32::from(sample);
        }
    }

    /// The next block up to `hold_back` samples before `now`: the time of its first sample,
    /// the mix and whether audio was lost.
    fn take(&mut self, now: u64, hold_back: i64) -> Option<(u64, Vec<i16>, bool)> {
        let len = (self.position(now) - hold_back - self.taken).min(MAX_BLOCK);
        if len <= 0 {
            return None;
        }
        let start = self.origin + self.taken as u64 * HNS_PER_SAMPLE;
        let mixed = self.pending.len().min(len as usize);
        let mut block: Vec<i16> = self
            .pending
            .drain(..mixed)
            .map(|s| s.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16)
            .collect();
        block.resize(len as usize, 0);
        self.taken += len;
        Some((start, block, std::mem::take(&mut self.lost)))
    }
}

/// The processes that belong to the recorded one, remembered with their start time so that a
/// reused process id is not taken for the application, and so that children stay members when
/// their parents have ended.
#[derive(Debug, Default)]
struct Tree {
    members: HashMap<u32, u64>,
}

impl Tree {
    /// `lookup` gives the start time and parent of a running process.
    fn new(root: u32, lookup: impl Fn(u32) -> Option<(u64, Option<u32>)>) -> Self {
        let members = lookup(root).map(|(started, _)| (root, started));
        Self {
            members: members.into_iter().collect(),
        }
    }

    /// True when `pid` or one of its ancestors is a member.
    fn contains(&mut self, pid: u32, lookup: impl Fn(u32) -> Option<(u64, Option<u32>)>) -> bool {
        let mut chain = Vec::new();
        let mut next = Some(pid);
        while let Some(pid) = next.filter(|_| chain.len() < 64) {
            let Some((started, parent)) = lookup(pid) else {
                return false;
            };
            chain.push((pid, started));
            if self.members.get(&pid) == Some(&started) {
                self.members.extend(chain);
                return true;
            }
            next = parent;
        }
        false
    }
}

fn lineage(system: &sysinfo::System) -> impl Fn(u32) -> Option<(u64, Option<u32>)> + '_ {
    |pid| {
        let process = system.process(sysinfo::Pid::from_u32(pid))?;
        Some((
            process.start_time(),
            process.parent().map(sysinfo::Pid::as_u32),
        ))
    }
}

/// Age of the first sample of a block of a playback stream monitor: at least what has queued
/// up since it (long after a stall of this thread), or the latency when that is believable.
fn stream_age(queued: usize, latency: Option<u64>) -> u64 {
    let latency = latency.filter(|l| *l <= MAX_STREAM_LATENCY_HNS);
    duration_hns(queued).max(latency.unwrap_or(0))
}

/// The monitor stream of one playback stream of the application.
struct Lane {
    input: u32,
    client: Option<u32>,
    recording: Recording,
    cursor: Cursor,
    gone_since: Option<Instant>,
}

impl Lane {
    fn mix(&mut self, mixer: &mut Mixer) {
        loop {
            let packet = match self.recording.read() {
                Ok(Some(packet)) => packet,
                Ok(None) => return,
                Err(e) => {
                    tracing::warn!(input = self.input, error = %e, "application stream lost");
                    return;
                }
            };
            let age = stream_age(packet.queued, packet.latency);
            mixer.lost |= packet.lost;
            let start = monotonic_hns().saturating_sub(age);
            mixer.add(&mut self.cursor, start, &packet.samples);
        }
    }

    /// A lane is dropped when its stream failed, or some time after its playback stream went
    /// away (not while the server has not answered, see [`Recording::is_pending`]).
    fn finished(&self) -> bool {
        let gone = self.gone_since.is_some_and(|t| t.elapsed() >= LINGER);
        !self.recording.is_alive() || (gone && !self.recording.is_pending())
    }
}

/// Follows the playback streams of one process tree.
struct Follower {
    // Declared before the connection: the streams must be dropped first.
    lanes: Vec<Lane>,
    connection: Connection,
    changed: Rc<Cell<bool>>,
    /// When the playback streams were last looked at.
    checked: Option<Instant>,
}

impl Follower {
    fn open() -> Result<Self> {
        let mut connection = Connection::open()?;
        let changed = connection.watch_sink_inputs()?;
        Ok(Self {
            lanes: Vec::new(),
            connection,
            changed,
            checked: None,
        })
    }

    /// Open a monitor stream for every new playback stream of the tree and mark the ones
    /// that are gone.
    fn refresh(&mut self, tree: &mut Tree, state: &SharedState) -> Result<()> {
        let inputs = self.connection.sink_inputs()?;
        let clients = self.connection.clients()?;
        let sinks = self.connection.devices()?.sinks;
        let (owners, system) = pulse::owners(&inputs, &clients);
        let lookup = lineage(&system);
        let wanted: Vec<(&StreamInfo, u32)> = inputs
            .iter()
            .zip(owners)
            .filter_map(|(input, pid)| Some((input, pid?)))
            .filter(|(_, pid)| tree.contains(*pid, &lookup))
            .collect();
        for lane in &mut self.lanes {
            let present = wanted
                .iter()
                .any(|(i, _)| i.index == lane.input && i.client == lane.client);
            lane.gone_since = match present {
                true => None,
                false => lane.gone_since.or_else(|| Some(Instant::now())),
            };
        }
        for (input, pid) in wanted {
            let known = self
                .lanes
                .iter()
                .any(|l| l.input == input.index && l.client == input.client);
            let Some(sink) = sinks.iter().find(|s| s.index == input.device) else {
                continue;
            };
            if !known {
                self.follow(input, pid, &sink.monitor, state);
            }
        }
        Ok(())
    }

    /// A stream that cannot be opened is left out; the next refresh tries it again.
    fn follow(&mut self, input: &StreamInfo, pid: u32, monitor: &str, state: &SharedState) {
        let target = Target::SinkInput {
            index: input.index,
            monitor,
        };
        let timing = StreamFlags::AUTO_TIMING_UPDATE | StreamFlags::INTERPOLATE_TIMING;
        let opened = self
            .connection
            .record(target, SAMPLE_RATE, FRAGMENT_BYTES, timing);
        let stream = format!("playback stream {} of process {pid}", input.index);
        match opened {
            Ok(recording) => {
                note(state, format!("{stream}: ok"));
                self.lanes.push(Lane {
                    input: input.index,
                    client: input.client,
                    recording,
                    cursor: Cursor::default(),
                    gone_since: None,
                });
            }
            Err(e) => note(state, format!("{stream}: {e}")),
        }
    }

    /// One turn: wait for audio, look for new and removed streams, mix what has arrived.
    fn turn(&mut self, mixer: &mut Mixer, tree: &mut Tree, state: &SharedState) -> Result<()> {
        self.connection.turn(TURN)?;
        let due = self.checked.is_none_or(|t| {
            let since = t.elapsed();
            since >= CHECK_EVERY || (since >= CHECK_AFTER_CHANGE && self.changed.get())
        });
        if due {
            self.changed.set(false);
            self.checked = Some(Instant::now());
            self.refresh(tree, state)?;
        }
        self.mix(mixer);
        Ok(())
    }

    fn mix(&mut self, mixer: &mut Mixer) {
        for lane in &mut self.lanes {
            lane.mix(mixer);
        }
        self.lanes.retain(|lane| !lane.finished());
    }
}

/// Hand everything of the mix that is old enough to the track.
fn store_mix(mixer: &mut Mixer, hold_back: i64, recorder: &mut TrackRecorder) -> Result<()> {
    let now = monotonic_hns();
    while let Some((start, block, lost)) = mixer.take(now, hold_back) {
        let flags = PacketFlags {
            discontinuity: lost,
            ..PacketFlags::default()
        };
        recorder.packet(Some(start), &block, flags)?;
    }
    Ok(())
}

fn capture_process(
    source: &Source,
    pid: u32,
    name: &str,
    shared: &Arc<CaptureContext>,
    state: &SharedState,
) -> Result<()> {
    // Read the tree before anything else: a process that has already ended matches nothing.
    let mut tree = Tree::new(pid, lineage(&pulse::process_table(&[pid])));
    let opened = Follower::open();
    let what = format!("playback streams of process {pid}");
    match &opened {
        Ok(_) => note(state, format!("{what}: ok")),
        Err(e) => note(state, format!("{what}: {e}")),
    }
    let mut follower = Some(opened?);
    let label = Format::Pcm16Mono16k.label();
    let mut recorder = TrackRecorder::start(source, label, name, shared, state)?;
    let mut mixer = Mixer::new(monotonic_hns());
    let mut outage = Outage::new();
    while !shared.stop.load(Ordering::Relaxed) {
        recorder.tick();
        if let Some(open) = follower.as_mut() {
            if let Err(e) = open.turn(&mut mixer, &mut tree, state) {
                tracing::warn!(error = %e, "audio server connection lost");
                follower = None;
                outage = Outage::new();
            }
        } else {
            follower = outage.retry(state, Follower::open)?;
            sleep(TURN);
        }
        store_mix(&mut mixer, HOLD_BACK, &mut recorder)?;
    }
    if let Some(open) = follower.as_mut() {
        // A lost connection has nothing more to deliver; what it did deliver is stored.
        let _ = open.connection.drain();
        open.mix(&mut mixer);
    }
    store_mix(&mut mixer, 0, &mut recorder)?;
    recorder.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One millisecond in 100 ns units.
    const MS: u64 = 10_000;

    fn devices() -> Devices {
        let sink = |name: &str, description: &str| pulse::Sink {
            index: 1,
            name: name.into(),
            description: description.into(),
            monitor: format!("{name}.monitor"),
        };
        let input = |name: &str, description: &str, is_monitor| pulse::Input {
            index: 2,
            name: name.into(),
            description: description.into(),
            is_monitor,
        };
        Devices {
            default_sink: Some("usb_out".into()),
            default_source: Some("usb_mic".into()),
            sinks: vec![sink("hdmi", "Monitor HDMI"), sink("usb_out", "USB Headset")],
            sources: vec![
                input("usb_out.monitor", "Monitor of USB Headset", true),
                input("usb_mic", "USB Headset Microphone", false),
            ],
        }
    }

    fn chosen(source: Source, devices: &Devices) -> Option<String> {
        choose_source(&source, devices)
    }

    #[test]
    fn default_sources_follow_the_defaults_of_the_server() {
        let mut d = devices();
        assert_eq!(chosen(Source::Mic(None), &d).as_deref(), Some("usb_mic"));
        let system = chosen(Source::System(None), &d);
        assert_eq!(system.as_deref(), Some("usb_out.monitor"));
        d.default_sink = Some("hdmi".into());
        let system = chosen(Source::System(None), &d);
        assert_eq!(system.as_deref(), Some("hdmi.monitor"));
    }

    #[test]
    fn names_and_descriptions_match_without_case_and_real_sources_win() {
        let d = devices();
        let mic = |text: &str| chosen(Source::Mic(Some(text.into())), &d);
        // Both sources match; the monitor is listed first but the microphone wins.
        assert_eq!(mic("headset").as_deref(), Some("usb_mic"));
        assert_eq!(mic("MONITOR OF").as_deref(), Some("usb_out.monitor"));
        assert_eq!(mic("webcam"), None);
        let system = chosen(Source::System(Some("hdmi".into())), &d);
        assert_eq!(system.as_deref(), Some("hdmi.monitor"));
        assert_eq!(chosen(Source::System(Some("webcam".into())), &d), None);
    }

    /// 20 ms blocks.
    const BLOCK: usize = 320;

    #[test]
    fn timestamps_follow_measurements_that_agree() {
        let mut s = Stamper::default();
        let late = Some(30 * MS);
        assert_eq!(s.stamp(1_000 * MS, late, BLOCK), Some(970 * MS));
        // 3 ms of jitter is a real measurement.
        assert_eq!(s.stamp(1_023 * MS, late, BLOCK), Some(993 * MS));
        assert_eq!(s.stamp(1_040 * MS, None, BLOCK), None);
    }

    #[test]
    fn a_timestamp_that_is_off_is_believed_only_when_it_stays_off() {
        let mut s = Stamper::default();
        s.stamp(1_000 * MS, Some(20 * MS), BLOCK);
        // 100 ms later than expected: not believed at once ...
        assert_eq!(s.stamp(1_120 * MS, Some(20 * MS), BLOCK), None);
        for i in 1..25 {
            assert_eq!(s.stamp((1_120 + i * 20) * MS, Some(20 * MS), BLOCK), None);
        }
        // ... but after half a second.
        let stamp = s.stamp(1_620 * MS, Some(20 * MS), BLOCK);
        assert_eq!(stamp, Some(1_600 * MS));
    }

    #[test]
    fn a_first_block_without_latency_is_as_old_as_it_is_long() {
        let mut s = Stamper::default();
        assert_eq!(s.stamp(1_000 * MS, None, BLOCK), Some(980 * MS));
    }

    #[test]
    fn a_stream_stays_contiguous_and_resumes_after_a_pause_at_once() {
        let mut c = Cursor::default();
        assert_eq!(c.place(1_000, BLOCK), 1_000);
        // Jitter is ignored.
        assert_eq!(c.place(1_500, BLOCK), 1_320);
        assert_eq!(c.place(50_000, BLOCK), 50_000);
    }

    #[test]
    fn a_stream_is_moved_back_only_when_the_measurements_stay_behind() {
        let mut c = Cursor::default();
        c.place(50_000, BLOCK);
        let mut position = 0;
        for i in 1..=24 {
            position = c.place(10_000 + i * BLOCK as i64, BLOCK);
        }
        assert_eq!(position, 50_000 + 24 * BLOCK as i64);
        // The 25th block completes half a second.
        let moved = c.place(10_000 + 25 * BLOCK as i64, BLOCK);
        assert_eq!(moved, 10_000 + 25 * BLOCK as i64);
    }

    #[test]
    fn streams_are_added_where_they_belong_and_silence_fills_the_rest() {
        let origin = 500 * MS;
        let mut m = Mixer::new(origin);
        let (mut a, mut b) = (Cursor::default(), Cursor::default());
        m.add(&mut a, origin + 10 * MS, &[100; 320]);
        m.add(&mut b, origin + 20 * MS, &[i16::MAX; 320]);
        let (start, block, lost) = m.take(origin + 100 * MS, 0).unwrap();
        assert_eq!((start, block.len(), lost), (origin, 1_600, false));
        assert_eq!(block[159], 0);
        assert_eq!(block[160], 100);
        assert_eq!(block[320], i16::MAX, "the sum is clipped");
        assert_eq!(block[500], i16::MAX);
        assert_eq!(block[640], 0);
        assert_eq!(m.take(origin + 100 * MS, 0), None);
    }

    #[test]
    fn the_mix_holds_back_and_silence_keeps_the_timeline() {
        let mut m = Mixer::new(0);
        assert_eq!(m.take(200 * MS, HOLD_BACK), None);
        let (start, block, _) = m.take(300 * MS, HOLD_BACK).unwrap();
        assert_eq!((start, block.len()), (0, 800));
        let (start, block, _) = m.take(1_000 * MS, HOLD_BACK).unwrap();
        assert_eq!(start, 50 * MS);
        assert_eq!(block, vec![0; MAX_BLOCK as usize]);
    }

    #[test]
    fn audio_that_arrives_too_late_is_cut_off_and_reported() {
        let mut m = Mixer::new(0);
        m.take(100 * MS, 0);
        let mut c = Cursor::default();
        // Starts 10 ms before the part already taken.
        m.add(&mut c, 90 * MS, &[7; 320]);
        let (_, block, _) = m.take(120 * MS, 0).unwrap();
        assert_eq!((block[0], block[159], block[160]), (7, 7, 0));
        m.add(&mut Cursor::default(), 10 * MS, &[7; 320]);
        assert!(m.take(140 * MS, 0).unwrap().2);
    }

    #[test]
    fn the_latency_reported_after_a_pause_is_not_believed() {
        assert_eq!(stream_age(BLOCK, Some(30 * MS)), 30 * MS);
        assert_eq!(stream_age(BLOCK, Some(959 * MS)), 20 * MS);
        assert_eq!(stream_age(BLOCK, None), 20 * MS);
        // A backlog of one second is that old, whatever the latency says.
        assert_eq!(stream_age(16_000, Some(30 * MS)), 1_000 * MS);
    }

    /// Process 1 started 10 and 20, 20 started 30. Start times are the pid times ten.
    fn family(pid: u32) -> Option<(u64, Option<u32>)> {
        let parent = match pid {
            1 => None,
            10 | 20 => Some(1),
            30 => Some(20),
            _ => return None,
        };
        Some((u64::from(pid) * 10, parent))
    }

    #[test]
    fn a_tree_holds_the_process_and_its_descendants() {
        let mut tree = Tree::new(20, family);
        assert!(tree.contains(20, family));
        assert!(tree.contains(30, family));
        assert!(!tree.contains(10, family));
        assert!(!tree.contains(1, family));
    }

    #[test]
    fn children_stay_members_after_the_parent_ended() {
        let mut tree = Tree::new(20, family);
        assert!(tree.contains(30, family));
        let orphaned = |pid| match pid {
            30 => Some((300, Some(1))),
            20 => None,
            other => family(other),
        };
        assert!(tree.contains(30, orphaned));
    }

    #[test]
    fn an_ended_or_reused_process_id_matches_nothing() {
        let mut gone = Tree::new(99, family);
        assert!(!gone.contains(99, family));
        let mut tree = Tree::new(20, family);
        let reused = |pid| match pid {
            20 => Some((9_999, Some(1))),
            other => family(other),
        };
        assert!(!tree.contains(20, reused));
    }
}
