//! The production [`StageRunner`]: worker steps through `uv`; speaker matching, clips and the
//! audio cleanup run in Rust.

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use store::{SampleRow, Store};

use crate::cleanup::{self, AudioRetention};
use crate::context::{self, ContextEnv, ContextOutcome, CycleSource};
use crate::stage::Stage;
use crate::supervisor::{now_ms, RunError, StageRunner};
use crate::voices::{self, VoiceSettings};
use crate::worker::{
    self, EnrollRequest, EnrollResponse, IngestRequest, IngestResponse, JobOptions, Launcher,
    LlmOptions, Secret, WorkerConfig, WorkerEvent,
};

/// Settings read before every stage, so changes apply to the next stage without a restart.
pub struct RunnerSettings {
    pub worker: WorkerConfig,
    pub meeting_root: PathBuf,
    /// The global policy; a project's own choice is applied over it by the runner.
    pub retention: AudioRetention,
    /// The user wants reports (`skip_reports` is off): the audio of a project meeting that
    /// got none for lack of a backend is kept, whatever the retention says.
    pub reports_wanted: bool,
    pub voice: VoiceSettings,
}

/// Picks the API key for the backend a stage runs with. It is called with the options the
/// stage actually uses, so the key always belongs to that job's endpoint.
type KeyResolver = Box<dyn Fn(&LlmOptions) -> Option<Secret> + Send + Sync>;

/// Called with `(meeting id, stage, fraction 0..1, message)` for every progress event.
type ProgressFn = Box<dyn Fn(&str, Stage, f64, &str) + Send + Sync>;

pub struct PipelineRunner {
    store: Arc<Mutex<Store>>,
    settings: Box<dyn Fn() -> RunnerSettings + Send + Sync>,
    progress: ProgressFn,
    /// Where the cycles of the meetings come from, for the context before `extract`.
    cycles: Option<Arc<dyn CycleSource>>,
    /// Chooses the API key from the options of the job; without it the key in
    /// [`RunnerSettings::worker`] is used as it is.
    key_resolver: Option<KeyResolver>,
    /// Replaces `uv run ... python -m bbb_worker`; for tests with a fake worker.
    launcher: Option<Launcher>,
    utc_offset_minutes: i32,
}

impl PipelineRunner {
    pub fn new(
        store: Arc<Mutex<Store>>,
        settings: impl Fn() -> RunnerSettings + Send + Sync + 'static,
        progress: impl Fn(&str, Stage, f64, &str) + Send + Sync + 'static,
    ) -> Self {
        Self {
            store,
            settings: Box::new(settings),
            progress: Box::new(progress),
            cycles: None,
            key_resolver: None,
            launcher: None,
            utc_offset_minutes: 0,
        }
    }

    /// Supplies the cycles of meetings. Without it a meeting that has a cycle cannot get
    /// its context and `extract` fails with a clear message.
    pub fn with_cycle_source(mut self, source: Arc<dyn CycleSource>) -> Self {
        self.cycles = Some(source);
        self
    }

    /// Chooses the API key of `extract` and `reduce` from the options of the job that runs
    /// (its backend and endpoint), instead of using a key fixed in the settings.
    pub fn with_key_resolver(
        mut self,
        resolver: impl Fn(&LlmOptions) -> Option<Secret> + Send + Sync + 'static,
    ) -> Self {
        self.key_resolver = Some(Box::new(resolver));
        self
    }

    /// Runs `launcher` in place of the Python worker and skips the environment bootstrap.
    /// For tests that fake the worker with a small script.
    pub fn with_launcher(mut self, launcher: Launcher) -> Self {
        self.launcher = Some(launcher);
        self
    }

    /// Offset of the user's time zone from UTC in minutes, to date meetings by the local
    /// calendar day (default 0).
    pub fn with_utc_offset_minutes(mut self, minutes: i32) -> Self {
        self.utc_offset_minutes = minutes;
        self
    }

    /// The cycle of the meeting, read without holding the store while the repository is
    /// consulted. `None` when the meeting has no cycle and so nothing is to be extracted.
    fn load_cycle_for(&self, meeting_id: &str) -> Result<Option<context::CycleData>, RunError> {
        let cycle_id = {
            let store = self
                .store
                .lock()
                .map_err(|_| RunError::new("store lock poisoned"))?;
            context::cycle_id_of(&store, meeting_id)?
        };
        let Some(cycle_id) = cycle_id else {
            return Ok(None);
        };
        let source = self.cycles.as_deref().ok_or_else(|| {
            RunError::new("no project source is configured, so the context cannot be built")
        })?;
        context::load_cycle(source, &cycle_id).map(Some)
    }

    /// The terms of the glossary of the meeting's project, for the speech model. They are read
    /// when transcription starts, not stored with the job, so every way a job is made and a
    /// project assigned or edited afterwards give the current list. `None` when there is no
    /// project, or it cannot be read: transcription never fails over its glossary.
    fn load_glossary_for(&self, meeting_id: &str) -> Option<Vec<String>> {
        let read = || -> Result<Option<Vec<String>>, RunError> {
            let cycle_id = {
                let store = self
                    .store
                    .lock()
                    .map_err(|_| RunError::new("store lock poisoned"))?;
                context::cycle_id_of(&store, meeting_id)?
            };
            match (cycle_id, self.cycles.as_deref()) {
                (Some(cycle_id), Some(source)) => source.glossary(&cycle_id),
                _ => Ok(None),
            }
        };
        match read() {
            Ok(terms) => terms,
            Err(e) => {
                tracing::warn!(
                    meeting = meeting_id,
                    error = %e,
                    "transcribing without the project glossary"
                );
                None
            }
        }
    }

    /// The step before `extract`: context and named transcript, from the cycle loaded by
    /// [`Self::load_cycle_for`]. Returns the progress message to report once the caller has
    /// released the store: the progress callback may lock the store itself (the application
    /// reads the queue state from it), and the lock is not reentrant.
    fn prepare_context(
        &self,
        store: &Store,
        data: &context::CycleData,
        meeting_id: &str,
        meeting_root: &std::path::Path,
    ) -> Result<Option<String>, RunError> {
        let env = ContextEnv {
            meeting_root,
            utc_offset_minutes: self.utc_offset_minutes,
        };
        if let ContextOutcome::Written {
            warnings,
            local_drafts,
            ..
        } = context::prepare_context_with(store, data, &env, meeting_id)?
        {
            for w in &warnings {
                tracing::warn!(meeting = meeting_id, "context: {w}");
            }
            return Ok(Some(format!(
                "Context ready ({local_drafts} earlier drafts)"
            )));
        }
        Ok(None)
    }
}

impl StageRunner for PipelineRunner {
    fn run(&self, meeting_id: &str, stage: Stage) -> Result<(), RunError> {
        self.run_inner(meeting_id, stage, None)
    }

    fn run_cancellable(
        &self,
        meeting_id: &str,
        stage: Stage,
        cancel: &AtomicBool,
    ) -> Result<(), RunError> {
        self.run_inner(meeting_id, stage, Some(cancel))
    }
}

impl PipelineRunner {
    fn run_inner(
        &self,
        meeting_id: &str,
        stage: Stage,
        cancel: Option<&AtomicBool>,
    ) -> Result<(), RunError> {
        let settings = (self.settings)();
        // Read what the stage needs, then release the store: a stage can run for an hour
        // and the UI must stay responsive meanwhile.
        // The cycle comes from the repository (files, Git): fetch it before the store is
        // locked for anything else.
        let cycle = if stage == Stage::Extract {
            self.load_cycle_for(meeting_id)?
        } else {
            None
        };
        let glossary = if stage == Stage::Asr {
            self.load_glossary_for(meeting_id)
        } else {
            None
        };
        let (job, details, continuations, choice, context_ready) = {
            let store = self
                .store
                .lock()
                .map_err(|_| RunError::new("store lock poisoned"))?;
            let job = store
                .get_job(meeting_id)
                .map_err(|e| RunError::new(e.to_string()))?
                .ok_or_else(|| RunError::new("the job no longer exists"))?;
            let details = store
                .get_meeting(meeting_id)
                .map_err(|e| RunError::new(e.to_string()))?
                .ok_or_else(|| RunError::new("the meeting no longer exists"))?;
            let continuations = store
                .list_continuations(meeting_id)
                .map_err(|e| RunError::new(e.to_string()))?;
            let choice = store
                .get_llm_choice(meeting_id)
                .map_err(|e| RunError::new(e.to_string()))?;
            // The context is built by the application, not the worker, right before the
            // first language-model stage.
            let mut context_ready = None;
            if stage == Stage::Extract {
                let Some(data) = &cycle else {
                    return Ok(());
                };
                context_ready =
                    self.prepare_context(&store, data, meeting_id, &settings.meeting_root)?;
            }
            (job, details, continuations, choice, context_ready)
        };
        // Outside the store lock: reporting reads the queue state from the store.
        if let Some(message) = context_ready {
            tracing::info!(stage = stage.as_str(), "context ready");
            (self.progress)(meeting_id, Stage::Extract, 0.0, &message);
        }

        match worker::step_name(stage) {
            Some(step) => {
                let mut options = JobOptions::from_json(&job.options);
                if let Some(terms) = glossary {
                    options.glossary = terms;
                }
                if stage.uses_llm() {
                    if options.llm.is_none() {
                        return Ok(());
                    }
                    // Whether the cloud may be used is the store's word, not the job's.
                    options = worker::with_store_confirmation(&options, choice.as_ref());
                }
                if self.launcher.is_none() {
                    // Environment bootstrap is idempotent and quick once the environment
                    // exists.
                    tracing::info!(stage = stage.as_str(), "preparing the environment");
                    match cancel {
                        // Pause and cancel stop `uv sync`; it also has a time limit.
                        Some(flag) => {
                            if !worker::ensure_environment_cancellable(&settings.worker, flag)? {
                                return Err(RunError::cancelled());
                            }
                        }
                        None => worker::ensure_environment(&settings.worker)?,
                    }
                }
                // The draft `reduce` is about to replace, to carry the ticks of its tasks over.
                // `Err` is a draft that exists but cannot be read: its ticks are then left alone.
                let old_draft = (stage == Stage::Reduce).then(|| {
                    crate::draft::DraftFiles::new(&settings.meeting_root.join(&details.meeting.dir))
                        .load_if_present()
                });
                tracing::info!(stage = stage.as_str(), step, "starting the worker");
                let mut cfg = settings.worker.clone();
                if let Some(resolve) = &self.key_resolver {
                    cfg.llm_api_key = options.llm.as_ref().and_then(resolve);
                }
                let completed = worker::run_step_cancellable(
                    self.launcher.as_ref(),
                    &cfg,
                    &details,
                    &continuations,
                    &settings.meeting_root,
                    &options,
                    step,
                    cancel,
                    |ev| {
                        if let WorkerEvent::Progress {
                            fraction, message, ..
                        } = ev
                        {
                            (self.progress)(meeting_id, stage, *fraction, message);
                        }
                    },
                )?;
                if !completed {
                    // Stopped through the cancel flag: the stage did not finish.
                    return Err(RunError::cancelled());
                }
                tracing::info!(stage = stage.as_str(), step, "the worker finished");
                if stage == Stage::Extract {
                    ensure_something_was_extracted(
                        &settings.meeting_root.join(&details.meeting.dir),
                    )?;
                }
                if stage == Stage::Reduce {
                    let meeting_dir = settings.meeting_root.join(&details.meeting.dir);
                    // A draft that `reduce` wrote anew (no `draft.new.json` beside the edited
                    // one) numbers its items from `i001` again: the local ticks move to the
                    // new ids of the same tasks, the rest are dropped.
                    match &old_draft {
                        Some(Ok(old)) => remap_draft_ticks(
                            &self.store,
                            self.cycles.as_deref(),
                            &meeting_dir,
                            old.as_ref(),
                        ),
                        Some(Err(e)) => tracing::warn!(
                            meeting = %meeting_id,
                            error = %e,
                            "the previous draft could not be read; keeping its ticks"
                        ),
                        None => {}
                    }
                    let snapshot = match self.store.lock() {
                        Ok(store) => match voices::collect_speaker_sync_snapshot(
                            &store,
                            meeting_id,
                            &settings.meeting_root,
                        ) {
                            Ok(snap) => snap,
                            Err(e) => {
                                tracing::warn!(
                                    meeting = %meeting_id,
                                    error = %e,
                                    "failed to collect speaker sync snapshot after reduce"
                                );
                                None
                            }
                        },
                        Err(_) => {
                            tracing::warn!(
                                meeting = %meeting_id,
                                "store lock poisoned while collecting speaker sync snapshot after reduce"
                            );
                            None
                        }
                    };
                    if let Some(snap) = snapshot {
                        match voices::apply_speaker_sync_files(&snap, &[]) {
                            Ok((_, Some(new_title))) => match self.store.lock() {
                                Ok(store) => {
                                    if let Err(e) =
                                        store.rename_meeting_auto(meeting_id, &new_title)
                                    {
                                        tracing::warn!(
                                            meeting = %meeting_id,
                                            error = %e,
                                            "failed to update meeting title after reduce"
                                        );
                                    }
                                }
                                Err(_) => {
                                    tracing::warn!(
                                        meeting = %meeting_id,
                                        "store lock poisoned while updating meeting title after reduce"
                                    );
                                }
                            },
                            Ok((_, None)) => {}
                            Err(e) => {
                                tracing::warn!(
                                    meeting = %meeting_id,
                                    error = %e,
                                    "failed to sync speaker names after reduce"
                                );
                            }
                        }
                    }
                    if let Ok(store) = self.store.lock() {
                        if store.meeting_needs_reprocess(meeting_id).unwrap_or(false) {
                            let _ = store.set_meeting_needs_reprocess(meeting_id, false);
                            // Unlock a previously published meeting so the updated draft can be
                            // reviewed and re-published (updating the existing folder and issues).
                            if let Ok(ops) = store.list_ops(Some(meeting_id)) {
                                let now = now_ms();
                                for op in ops {
                                    if op.state == store::OpState::Done {
                                        let _ = store.supersede_done_op(op.id, now);
                                    }
                                }
                            }
                        }
                    }
                }
                Ok(())
            }
            None => {
                let store = self
                    .store
                    .lock()
                    .map_err(|_| RunError::new("store lock poisoned"))?;
                match stage {
                    Stage::SpeakerId => voices::run_speaker_id(
                        &store,
                        meeting_id,
                        &settings.meeting_root.join(&details.meeting.dir),
                        &settings.voice,
                    )
                    .map(|_| ()),
                    Stage::Clips => voices::run_clips(
                        &store,
                        meeting_id,
                        &settings.meeting_root,
                        &settings.voice,
                        now_ms(),
                    )
                    .map(|_| ()),
                    _ => {
                        // The project's own choice beats the global setting. A stored
                        // choice that cannot be read fails the stage: the audio stays.
                        let mut retention =
                            cleanup::effective_retention(&store, meeting_id, settings.retention)
                                .map_err(|e| RunError::new(e.to_string()))?;
                        if settings.reports_wanted
                            && cleanup::report_missing(&store, &job)
                                .map_err(|e| RunError::new(e.to_string()))?
                        {
                            retention = AudioRetention::Keep;
                        }
                        cleanup::apply(&store, &job, &settings.meeting_root, retention)
                            .map_err(|e| RunError::new(e.to_string()))?;
                        if store.meeting_needs_reprocess(meeting_id).unwrap_or(false) {
                            let _ = store.set_meeting_needs_reprocess(meeting_id, false);
                        }
                        Ok(())
                    }
                }
            }
        }
    }
}

/// Moves the local ticks (`draft:<meeting id>/<item>`) of the draft of `meeting_dir` to the new
/// ids of the same tasks when `reduce` replaced it (`old` is the draft as it was before) and the
/// meeting is not yet published in the project repository; the ticks of tasks that are gone are
/// deleted. Done time and the meeting that closed a task move along with the tick.
/// Nothing happens when the run left `draft.new.json` instead (the edited draft stays until the
/// user accepts the new one), or when the meeting already has a `meeting.json` in the repository
/// (its pre-publish ticks live only under `draft:<meeting id>/...` and are read as aliases).
/// A failure is logged, never an error.
fn remap_draft_ticks(
    store: &std::sync::Mutex<Store>,
    cycles: Option<&dyn CycleSource>,
    meeting_dir: &std::path::Path,
    old: Option<&cycle_store::Draft>,
) {
    let files = crate::draft::DraftFiles::new(meeting_dir);
    if files.has_new_draft() {
        return;
    }
    let Ok(draft) = files.load() else {
        return;
    };
    if let Some(source) = cycles {
        match source.load(&draft.cycle) {
            Ok(Some(data)) => {
                if data
                    .previous_dirs
                    .iter()
                    .any(|dir| cycle_store::meeting_ids_in(dir).contains(&draft.meeting_id))
                {
                    return;
                }
            }
            Ok(None) => {}
            Err(e) => {
                tracing::warn!(
                    cycle = %draft.cycle,
                    meeting = %draft.meeting_id,
                    error = %e,
                    "could not check whether the meeting is published; keeping draft ticks"
                );
                return;
            }
        }
    }
    let prefix = format!("draft:{}/", draft.meeting_id);
    let map = remap_keys(&prefix, old, &draft);
    match store.lock() {
        Ok(store) => {
            if let Err(e) = store.remap_task_completions(&draft.cycle, &prefix, &map) {
                tracing::warn!(error = %e, "could not move the ticks of the replaced draft");
            }
        }
        Err(_) => tracing::warn!("store lock poisoned while moving the ticks of a draft"),
    }
}

/// The `(old key, new key)` pairs of the tasks of `old` that `new` has again.
pub(crate) fn remap_keys(
    prefix: &str,
    old: Option<&cycle_store::Draft>,
    new: &cycle_store::Draft,
) -> Vec<(String, String)> {
    old.map(|old| {
        crate::draft::match_redrafted_tasks(old, new)
            .into_iter()
            .map(|(o, n)| (format!("{prefix}{o}"), format!("{prefix}{n}")))
            .collect()
    })
    .unwrap_or_default()
}

/// A finished `extract` in which every window was skipped (no valid answer from the model)
/// left no items: the draft would be empty but look like a meeting without items. The stage
/// fails instead, so the user can retry it; `windows.json` stays for inspection.
fn ensure_something_was_extracted(meeting_dir: &std::path::Path) -> Result<(), RunError> {
    let path = meeting_dir
        .join("work")
        .join("extract")
        .join("windows.json");
    let Ok(bytes) = std::fs::read(&path) else {
        return Ok(());
    };
    let Ok(doc) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return Ok(());
    };
    let Some(windows) = doc.get("windows").and_then(|w| w.as_array()) else {
        return Ok(());
    };
    let skipped = windows
        .iter()
        .filter(|w| w.get("skipped").and_then(|s| s.as_bool()) == Some(true))
        .count();
    if !windows.is_empty() && skipped == windows.len() {
        return Err(RunError::new(format!(
            "the model gave no usable answer for any of the {} windows (rate limit, outage or              invalid output); retry the stage",
            windows.len()
        )));
    }
    Ok(())
}

/// Run the worker's `"ingest"` command without holding a store lock, supporting cooperative
/// cancellation via `cancel`. Returns `Ok(Some(response))` on completion and `Ok(None)` when
/// cancelled. Callers should persist the returned [`IngestResponse`] with
/// [`worker::record_ingest`].
pub fn run_ingest_cancellable(
    cfg: &WorkerConfig,
    launcher: Option<&Launcher>,
    req: &IngestRequest,
    cancel: &AtomicBool,
    on_event: impl FnMut(&WorkerEvent),
) -> Result<Option<IngestResponse>, RunError> {
    if launcher.is_none() && !worker::ensure_environment_cancellable(cfg, cancel)? {
        return Ok(None);
    }
    worker::run_ingest_cancellable(launcher, cfg, req, Some(cancel), on_event)
}

/// Run the worker's `"ingest"` command for an imported media file and persist the resulting
/// tracks, segments, screenshots and duration in `store`.
pub fn ingest_meeting(
    store: &Store,
    cfg: &WorkerConfig,
    launcher: Option<&Launcher>,
    req: &IngestRequest,
    on_event: impl FnMut(&WorkerEvent),
) -> Result<IngestResponse, RunError> {
    if launcher.is_none() {
        worker::ensure_environment(cfg)?;
    }
    let resp = worker::run_ingest_with(launcher, cfg, req, on_event)?;
    worker::record_ingest(store, &req.meeting_id, &resp)
        .map_err(|e| RunError::new(e.to_string()))?;
    Ok(resp)
}

/// Run the worker's `"enroll"` command on a 15-30 s user-supplied sample file, save the preview
/// clip under `<meeting_root>/.voice-samples/<participant_id>.wav`, and store the 256-dim
/// voice sample and `sample_clip_file` on `participant_id` in `store`.
#[allow(clippy::too_many_arguments)]
pub fn enroll_participant_voice(
    store: &Store,
    cfg: &WorkerConfig,
    launcher: Option<&Launcher>,
    participant_id: &str,
    input_path: &Path,
    meeting_root: &Path,
    // From `worker::require_current_environment`: nothing is waited for or rebuilt here.
    _env: &crate::environment::EnvGuard,
    on_event: impl FnMut(&WorkerEvent),
) -> Result<EnrollResponse, RunError> {
    let rel_clip = voices::participant_sample_clip_rel(participant_id);
    let clip_out_path = meeting_root.join(&rel_clip);
    let output_path = meeting_root
        .join(voices::VOICE_SAMPLES_DIR)
        .join(format!("{}.enroll.json", participant_id.replace(':', "_")));
    let req = EnrollRequest {
        input_path: input_path.to_path_buf(),
        clip_out_path,
        output_path: output_path.clone(),
    };
    let resp = worker::run_enroll_with(launcher, cfg, &req, on_event)?;
    let _ = std::fs::remove_file(&output_path);
    let _ = std::fs::remove_file(
        meeting_root
            .join(voices::VOICE_SAMPLES_DIR)
            .join("enroll-manifest.json"),
    );

    store
        .put_sample(
            participant_id,
            &SampleRow {
                source_key: "manual_enroll".into(),
                embedding: resp.embedding.clone(),
                speech_ms: resp.duration_ms.max(10_000),
            },
            now_ms(),
        )
        .map_err(|e| RunError::new(e.to_string()))?;
    store
        .set_participant_sample_clip(participant_id, Some(&rel_clip))
        .map_err(|e| RunError::new(e.to_string()))?;
    Ok(resp)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    const DRAFT: &str = r#"{"version":1,"meeting_id":"m1","cycle":"NOMAD","date":"2026-11-06",
        "language":"en","mode":"fixed","template":null,"meeting_type":null,"sections":[],
        "summary":"","items":[],"warnings":[]}"#;

    /// A draft with the given tasks `(id, text)`.
    fn draft_with(tasks: &[(&str, &str)]) -> cycle_store::Draft {
        let mut d = cycle_store::Draft::from_json_str(DRAFT).unwrap();
        d.items = tasks
            .iter()
            .map(|(id, text)| {
                let mut i = cycle_store::Draft::from_json_str(include_str!(
                    "../../../worker/tests/fixtures/meeting.valid.json"
                ))
                .unwrap()
                .items[1]
                    .clone();
                i.id = (*id).into();
                i.text = (*text).into();
                i.item_type = cycle_store::ItemType::Task;
                i.assignee = None;
                i.assignee_name = None;
                i.source = None;
                i
            })
            .collect();
        d
    }

    #[test]
    fn a_redraft_moves_ticks_to_the_same_tasks_and_drops_the_rest() {
        let dir = tempfile::tempdir().unwrap();
        let work = dir.path().join("work");
        fs::create_dir_all(&work).unwrap();
        let old = draft_with(&[("i001", "Order the cable"), ("i002", "Draw the diagram")]);
        let new = draft_with(&[
            ("i001", "Brand new"),
            ("i002", "Order the cable"),
            ("i003", "Draw the diagram"),
        ]);
        crate::draft::DraftFiles::new(dir.path())
            .save(&new)
            .unwrap();
        let store = Mutex::new(Store::open_in_memory().unwrap());
        let seed = || {
            let s = store.lock().unwrap();
            for (cycle, key, done, at) in [
                ("NOMAD", "draft:m1/i001", true, 11),
                ("NOMAD", "draft:m1/i002", false, 22),
                ("NOMAD", "draft:m1/i007", true, 33),
                ("NOMAD", "draft:m2/i001", true, 44),
                ("NOMAD", "2026-11-06/i001", true, 55),
                ("OTHER", "draft:m1/i001", true, 66),
            ] {
                s.set_task_done(cycle, key, done, None, at).unwrap();
            }
        };
        let rows = |cycle: &str| -> Vec<(String, bool, i64)> {
            let mut rows: Vec<_> = store
                .lock()
                .unwrap()
                .list_task_completion_rows(cycle)
                .unwrap()
                .into_iter()
                .map(|c| (c.task_key, c.done, c.updated_unix_ms))
                .collect();
            rows.sort();
            rows
        };

        // `reduce` left a newer draft next to the edited one: the old items stay, and so do
        // the ticks.
        seed();
        fs::write(work.join("draft.new.json"), "{}").unwrap();
        remap_draft_ticks(&store, None, dir.path(), Some(&old));
        assert_eq!(rows("NOMAD").len(), 5);

        // `reduce` wrote the draft anew: the ticks follow their tasks to the new ids, the tick
        // of a task that is gone is deleted, nothing else is touched.
        fs::remove_file(work.join("draft.new.json")).unwrap();
        remap_draft_ticks(&store, None, dir.path(), Some(&old));
        assert_eq!(
            rows("NOMAD"),
            [
                ("2026-11-06/i001".to_string(), true, 55),
                ("draft:m1/i002".to_string(), true, 11),
                ("draft:m1/i003".to_string(), false, 22),
                ("draft:m2/i001".to_string(), true, 44),
            ]
        );
        assert_eq!(rows("OTHER"), [("draft:m1/i001".to_string(), true, 66)]);

        // Without the old draft nothing can be matched: the ticks are dropped.
        seed();
        remap_draft_ticks(&store, None, dir.path(), None);
        assert_eq!(rows("NOMAD").len(), 2);
    }

    #[test]
    fn remap_draft_ticks_keeps_ticks_when_meeting_is_already_in_repo() {
        let dir = tempfile::tempdir().unwrap();
        let work = dir.path().join("work");
        fs::create_dir_all(&work).unwrap();
        fs::write(work.join("draft.json"), DRAFT).unwrap();
        let repo_meetings = dir.path().join("repo-meetings");
        fs::create_dir_all(&repo_meetings).unwrap();

        let source = {
            let meetings_dir = repo_meetings.clone();
            move |cycle_id: &str| -> Result<Option<context::CycleData>, RunError> {
                if cycle_id != "NOMAD" {
                    return Ok(None);
                }
                Ok(Some(context::CycleData {
                    cycle: cycle_store::Cycle::new("NOMAD", "Nomad"),
                    templates: Vec::new(),
                    topics: Vec::new(),
                    issues: Vec::new(),
                    closed_issue_ids: Vec::new(),
                    issue_links: Vec::new(),
                    previous_dirs: vec![meetings_dir.clone()],
                }))
            }
        };

        let store = Mutex::new(Store::open_in_memory().unwrap());
        let seed = || {
            let s = store.lock().unwrap();
            s.set_task_done("NOMAD", "draft:m1/i1", true, None, 5)
                .unwrap();
            s.set_task_done("NOMAD", "draft:m2/i1", true, None, 5)
                .unwrap();
        };
        let keys = || -> Vec<String> {
            let mut k: Vec<String> = store
                .lock()
                .unwrap()
                .list_task_completion_rows("NOMAD")
                .unwrap()
                .into_iter()
                .map(|c| c.task_key)
                .collect();
            k.sort();
            k
        };

        // Not published yet: draft ticks for m1 are deleted.
        seed();
        remap_draft_ticks(&store, Some(&source), dir.path(), None);
        assert_eq!(keys(), ["draft:m2/i1"]);

        // Published in the repo (meeting.json present): draft ticks for m1 are kept.
        let published = repo_meetings.join("2026-11-06");
        fs::create_dir_all(&published).unwrap();
        fs::write(published.join("meeting.json"), DRAFT).unwrap();
        seed();
        remap_draft_ticks(&store, Some(&source), dir.path(), None);
        assert_eq!(keys(), ["draft:m1/i1", "draft:m2/i1"]);
    }
}
