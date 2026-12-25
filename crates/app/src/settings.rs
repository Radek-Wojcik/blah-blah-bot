//! User settings, stored as JSON in the application config folder.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

use recorder::detect::Sensitivity;
use serde::{Deserialize, Serialize};

pub const DEFAULT_RECORD_HOTKEY: &str = "Ctrl+Alt+Shift+F9";
pub const DEFAULT_SCREENSHOT_HOTKEY: &str = "Ctrl+Alt+Shift+F10";
pub const DEFAULT_SPEAKER_RECOGNITION_THRESHOLD: f32 = 0.75;
pub const MIN_SPEAKER_RECOGNITION_THRESHOLD: f32 = 0.50;
pub const MAX_SPEAKER_RECOGNITION_THRESHOLD: f32 = 1.00;
pub const DEFAULT_VOICE_SAMPLES_PER_PERSON: u32 = 5;
pub const MIN_VOICE_SAMPLES_PER_PERSON: u32 = 3;
pub const MAX_VOICE_SAMPLES_PER_PERSON: u32 = 5;

/// How mouse side buttons (X1/X2, back/forward) behave in the UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MouseButtonsMode {
    #[default]
    Normal,
    Swapped,
    Off,
}

fn default_false() -> bool {
    false
}

fn default_speaker_recognition_threshold() -> f32 {
    DEFAULT_SPEAKER_RECOGNITION_THRESHOLD
}

fn default_voice_samples_per_person() -> u32 {
    DEFAULT_VOICE_SAMPLES_PER_PERSON
}

/// How a cycle repository came to be registered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RepoKind {
    /// A folder on this machine (created by the application or chosen by the user).
    Local,
    /// A clone of a remote repository made by the application.
    Clone,
}

/// A registered cycle repository. Holds no credentials: a remote that needs them relies on
/// the Git credential helper of the machine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CycleRepoSetting {
    pub id: String,
    pub path: String,
    #[serde(default)]
    pub remote: Option<String>,
    pub kind: RepoKind,
    /// `owner/name` on GitHub, when it cannot be read from `remote` (a GitHub Enterprise
    /// server, or a local repository that issues are published to).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub github_repo: Option<String>,
    /// Base address of the GitHub API of that repository; the public GitHub when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub github_api: Option<String>,
}

/// The report choice of the last recording that started, offered again next time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LastReport {
    pub cycle_id: String,
    pub mode: String,
    #[serde(default)]
    pub template: Option<String>,
    #[serde(default)]
    pub meeting_type: Option<String>,
}

/// The local bridge to the Chrome extension.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct BridgeSettings {
    /// Listen for the extension at all.
    pub enabled: bool,
    /// Port tried first on `127.0.0.1`.
    pub port: u16,
    /// Ports tried in order when `port` is taken.
    pub port_fallbacks: Vec<u16>,
    /// Extension ids accepted as `Origin`; by default the id of the extension of this
    /// release (it follows from the key in its manifest). Empty accepts any extension
    /// (pairing still decides who may stream).
    pub allowed_extension_ids: Vec<String>,
    /// Paired extensions. Changed only through pairing and unpairing: a settings save from
    /// the UI keeps the stored list.
    pub clients: Vec<bridge::pairing::PairedClient>,
    /// Record a tab the extension starts while a recording runs, without asking.
    pub auto_add_tabs: bool,
}

impl Default for BridgeSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            port: bridge::server::DEFAULT_PORT,
            port_fallbacks: bridge::server::FALLBACK_PORTS.collect(),
            allowed_extension_ids: vec![bridge::server::EXTENSION_ID.to_string()],
            clients: Vec::new(),
            auto_add_tabs: true,
        }
    }
}

impl BridgeSettings {
    /// Ports in the order they are tried.
    pub fn ports(&self) -> Vec<u16> {
        let mut out = vec![self.port];
        out.extend(
            self.port_fallbacks
                .iter()
                .copied()
                .filter(|p| *p != self.port),
        );
        out
    }

    /// The settings as the UI may see them: no secret hashes.
    pub fn redacted(mut self) -> Self {
        for c in &mut self.clients {
            c.secret_sha256.clear();
        }
        self
    }

    /// Check values entered in the settings screen.
    pub fn validate(&self) -> Result<(), String> {
        if self.port < 1024 || self.port_fallbacks.iter().any(|p| *p < 1024) {
            return Err("Bridge ports must be between 1024 and 65535".into());
        }
        if self.port_fallbacks.len() > 32 {
            return Err("At most 32 fallback ports".into());
        }
        if self.allowed_extension_ids.is_empty() {
            return Err("At least one extension id is required".into());
        }
        let id_ok = |id: &String| id.len() == 32 && id.bytes().all(|b| (b'a'..=b'p').contains(&b));
        if let Some(bad) = self.allowed_extension_ids.iter().find(|id| !id_ok(id)) {
            return Err(format!(
                "`{bad}` is not a Chrome extension id (32 letters a to p)"
            ));
        }
        Ok(())
    }
}

/// Meeting detection: which applications raise a "start recording?" prompt and how readily.
/// The numbers behind each sensitivity live in `recorder::detect::Presets`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DetectionSettings {
    /// Watch for calls at all.
    pub enabled: bool,
    /// `low`, `balanced` or `high`.
    pub sensitivity: Sensitivity,
    /// Conferencing applications whose use of the microphone counts as a call (executable
    /// names without `.exe`, lowercase). Browsers are never detected this way.
    pub known_apps: Vec<String>,
    /// Applications the user chose "Never" for.
    pub opted_out: Vec<String>,
    /// Use the Google Meet reports of the browser extension.
    pub meet: bool,
}

impl Default for DetectionSettings {
    fn default() -> Self {
        let d = recorder::detect::DetectConfig::default();
        Self {
            enabled: d.enabled,
            sensitivity: d.sensitivity,
            known_apps: d.known_apps,
            opted_out: d.opted_out,
            meet: d.meet,
        }
    }
}

impl DetectionSettings {
    /// The detector's configuration.
    pub fn to_config(&self) -> recorder::detect::DetectConfig {
        recorder::detect::DetectConfig {
            enabled: self.enabled,
            sensitivity: self.sensitivity,
            known_apps: self.known_apps.clone(),
            opted_out: self.opted_out.clone(),
            meet: self.meet,
            ..recorder::detect::DetectConfig::default()
        }
    }

    /// Opt out of prompts for `app` ("Never for ..."). Google Meet has its own toggle, so
    /// opting out of it switches `meet` off instead of trapping `"meet"` in `opted_out`.
    pub fn opt_out(&mut self, app: &str) {
        let stem = recorder::detect::app_stem(app);
        if stem == recorder::detect::MEET_APP {
            self.meet = false;
            self.opted_out.retain(|a| a != recorder::detect::MEET_APP);
        } else if !stem.is_empty() && !self.opted_out.contains(&stem) {
            self.opted_out.push(stem);
        }
    }

    /// Migrate legacy settings where `"meet"` was stored in `opted_out` (instead of switching
    /// `meet` off) or hand-edited into `known_apps`.
    pub fn migrate_legacy_meet(&mut self) {
        if self
            .opted_out
            .iter()
            .any(|a| recorder::detect::app_stem(a) == recorder::detect::MEET_APP)
        {
            self.meet = false;
            self.opted_out
                .retain(|a| recorder::detect::app_stem(a) != recorder::detect::MEET_APP);
        }
        self.known_apps
            .retain(|a| recorder::detect::app_stem(a) != recorder::detect::MEET_APP);
    }

    /// Normalize the lists (stems, lowercase, no duplicates) and check them.
    pub fn normalized(mut self) -> Result<Self, String> {
        let clean = |list: &mut Vec<String>| {
            let mut out: Vec<String> = Vec::new();
            for a in list.iter() {
                let stem = recorder::detect::app_stem(a);
                if !stem.is_empty() && !out.contains(&stem) {
                    out.push(stem);
                }
            }
            *list = out;
        };
        clean(&mut self.known_apps);
        clean(&mut self.opted_out);
        if self
            .known_apps
            .iter()
            .any(|a| a == recorder::detect::MEET_APP)
        {
            return Err("Google Meet has its own toggle".into());
        }
        self.migrate_legacy_meet();
        if self.known_apps.len() > 64 || self.opted_out.len() > 64 {
            return Err("At most 64 applications in a list".into());
        }
        if let Some(bad) = self
            .known_apps
            .iter()
            .chain(&self.opted_out)
            .find(|a| a.len() > 64 || a.contains(['\\', '/', ':']))
        {
            return Err(format!("`{bad}` is not an executable name"));
        }
        Ok(self)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    /// Folder for recordings. Empty means the default under the user's documents folder.
    pub recordings_dir: String,
    pub record_hotkey: String,
    pub screenshot_hotkey: String,
    /// Behavior of mouse side buttons (back/forward) in the main UI.
    #[serde(default)]
    pub mouse_buttons: MouseButtonsMode,
    /// Whether legacy `Ctrl+Alt+R` / `Ctrl+Alt+S` defaults have been migrated.
    #[serde(default = "default_false")]
    pub hotkeys_migrated: bool,
    /// Whether the legacy `"Inbox"` display name of the default project has been migrated once.
    #[serde(default = "default_false")]
    pub inbox_name_migrated: bool,
    /// Automatically export Markdown reports and transcripts to a local directory.
    #[serde(default)]
    pub local_save_enabled: bool,
    /// Target directory for local Markdown exports when `local_save_enabled` is true.
    #[serde(default)]
    pub local_save_dir: String,
    /// Stable keys of the last selected audio sources in the recorder picker.
    #[serde(default)]
    pub last_source_keys: Vec<String>,
    /// Registered cycle repositories. Changed only through the cycle commands: a settings
    /// save from the UI keeps the stored list.
    pub cycle_repos: Vec<CycleRepoSetting>,
    /// What the last recording used; filled by the application when a recording starts.
    pub last_report: Option<LastReport>,
    /// The bridge to the Chrome extension.
    pub bridge: BridgeSettings,
    /// Meeting detection. Changed through the detection commands: a settings save from the
    /// settings screen keeps the stored value.
    pub detection: DetectionSettings,
    /// The global "When to publish" rules: what each target does in every project that has no
    /// rule of its own. Changed through `set_global_publish_rule`: a settings save from the
    /// settings screen keeps the stored value.
    pub publish_rules: publishers::rules::GlobalPublishRules,
    /// Cosine similarity threshold (0.50..=1.00) at or above which speaker recognition matches
    /// are auto-approved without manual confirmation.
    #[serde(default = "default_speaker_recognition_threshold")]
    pub speaker_recognition_threshold: f32,
    /// Maximum voice samples kept per person (3..=5, default 5).
    #[serde(default = "default_voice_samples_per_person")]
    pub voice_samples_per_person: u32,
    /// Custom display order of projects (cycle ids) in the Projects tab.
    /// Empty means the default alphabetical-by-id order.
    #[serde(default)]
    pub project_order: Vec<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            recordings_dir: String::new(),
            record_hotkey: DEFAULT_RECORD_HOTKEY.into(),
            screenshot_hotkey: DEFAULT_SCREENSHOT_HOTKEY.into(),
            mouse_buttons: MouseButtonsMode::default(),
            hotkeys_migrated: true,
            inbox_name_migrated: false,
            local_save_enabled: false,
            local_save_dir: String::new(),
            last_source_keys: Vec::new(),
            cycle_repos: Vec::new(),
            last_report: None,
            bridge: BridgeSettings::default(),
            detection: DetectionSettings::default(),
            publish_rules: publishers::rules::GlobalPublishRules::default(),
            speaker_recognition_threshold: DEFAULT_SPEAKER_RECOGNITION_THRESHOLD,
            voice_samples_per_person: DEFAULT_VOICE_SAMPLES_PER_PERSON,
            project_order: Vec::new(),
        }
    }
}

impl Settings {
    /// Migrate legacy `Ctrl+Alt+R` / `Ctrl+Alt+S` defaults once, independently per key. A key is
    /// left alone when the new default would equal the other key (no duplicates).
    pub fn migrate_legacy_hotkeys(&mut self) -> bool {
        if self.hotkeys_migrated {
            return false;
        }
        let same = |a: &str, b: &str| a.trim().eq_ignore_ascii_case(b.trim());
        if same(&self.screenshot_hotkey, "Ctrl+Alt+S")
            && !same(&self.record_hotkey, DEFAULT_SCREENSHOT_HOTKEY)
        {
            self.screenshot_hotkey = DEFAULT_SCREENSHOT_HOTKEY.into();
        }
        if same(&self.record_hotkey, "Ctrl+Alt+R")
            && !same(&self.screenshot_hotkey, DEFAULT_RECORD_HOTKEY)
        {
            self.record_hotkey = DEFAULT_RECORD_HOTKEY.into();
        }
        self.hotkeys_migrated = true;
        true
    }

    pub fn validate_speaker_recognition_threshold(&self) -> Result<(), String> {
        let t = self.speaker_recognition_threshold;
        if !t.is_finite()
            || !(MIN_SPEAKER_RECOGNITION_THRESHOLD..=MAX_SPEAKER_RECOGNITION_THRESHOLD).contains(&t)
        {
            return Err("Speaker recognition threshold must be between 50% and 100%".into());
        }
        Ok(())
    }

    pub fn validate_voice_samples_per_person(&self) -> Result<(), String> {
        if !(MIN_VOICE_SAMPLES_PER_PERSON..=MAX_VOICE_SAMPLES_PER_PERSON)
            .contains(&self.voice_samples_per_person)
        {
            return Err(format!(
                "Voice samples per person must be between {} and {}",
                MIN_VOICE_SAMPLES_PER_PERSON, MAX_VOICE_SAMPLES_PER_PERSON
            ));
        }
        Ok(())
    }

    /// Load settings; a missing or unreadable file yields the defaults. A file that cannot be
    /// understood is kept next to it first (see [`preserve_unreadable`]): the next save
    /// replaces it. A file that is there but cannot be read is never replaced.
    pub fn load(path: &Path) -> Self {
        let mut settings: Self = match read_settings_file(path) {
            Ok(found) => found.unwrap_or_default(),
            Err(Unread::Invalid(bytes)) => {
                preserve_unreadable(path, &bytes);
                Self::default()
            }
            Err(Unread::Unavailable) => Self::default(),
        };
        if settings.validate_speaker_recognition_threshold().is_err() {
            settings.speaker_recognition_threshold = DEFAULT_SPEAKER_RECOGNITION_THRESHOLD;
        }
        if settings.validate_voice_samples_per_person().is_err() {
            settings.voice_samples_per_person = DEFAULT_VOICE_SAMPLES_PER_PERSON;
        }
        settings.detection.migrate_legacy_meet();
        if settings.migrate_legacy_hotkeys() {
            let _ = settings.save(path);
        }
        settings
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        refuse_unavailable(path)?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_string_pretty(self).map_err(std::io::Error::other)?;
        // Write to a temporary file first so a crash cannot leave a half-written settings file.
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, json)?;
        std::fs::rename(&tmp, path)
    }

    /// These settings with the values only the application changes (the repository list,
    /// the last report, the paired extensions and the voice sample limit) taken from `current`, so a settings screen
    /// that does not know them cannot wipe them.
    pub fn keeping_managed_from(mut self, current: &Settings) -> Self {
        self.cycle_repos = current.cycle_repos.clone();
        self.last_report = current.last_report.clone();
        self.bridge.clients = current.bridge.clients.clone();
        self.detection = current.detection.clone();
        self.publish_rules = current.publish_rules;
        // Changed only by its own command, so a stale settings form cannot overwrite it.
        self.voice_samples_per_person = current.voice_samples_per_person;
        self.project_order = current.project_order.clone();
        self.hotkeys_migrated = true;
        self.inbox_name_migrated = current.inbox_name_migrated;
        if self.last_source_keys.is_empty() {
            self.last_source_keys = current.last_source_keys.clone();
        }
        self
    }

    /// The settings as the UI may see them: secret hashes removed.
    pub fn redacted(mut self) -> Self {
        self.bridge = self.bridge.redacted();
        self
    }

    /// Checks the folders this save newly sets: the recordings folder must be on a local drive.
    /// A value that did not change is left alone, so a folder chosen by an older version does
    /// not block unrelated changes.
    pub fn check_new_locations(&self, current: &Settings) -> Result<(), crate::setup::PathProblem> {
        let new = self.recordings_dir.trim();
        if !new.is_empty() && new != current.recordings_dir.trim() {
            crate::setup::check_local_folder("Recordings folder", new)?;
        }
        Ok(())
    }

    /// Effective recordings folder.
    pub fn recordings_root(&self, default: PathBuf) -> PathBuf {
        if self.recordings_dir.trim().is_empty() {
            default
        } else {
            PathBuf::from(&self.recordings_dir)
        }
    }
}

/// Why a settings file that exists gave no settings.
pub(crate) enum Unread {
    /// Its bytes are not what they should be.
    Invalid(Vec<u8>),
    /// It could not be read; it may well hold the user's values.
    Unavailable,
}

/// The files that could not be read when they were loaded. What runs now started from the
/// defaults, so saving it would replace the user's values, even once the file can be read again.
static UNAVAILABLE: Mutex<BTreeSet<PathBuf>> = Mutex::new(BTreeSet::new());

fn unavailable() -> MutexGuard<'static, BTreeSet<PathBuf>> {
    UNAVAILABLE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Reads a JSON settings file: `Ok(None)` when there is none.
pub(crate) fn read_settings_file<T: serde::de::DeserializeOwned>(
    path: &Path,
) -> Result<Option<T>, Unread> {
    let read = std::fs::read(path);
    let mut blocked = unavailable();
    let bytes = match read {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            blocked.remove(path);
            return Ok(None);
        }
        Err(e) => {
            tracing::warn!(error = %e.kind(), "a settings file could not be read");
            blocked.insert(path.to_path_buf());
            return Err(Unread::Unavailable);
        }
    };
    blocked.remove(path);
    match serde_json::from_slice(&bytes) {
        Ok(value) => Ok(Some(value)),
        Err(_) => Err(Unread::Invalid(bytes)),
    }
}

/// Fails for a settings file that could not be read when it was loaded.
pub(crate) fn refuse_unavailable(path: &Path) -> std::io::Result<()> {
    if unavailable().contains(path) {
        return Err(std::io::Error::other(
            "the settings file could not be read at startup; restart the application to change \
             settings",
        ));
    }
    Ok(())
}

/// Keeps a copy of a settings file that could not be understood, as `<name>.unreadable` (or with
/// the time added when that name holds something else), so that the user's values are not lost.
pub(crate) fn preserve_unreadable(path: &Path, bytes: &[u8]) {
    let Some(name) = path.file_name().map(|n| n.to_string_lossy().into_owned()) else {
        return;
    };
    let mut copy = path.with_file_name(format!("{name}.unreadable"));
    match std::fs::read(&copy) {
        Ok(kept) if kept == bytes => return,
        Ok(_) => {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_millis());
            copy = path.with_file_name(format!("{name}.unreadable-{now}"));
        }
        Err(_) => {}
    }
    match std::fs::write(&copy, bytes) {
        Ok(()) => tracing::warn!(file = %name, "settings could not be read; a copy was kept"),
        Err(e) => {
            tracing::warn!(file = %name, error = %e.kind(), "unreadable settings were not copied")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A settings path in a fresh folder under `target/tmp`; the folder goes with the guard.
    fn temp(name: &str) -> (test_tmp::TestDir, PathBuf) {
        let dir = test_tmp::TestDir::new(&format!("app-settings-{name}"));
        let path = dir.path().join("settings.json");
        (dir, path)
    }

    #[test]
    fn a_network_recordings_folder_is_refused_unless_it_was_already_set() {
        // Linux has no syntax for another computer: what is refused there is a relative path.
        let (refused, code, local) = if cfg!(windows) {
            (r"\\host\share\rec", "path_network", r"D:\Rec")
        } else {
            ("share/rec", "path_not_absolute", "/mnt/data/rec")
        };
        let mut current = Settings::default();
        let mut new = current.clone();
        new.recordings_dir = refused.into();
        assert_eq!(new.check_new_locations(&current).unwrap_err().code, code);
        current.recordings_dir = new.recordings_dir.clone();
        assert!(new.check_new_locations(&current).is_ok());
        new.recordings_dir = local.into();
        assert!(new.check_new_locations(&current).is_ok());
        new.recordings_dir = String::new();
        assert!(new.check_new_locations(&current).is_ok());
    }

    #[test]
    fn missing_file_gives_defaults() {
        let (_dir, path) = temp("missing");
        assert_eq!(Settings::load(&path), Settings::default());
    }

    #[test]
    fn round_trip() {
        let (_dir, path) = temp("round");
        let s = Settings {
            recordings_dir: "D:\\Rec".into(),
            record_hotkey: "Ctrl+F9".into(),
            screenshot_hotkey: "Ctrl+F10".into(),
            mouse_buttons: MouseButtonsMode::Swapped,
            hotkeys_migrated: true,
            inbox_name_migrated: true,
            local_save_enabled: true,
            local_save_dir: "D:\\Notes".into(),
            last_source_keys: vec!["mic:default".into()],
            cycle_repos: vec![CycleRepoSetting {
                id: "local".into(),
                path: "D:/Cycles".into(),
                remote: None,
                kind: RepoKind::Local,
                github_repo: None,
                github_api: None,
            }],
            last_report: Some(LastReport {
                cycle_id: "NOMAD".into(),
                mode: "by-type".into(),
                template: None,
                meeting_type: Some("budget".into()),
            }),
            bridge: BridgeSettings {
                port: 18000,
                clients: vec![client("c-1")],
                ..BridgeSettings::default()
            },
            detection: DetectionSettings {
                sensitivity: Sensitivity::High,
                opted_out: vec!["zoom".into()],
                ..DetectionSettings::default()
            },
            publish_rules: publishers::rules::GlobalPublishRules {
                github: cycle_store::PublishMode::Auto,
                ..publishers::rules::GlobalPublishRules::default()
            },
            speaker_recognition_threshold: 0.80,
            voice_samples_per_person: 4,
            project_order: vec!["BETA".into(), "ALPHA".into()],
        };
        s.save(&path).unwrap();
        assert_eq!(Settings::load(&path), s);
    }

    #[test]
    fn partial_file_fills_defaults() {
        let (_dir, path) = temp("partial");
        std::fs::write(&path, r#"{"recordHotkey":"Ctrl+F1"}"#).unwrap();
        let s = Settings::load(&path);
        assert_eq!(s.record_hotkey, "Ctrl+F1");
        assert_eq!(s.screenshot_hotkey, Settings::default().screenshot_hotkey);
    }

    #[test]
    fn corrupt_file_gives_defaults() {
        let (_dir, path) = temp("corrupt");
        std::fs::write(&path, "{not json").unwrap();
        assert_eq!(Settings::load(&path), Settings::default());
    }

    #[test]
    fn a_file_that_could_not_be_read_is_not_overwritten() {
        let (_dir, path) = temp("unavailable");
        // A folder in its place: reading fails, and not because nothing is there.
        std::fs::create_dir_all(&path).unwrap();
        let loaded = Settings::load(&path);
        assert_eq!(loaded, Settings::default());

        std::fs::remove_dir(&path).unwrap();
        std::fs::write(&path, "{}").unwrap();
        assert!(loaded.save(&path).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{}");

        // Read once it can be, it is saved again.
        Settings::load(&path).save(&path).unwrap();
    }

    #[test]
    fn a_corrupt_file_is_kept_before_it_can_be_overwritten() {
        let (dir, path) = temp("corrupt-kept");
        let kept = dir.path().join(format!(
            "{}.unreadable",
            path.file_name().unwrap().to_string_lossy()
        ));
        std::fs::write(&path, "{first").unwrap();
        Settings::load(&path).save(&path).unwrap();
        assert_eq!(std::fs::read_to_string(&kept).unwrap(), "{first");

        // A later one does not replace the copy.
        std::fs::write(&path, "{second").unwrap();
        Settings::load(&path);
        assert_eq!(std::fs::read_to_string(&kept).unwrap(), "{first");
        let copies = std::fs::read_dir(dir.path())
            .unwrap()
            .filter(|e| {
                let name = e.as_ref().unwrap().file_name();
                name.to_string_lossy().contains(".unreadable")
            })
            .count();
        assert_eq!(copies, 2);
    }

    #[test]
    fn empty_dir_uses_default_root() {
        let s = Settings::default();
        assert_eq!(s.recordings_root(PathBuf::from("X")), PathBuf::from("X"));
    }

    #[test]
    fn a_file_from_before_cycles_still_loads() {
        let (_dir, path) = temp("old");
        std::fs::write(
            &path,
            r#"{"recordingsDir":"D:/Rec","recordHotkey":"Ctrl+F1","screenshotHotkey":"Ctrl+F2"}"#,
        )
        .unwrap();
        let s = Settings::load(&path);
        assert_eq!(s.recordings_dir, "D:/Rec");
        assert_eq!(s.record_hotkey, "Ctrl+F1");
        assert!(s.cycle_repos.is_empty());
        assert_eq!(s.last_report, None);
    }

    #[test]
    fn repo_and_last_report_use_the_camel_case_contract() {
        let s: Settings = serde_json::from_str(
            r#"{"cycleRepos":[{"id":"r1","path":"C:/r","remote":"https://example.com/r.git","kind":"clone"}],
                "lastReport":{"cycleId":"A","mode":"template","template":"weekly"}}"#,
        )
        .unwrap();
        assert_eq!(s.cycle_repos[0].kind, RepoKind::Clone);
        assert_eq!(
            s.cycle_repos[0].remote.as_deref(),
            Some("https://example.com/r.git")
        );
        let last = s.last_report.unwrap();
        assert_eq!((last.cycle_id.as_str(), last.meeting_type), ("A", None));
    }

    #[test]
    fn a_settings_save_keeps_the_repositories_and_the_last_report() {
        let mut current = Settings::default();
        current.cycle_repos.push(CycleRepoSetting {
            id: "local".into(),
            path: "X".into(),
            remote: None,
            kind: RepoKind::Local,
            github_repo: None,
            github_api: None,
        });
        current.last_report = Some(LastReport {
            cycle_id: "A".into(),
            mode: "fixed".into(),
            template: None,
            meeting_type: None,
        });
        let from_ui = Settings {
            record_hotkey: "Ctrl+F5".into(),
            ..Settings::default()
        };
        let merged = from_ui.keeping_managed_from(&current);
        assert_eq!(merged.record_hotkey, "Ctrl+F5");
        assert_eq!(merged.cycle_repos, current.cycle_repos);
        assert_eq!(merged.last_report, current.last_report);
    }

    fn client(id: &str) -> bridge::pairing::PairedClient {
        bridge::pairing::PairedClient {
            id: id.into(),
            name: "Chrome 136".into(),
            ext_version: "0.6.0".into(),
            secret_sha256: "ab".repeat(32),
            paired_unix_ms: 1,
        }
    }

    #[test]
    fn a_settings_save_keeps_the_paired_extensions_but_takes_the_bridge_options() {
        let mut current = Settings::default();
        current.bridge.clients.push(client("c-1"));
        let mut from_ui = Settings::default().redacted();
        from_ui.bridge.enabled = false;
        from_ui.bridge.auto_add_tabs = false;
        let merged = from_ui.keeping_managed_from(&current);
        assert_eq!(merged.bridge.clients, current.bridge.clients);
        assert!(!merged.bridge.enabled && !merged.bridge.auto_add_tabs);
    }

    #[test]
    fn the_ui_never_sees_secret_hashes() {
        let mut s = Settings::default();
        s.bridge.clients.push(client("c-1"));
        let shown = s.redacted();
        assert_eq!(shown.bridge.clients[0].id, "c-1");
        assert!(shown.bridge.clients[0].secret_sha256.is_empty());
    }

    #[test]
    fn bridge_defaults_and_validation() {
        let b = BridgeSettings::default();
        assert!(b.enabled && b.auto_add_tabs);
        assert_eq!(b.ports().first(), Some(&17_555));
        assert_eq!(b.ports().len(), 10);
        assert_eq!(b.allowed_extension_ids, [bridge::server::EXTENSION_ID]);
        assert!(b.validate().is_ok());
        let low = BridgeSettings {
            port: 80,
            ..BridgeSettings::default()
        };
        assert!(low.validate().is_err());
        let bad_id = BridgeSettings {
            allowed_extension_ids: vec!["not-an-id".into()],
            ..BridgeSettings::default()
        };
        assert!(bad_id.validate().is_err());
        let empty_ids = BridgeSettings {
            allowed_extension_ids: Vec::new(),
            ..BridgeSettings::default()
        };
        assert!(empty_ids.validate().is_err());
        let good_id = BridgeSettings {
            allowed_extension_ids: vec!["mddhpjgdobfbknicbomoojpbpkgfpima".into()],
            ..BridgeSettings::default()
        };
        assert!(good_id.validate().is_ok());
        // A file from before the bridge existed gets the defaults.
        let s: Settings = serde_json::from_str(r#"{"recordHotkey":"Ctrl+F1"}"#).unwrap();
        assert_eq!(s.bridge, BridgeSettings::default());
    }

    #[test]
    fn detection_defaults_to_balanced_with_the_known_apps() {
        let d = DetectionSettings::default();
        assert!(d.enabled && d.meet);
        assert_eq!(d.sensitivity, Sensitivity::Balanced);
        assert_eq!(d.known_apps, recorder::detect::KNOWN_APPS);
        assert!(d.opted_out.is_empty());
        // A file from before detection existed gets the defaults; the camelCase names hold.
        let s: Settings = serde_json::from_str(r#"{"recordHotkey":"Ctrl+F1"}"#).unwrap();
        assert_eq!(s.detection, d);
        let s: Settings = serde_json::from_str(
            r#"{"detection":{"sensitivity":"low","knownApps":["zoom"],"optedOut":["slack"]}}"#,
        )
        .unwrap();
        assert_eq!(s.detection.sensitivity, Sensitivity::Low);
        assert_eq!(s.detection.known_apps, ["zoom"]);
        assert_eq!(s.detection.opted_out, ["slack"]);
        assert!(s.detection.enabled);
    }

    #[test]
    fn detection_lists_are_normalized_and_checked() {
        let d = DetectionSettings {
            known_apps: vec![
                " Zoom.EXE ".into(),
                "zoom".into(),
                "".into(),
                "Slack".into(),
            ],
            ..DetectionSettings::default()
        };
        assert_eq!(d.normalized().unwrap().known_apps, ["zoom", "slack"]);
        let bad = DetectionSettings {
            known_apps: vec!["C:\\x\\app".into()],
            ..DetectionSettings::default()
        };
        assert!(bad.normalized().is_err());
    }

    #[test]
    fn a_settings_save_keeps_the_detection_settings() {
        let mut current = Settings::default();
        current.detection.opted_out.push("discord".into());
        let merged = Settings::default().keeping_managed_from(&current);
        assert_eq!(merged.detection, current.detection);
    }

    #[test]
    fn a_settings_save_keeps_the_publish_rules() {
        let mut current = Settings::default();
        current.publish_rules.discord = cycle_store::PublishMode::Off;
        let merged = Settings::default().keeping_managed_from(&current);
        assert_eq!(merged.publish_rules, current.publish_rules);
    }

    #[test]
    fn opting_out_of_meet_toggles_meet_and_migrates_legacy_opt_out() {
        let mut d = DetectionSettings::default();
        d.opt_out("meet");
        assert!(!d.meet);
        assert!(d.opted_out.is_empty());

        d.opt_out("Discord.EXE");
        assert_eq!(d.opted_out, ["discord"]);

        // Saving an unrelated setting on legacy `{ meet: true, optedOut: ["meet"] }` must keep
        // Meet off instead of silently re-enabling it.
        let legacy = DetectionSettings {
            sensitivity: Sensitivity::High,
            meet: true,
            opted_out: vec!["meet".into(), "zoom".into()],
            ..DetectionSettings::default()
        };
        let migrated = legacy.normalized().unwrap();
        assert!(!migrated.meet);
        assert_eq!(migrated.opted_out, ["zoom"]);

        // Explicitly re-enabling Meet once `"meet"` is gone keeps Meet on.
        let reenabled = DetectionSettings {
            meet: true,
            ..migrated
        }
        .normalized()
        .unwrap();
        assert!(reenabled.meet);
        assert_eq!(reenabled.opted_out, ["zoom"]);

        // Reject `"meet"` / `"Meet.exe"` in `known_apps` on save (Google Meet has its own toggle).
        for candidate in ["meet", "Meet.exe"] {
            let with_meet = DetectionSettings {
                known_apps: vec!["zoom".into(), candidate.into()],
                ..DetectionSettings::default()
            };
            assert!(with_meet.normalized().is_err());
        }

        // Loading a legacy settings file migrates `"meet"` out of `opted_out` and strips a
        // hand-edited `"meet"` entry from `known_apps`.
        let (_dir, path) = temp("legacy-meet");
        std::fs::write(
            &path,
            r#"{"detection":{"meet":true,"knownApps":["zoom","Meet.exe"],"optedOut":["meet","zoom"]}}"#,
        )
        .unwrap();
        let loaded = Settings::load(&path);
        assert!(!loaded.detection.meet);
        assert_eq!(loaded.detection.known_apps, ["zoom"]);
        assert_eq!(loaded.detection.opted_out, ["zoom"]);
    }

    #[test]
    fn legacy_hotkeys_migrate_once_independently_and_persist() {
        let (_dir, path) = temp("legacy-hotkeys");
        std::fs::write(
            &path,
            r#"{"recordHotkey":"ctrl+alt+r","screenshotHotkey":"Ctrl+F10"}"#,
        )
        .unwrap();
        let loaded = Settings::load(&path);
        assert_eq!(loaded.record_hotkey, DEFAULT_RECORD_HOTKEY);
        assert_eq!(loaded.screenshot_hotkey, "Ctrl+F10");
        assert!(loaded.hotkeys_migrated);

        // Persisted file has hotkeysMigrated: true, so a subsequent manual change back to
        // Ctrl+Alt+R is NOT overwritten.
        let mut manual = Settings::load(&path);
        manual.record_hotkey = "Ctrl+Alt+R".into();
        manual.save(&path).unwrap();
        let reloaded = Settings::load(&path);
        assert_eq!(reloaded.record_hotkey, "Ctrl+Alt+R");
        assert!(reloaded.hotkeys_migrated);
    }

    #[test]
    fn legacy_migration_does_not_create_a_duplicate_with_the_other_key() {
        let (_dir, path) = temp("legacy-dup");
        std::fs::write(
            &path,
            format!(
                r#"{{"recordHotkey":"Ctrl+Alt+R","screenshotHotkey":"{DEFAULT_RECORD_HOTKEY}"}}"#
            ),
        )
        .unwrap();
        let loaded = Settings::load(&path);
        assert_eq!(loaded.record_hotkey, "Ctrl+Alt+R");
        assert_eq!(loaded.screenshot_hotkey, DEFAULT_RECORD_HOTKEY);
        assert!(loaded.hotkeys_migrated);

        let (_dir2, path2) = temp("legacy-dup2");
        std::fs::write(
            &path2,
            format!(
                r#"{{"recordHotkey":"{DEFAULT_SCREENSHOT_HOTKEY}","screenshotHotkey":"Ctrl+Alt+S"}}"#
            ),
        )
        .unwrap();
        let loaded = Settings::load(&path2);
        assert_eq!(loaded.screenshot_hotkey, "Ctrl+Alt+S");
        assert_eq!(loaded.record_hotkey, DEFAULT_SCREENSHOT_HOTKEY);
    }

    #[test]
    fn mouse_buttons_mode_defaults_to_normal_and_round_trips() {
        assert_eq!(Settings::default().mouse_buttons, MouseButtonsMode::Normal);
        let s: Settings = serde_json::from_str(r#"{"mouseButtons":"off"}"#).unwrap();
        assert_eq!(s.mouse_buttons, MouseButtonsMode::Off);
        let s2: Settings = serde_json::from_str(r#"{"mouseButtons":"swapped"}"#).unwrap();
        assert_eq!(s2.mouse_buttons, MouseButtonsMode::Swapped);
    }

    #[test]
    fn speaker_recognition_threshold_defaults_to_075_and_validates_range() {
        assert_eq!(Settings::default().speaker_recognition_threshold, 0.75);
        // Old settings file without the field defaults to 0.75.
        let legacy: Settings = serde_json::from_str(r#"{"recordingsDir":"C:\\rec"}"#).unwrap();
        assert_eq!(legacy.speaker_recognition_threshold, 0.75);
        assert!(legacy.validate_speaker_recognition_threshold().is_ok());

        for valid in [0.50_f32, 0.75, 1.00] {
            let s = Settings {
                speaker_recognition_threshold: valid,
                ..Settings::default()
            };
            assert!(
                s.validate_speaker_recognition_threshold().is_ok(),
                "{valid} should be valid"
            );
        }

        for invalid in [0.49_f32, 1.01, f32::NAN, f32::INFINITY] {
            let s = Settings {
                speaker_recognition_threshold: invalid,
                ..Settings::default()
            };
            assert!(
                s.validate_speaker_recognition_threshold().is_err(),
                "{invalid} should be rejected"
            );
        }
    }

    #[test]
    fn voice_samples_per_person_defaults_to_5_and_validates_3_to_5() {
        assert_eq!(Settings::default().voice_samples_per_person, 5);
        let legacy: Settings = serde_json::from_str(r#"{"recordingsDir":"C:\\rec"}"#).unwrap();
        assert_eq!(legacy.voice_samples_per_person, 5);
        assert!(legacy.validate_voice_samples_per_person().is_ok());

        for valid in [3u32, 4, 5] {
            let s = Settings {
                voice_samples_per_person: valid,
                ..Settings::default()
            };
            assert!(
                s.validate_voice_samples_per_person().is_ok(),
                "{valid} should be valid"
            );
        }

        for invalid in [0u32, 1, 2, 6, 20] {
            let s = Settings {
                voice_samples_per_person: invalid,
                ..Settings::default()
            };
            assert!(
                s.validate_voice_samples_per_person().is_err(),
                "{invalid} should be rejected"
            );
        }
    }

    #[test]
    fn a_settings_save_keeps_the_voice_sample_limit() {
        let current = Settings {
            voice_samples_per_person: 3,
            ..Settings::default()
        };
        let stale_form = Settings {
            voice_samples_per_person: 5,
            ..Settings::default()
        };
        assert_eq!(
            stale_form
                .keeping_managed_from(&current)
                .voice_samples_per_person,
            3
        );
    }

    #[test]
    fn project_order_defaults_empty_and_survives_settings_saves() {
        let legacy: Settings = serde_json::from_str("{}").expect("legacy settings deserialize");
        assert!(legacy.project_order.is_empty());

        let current = Settings {
            project_order: vec!["BETA".into(), "ALPHA".into()],
            ..Settings::default()
        };
        let merged = Settings::default().keeping_managed_from(&current);
        assert_eq!(merged.project_order, vec!["BETA", "ALPHA"]);
    }
}
