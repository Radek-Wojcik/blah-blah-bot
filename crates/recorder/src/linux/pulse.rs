//! One connection to the PulseAudio server (PipeWire answers the same protocol), with the
//! introspection and record streams that capture and session listing need, and the lookup of
//! the processes that own the streams.
//!
//! The standard main loop is single-threaded: every thread that talks to the server owns its
//! own [`Connection`]. A [`Recording`] must be dropped before the connection it came from, so
//! declare it first in every struct that holds both.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

use libpulse_binding as pulse;
use pulse::callbacks::ListResult;
use pulse::context::subscribe::InterestMaskSet;
use pulse::context::{Context, FlagSet as ContextFlags, State as ContextState};
use pulse::def::BufferAttr;
use pulse::mainloop::standard::Mainloop;
use pulse::operation::{Operation, State as OperationState};
use pulse::proplist::Proplist;
use pulse::sample::{Format, Spec};
use pulse::stream::{FlagSet as StreamFlags, Latency, PeekResult, State as StreamState, Stream};
use pulse::time::MicroSeconds;
use pulse::volume::{ChannelVolumes, Volume};

use crate::error::{RecorderError, Result};

/// Name under which the recorder shows up in volume controls.
const CLIENT_NAME: &str = "blah-blah-bot";
/// Longest wait for the server to accept the connection.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
/// Longest wait for the answer to a request; short, so that a hung server does not keep a
/// capture thread from seeing its stop flag.
const REPLY_TIMEOUT: Duration = Duration::from_millis(500);
/// Sleep of one main loop turn while waiting for an answer.
const WAIT_TURN: Duration = Duration::from_millis(5);
/// Most main loop turns spent on already received messages in one [`Connection::drain`].
const DRAIN_TURNS: usize = 2_000;
/// Longest hole that is turned into silence, in samples (one minute at 16 kHz).
const MAX_HOLE: usize = 960_000;
/// Longest parent chain of a process that is read.
const CHAIN: usize = 32;
/// Resampler that PulseAudio gives to streams that asked for peak values only.
const PEAK_RESAMPLER: &str = "peaks";
/// The kernel cuts process names (`comm`) to this many bytes.
const COMM_LEN: usize = 15;

fn error(context: &'static str, message: impl std::fmt::Display) -> RecorderError {
    RecorderError::audio(context, message)
}

/// A playback device.
#[derive(Debug, Clone, Default, PartialEq)]
pub(super) struct Sink {
    pub index: u32,
    pub name: String,
    pub description: String,
    /// Name of the source that records what the sink plays.
    pub monitor: String,
}

/// A recording device; the monitors of the sinks are recording devices too.
#[derive(Debug, Clone, Default, PartialEq)]
pub(super) struct Input {
    pub index: u32,
    pub name: String,
    pub description: String,
    pub is_monitor: bool,
}

/// The devices of the server and which of them are the default ones.
#[derive(Debug, Clone, Default)]
pub(super) struct Devices {
    pub default_sink: Option<String>,
    pub default_source: Option<String>,
    pub sinks: Vec<Sink>,
    pub sources: Vec<Input>,
}

/// A playback stream (sink input) or a recording stream (source output) of any application.
#[derive(Debug, Clone, Default)]
pub(super) struct StreamInfo {
    pub index: u32,
    /// Index of the sink or source the stream is connected to.
    pub device: u32,
    pub client: Option<u32>,
    pub pid: Option<u32>,
    /// Executable name the client reports about itself.
    pub binary: Option<String>,
    pub name: String,
    pub corked: bool,
    pub muted: bool,
    pub volume: Option<f32>,
    /// A level meter of a volume control, not a use of the device.
    pub metering: bool,
}

/// What the server knows about the process behind a connection.
#[derive(Debug, Clone, Default)]
pub(super) struct ClientInfo {
    pub index: u32,
    pub pid: Option<u32>,
    pub binary: Option<String>,
    /// Process id the PipeWire server read from the socket, for native clients only: for
    /// PulseAudio clients it is the id of `pipewire-pulse`.
    pub socket_pid: Option<u32>,
}

/// What a recording stream records.
pub(super) enum Target<'a> {
    /// A source (microphone or monitor) by name.
    Source(&'a str),
    /// One playback stream, before it is mixed into its sink.
    SinkInput { index: u32, monitor: &'a str },
}

/// One block read from a recording stream.
pub(super) struct Packet {
    pub samples: Vec<i16>,
    /// Age of the first sample when it was read, in 100 ns units.
    pub latency: Option<u64>,
    /// Samples that had arrived and were not read yet, this block included.
    pub queued: usize,
    /// The server lost this stretch; `samples` is silence of the same length.
    pub lost: bool,
}

/// A connected recording stream. Dropping it removes it from the server.
pub(super) struct Recording {
    stream: Stream,
}

impl Recording {
    /// The stream has neither failed nor ended.
    pub fn is_alive(&self) -> bool {
        self.stream.get_state().is_good()
    }

    /// The server has not answered yet. Such a stream cannot be removed, so keep it until it
    /// is ready. A monitor of a paused playback stream stays in this state until that plays.
    pub fn is_pending(&self) -> bool {
        self.stream.get_state() == StreamState::Creating
    }

    fn latency(&self) -> Option<u64> {
        match self.stream.get_latency() {
            Ok(Latency::Positive(MicroSeconds(us))) => Some(us * 10),
            _ => None,
        }
    }

    /// The next block the stream received, `None` when there is none.
    pub fn read(&mut self) -> Result<Option<Packet>> {
        if self.stream.get_state() != StreamState::Ready {
            return Ok(None);
        }
        let latency = self.latency();
        let queued = self.stream.readable_size().unwrap_or(0) / 2;
        let peeked = self
            .stream
            .peek()
            .map_err(|e| error("read audio stream", e))?;
        let (samples, lost) = match peeked {
            PeekResult::Empty => return Ok(None),
            PeekResult::Hole(bytes) => (vec![0; (bytes / 2).min(MAX_HOLE)], true),
            PeekResult::Data(bytes) => {
                let pairs = bytes.chunks_exact(2);
                let samples = pairs.map(|b| i16::from_le_bytes([b[0], b[1]]));
                (samples.collect(), false)
            }
        };
        self.stream
            .discard()
            .map_err(|e| error("read audio stream", e))?;
        Ok(Some(Packet {
            samples,
            latency,
            queued,
            lost,
        }))
    }
}

impl Drop for Recording {
    fn drop(&mut self) {
        // Dropping the handle alone would leave the stream running on the server.
        if self.stream.get_state() == StreamState::Ready {
            if let Err(e) = self.stream.disconnect() {
                tracing::debug!(error = %e, "disconnect audio stream failed");
            }
        }
    }
}

/// Collects all items of one introspection list request.
macro_rules! list {
    ($connection:expr, $method:ident, $convert:expr) => {{
        let items = Rc::new(RefCell::new(Vec::new()));
        let sink = Rc::clone(&items);
        let operation = $connection.context.introspect().$method(move |result| {
            if let ListResult::Item(info) = result {
                sink.borrow_mut().push($convert(info));
            }
        });
        $connection.wait(&operation).map(|()| items.take())
    }};
}

/// A connection to the audio server with its own main loop.
pub(super) struct Connection {
    // Declared before the main loop: the context must be dropped first.
    context: Context,
    mainloop: Mainloop,
}

impl Connection {
    /// Connect to the running server; never starts one.
    pub fn open() -> Result<Self> {
        const WHAT: &str = "connect to the audio server";
        let mainloop = Mainloop::new().ok_or_else(|| error(WHAT, "no main loop"))?;
        let context =
            Context::new(&mainloop, CLIENT_NAME).ok_or_else(|| error(WHAT, "no context"))?;
        let mut connection = Self { context, mainloop };
        connection
            .context
            .connect(None, ContextFlags::NOAUTOSPAWN, None)
            .map_err(|e| error(WHAT, e))?;
        let deadline = Instant::now() + CONNECT_TIMEOUT;
        loop {
            match connection.context.get_state() {
                ContextState::Ready => return Ok(connection),
                ContextState::Failed | ContextState::Terminated => {
                    return Err(error(WHAT, connection.context.errno()))
                }
                _ if Instant::now() >= deadline => return Err(error(WHAT, "timed out")),
                _ => connection.iterate(WAIT_TURN)?,
            };
        }
    }

    /// One turn of the main loop, waiting at most `timeout`; returns the events handled.
    fn iterate(&mut self, timeout: Duration) -> Result<u32> {
        const WHAT: &str = "audio server connection";
        let timeout = MicroSeconds(timeout.as_micros() as u64);
        self.mainloop
            .prepare(Some(timeout))
            .map_err(|e| error(WHAT, e))?;
        self.mainloop.poll().map_err(|e| error(WHAT, e))?;
        self.mainloop.dispatch().map_err(|e| error(WHAT, e))
    }

    fn check(&self) -> Result<()> {
        if self.context.get_state() == ContextState::Ready {
            Ok(())
        } else {
            Err(error("audio server connection", self.context.errno()))
        }
    }

    /// Wait up to `timeout` for messages and handle everything that has arrived.
    pub fn turn(&mut self, timeout: Duration) -> Result<()> {
        self.iterate(timeout)?;
        self.drain()
    }

    /// Handle everything that has already arrived, without waiting.
    pub fn drain(&mut self) -> Result<()> {
        for _ in 0..DRAIN_TURNS {
            if self.iterate(Duration::ZERO)? == 0 {
                break;
            }
        }
        self.check()
    }

    fn wait<C: ?Sized>(&mut self, operation: &Operation<C>) -> Result<()> {
        let deadline = Instant::now() + REPLY_TIMEOUT;
        while operation.get_state() == OperationState::Running {
            if Instant::now() >= deadline {
                return Err(error("audio server request", "timed out"));
            }
            self.iterate(WAIT_TURN)?;
            self.check()?;
        }
        self.check()
    }

    /// All sinks and sources and the default ones.
    pub fn devices(&mut self) -> Result<Devices> {
        let defaults = Rc::new(RefCell::new((None, None)));
        let found = Rc::clone(&defaults);
        let operation = self.context.introspect().get_server_info(move |info| {
            *found.borrow_mut() = (
                info.default_sink_name.as_ref().map(ToString::to_string),
                info.default_source_name.as_ref().map(ToString::to_string),
            );
        });
        self.wait(&operation)?;
        let (default_sink, default_source) = defaults.take();
        Ok(Devices {
            default_sink,
            default_source,
            sinks: list!(self, get_sink_info_list, sink)?,
            sources: list!(self, get_source_info_list, input)?,
        })
    }

    /// Playback streams of all applications.
    pub fn sink_inputs(&mut self) -> Result<Vec<StreamInfo>> {
        list!(self, get_sink_input_info_list, sink_input)
    }

    /// Recording streams of all applications.
    pub fn source_outputs(&mut self) -> Result<Vec<StreamInfo>> {
        list!(self, get_source_output_info_list, source_output)
    }

    /// The connections to the server with their processes.
    pub fn clients(&mut self) -> Result<Vec<ClientInfo>> {
        list!(self, get_client_info_list, client)
    }

    /// A flag that is raised whenever a playback stream appears, changes or goes away.
    pub fn watch_sink_inputs(&mut self) -> Result<Rc<Cell<bool>>> {
        let changed = Rc::new(Cell::new(true));
        let raise = Rc::clone(&changed);
        self.context
            .set_subscribe_callback(Some(Box::new(move |_, _, _| raise.set(true))));
        let operation = self.context.subscribe(InterestMaskSet::SINK_INPUT, |_| {});
        self.wait(&operation)?;
        Ok(changed)
    }

    /// Send the requests that are still queued. The library only sends on a turn of the
    /// main loop, so call this when no turn follows for a while.
    pub fn flush(&mut self) -> Result<()> {
        self.drain()
    }

    /// Start a mono 16-bit recording stream at `rate`, delivered in blocks of
    /// `fragment` bytes; the server converts. The answer arrives later, see
    /// [`Recording::is_pending`].
    pub fn record(
        &mut self,
        target: Target<'_>,
        rate: u32,
        fragment: u32,
        extra: StreamFlags,
    ) -> Result<Recording> {
        const WHAT: &str = "open record stream";
        let spec = Spec {
            format: Format::S16le,
            channels: 1,
            rate,
        };
        // The process id lets session listing and the meeting detector skip our own streams.
        let mut properties = Proplist::new().ok_or_else(|| error(WHAT, "no property list"))?;
        properties
            .set_str("application.process.id", &std::process::id().to_string())
            .map_err(|()| error(WHAT, "property refused"))?;
        let mut stream =
            Stream::new_with_proplist(&mut self.context, "capture", &spec, None, &mut properties)
                .ok_or_else(|| error(WHAT, self.context.errno()))?;
        let device = match target {
            Target::Source(name) => name,
            Target::SinkInput { index, monitor } => {
                stream
                    .set_monitor_stream(index)
                    .map_err(|e| error(WHAT, e))?;
                monitor
            }
        };
        let buffer = BufferAttr {
            maxlength: u32::MAX,
            tlength: u32::MAX,
            prebuf: u32::MAX,
            minreq: u32::MAX,
            fragsize: fragment,
        };
        // We choose the device ourselves, so the server must not move the stream.
        let flags = StreamFlags::DONT_MOVE | StreamFlags::ADJUST_LATENCY | extra;
        stream
            .connect_record(Some(device), Some(&buffer), flags)
            .map_err(|e| error(WHAT, e))?;
        Ok(Recording { stream })
    }

    /// Wait until the server has accepted `recording`.
    pub fn wait_ready(&mut self, recording: &Recording) -> Result<()> {
        let deadline = Instant::now() + REPLY_TIMEOUT;
        while recording.is_pending() && Instant::now() < deadline {
            self.iterate(WAIT_TURN)?;
            self.check()?;
        }
        match recording.stream.get_state() {
            StreamState::Ready => Ok(()),
            StreamState::Creating => Err(error("open record stream", "timed out")),
            _ => Err(error("open record stream", self.context.errno())),
        }
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        self.context.set_subscribe_callback(None);
        self.context.disconnect();
    }
}

fn text<T: ToString>(value: &Option<T>) -> String {
    value.as_ref().map_or_else(String::new, ToString::to_string)
}

fn number(properties: &Proplist, key: &str) -> Option<u32> {
    properties.get_str(key)?.parse().ok()
}

fn sink(info: &pulse::context::introspect::SinkInfo) -> Sink {
    Sink {
        index: info.index,
        name: text(&info.name),
        description: text(&info.description),
        monitor: text(&info.monitor_source_name),
    }
}

fn input(info: &pulse::context::introspect::SourceInfo) -> Input {
    Input {
        index: info.index,
        name: text(&info.name),
        description: text(&info.description),
        is_monitor: info.monitor_of_sink.is_some(),
    }
}

/// Linear share of the normal volume, as volume controls show it (boosts count as 1).
fn share(volume: &ChannelVolumes) -> f32 {
    (volume.avg().0 as f32 / Volume::NORMAL.0 as f32).clamp(0.0, 1.0)
}

/// The parts of a stream description that both directions take from the property list.
fn described(properties: &Proplist, media: String) -> StreamInfo {
    StreamInfo {
        pid: number(properties, "application.process.id"),
        binary: properties.get_str("application.process.binary"),
        name: properties.get_str("application.name").unwrap_or(media),
        ..StreamInfo::default()
    }
}

fn sink_input(info: &pulse::context::introspect::SinkInputInfo) -> StreamInfo {
    StreamInfo {
        index: info.index,
        device: info.sink,
        client: info.client,
        corked: info.corked,
        muted: info.mute,
        volume: info.has_volume.then(|| share(&info.volume)),
        ..described(&info.proplist, text(&info.name))
    }
}

fn source_output(info: &pulse::context::introspect::SourceOutputInfo) -> StreamInfo {
    StreamInfo {
        index: info.index,
        device: info.source,
        client: info.client,
        corked: info.corked,
        muted: info.mute,
        volume: info.has_volume.then(|| share(&info.volume)),
        // PipeWire marks level meters with a property, PulseAudio by how it resamples them.
        metering: info.proplist.get_str("stream.monitor").as_deref() == Some("true")
            || info.resample_method.as_deref() == Some(PEAK_RESAMPLER),
        ..described(&info.proplist, text(&info.name))
    }
}

fn client(info: &pulse::context::introspect::ClientInfo) -> ClientInfo {
    let properties = &info.proplist;
    let native = properties.get_str("client.api").as_deref() != Some("pipewire-pulse");
    ClientInfo {
        index: info.index,
        pid: number(properties, "application.process.id"),
        binary: properties.get_str("application.process.binary"),
        socket_pid: number(properties, "pipewire.sec.pid").filter(|_| native),
    }
}

/// The processes `pids` and their ancestors, as they are now.
pub(super) fn process_table(pids: &[u32]) -> sysinfo::System {
    let mut system = sysinfo::System::new();
    let kind = sysinfo::ProcessRefreshKind::nothing()
        .with_exe(sysinfo::UpdateKind::OnlyIfNotSet)
        .without_tasks();
    let mut frontier: Vec<sysinfo::Pid> = pids.iter().map(|p| sysinfo::Pid::from_u32(*p)).collect();
    for _ in 0..CHAIN {
        frontier.sort_unstable();
        frontier.dedup();
        frontier.retain(|p| system.process(*p).is_none());
        if frontier.is_empty() {
            break;
        }
        let update = sysinfo::ProcessesToUpdate::Some(&frontier);
        system.refresh_processes_specifics(update, true, kind);
        frontier = frontier
            .iter()
            .filter_map(|p| system.process(*p).and_then(sysinfo::Process::parent))
            .collect();
    }
    system
}

/// True when a process with this `comm` name and executable file can be the `binary` that a
/// client says it is.
fn is_binary(binary: &str, comm: &str, exe: Option<&str>) -> bool {
    comm == binary
        || (comm.len() == COMM_LEN && binary.starts_with(comm))
        // The link of a program that was updated while running ends in " (deleted)".
        || exe.is_some_and(|e| e.trim_end_matches(" (deleted)") == binary)
}

/// The first process id that belongs to a process which can be `binary`. A sandboxed
/// application (Flatpak, Snap) reports the id of its own namespace, which outside is either
/// free or some other program.
fn choose_pid(
    candidates: [Option<u32>; 3],
    binary: Option<&str>,
    lookup: impl Fn(u32) -> Option<(String, Option<String>)>,
) -> Option<u32> {
    candidates.into_iter().flatten().find(|pid| {
        lookup(*pid)
            .is_some_and(|(comm, exe)| binary.is_none_or(|b| is_binary(b, &comm, exe.as_deref())))
    })
}

/// The owner of every stream, `None` where no existing process can be named. The second value
/// holds those processes and their ancestors.
pub(super) fn owners(
    streams: &[StreamInfo],
    clients: &[ClientInfo],
) -> (Vec<Option<u32>>, sysinfo::System) {
    let client_of = |s: &StreamInfo| clients.iter().find(|c| Some(c.index) == s.client);
    let candidates = |s: &StreamInfo| {
        let client = client_of(s);
        [
            s.pid,
            client.and_then(|c| c.pid),
            client.and_then(|c| c.socket_pid),
        ]
    };
    let pids: Vec<u32> = streams.iter().flat_map(candidates).flatten().collect();
    let system = process_table(&pids);
    let lookup = |pid: u32| {
        system.process(sysinfo::Pid::from_u32(pid)).map(|p| {
            let exe = p.exe().and_then(|e| e.file_name());
            (
                p.name().to_string_lossy().into_owned(),
                exe.map(|e| e.to_string_lossy().into_owned()),
            )
        })
    };
    let owners = streams
        .iter()
        .map(|s| {
            let binary = s
                .binary
                .as_deref()
                .or_else(|| client_of(s).and_then(|c| c.binary.as_deref()));
            choose_pid(candidates(s), binary, lookup)
        })
        .collect();
    (owners, system)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn processes(pid: u32) -> Option<(String, Option<String>)> {
        match pid {
            10 => Some(("systemd".into(), Some("systemd".into()))),
            20 => Some(("Isolated Web Co".into(), Some("firefox".into()))),
            30 => Some(("a-very-long-pro".into(), None)),
            40 => Some(("pw-play".into(), Some("pw-cat (deleted)".into()))),
            _ => None,
        }
    }

    #[test]
    fn a_process_id_that_does_not_exist_or_is_another_program_is_not_trusted() {
        let firefox = Some("firefox");
        assert_eq!(choose_pid([Some(99), None, None], firefox, processes), None);
        assert_eq!(choose_pid([Some(10), None, None], firefox, processes), None);
        // The next candidate is taken.
        let found = choose_pid([Some(10), Some(20), None], firefox, processes);
        assert_eq!(found, Some(20));
    }

    #[test]
    fn a_binary_matches_the_executable_or_the_cut_process_name() {
        let long = Some("a-very-long-program");
        assert_eq!(
            choose_pid([Some(30), None, None], long, processes),
            Some(30)
        );
        let updated = Some("pw-cat");
        assert_eq!(
            choose_pid([Some(40), None, None], updated, processes),
            Some(40)
        );
        // Without a reported binary only the existence counts.
        assert_eq!(
            choose_pid([None, Some(10), None], None, processes),
            Some(10)
        );
    }

    #[test]
    fn the_own_process_is_in_the_table_with_its_parent() {
        let own = std::process::id();
        let system = process_table(&[own]);
        let process = system.process(sysinfo::Pid::from_u32(own)).unwrap();
        let parent = process.parent().unwrap();
        assert!(system.process(parent).is_some());
    }
}
