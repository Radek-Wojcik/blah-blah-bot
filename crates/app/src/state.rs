//! Shared application state managed by Tauri.

use knowledge::state::Knowledge;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use recorder::screenshot::Frame;
use recorder::session::{CaptureBackend, RoutingBackend, ToneBackend, WasapiBackend};
use tauri::{AppHandle, Manager};

use crate::briefing::{BriefingSource, PublishingSource};
use crate::browser::{AppHost, Browser};
use crate::cycles::ParticipantSync;
use crate::detection::Detection;
use crate::ipc::{IpcError, IpcResult};
use crate::overlay::Preview;
use crate::processing::Processing;
use crate::publishing::{AppEnv, Publishing};
use crate::recording::Recorder;
use crate::settings::{CycleRepoSetting, Settings};

/// A desktop capture waiting for the user to choose a region, with the moment it was taken.
pub struct PendingShot {
    pub frame: Arc<Frame>,
    /// The PNG shown in the overlay, encoded while the overlay opens.
    pub preview: Arc<Preview>,
    pub offset_ms: f64,
}

pub struct AppState {
    store: Arc<Mutex<store::Store>>,
    settings: Arc<Mutex<Settings>>,
    settings_path: PathBuf,
    data_dir: PathBuf,
    default_recordings: PathBuf,
    pub recorder: Recorder,
    processing: Arc<Processing>,
    publishing: Arc<Publishing>,
    pub pending_shot: Mutex<Option<PendingShot>>,
    browser: Arc<Browser>,
    browser_host: Arc<AppHost>,
    detection: Arc<Detection>,
    briefing: Arc<dyn BriefingSource>,
    knowledge: Arc<knowledge::state::Knowledge>,
    demo: bool,
}

/// A recordings folder the knowledge base has never seen would not be kept out of it once
/// the settings name another one. One without recordings (the documents folder, say) is not
/// remembered: it would leave the owner's files out for good.
fn keep_earlier_recordings(knowledge: &Knowledge, before: &Path, after: &Path) {
    if before != after
        && holds_recordings(before)
        && knowledge
            .remember_recordings(&[before.to_path_buf()])
            .is_err()
    {
        tracing::warn!("could not remember the earlier recordings folder");
    }
}

/// `true` also when the folder cannot be read (a disconnected drive): nothing tells then.
fn holds_recordings(folder: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return true;
    };
    entries.flatten().any(|e| {
        ["journal.jsonl", "work/draft.json", "work/transcript.json"]
            .iter()
            .any(|file| e.path().join(file).is_file())
    })
}

/// The save folders the settings and the projects name now, together with every earlier one:
/// the meetings written there stay out of the knowledge bases after a change.
pub(crate) fn keep_save_folders(
    knowledge: &Knowledge,
    store: &store::Store,
    global: &str,
) -> IpcResult<Vec<PathBuf>> {
    let mut named = store.list_local_save_dirs()?;
    named.push(global.to_string());
    let named: Vec<PathBuf> = named
        .iter()
        .map(|f| f.trim())
        .filter(|f| !f.is_empty())
        .map(PathBuf::from)
        .collect();
    knowledge
        .remember_saves(&named)
        .map_err(|e| IpcError::new("io", e.to_string()))
}

/// Keeps the stored participants of a cycle in step with `cycle.yaml`, locking the database
/// for that call alone.
impl ParticipantSync for AppState {
    fn sync_participants(
        &self,
        cycle_id: &str,
        participants: &[(String, String)],
    ) -> IpcResult<store::SyncOutcome> {
        self.with_store(|s| s.sync_cycle_participants(cycle_id, participants))
    }
}

impl AppState {
    pub fn open(app: &AppHandle) -> Result<Self, Box<dyn std::error::Error>> {
        // `BBB_DATA_DIR` puts all application data in one folder: used by the end-to-end
        // tests so they never touch the real library.
        let (data_dir, local_data_dir, config_dir, default_recordings) =
            match std::env::var_os("BBB_DATA_DIR") {
                Some(dir) => {
                    let dir = PathBuf::from(dir);
                    (
                        dir.join("data"),
                        dir.join("local"),
                        dir.join("config"),
                        dir.join("recordings"),
                    )
                }
                None => (
                    app.path().app_data_dir()?,
                    app.path().app_local_data_dir()?,
                    app.path().app_config_dir()?,
                    app.path()
                        .document_dir()?
                        .join("BlahBlahBot")
                        .join("recordings"),
                ),
            };
        std::fs::create_dir_all(&data_dir)?;
        std::fs::create_dir_all(&local_data_dir)?;
        let settings_path = config_dir.join("settings.json");
        let store = Arc::new(Mutex::new(store::Store::open(
            &data_dir.join("blah-blah-bot.db"),
        )?));

        // `BBB_DEMO=1` swaps real audio capture for generated tones: used by the demo mode,
        // the UI screenshots script and tests of the application itself.
        let demo = std::env::var_os("BBB_DEMO").is_some();
        let devices: Arc<dyn CaptureBackend> = if demo {
            Arc::new(ToneBackend)
        } else {
            Arc::new(WasapiBackend)
        };
        let loaded = Settings::load(&settings_path);
        // Browser tabs come from the bridge, in demo mode as well.
        let browser_host = Arc::new(AppHost::default());
        let browser = Browser::new(&loaded.bridge, browser_host.clone());
        let backend: Arc<dyn CaptureBackend> =
            Arc::new(RoutingBackend::new(devices, browser.tab_source()));
        let detection = Detection::new(&loaded.detection);
        let settings = Arc::new(Mutex::new(loaded));
        let root_app = app.clone();
        let repos_settings = settings.clone();
        let proc_threshold_settings = settings.clone();
        let briefing_settings = settings.clone();
        let processing = Processing::new(
            app.clone(),
            store.clone(),
            &data_dir,
            &local_data_dir,
            &config_dir,
            move || {
                root_app
                    .state::<AppState>()
                    .recordings_root()
                    .unwrap_or_default()
            },
            move || {
                repos_settings
                    .lock()
                    .map(|s| s.cycle_repos.clone())
                    .unwrap_or_default()
            },
            move || {
                proc_threshold_settings
                    .lock()
                    .map(|s| s.speaker_recognition_threshold)
                    .unwrap_or(crate::settings::DEFAULT_SPEAKER_RECOGNITION_THRESHOLD)
            },
        );
        let env_settings = settings.clone();
        let env_rules = settings.clone();
        let env_threshold = settings.clone();
        let env_app = app.clone();
        let publishing = Publishing::new(
            store.clone(),
            Arc::new(
                AppEnv::new(
                    move || {
                        env_settings
                            .lock()
                            .map(|s| s.cycle_repos.clone())
                            .unwrap_or_default()
                    },
                    move || {
                        env_app
                            .state::<AppState>()
                            .recordings_root()
                            .unwrap_or_default()
                    },
                    Arc::new(crate::secrets::Credentials),
                )
                .with_global_rules(move || {
                    env_rules
                        .lock()
                        .map(|s| s.publish_rules)
                        .unwrap_or_default()
                })
                .with_speaker_threshold(move || {
                    env_threshold
                        .lock()
                        .map(|s| s.speaker_recognition_threshold)
                        .unwrap_or(crate::settings::DEFAULT_SPEAKER_RECOGNITION_THRESHOLD)
                }),
            ),
        );
        Ok(Self {
            recorder: Recorder::new(store.clone(), backend, demo),
            processing,
            publishing,
            store,
            settings,
            settings_path,
            data_dir,
            default_recordings,
            pending_shot: Mutex::new(None),
            browser,
            browser_host,
            detection,
            knowledge: Arc::new(Knowledge::new(&local_data_dir)),
            // The tasks come from the issues Stage 5 reads back from GitHub; a repository that
            // is not linked or whose issues were never read falls back to the cycle files.
            briefing: Arc::new(PublishingSource::new(
                move || {
                    briefing_settings
                        .lock()
                        .map(|s| s.cycle_repos.clone())
                        .unwrap_or_default()
                },
                Arc::new(crate::secrets::Credentials),
                crate::issue_sync::quick_client,
            )),
            demo,
        })
    }

    /// Where the briefing gets its tasks and topics from.
    pub fn briefing(&self) -> &Arc<dyn BriefingSource> {
        &self.briefing
    }

    /// The project knowledge bases.
    pub fn knowledge(&self) -> &Arc<knowledge::state::Knowledge> {
        &self.knowledge
    }

    /// The bridge to the Chrome extension.
    pub fn browser(&self) -> &Arc<Browser> {
        &self.browser
    }

    /// Start the bridge once the application is set up.
    pub fn start_browser(&self, app: AppHandle) {
        self.browser_host.bind(app);
        match self.settings() {
            Ok(s) => self.browser.apply(&s.bridge),
            Err(e) => tracing::error!(error = %e, "bridge not started"),
        }
    }

    /// Meeting detection.
    pub fn detection(&self) -> &Arc<Detection> {
        &self.detection
    }

    /// Start watching for calls once the application is set up (not in demo mode, which has
    /// no real audio sessions).
    pub fn start_detection(&self, app: AppHandle) {
        if !self.demo {
            self.detection.start(app);
        }
    }

    /// Run `f` with the store locked.
    pub fn with_store<T>(&self, f: impl FnOnce(&store::Store) -> store::Result<T>) -> IpcResult<T> {
        let guard = self
            .store
            .lock()
            .map_err(|_| IpcError::new("internal", "store lock poisoned"))?;
        Ok(f(&guard)?)
    }

    /// Like [`AppState::with_store`] for code that has its own error type already.
    pub fn with_store_ipc<T>(&self, f: impl FnOnce(&store::Store) -> IpcResult<T>) -> IpcResult<T> {
        let guard = self
            .store
            .lock()
            .map_err(|_| IpcError::new("internal", "store lock poisoned"))?;
        f(&guard)
    }

    /// Folder of the database and of the repositories the application creates.
    pub fn data_dir(&self) -> &std::path::Path {
        &self.data_dir
    }

    pub fn is_demo(&self) -> bool {
        self.demo
    }

    /// The registered cycle repositories.
    pub fn cycle_repos(&self) -> Vec<CycleRepoSetting> {
        self.settings
            .lock()
            .map(|s| s.cycle_repos.clone())
            .unwrap_or_default()
    }

    pub fn processing(&self) -> &Arc<Processing> {
        &self.processing
    }

    pub fn publishing(&self) -> &Arc<Publishing> {
        &self.publishing
    }

    pub fn mark_interrupted(&self) -> IpcResult<Vec<String>> {
        self.with_store(|s| s.mark_interrupted_recoverable())
    }

    pub fn settings(&self) -> IpcResult<Settings> {
        self.settings
            .lock()
            .map(|s| s.clone())
            .map_err(|_| IpcError::new("internal", "settings lock poisoned"))
    }

    /// Save settings from the settings screen. The repository list and the last report are
    /// kept as they are: only the cycle commands change them.
    pub fn save_settings(&self, new: Settings) -> IpcResult<()> {
        new.bridge
            .validate()
            .map_err(|m| IpcError::new("invalid", m))?;
        new.validate_speaker_recognition_threshold()
            .map_err(|m| IpcError::new("invalid", m))?;
        new.validate_voice_samples_per_person()
            .map_err(|m| IpcError::new("invalid", m))?;
        let recordings = self.recordings_root()?;
        // Before the change, so that the folder it replaces is known.
        self.warn_save_folders();
        let bridge = self.update_settings(|s| {
            new.check_new_locations(s)
                .map_err(|p| IpcError::new("invalid", p.message))?;
            *s = new.keeping_managed_from(s);
            Ok(s.bridge.clone())
        })?;
        keep_earlier_recordings(&self.knowledge, &recordings, &self.recordings_root()?);
        // Outside the settings lock: the bridge may report back into the settings.
        self.browser.apply(&bridge);
        Ok(())
    }

    /// Every folder the meetings are or were saved to, besides the default one.
    pub fn save_folders(&self) -> IpcResult<Vec<PathBuf>> {
        let global = self.settings()?.local_save_dir;
        self.with_store_ipc(|s| keep_save_folders(&self.knowledge, s, &global))
    }

    /// [`AppState::save_folders`] before a change of one; a failure does not stop the change.
    pub(crate) fn warn_save_folders(&self) {
        if self.save_folders().is_err() {
            tracing::warn!("could not remember the save folders");
        }
    }

    /// Change only the per-person voice sample limit, leaving every other setting as it is.
    pub fn set_voice_samples_per_person(&self, value: u32) -> IpcResult<()> {
        self.update_settings(|s| {
            s.voice_samples_per_person = value;
            s.validate_voice_samples_per_person()
                .map_err(|m| IpcError::new("invalid", m))
        })
    }

    /// Change the settings under the lock and save them. Nothing is stored when `f` fails.
    pub fn update_settings<T>(
        &self,
        f: impl FnOnce(&mut Settings) -> IpcResult<T>,
    ) -> IpcResult<T> {
        let mut guard = self
            .settings
            .lock()
            .map_err(|_| IpcError::new("internal", "settings lock poisoned"))?;
        let mut next = guard.clone();
        let out = f(&mut next)?;
        next.save(&self.settings_path)?;
        *guard = next;
        Ok(out)
    }

    /// Where recordings go unless the settings name another folder.
    pub(crate) fn default_recordings(&self) -> &std::path::Path {
        &self.default_recordings
    }

    /// Folder recordings are written to.
    pub fn recordings_root(&self) -> IpcResult<PathBuf> {
        Ok(self
            .settings()?
            .recordings_root(self.default_recordings.clone()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_replaced_recordings_folder_is_remembered() {
        let dir = tempfile::tempdir().unwrap();
        let knowledge = Knowledge::new(dir.path());
        let old = dir.path().join("old");
        let documents = dir.path().join("documents");
        std::fs::create_dir_all(old.join("m1")).unwrap();
        std::fs::write(old.join("m1").join("journal.jsonl"), "").unwrap();
        std::fs::create_dir_all(documents.join("letters")).unwrap();
        let new = Path::new("new");
        keep_earlier_recordings(&knowledge, &old, &old);
        keep_earlier_recordings(&knowledge, &documents, new);
        assert!(!knowledge.root().exists());
        keep_earlier_recordings(&knowledge, &old, new);
        assert_eq!(knowledge.remember_recordings(&[]).unwrap(), [old]);
    }

    #[test]
    fn earlier_save_folders_are_remembered() {
        let dir = tempfile::tempdir().unwrap();
        let knowledge = Knowledge::new(dir.path());
        let store = store::Store::open(&dir.path().join("db.sqlite")).unwrap();
        let mut prefs = store.get_project_prefs("NOMAD").unwrap();
        for folder in ["first", "second"] {
            prefs.local_save_dir = folder.into();
            store.set_project_prefs(&prefs).unwrap();
            keep_save_folders(&knowledge, &store, "").unwrap();
        }
        assert_eq!(
            keep_save_folders(&knowledge, &store, "global").unwrap(),
            ["first", "second", "global"].map(PathBuf::from)
        );
    }
}
