//! Audio sessions through PulseAudio: playback and recording streams with their processes.
//!
//! The server has no level meter per stream, so [`SessionMonitor`] keeps a peak-detecting
//! monitor stream on every playback stream, as volume controls do.

use std::collections::HashMap;

use libpulse_binding::stream::FlagSet as StreamFlags;

use super::pulse::{self, Connection, Devices, Recording, StreamInfo, Target};
use crate::detect::{AppSession, Flow, Level, SessionState};
use crate::error::Result;
use crate::sessions::{AppResolver, RawSession, SessionInfo};

/// Peak values per second a level meter stream delivers. Far more than needed: at 25 and 50
/// PipeWire 1.0 starts some meters seconds late, or never, when several streams play.
const METER_RATE: u32 = 1_000;
/// Bytes per block: 40 ms of peak values.
const METER_FRAGMENT: u32 = METER_RATE / 25 * 2;

/// One stream of an application with what the server says about it.
struct Found {
    info: SessionInfo,
    /// Index of the stream on the server.
    index: u32,
    corked: bool,
    /// Monitor source of the sink of a playback stream.
    monitor: Option<String>,
}

/// True for a recording stream that uses a microphone: not a level meter, and not a
/// recording of what is being played (those sit on a monitor, or on no source at all when
/// they monitor a single playback stream).
fn uses_microphone(output: &StreamInfo, devices: &Devices) -> bool {
    !output.metering
        && devices
            .sources
            .iter()
            .any(|s| s.index == output.device && !s.is_monitor)
}

/// The streams of one direction that belong to a process.
fn describe(
    streams: &[StreamInfo],
    clients: &[pulse::ClientInfo],
    devices: &Devices,
    flow: Flow,
) -> Vec<Found> {
    let (owners, system) = pulse::owners(streams, clients);
    let found = streams.iter().zip(owners).filter_map(|(stream, pid)| {
        let pid = pid?;
        let process = system.process(sysinfo::Pid::from_u32(pid))?;
        let name = process.name().to_string_lossy().into_owned();
        if crate::source_list::is_system_audio_session(pid, &name, &stream.name) {
            return None;
        }
        let sink = devices.sinks.iter().find(|s| s.index == stream.device);
        let source = devices.sources.iter().find(|s| s.index == stream.device);
        let (device, monitor) = match flow {
            Flow::Render => (
                sink.map(|s| s.description.clone()),
                sink.map(|s| s.monitor.clone()),
            ),
            Flow::Capture => (source.map(|s| s.description.clone()), None),
        };
        let state = if stream.corked { "inactive" } else { "active" };
        let info = SessionInfo {
            pid,
            parent_pid: process.parent().map(sysinfo::Pid::as_u32),
            process: name,
            display_name: stream.name.clone(),
            state: state.into(),
            device: device.unwrap_or_default(),
            volume: stream.volume,
            muted: Some(stream.muted),
            peak: None,
            flow,
        };
        Some(Found {
            info,
            index: stream.index,
            corked: stream.corked,
            monitor,
        })
    });
    found.collect()
}

/// All playback streams and, when asked, all microphone streams of applications.
fn find_sessions(connection: &mut Connection, with_capture: bool) -> Result<Vec<Found>> {
    let devices = connection.devices()?;
    let clients = connection.clients()?;
    let inputs = connection.sink_inputs()?;
    let mut found = describe(&inputs, &clients, &devices, Flow::Render);
    if with_capture {
        let mut outputs = connection.source_outputs()?;
        outputs.retain(|o| uses_microphone(o, &devices));
        found.extend(describe(&outputs, &clients, &devices, Flow::Capture));
    }
    Ok(found)
}

fn list(with_capture: bool) -> Result<Vec<SessionInfo>> {
    let mut connection = Connection::open()?;
    let found = find_sessions(&mut connection, with_capture)?;
    let mut out: Vec<SessionInfo> = found.into_iter().map(|f| f.info).collect();
    out.sort_by_key(|s| (s.pid, s.flow, s.device.clone()));
    Ok(out)
}

/// Playback streams of all applications. No peak levels: measuring them takes time, which
/// only [`SessionMonitor`] spends.
pub fn list_sessions() -> Result<Vec<SessionInfo>> {
    list(false)
}

/// Playback and recording streams of all applications, with the direction in `flow`.
pub fn list_sessions_with_capture() -> Result<Vec<SessionInfo>> {
    list(true)
}

/// The connection of a monitor with its level meters.
struct Link {
    // Declared before the connection: the streams must be dropped first.
    /// Level meter of each playback stream, by stream index.
    meters: HashMap<u32, Recording>,
    /// Meters that are no longer needed but that the server has not answered yet.
    retired: Vec<Recording>,
    connection: Connection,
}

/// Highest value the meter delivered since it was last read, 0.0 to 1.0.
fn peak_since_last(meter: &mut Recording) -> Option<f32> {
    let mut peak = None;
    loop {
        match meter.read() {
            Ok(Some(packet)) => {
                for sample in packet.samples {
                    let value = f32::from(sample.unsigned_abs()) / 32768.0;
                    peak = Some(value.max(peak.unwrap_or(0.0)));
                }
            }
            Ok(None) => return peak,
            Err(e) => {
                tracing::debug!(error = %e, "level meter failed");
                return peak;
            }
        }
    }
}

impl Link {
    fn open() -> Result<Self> {
        Ok(Self {
            meters: HashMap::new(),
            retired: Vec::new(),
            connection: Connection::open()?,
        })
    }

    /// Remove the meters of playback streams that are gone.
    fn retire(&mut self, found: &[Found]) {
        let gone: Vec<u32> = self
            .meters
            .keys()
            .copied()
            .filter(|index| {
                !found
                    .iter()
                    .any(|f| f.info.flow == Flow::Render && f.index == *index)
            })
            .collect();
        for index in gone {
            self.retired.extend(self.meters.remove(&index));
        }
        self.retired.retain(Recording::is_pending);
    }

    /// Peak of one playback stream since the last poll. A stream seen for the first time
    /// gets its meter now and reads as silent until the next poll.
    fn peak(&mut self, found: &Found) -> Option<f32> {
        if let Some(meter) = self.meters.get_mut(&found.index) {
            if meter.is_alive() {
                return peak_since_last(meter);
            }
        }
        let target = Target::SinkInput {
            index: found.index,
            monitor: found.monitor.as_deref()?,
        };
        let opened =
            self.connection
                .record(target, METER_RATE, METER_FRAGMENT, StreamFlags::PEAK_DETECT);
        match opened {
            Ok(meter) => {
                self.meters.insert(found.index, meter);
            }
            Err(e) => tracing::debug!(error = %e, "level meter not available"),
        }
        None
    }

    fn poll(&mut self) -> Result<Vec<RawSession>> {
        self.connection.drain()?;
        let found = find_sessions(&mut self.connection, true)?;
        self.retire(&found);
        let sessions = found.iter().map(|f| {
            let peak = match f.info.flow {
                Flow::Render => self.peak(f),
                Flow::Capture => None,
            };
            let state = if f.corked {
                SessionState::Inactive
            } else {
                SessionState::Active
            };
            RawSession {
                pid: f.info.pid,
                flow: f.info.flow,
                state,
                // Values from before a pause may still wait in a paused stream's meter.
                peak: Level::from_peak(peak.filter(|_| !f.corked)),
            }
        });
        let sessions = sessions.collect();
        // Sends the requests for new meters and for removing old ones.
        self.connection.flush()?;
        Ok(sessions)
    }
}

/// Polls playback and recording streams and ties each to its application. Meant to be kept by
/// one thread (create it there) and polled about once a second.
pub struct SessionMonitor {
    link: Option<Link>,
    apps: AppResolver,
}

impl SessionMonitor {
    /// `known` are the application stems that stream owners are mapped to when one of their
    /// ancestors is such an application (see [`crate::detect::resolve_app`]).
    pub fn new(known: Vec<String>) -> Result<Self> {
        Ok(Self {
            link: Some(Link::open()?),
            apps: AppResolver::new(known),
        })
    }

    /// Change the applications that stream owners are mapped to.
    pub fn set_known(&mut self, known: Vec<String>) {
        self.apps.set_known(known);
    }

    fn read(&mut self) -> Result<Vec<RawSession>> {
        let mut link = match self.link.take() {
            Some(link) => link,
            None => Link::open()?,
        };
        // A link that fails is dropped, so the next read connects again.
        let sessions = link.poll()?;
        self.link = Some(link);
        Ok(sessions)
    }

    /// One poll. Streams of this process are left out.
    pub fn poll(&mut self) -> Result<Vec<AppSession>> {
        let had_link = self.link.is_some();
        let sessions = match self.read() {
            // The server may have restarted since the last poll: connect again at once.
            Err(e) if had_link => {
                tracing::debug!(error = %e, "connecting to the audio server again");
                self.read()?
            }
            other => other?,
        };
        Ok(self.apps.tie(sessions))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_streams_on_a_real_source_count_as_microphone_use() {
        let source = |index, is_monitor| pulse::Input {
            index,
            is_monitor,
            ..pulse::Input::default()
        };
        let devices = Devices {
            sources: vec![source(1, false), source(2, true)],
            ..Devices::default()
        };
        let output = |device, metering| StreamInfo {
            device,
            metering,
            ..StreamInfo::default()
        };
        assert!(uses_microphone(&output(1, false), &devices));
        assert!(!uses_microphone(&output(1, true), &devices), "level meter");
        assert!(!uses_microphone(&output(2, false), &devices), "monitor");
        // The monitor of one playback stream has no source.
        assert!(!uses_microphone(&output(u32::MAX, false), &devices));
    }
}
