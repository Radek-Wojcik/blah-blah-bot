//! WASAPI capture threads: microphone, system loopback and per-process loopback.

use std::sync::atomic::Ordering;
use std::sync::Arc;

use wasapi::{
    initialize_mta, AudioCaptureClient, AudioClient, DeviceEnumerator, Direction, SampleType,
    StreamMode, WasapiError, WaveFormat,
};

use crate::capture::{
    report_result, set_state, CaptureContext, SharedState, Source, TrackRecorder,
};
use crate::convert::{Converter, Format};
use crate::error::{RecorderError, Result};
use crate::mic_tuning::{MicTuning, MmcssGuard};
use crate::tracker::PacketFlags;

fn wave_format(format: Format) -> WaveFormat {
    match format {
        Format::Pcm16Mono16k => WaveFormat::new(16, 16, SampleType::Int, 16_000, 1, None),
        Format::Float32Stereo48k => WaveFormat::new(32, 32, SampleType::Float, 48_000, 2, None),
    }
}

/// Create and initialize a client for the source in one specific format.
///
/// Can also be used to probe whether a source can be opened at all.
pub fn try_format(source: &Source, format: Format) -> Result<AudioClient> {
    try_format_tuned(source, format, &MicTuning::default())
}

/// [`try_format`] with the event buffer duration of `tuning` (microphone sources only; every
/// other source ignores the tuning).
pub fn try_format_tuned(
    source: &Source,
    format: Format,
    tuning: &MicTuning,
) -> Result<AudioClient> {
    let buffer_duration_hns = if matches!(source, Source::Mic(_)) {
        tuning.buffer_hns()
    } else {
        0
    };
    let attempt: std::result::Result<AudioClient, WasapiError> = (|| {
        let mut client = match source {
            Source::Process { pid, tree } => {
                AudioClient::new_application_loopback_client(*pid, *tree)?
            }
            Source::Mic(None) => DeviceEnumerator::new()?
                .get_default_device(Direction::Capture)?
                .get_iaudioclient()?,
            Source::Mic(Some(name)) => {
                let wanted = name.to_lowercase();
                let devices = DeviceEnumerator::new()?.get_device_collection(Direction::Capture)?;
                let mut found = None;
                for d in &devices {
                    let d = d?;
                    if d.get_friendlyname()
                        .is_ok_and(|n| n.to_lowercase().contains(&wanted))
                    {
                        found = Some(d);
                        break;
                    }
                }
                found
                    .ok_or_else(|| WasapiError::DeviceNotFound(name.clone()))?
                    .get_iaudioclient()?
            }
            Source::System(None) => {
                // Prefer exclude-self process loopback so all render devices (including
                // non-default Bluetooth/USB headsets) are captured without a feedback loop.
                match AudioClient::new_application_loopback_client(std::process::id(), false) {
                    Ok(c) => c,
                    Err(_) => DeviceEnumerator::new()?
                        .get_default_device(Direction::Render)?
                        .get_iaudioclient()?,
                }
            }
            Source::System(Some(name)) => {
                let wanted = name.to_lowercase();
                let devices = DeviceEnumerator::new()?.get_device_collection(Direction::Render)?;
                let mut found = None;
                for d in &devices {
                    let d = d?;
                    if d.get_friendlyname()
                        .is_ok_and(|n| n.to_lowercase().contains(&wanted))
                    {
                        found = Some(d);
                        break;
                    }
                }
                found
                    .ok_or_else(|| WasapiError::DeviceNotFound(name.clone()))?
                    .get_iaudioclient()?
            }
        };
        let mode = StreamMode::EventsShared {
            autoconvert: true,
            buffer_duration_hns,
        };
        client.initialize_client(&wave_format(format), Direction::Capture, mode, None)?;
        Ok(client)
    })();
    attempt.map_err(|e| RecorderError::audio("open audio client", e))
}

/// Create a client, trying the formats in order and logging every attempt.
///
/// A tuned buffer duration that the device refuses is logged as a warning and the same
/// format is opened again with the default buffer.
fn open_client(
    source: &Source,
    tuning: &MicTuning,
    log: &mut Vec<String>,
) -> Result<(AudioClient, Format)> {
    let mut last_err = RecorderError::audio("open audio client", "no format tried");
    let wants_buffer = matches!(source, Source::Mic(_)) && tuning.buffer_ms.is_some();
    for format in [Format::Pcm16Mono16k, Format::Float32Stereo48k] {
        let mut note = String::new();
        let mut attempt = try_format_tuned(source, format, tuning);
        if wants_buffer {
            match &attempt {
                Ok(_) => note = format!(" (buffer {} ms)", tuning.buffer_ms.unwrap_or(0)),
                Err(e) => {
                    tracing::warn!(error = %e, "tuned microphone buffer refused, using the default buffer");
                    log.push(format!("{}: tuned buffer failed: {e}", format.label()));
                    attempt = try_format(source, format);
                }
            }
        }
        match attempt {
            Ok(client) => {
                log.push(format!("{}: ok{note}", format.label()));
                return Ok((client, format));
            }
            Err(e) => {
                log.push(format!("{}: {}", format.label(), e));
                last_err = e;
            }
        }
    }
    Err(last_err)
}

/// Thread body for one track: opens the source, captures until `shared.stop` is set (or an
/// error occurs) and finishes the track. Progress and failure are reported through `state`;
/// nothing is returned because the thread has no caller to hand an error to.
pub fn run_track(source: Source, name: String, shared: Arc<CaptureContext>, state: SharedState) {
    tracing::info!(track = %name, "capture thread started");
    let result = run_track_inner(&source, &shared, &state, &name);
    report_result(&name, &state, result);
}

fn run_track_inner(
    source: &Source,
    shared: &Arc<CaptureContext>,
    state: &SharedState,
    name: &str,
) -> Result<()> {
    // COM must be initialized on every thread that talks to WASAPI.
    initialize_mta()
        .ok()
        .map_err(|e| RecorderError::audio("COM initialization", e))?;

    let mut init_log = Vec::new();
    // Experiment: microphone-only tuning; every failure falls back to the default behaviour.
    let tuning = shared.mic_tuning;
    let _mmcss = (matches!(source, Source::Mic(_)) && tuning.mmcss)
        .then(MmcssGuard::enter)
        .flatten();
    if _mmcss.is_some() {
        init_log.push("mmcss: Pro Audio".to_string());
    }
    if tuning.is_active() && matches!(source, Source::Mic(_)) {
        tracing::info!(track = name, tuning = %tuning.describe(), "microphone tuning requested");
    }
    let opened = open_client(source, &tuning, &mut init_log);
    set_state(state, |s| s.init_log = init_log.clone());
    let (client, format) = opened?;
    let capture: AudioCaptureClient = client
        .get_audiocaptureclient()
        .map_err(|e| RecorderError::audio("capture client", e))?;
    let event = client
        .set_get_eventhandle()
        .map_err(|e| RecorderError::audio("event handle", e))?;

    client
        .start_stream()
        .map_err(|e| RecorderError::audio("start stream", e))?;
    let mut recorder = TrackRecorder::start(source, format.label(), name, shared, state)?;
    let mut converter = Converter::new(format);

    let frame_bytes = format.frame_bytes();
    // One second of audio is far more than a packet; the buffer is reused.
    let mut buf = vec![0u8; frame_bytes * 48_000];
    let mut samples: Vec<i16> = Vec::with_capacity(48_000);

    'outer: while !shared.stop.load(Ordering::Relaxed) {
        recorder.tick();
        match event.wait_for_event(200) {
            Ok(()) => {}
            Err(WasapiError::EventTimeout) => continue,
            Err(e) => return Err(RecorderError::audio("wait for audio event", e)),
        }
        loop {
            let packet_frames = capture
                .get_next_packet_size()
                .map_err(|e| RecorderError::audio("packet size", e))?
                .unwrap_or(0);
            if packet_frames == 0 {
                break;
            }
            let (frames, info) = capture
                .read_from_device(&mut buf)
                .map_err(|e| RecorderError::audio("read packet", e))?;
            if frames == 0 {
                break;
            }
            let flags = PacketFlags {
                discontinuity: info.flags.data_discontinuity,
                silent: info.flags.silent,
                timestamp_error: info.flags.timestamp_error,
            };
            // Frames in the converted (16 kHz) domain; the converter may hold back a
            // fraction of a frame, so the count is taken from its output.
            samples.clear();
            converter.convert(&buf[..frames as usize * frame_bytes], &mut samples);
            let usable = !flags.timestamp_error && info.timestamp != 0;
            recorder.packet(usable.then_some(info.timestamp), &samples, flags)?;
            if shared.stop.load(Ordering::Relaxed) {
                break 'outer;
            }
        }
    }

    if let Err(e) = client.stop_stream() {
        tracing::debug!(track = name, error = %e, "stop stream failed");
    }
    recorder.finish()
}
