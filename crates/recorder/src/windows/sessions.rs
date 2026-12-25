//! Listing of audio sessions on all active playback devices, used to offer the applications
//! that can be captured, and the poll of playback and microphone sessions that feeds the
//! meeting detector.

use std::time::{Duration, Instant};

use wasapi::{initialize_mta, DeviceEnumerator, Direction};

use crate::detect::{AppSession, Flow, Level, SessionState};
use crate::error::{RecorderError, Result};
use crate::sessions::{AppResolver, RawSession, SessionInfo};

/// Volume, mute flag and peak of one session of a device.
fn session_levels(device: &wasapi::Device, index: i32) -> (Option<f32>, Option<bool>, Option<f32>) {
    use windows::core::Interface;
    use windows::Win32::Media::Audio::Endpoints::IAudioMeterInformation;
    use windows::Win32::Media::Audio::{IAudioSessionManager2, ISimpleAudioVolume};
    use windows::Win32::System::Com::CLSCTX_ALL;

    // SAFETY: plain COM calls on interfaces obtained from the system; COM is initialized.
    unsafe {
        let Ok(manager) = device
            .as_immdevice()
            .Activate::<IAudioSessionManager2>(CLSCTX_ALL, None)
        else {
            return (None, None, None);
        };
        let Ok(list) = manager.GetSessionEnumerator() else {
            return (None, None, None);
        };
        let Ok(control) = list.GetSession(index) else {
            return (None, None, None);
        };
        let vol = control.cast::<ISimpleAudioVolume>().ok();
        (
            vol.as_ref().and_then(|v| v.GetMasterVolume().ok()),
            vol.as_ref()
                .and_then(|v| v.GetMute().ok())
                .map(|m| m.as_bool()),
            control
                .cast::<IAudioMeterInformation>()
                .ok()
                .and_then(|m| m.GetPeakValue().ok()),
        )
    }
}

/// List sessions of all active render devices. System sound and system audio host sessions
/// (`pid == 0`, `AudioSrv.dll`, `audiodg`, `svchost`, `system`) are excluded.
pub fn list_sessions() -> Result<Vec<SessionInfo>> {
    list_sessions_of(&[Direction::Render])
}

/// List the sessions of all active playback devices and of all active microphones, with the
/// direction in `flow`.
pub fn list_sessions_with_capture() -> Result<Vec<SessionInfo>> {
    list_sessions_of(&[Direction::Render, Direction::Capture])
}

fn flow_of(direction: Direction) -> Flow {
    match direction {
        Direction::Render => Flow::Render,
        Direction::Capture => Flow::Capture,
    }
}

fn list_sessions_of(directions: &[Direction]) -> Result<Vec<SessionInfo>> {
    // Already initialized on this thread is fine; the result is intentionally ignored.
    let _ = initialize_mta();
    let enumerator =
        DeviceEnumerator::new().map_err(|e| RecorderError::audio("device enumerator", e))?;

    let mut sys = sysinfo::System::new();
    sys.refresh_processes(sysinfo::ProcessesToUpdate::All, true);

    let mut out = Vec::new();
    for direction in directions {
        let flow = flow_of(*direction);
        let devices = enumerator
            .get_device_collection(*direction)
            .map_err(|e| RecorderError::audio("list audio devices", e))?;
        for device in &devices {
            let device = device.map_err(|e| RecorderError::audio("open audio device", e))?;
            let device_name = device.get_friendlyname().unwrap_or_default();
            let Ok(manager) = device.get_iaudiosessionmanager() else {
                continue;
            };
            let Ok(sessions) = manager.get_audiosessionenumerator() else {
                continue;
            };
            let count = sessions.get_count().unwrap_or(0);
            for i in 0..count {
                let Ok(session) = sessions.get_session(i) else {
                    continue;
                };
                let pid = session.get_process_id().unwrap_or(0);
                if pid == 0 {
                    continue;
                }
                let proc = sys.process(sysinfo::Pid::from_u32(pid));
                let process = proc
                    .map(|p| p.name().to_string_lossy().into_owned())
                    .unwrap_or_default();
                let display_name = session.get_display_name().unwrap_or_default();
                if crate::source_list::is_system_audio_session(pid, &process, &display_name) {
                    continue;
                }
                let (volume, muted, peak) = session_levels(&device, i);
                out.push(SessionInfo {
                    pid,
                    parent_pid: proc.and_then(|p| p.parent()).map(sysinfo::Pid::as_u32),
                    process,
                    display_name,
                    state: session
                        .get_state()
                        .map_or_else(|_| "unknown".into(), |s| s.to_string()),
                    device: device_name.clone(),
                    volume,
                    muted,
                    peak,
                    flow,
                });
            }
        }
    }
    out.sort_by_key(|s| (s.pid, s.flow, s.device.clone()));
    Ok(out)
}

type Managers = Vec<(Flow, windows::Win32::Media::Audio::IAudioSessionManager2)>;

/// The session manager of every active playback and microphone device.
fn open_managers(enumerator: &DeviceEnumerator) -> Result<Managers> {
    use windows::Win32::Media::Audio::IAudioSessionManager2;
    use windows::Win32::System::Com::CLSCTX_ALL;

    let mut out = Vec::new();
    for direction in [Direction::Render, Direction::Capture] {
        let devices = enumerator
            .get_device_collection(direction)
            .map_err(|e| RecorderError::audio("list audio devices", e))?;
        for device in &devices {
            let Ok(device) = device else { continue };
            // SAFETY: plain COM call on an interface obtained from the system; COM is
            // initialized on this thread.
            let manager = unsafe {
                device
                    .as_immdevice()
                    .Activate::<IAudioSessionManager2>(CLSCTX_ALL, None)
            };
            if let Ok(manager) = manager {
                out.push((flow_of(direction), manager));
            }
        }
    }
    Ok(out)
}

/// Sessions of all given managers, reading only what the detector needs: the owner, the
/// state and the coarse peak. The second value is `false` when a manager failed (a device
/// went away), so the caller opens them again.
fn read_sessions(managers: &Managers) -> (Vec<RawSession>, bool) {
    use windows::core::Interface;
    use windows::Win32::Media::Audio::Endpoints::IAudioMeterInformation;
    use windows::Win32::Media::Audio::{
        AudioSessionStateActive, AudioSessionStateExpired, IAudioSessionControl2,
    };

    let mut out = Vec::new();
    let mut ok = true;
    for (flow, manager) in managers {
        // SAFETY: plain COM calls on interfaces obtained from the system; COM is initialized
        // on this thread.
        unsafe {
            let Ok(list) = manager.GetSessionEnumerator() else {
                ok = false;
                continue;
            };
            for i in 0..list.GetCount().unwrap_or(0) {
                let Ok(control) = list.GetSession(i) else {
                    continue;
                };
                let Ok(control2) = control.cast::<IAudioSessionControl2>() else {
                    continue;
                };
                let state = match control.GetState() {
                    Ok(s) if s == AudioSessionStateActive => SessionState::Active,
                    Ok(s) if s == AudioSessionStateExpired => SessionState::Expired,
                    _ => SessionState::Inactive,
                };
                let peak = control
                    .cast::<IAudioMeterInformation>()
                    .ok()
                    .and_then(|m| m.GetPeakValue().ok());
                out.push(RawSession {
                    pid: control2.GetProcessId().unwrap_or(0),
                    flow: *flow,
                    state,
                    peak: Level::from_peak(peak),
                });
            }
        }
    }
    (out, ok)
}

/// The list of devices is read again this often (a device may be plugged in or removed).
const DEVICES_EVERY: Duration = Duration::from_secs(30);

/// Polls playback and microphone sessions and ties each to its application. Meant to be kept
/// by one thread (create it there) and polled about once a second. The session managers of
/// the devices are kept between polls, and the application of a process is looked up once
/// when its session first appears, from a refresh of that process and its parents only (not
/// of every process); the answer is kept until the session is gone.
pub struct SessionMonitor {
    enumerator: DeviceEnumerator,
    managers: Managers,
    managers_at: Option<Instant>,
    apps: AppResolver,
}

impl SessionMonitor {
    /// `known` are the application stems that session owners are mapped to when one of their
    /// ancestors is such an application (see [`crate::detect::resolve_app`]).
    pub fn new(known: Vec<String>) -> Result<Self> {
        let _ = initialize_mta();
        Ok(Self {
            enumerator: DeviceEnumerator::new()
                .map_err(|e| RecorderError::audio("device enumerator", e))?,
            managers: Vec::new(),
            managers_at: None,
            apps: AppResolver::new(known),
        })
    }

    /// Change the applications that session owners are mapped to.
    pub fn set_known(&mut self, known: Vec<String>) {
        self.apps.set_known(known);
    }

    /// One poll. Sessions of this process and the system sounds session are left out.
    pub fn poll(&mut self) -> Result<Vec<AppSession>> {
        let now = Instant::now();
        if self
            .managers_at
            .is_none_or(|t| now.duration_since(t) >= DEVICES_EVERY)
        {
            self.managers = open_managers(&self.enumerator)?;
            self.managers_at = Some(now);
        }
        let (raw, ok) = read_sessions(&self.managers);
        if !ok {
            // A device went away: read the device list again at the next poll.
            self.managers_at = None;
        }
        Ok(self.apps.tie(raw))
    }
}
