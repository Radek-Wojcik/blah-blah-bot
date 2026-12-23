//! Starting a publication: freezing what is published, queueing the planned operations and
//! the lock that keeps the draft as it was published.
//!
//! # The snapshot
//!
//! Publishing copies what goes out into `work/publish/<n>/` of the meeting folder: the draft
//! as `meeting.json` (with the decisions on the status changes), the rendered `report.md`,
//! `transcript.md` and the screenshots that are not inside an excluded passage (only the
//! draft's `key_screenshots` among them when it has any). Every
//! operation reads from there, so a retry days later publishes what the user approved, not
//! what the draft looks like by then. The draft files of Stage 4 are not touched.
//!
//! The snapshot also keeps the people the report header lists (`people.json`, see
//! [`PEOPLE_FILE`]). It is for the application only: it is neither committed nor attached.
//!
//! # The lock
//!
//! From the moment an operation of a meeting is running or done (something was sent), the
//! draft is read-only: an edit, a change of mode or a decision on a status change is refused
//! with the code `published`. Queued, failed and cancelled operations, and a commit that only
//! stayed on this computer (`pushed: false`), leave the draft editable.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::hash::{Hash, Hasher};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use cycle_store::{Correction, Cycle, DiscordMode, Draft, Topic};
use store::{
    ExternalRef, OpState, OutboxKind, OutboxOp, Publication, RefTarget, Store, StoreError,
};

use crate::correction::{self, CorrectionPlan, CorrectionPlanInput};
use crate::gate::{self, RepoVisibility};
use crate::github::Github;
use crate::outbox::{Env, RepoContext};
use crate::plan::{
    self, Block, PlanInput, PublishPlan, RepoFacts, SnapshotRef, TopicsPlan, COMMIT_KEY,
    DISCORD_KEY, DISCORD_POST_REF_KEY,
};
use crate::rules::{PublishTarget, TargetRules, Trigger};
use crate::update::{self, BusyReason, UpdatePlan, UpdatePlanInput};

/// Folder of the snapshots below the meeting folder.
pub const SNAPSHOT_DIR: &str = "work/publish";

/// The names of the people detected in the meeting, as the report header lists them, inside a
/// snapshot. An empty list means nobody was detected and the header fell back to the project's
/// participants; a snapshot without the file was made before the list was kept.
pub const PEOPLE_FILE: &str = "people.json";

/// What goes into a snapshot.
pub struct SnapshotInput<'a> {
    pub draft: &'a Draft,
    pub report_md: &'a str,
    /// `None` when the meeting has no transcript.
    pub transcript_md: Option<&'a str>,
    /// `(name below img/, source file)`.
    pub images: &'a [(String, PathBuf)],
}

/// A frozen snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frozen {
    pub n: u32,
    pub dir: PathBuf,
    /// Relative to `dir`, sorted.
    pub files: Vec<String>,
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

fn write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, bytes)
}

/// Whether a screenshot goes out: always without key screenshots, otherwise only the key
/// ones (listed as `img/<name>` or `<name>`).
fn is_key(key: &[String], name: &str) -> bool {
    key.is_empty()
        || key
            .iter()
            .any(|k| k.strip_prefix("img/").unwrap_or(k) == name)
}

/// Writes the next snapshot of the meeting folder. Images whose name could break a path are
/// left out.
pub fn freeze(meeting_dir: &Path, input: &SnapshotInput<'_>) -> io::Result<Frozen> {
    let base = meeting_dir.join(SNAPSHOT_DIR);
    fs::create_dir_all(&base)?;
    // The folder is claimed with `create_dir`, which fails when the folder exists, and its number
    // is above every folder on disk: a snapshot never lands in a folder another one used.
    let highest = fs::read_dir(&base)?
        .filter_map(|e| e.ok())
        .filter_map(|e| e.file_name().to_str().and_then(|n| n.parse::<u32>().ok()))
        .max()
        .unwrap_or(0);
    let mut n = highest + 1;
    let dir = loop {
        let candidate = base.join(n.to_string());
        match fs::create_dir(&candidate) {
            Ok(()) => break candidate,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => n += 1,
            Err(e) => return Err(e),
        }
    };
    let result = (|| -> io::Result<()> {
        let mut json =
            serde_json::to_vec_pretty(&input.draft.to_value()).map_err(io::Error::other)?;
        json.push(b'\n');
        write(&dir.join("meeting.json"), &json)?;
        write(&dir.join("report.md"), input.report_md.as_bytes())?;
        if let Some(t) = input.transcript_md {
            write(&dir.join("transcript.md"), t.as_bytes())?;
        }
        let key = &input.draft.key_screenshots;
        for (name, source) in input.images {
            if valid_name(name) && is_key(key, name) {
                write(&dir.join("img").join(name), &fs::read(source)?)?;
            }
        }
        Ok(())
    })();
    if let Err(e) = result {
        let _ = fs::remove_dir_all(&dir);
        return Err(e);
    }
    let files = list_files(&dir)?;
    Ok(Frozen { n, dir, files })
}

/// [`freeze`] that also records the detected people of the report header ([`PEOPLE_FILE`]).
pub fn freeze_with_people(
    meeting_dir: &Path,
    input: &SnapshotInput<'_>,
    header_people: &[String],
) -> io::Result<Frozen> {
    let frozen = freeze(meeting_dir, input)?;
    let written = serde_json::to_vec(header_people)
        .map_err(io::Error::other)
        .and_then(|json| write(&frozen.dir.join(PEOPLE_FILE), &json));
    if let Err(e) = written {
        let _ = fs::remove_dir_all(&frozen.dir);
        return Err(e);
    }
    Ok(frozen)
}

/// The detected people a snapshot recorded; `None` when it recorded none (an older snapshot)
/// or the file cannot be read.
pub fn read_people(snapshot: &Path) -> Option<Vec<String>> {
    let text = fs::read_to_string(snapshot.join(PEOPLE_FILE)).ok()?;
    serde_json::from_str(&text).ok()
}

/// The files of a snapshot that go out, relative and sorted, with `/` separators:
/// [`PEOPLE_FILE`] is left out.
pub fn list_files(dir: &Path) -> io::Result<Vec<String>> {
    fn walk(root: &Path, dir: &Path, out: &mut Vec<String>) -> io::Result<()> {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let path = entry.path();
            if entry.file_type()?.is_dir() {
                walk(root, &path, out)?;
            } else if let Ok(rel) = path.strip_prefix(root) {
                if rel == Path::new(PEOPLE_FILE) {
                    continue;
                }
                out.push(rel.to_string_lossy().replace('\\', "/"));
            }
        }
        Ok(())
    }
    let mut out = Vec::new();
    walk(dir, dir, &mut out)?;
    out.sort();
    Ok(out)
}

// ----- the lock -------------------------------------------------------------------------------

/// Whether a single outbox operation locks the draft from editing.
/// Only operations that have actually been sent or are currently in flight (`Done` or `Running`)
/// lock the draft. Queued, failed, cancelled, and local-only unsent commits (`pushed: false`)
/// leave the draft editable.
pub fn op_locks_draft(op: &OutboxOp) -> bool {
    match op.state {
        OpState::Running => true,
        OpState::Done => !plan::is_unpushed_local_commit(op),
        OpState::Queued | OpState::Failed | OpState::Cancelled => false,
    }
}

/// Whether any of the given operations lock the draft from editing.
pub fn ops_lock_draft(ops: &[OutboxOp]) -> bool {
    ops.iter().any(op_locks_draft)
}

/// Whether a single outbox operation is currently in flight (`Running`).
pub fn op_is_sending(op: &OutboxOp) -> bool {
    op.state == OpState::Running
}

/// Whether any of the given operations is currently in flight (`Running`).
pub fn ops_are_sending(ops: &[OutboxOp]) -> bool {
    ops.iter().any(op_is_sending)
}

/// Whether the secret of the Discord webhook reference of `cycle` is stored.
pub fn discord_webhook_secret_set(env: &dyn Env, cycle: &Cycle) -> bool {
    matches!(
        cycle.targets.discord.as_ref().and_then(|d| d.mode()),
        Some(DiscordMode::Webhook(r)) if env.webhook(r).is_some()
    )
}

/// The target rules of a repository context, with the configuration state of every target.
pub fn target_rules(env: &dyn Env, ctx: &RepoContext) -> TargetRules {
    TargetRules::for_repo(
        &ctx.cycle,
        &env.global_publish_rules(),
        ctx.has_remote || ctx.github.is_some(),
        discord_webhook_secret_set(env, &ctx.cycle),
    )
}

/// Why the draft of a meeting is read-only, when it is: the operations that hold it.
pub fn lock_reason(store: &Store, meeting_id: &str) -> Result<Option<String>, StoreError> {
    let ops = store.list_ops(Some(meeting_id))?;
    Ok(ops_lock_draft(&ops).then(|| {
        "this meeting has been published (or is currently being published), so its draft is read-only".to_string()
    }))
}

/// Whether the draft of a meeting is read-only.
pub fn is_locked(store: &Store, meeting_id: &str) -> Result<bool, StoreError> {
    Ok(lock_reason(store, meeting_id)?.is_some())
}

/// Why the draft of a meeting cannot be edited right now: an outbox operation is running.
pub fn sending_reason(store: &Store, meeting_id: &str) -> Result<Option<String>, StoreError> {
    let ops = store.list_ops(Some(meeting_id))?;
    Ok(ops_are_sending(&ops).then(|| {
        "this meeting is currently being published; wait until sending finishes before editing the draft".to_string()
    }))
}

/// Whether any outbox operation of the meeting is currently running (sending).
pub fn is_sending(store: &Store, meeting_id: &str) -> Result<bool, StoreError> {
    Ok(sending_reason(store, meeting_id)?.is_some())
}

// ----- starting -------------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum StartError {
    #[error("{}", .0.first().map_or_else(String::new, Block::message))]
    Blocked(Vec<Block>),
    #[error("the files of the publication cannot be written: {0}")]
    Files(String),
    #[error(transparent)]
    Store(#[from] StoreError),
}

/// What a started publication needs besides its plan.
pub struct Start<'a> {
    pub meeting_id: &'a str,
    pub cycle_id: &'a str,
    /// Where the snapshot is, relative to the snapshot root.
    pub snapshot_dir: &'a str,
    pub repo_key: Option<String>,
}

/// Queues the operations of a plan and records the publication. A blocked plan queues
/// nothing. Returns each operation and whether it was new (an operation that is queued
/// already, or done, is left as it is).
pub fn start(
    store: &Store,
    start: &Start<'_>,
    plan: &PublishPlan,
    now_ms: i64,
) -> Result<Vec<(OutboxOp, bool)>, StartError> {
    if plan.is_blocked() {
        return Err(StartError::Blocked(plan.blocks.clone()));
    }
    // A commit that stayed on this computer is replaced by the commit of this plan when it
    // goes to a remote now. Only then, and never for a refused or commit-less plan.
    if plan.summary.pushes && plan.ops.iter().any(|o| o.op_key == COMMIT_KEY) {
        for op in store.list_ops(Some(start.meeting_id))? {
            if op.op_key == COMMIT_KEY && plan::is_unpushed_local_commit(&op) {
                store.supersede_done_op(op.id, now_ms)?;
            }
        }
    }
    let live = store
        .list_ops(Some(start.meeting_id))?
        .iter()
        .any(|o| o.state != OpState::Cancelled);
    let current = store.get_publication(start.meeting_id)?;
    // A publication whose operations were all cancelled starts over with its new snapshot;
    // one that is still in progress keeps the snapshot it has.
    let replace = match &current {
        None => true,
        Some(row) => !live && row.snapshot_dir != start.snapshot_dir,
    };
    if replace {
        store.put_publication(&Publication {
            meeting_id: start.meeting_id.to_string(),
            cycle_id: start.cycle_id.to_string(),
            // The folder is only reused for the same project and repository: elsewhere it
            // would be written over a folder that belongs to another meeting.
            folder: current
                .as_ref()
                .filter(|c| c.cycle_id == start.cycle_id && c.repo_key == start.repo_key)
                .and_then(|c| c.folder.clone()),
            repo_key: start.repo_key.clone(),
            commit_sha: None,
            report_url: None,
            snapshot_dir: start.snapshot_dir.to_string(),
            published_unix_ms: None,
        })?;
    }
    let mut out = Vec::new();
    for op in &plan.ops {
        out.push(store.enqueue_op(op, now_ms)?);
    }
    Ok(out)
}

// ----- from a meeting to queued operations ---------------------------------------------------

/// What the application knows about a meeting when the user publishes it (or when its draft
/// is complete).
pub struct Prepared<'a> {
    pub env: &'a dyn Env,
    pub meeting_id: &'a str,
    /// The meeting folder, relative to the snapshot root of the environment.
    pub meeting_rel: &'a str,
    pub draft: &'a Draft,
    pub ctx: &'a RepoContext,
    /// The report rendered for GitHub.
    pub report_md: &'a str,
    /// The detected people the report header lists; empty when nobody was detected.
    pub header_people: &'a [String],
    pub transcript_md: Option<&'a str>,
    /// `(name below img/, source file)`, the screenshots that may be published.
    pub images: &'a [(String, PathBuf)],
    /// Anchor in the published transcript, by item id and proposal id.
    pub anchors: &'a BTreeMap<String, String>,
    pub trigger: Trigger,
    pub targets: &'a [PublishTarget],
}

/// Asks GitHub for the visibility of the repository of `ctx` (never guessed): the only part
/// of [`repo_facts`] that uses the network. It takes no [`Store`], so a caller never needs to
/// hold the database lock while it waits for GitHub.
pub fn probe_visibility(env: &dyn Env, ctx: &RepoContext) -> RepoVisibility {
    match &ctx.github {
        Some(g) if ctx.has_remote => {
            let token = env.github_token(&g.api).unwrap_or_default();
            match Github::with_client(env.client(), &g.api, &token) {
                Ok(github) => gate::probe(&github, &g.repo),
                Err(_) => RepoVisibility::Unknown,
            }
        }
        // Nothing leaves a repository without a remote.
        _ if !ctx.has_remote => RepoVisibility::NotPublic,
        // A remote that is not on GitHub cannot be asked.
        _ => RepoVisibility::Unknown,
    }
}

/// Whether [`probe_visibility`] talks to the network for `ctx`.
pub fn probe_needs_network(ctx: &RepoContext) -> bool {
    ctx.github.is_some() && ctx.has_remote
}

/// What the repository is like, as far as the plan and the check need to know: where issues
/// go, whether a remote receives the commit, its `visibility` (found with
/// [`probe_visibility`]) and whether the user confirmed it (a database lookup only).
pub fn repo_facts_with_visibility(
    store: &Store,
    ctx: &RepoContext,
    visibility: RepoVisibility,
) -> Result<RepoFacts, StoreError> {
    let confirmed = match ctx.repo_key() {
        Some(key) => store.get_repo_confirmation(&key)?.is_some(),
        None => false,
    };
    Ok(RepoFacts {
        github: ctx.github.clone(),
        has_remote: ctx.has_remote,
        visibility,
        confirmed,
    })
}

/// [`probe_visibility`] and [`repo_facts_with_visibility`] in one: for callers that do not
/// mind holding the store while GitHub answers (tests). The application probes first, without
/// the lock.
pub fn repo_facts(
    env: &dyn Env,
    store: &Store,
    ctx: &RepoContext,
) -> Result<RepoFacts, StoreError> {
    repo_facts_with_visibility(store, ctx, probe_visibility(env, ctx))
}

/// How long a probed visibility is trusted.
pub const VISIBILITY_TTL_MS: i64 = 30_000;

/// A short-lived memory of what GitHub said about the visibility of a repository, so that a
/// screen that asks for the plan again and again does not ask GitHub each time. The key is the
/// repository and the token in use (a changed token or a repository linked elsewhere is a
/// different key). An answer that is `Unknown` is never kept: it may only mean the network was
/// down. The lock of the map is never held while GitHub is asked.
pub struct VisibilityCache {
    ttl_ms: i64,
    entries: Mutex<HashMap<String, (i64, RepoVisibility)>>,
}

impl Default for VisibilityCache {
    fn default() -> Self {
        Self::with_ttl_ms(VISIBILITY_TTL_MS)
    }
}

impl VisibilityCache {
    pub fn with_ttl_ms(ttl_ms: i64) -> Self {
        Self {
            ttl_ms,
            entries: Mutex::new(HashMap::new()),
        }
    }

    fn entries(&self) -> std::sync::MutexGuard<'_, HashMap<String, (i64, RepoVisibility)>> {
        self.entries.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn key(env: &dyn Env, ctx: &RepoContext) -> Option<String> {
        let g = ctx.github.as_ref().filter(|_| ctx.has_remote)?;
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        env.github_token(&g.api).hash(&mut hasher);
        Some(format!("{}|{:x}", ctx.repo_key()?, hasher.finish()))
    }

    /// Forgets everything (the publishing targets or a token changed).
    pub fn invalidate(&self) {
        self.entries().clear();
    }

    /// The visibility of the repository: from the memory when it is younger than the TTL,
    /// otherwise from `probe`, called with no lock held.
    pub fn visibility(
        &self,
        env: &dyn Env,
        ctx: &RepoContext,
        probe: impl FnOnce(&dyn Env, &RepoContext) -> RepoVisibility,
    ) -> RepoVisibility {
        let Some(key) = Self::key(env, ctx) else {
            return probe(env, ctx);
        };
        let now = env.now_ms();
        let kept = self
            .entries()
            .get(&key)
            .filter(|(at, _)| now - at < self.ttl_ms)
            .map(|(_, v)| *v);
        if let Some(v) = kept {
            return v;
        }
        self.refresh_keyed(key, env, ctx, probe)
    }

    /// Asks anyway and remembers the answer (the user is about to confirm what is there now).
    pub fn refresh(
        &self,
        env: &dyn Env,
        ctx: &RepoContext,
        probe: impl FnOnce(&dyn Env, &RepoContext) -> RepoVisibility,
    ) -> RepoVisibility {
        match Self::key(env, ctx) {
            Some(key) => self.refresh_keyed(key, env, ctx, probe),
            None => probe(env, ctx),
        }
    }

    fn refresh_keyed(
        &self,
        key: String,
        env: &dyn Env,
        ctx: &RepoContext,
        probe: impl FnOnce(&dyn Env, &RepoContext) -> RepoVisibility,
    ) -> RepoVisibility {
        let found = probe(env, ctx);
        let mut entries = self.entries();
        if found == RepoVisibility::Unknown {
            entries.remove(&key);
        } else {
            entries.insert(key, (env.now_ms(), found));
        }
        found
    }
}

#[allow(clippy::too_many_arguments)]
fn plan_input<'a>(
    p: &'a Prepared<'a>,
    facts: &'a RepoFacts,
    snapshot: &'a SnapshotRef,
    existing: &'a [OutboxOp],
    existing_refs: &'a [ExternalRef],
    topics: &'a [cycle_store::Topic],
    speakers_confirmed: bool,
    locally_done: &'a [String],
) -> PlanInput<'a> {
    let discord_mode = p.ctx.cycle.targets.discord.as_ref().and_then(|d| d.mode());
    let webhook =
        matches!(discord_mode, Some(DiscordMode::Webhook(r)) if p.env.webhook(r).is_some());
    let discord_bot_token_set = matches!(
        discord_mode,
        Some(DiscordMode::Bot(b)) if p.env.discord_bot_token(&b.token).is_some()
    );
    let notion_token_set = p
        .ctx
        .cycle
        .targets
        .notion
        .as_ref()
        .is_some_and(|n| p.env.notion_token(&n.token).is_some());
    PlanInput {
        meeting_id: p.meeting_id,
        draft: p.draft,
        cycle: &p.ctx.cycle,
        local_topics: topics,
        repo: facts,
        global_rules: p.env.global_publish_rules(),
        discord_webhook_set: webhook,
        discord_bot_token_set,
        notion_token_set,
        existing_refs,
        anchors: p.anchors,
        snapshot,
        existing,
        trigger: p.trigger,
        targets: p.targets,
        speakers_confirmed,
        locally_done,
    }
}

/// The task items of `meeting_id` that were ticked as done in the application while the
/// meeting was still a local draft (key `draft:<meeting id>/<item id>`).
pub fn locally_done_items(
    store: &Store,
    cycle_id: &str,
    meeting_id: &str,
) -> Result<Vec<String>, StoreError> {
    let prefix = format!("draft:{meeting_id}/");
    Ok(store
        .list_task_completions(cycle_id)?
        .iter()
        .filter(|c| c.done)
        .filter_map(|c| c.task_key.strip_prefix(&prefix).map(str::to_string))
        .collect())
}

/// Cancels the issue operations of `meeting_id` that are still waiting in the outbox (queued or
/// failed) for the task items in `locally_done`: a task the user ticked as done in the
/// application gets no GitHub issue, also when its operation was queued by an earlier
/// publication that has not been carried out yet. Returns how many were cancelled.
pub fn cancel_issue_ops_of_done_tasks(
    store: &Store,
    meeting_id: &str,
    locally_done: &[String],
    now_ms: i64,
) -> Result<usize, StoreError> {
    if locally_done.is_empty() {
        return Ok(0);
    }
    let keys: Vec<String> = locally_done.iter().map(|id| plan::issue_key(id)).collect();
    let mut cancelled = 0;
    for op in store.list_ops(Some(meeting_id))? {
        if matches!(op.state, OpState::Queued | OpState::Failed) && keys.contains(&op.op_key) {
            store.cancel_op_releasing_dependents(op.id, now_ms)?;
            cancelled += 1;
        }
    }
    Ok(cancelled)
}

/// Adds to the plan what the commit does to `topics.yaml`, topic by topic, from the clone and
/// the remote branch as last fetched. When that cannot be told the plan says so and the screen
/// has only the topics' names (`topics_added`, `topics_set`).
fn attach_topics(p: &Prepared<'_>, local: &[Topic], plan: &mut PublishPlan) {
    let Some(commit) = plan.commit_payload() else {
        return;
    };
    // Without a topic of the meeting the commit leaves the file alone.
    if commit.topics_add.is_empty() && commit.topics_set.is_empty() {
        return;
    }
    let ours = plan::apply_topics(local, &commit.topics_add, &commit.topics_set, &commit.date);
    match cycle_store::preview_topics(&p.ctx.repo, &p.ctx.cycle.id, &ours) {
        Ok(preview) => {
            if p.ctx.has_remote && !preview.against_remote {
                plan.notes.push(
                    "topics.yaml is compared with this clone only, because nothing was fetched from the remote yet: what others changed there shows up when you publish"
                        .into(),
                );
            }
            plan.summary.topics = Some(TopicsPlan::of(&preview.merge, preview.against_remote));
        }
        Err(_) => plan.notes.push(
            "topics.yaml could not be compared with the repository: the topics are listed by name only"
                .into(),
        ),
    }
}

/// What the database says that a preview needs (see [`gather_preview`]).
pub struct PreviewData {
    pub facts: RepoFacts,
    existing: Vec<OutboxOp>,
    existing_refs: Vec<ExternalRef>,
    speakers_confirmed: bool,
    locally_done: Vec<String>,
}

/// The database part of a preview: the only part that needs the store. Takes the visibility
/// found with [`probe_visibility`] (or from a [`VisibilityCache`]) instead of asking GitHub.
pub fn gather_preview(
    store: &Store,
    p: &Prepared<'_>,
    visibility: RepoVisibility,
) -> Result<PreviewData, StoreError> {
    let facts = repo_facts_with_visibility(store, p.ctx, visibility)?;
    let existing = store.list_ops(Some(p.meeting_id))?;
    let existing_refs = store.list_external_refs(p.meeting_id)?;
    let voices = store.list_meeting_voices(p.meeting_id)?;
    let speakers_confirmed =
        store::voices_confirmed_at_threshold(&voices, p.env.speaker_recognition_threshold());
    let locally_done = locally_done_items(store, &p.ctx.cycle.id, p.meeting_id)?;
    Ok(PreviewData {
        facts,
        existing,
        existing_refs,
        speakers_confirmed,
        locally_done,
    })
}

/// The files and git part of a preview (the topics of the repository, `topics.yaml` against
/// the remote branch): no store, so it runs with the database free.
pub fn build_preview(p: &Prepared<'_>, data: &PreviewData) -> PublishPlan {
    let topics = p.ctx.repo.load_topics(&p.ctx.cycle.id).unwrap_or_default();
    let snapshot = SnapshotRef::default();
    let mut plan = plan::build(&plan_input(
        p,
        &data.facts,
        &snapshot,
        &data.existing,
        &data.existing_refs,
        &topics,
        data.speakers_confirmed,
        &data.locally_done,
    ));
    attach_topics(p, &topics, &mut plan);
    plan
}

/// What publishing would do, without freezing or queueing anything (the screen that asks
/// before it does), with the visibility of the repository already known. The caller's store is
/// borrowed for the whole call, files and git included: to leave it free for those, call
/// [`gather_preview`] and then [`build_preview`].
pub fn preview_with_visibility(
    store: &Store,
    p: &Prepared<'_>,
    visibility: RepoVisibility,
) -> Result<PublishPlan, StoreError> {
    let data = gather_preview(store, p, visibility)?;
    Ok(build_preview(p, &data))
}

/// What publishing would do, without freezing or queueing anything (the screen that asks
/// before it does). Asks GitHub for the visibility of the repository.
pub fn preview(store: &Store, p: &Prepared<'_>) -> Result<PublishPlan, StoreError> {
    preview_with_visibility(store, p, probe_visibility(p.env, p.ctx))
}

/// What a started publication did.
pub struct Outcome {
    pub plan: PublishPlan,
    /// Each operation and whether it is new.
    pub ops: Vec<(OutboxOp, bool)>,
    /// The snapshot the operations read from, relative to the snapshot root.
    pub snapshot_dir: String,
}

/// Freezes the meeting (or reuses the snapshot of a publication in progress), plans, checks
/// and queues. A refused plan leaves nothing behind: no operation, no publication, and a
/// snapshot made for it is removed.
pub fn publish(store: &Store, p: &Prepared<'_>) -> Result<Outcome, StartError> {
    publish_with_visibility(store, p, probe_visibility(p.env, p.ctx))
}

/// [`publish`] with the visibility of the repository already known (no HTTP in here).
pub fn publish_with_visibility(
    store: &Store,
    p: &Prepared<'_>,
    visibility: RepoVisibility,
) -> Result<Outcome, StartError> {
    let root = p.env.snapshot_root();
    let existing = store.list_ops(Some(p.meeting_id))?;
    let publication = store.get_publication(p.meeting_id)?;
    // A commit that only stayed on this computer does not count as a live publication once the
    // repository has a remote: it is queued again, but only when this plan has a commit
    // (`start` supersedes it then, never before).
    let supersedable = |o: &OutboxOp| {
        p.ctx.has_remote && o.op_key == COMMIT_KEY && plan::is_unpushed_local_commit(o)
    };
    let has_supersedable = existing.iter().any(supersedable);
    let live = existing
        .iter()
        .any(|o| o.state != OpState::Cancelled && !supersedable(o));
    let reuse = |row: &Publication| -> Result<SnapshotRef, StartError> {
        let files = list_files(&root.join(&row.snapshot_dir))
            .map_err(|e| StartError::Files(e.to_string()))?;
        Ok(SnapshotRef {
            dir: row.snapshot_dir.clone(),
            files,
        })
    };
    let (mut snapshot, mut fresh) = match (live, &publication) {
        (true, Some(row)) => (reuse(row)?, None),
        _ => {
            let frozen = freeze_with_people(
                &root.join(p.meeting_rel),
                &SnapshotInput {
                    draft: p.draft,
                    report_md: p.report_md,
                    transcript_md: p.transcript_md,
                    images: p.images,
                },
                p.header_people,
            )
            .map_err(|e| StartError::Files(e.to_string()))?;
            (
                SnapshotRef {
                    dir: format!(
                        "{}/{SNAPSHOT_DIR}/{}",
                        p.meeting_rel.trim_end_matches('/'),
                        frozen.n
                    ),
                    files: frozen.files,
                },
                Some(frozen.dir),
            )
        }
    };
    let facts = repo_facts_with_visibility(store, p.ctx, visibility)?;
    let existing_refs = store.list_external_refs(p.meeting_id)?;
    let topics = p.ctx.repo.load_topics(&p.ctx.cycle.id).unwrap_or_default();
    let voices = store.list_meeting_voices(p.meeting_id)?;
    let speakers_confirmed =
        store::voices_confirmed_at_threshold(&voices, p.env.speaker_recognition_threshold());
    let locally_done = locally_done_items(store, &p.ctx.cycle.id, p.meeting_id)?;
    let build = |snapshot: &SnapshotRef| {
        plan::build(&plan_input(
            p,
            &facts,
            snapshot,
            &existing,
            &existing_refs,
            &topics,
            speakers_confirmed,
            &locally_done,
        ))
    };
    let mut plan = build(&snapshot);
    // The old local commit stays as it is when this publication has no commit (blocked, or
    // only Discord or Notion): then it keeps its own snapshot and the new one is dropped.
    let commits = plan.ops.iter().any(|o| o.op_key == COMMIT_KEY);
    if has_supersedable && !live && !commits {
        if let Some(row) = &publication {
            if let Some(dir) = fresh.take() {
                let _ = fs::remove_dir_all(dir);
            }
            snapshot = reuse(row)?;
            plan = build(&snapshot);
        }
    }
    attach_topics(p, &topics, &mut plan);
    let started = start(
        store,
        &Start {
            meeting_id: p.meeting_id,
            cycle_id: &p.ctx.cycle.id,
            snapshot_dir: &snapshot.dir,
            repo_key: p.ctx.repo_key(),
        },
        &plan,
        p.env.now_ms(),
    );
    match started {
        Ok(ops) => {
            if p.trigger == Trigger::Explicit {
                refresh_waiting_commit(store, &plan, &ops)?;
            }
            // The plan has no issue for a task ticked in the app, but one queued earlier is
            // still in the outbox.
            cancel_issue_ops_of_done_tasks(store, p.meeting_id, &locally_done, p.env.now_ms())?;
            Ok(Outcome {
                plan,
                ops,
                snapshot_dir: snapshot.dir,
            })
        }
        Err(e) => {
            if let Some(dir) = fresh {
                let _ = fs::remove_dir_all(dir);
            }
            Err(e)
        }
    }
}

/// Re-exports the tasks of a meeting to Notion: mapped fields are updated on existing pages
/// (preserving their status), trashed pages are left alone, and any new or missing-ref tasks
/// are matched by key or created. When earlier `ExportNotion` operations are already `done`,
/// fresh keys (`notion:<item>:r2`, `r3`, ...) are queued so the dispatcher runs them again.
pub fn reexport_notion(store: &Store, p: &Prepared<'_>) -> Result<Outcome, StartError> {
    reexport_notion_with_visibility(store, p, probe_visibility(p.env, p.ctx))
}

/// [`reexport_notion`] with the visibility of the repository already known.
pub fn reexport_notion_with_visibility(
    store: &Store,
    p: &Prepared<'_>,
    visibility: RepoVisibility,
) -> Result<Outcome, StartError> {
    let root = p.env.snapshot_root();
    let existing = store.list_ops(Some(p.meeting_id))?;
    let existing_refs = store.list_external_refs(p.meeting_id)?;
    let publication = store.get_publication(p.meeting_id)?;
    let (snapshot, fresh) = match publication {
        Some(row) if root.join(&row.snapshot_dir).is_dir() => {
            let files = list_files(&root.join(&row.snapshot_dir))
                .map_err(|e| StartError::Files(e.to_string()))?;
            (
                SnapshotRef {
                    dir: row.snapshot_dir,
                    files,
                },
                None,
            )
        }
        _ => {
            let frozen = freeze_with_people(
                &root.join(p.meeting_rel),
                &SnapshotInput {
                    draft: p.draft,
                    report_md: p.report_md,
                    transcript_md: p.transcript_md,
                    images: p.images,
                },
                p.header_people,
            )
            .map_err(|e| StartError::Files(e.to_string()))?;
            (
                SnapshotRef {
                    dir: format!(
                        "{}/{SNAPSHOT_DIR}/{}",
                        p.meeting_rel.trim_end_matches('/'),
                        frozen.n
                    ),
                    files: frozen.files,
                },
                Some(frozen.dir),
            )
        }
    };
    let facts = repo_facts_with_visibility(store, p.ctx, visibility)?;
    let topics = p.ctx.repo.load_topics(&p.ctx.cycle.id).unwrap_or_default();
    let mut input = plan_input(
        p,
        &facts,
        &snapshot,
        &existing,
        &existing_refs,
        &topics,
        true,
        &[],
    );
    input.trigger = Trigger::Explicit;
    input.targets = &[PublishTarget::Notion];
    let mut plan = plan::build(&input);

    // If an earlier Notion export for the same item is already done, pick the next unused key
    // so the re-export actually runs while keeping in-flight/failed exports deduplicated.
    for op in &mut plan.ops {
        if op.kind != OutboxKind::ExportNotion {
            continue;
        }
        let base = op.op_key.clone();
        let active = existing.iter().find(|e| {
            (e.op_key == base || e.op_key.starts_with(&format!("{base}:r")))
                && matches!(
                    e.state,
                    OpState::Queued | OpState::Running | OpState::Failed
                )
        });
        if let Some(in_flight) = active {
            op.op_key = in_flight.op_key.clone();
            continue;
        }
        let base_done = existing
            .iter()
            .any(|e| e.op_key == base && e.state == OpState::Done);
        if base_done {
            let mut run = 2u32;
            loop {
                let candidate = format!("{base}:r{run}");
                let taken = existing
                    .iter()
                    .any(|e| e.op_key == candidate && e.state != OpState::Cancelled);
                if !taken {
                    op.op_key = candidate;
                    break;
                }
                run += 1;
            }
        }
    }

    let started = start(
        store,
        &Start {
            meeting_id: p.meeting_id,
            cycle_id: &p.ctx.cycle.id,
            snapshot_dir: &snapshot.dir,
            repo_key: p.ctx.repo_key(),
        },
        &plan,
        p.env.now_ms(),
    );
    match started {
        Ok(ops) => Ok(Outcome {
            plan,
            ops,
            snapshot_dir: snapshot.dir,
        }),
        Err(e) => {
            if let Some(dir) = fresh {
                let _ = fs::remove_dir_all(dir);
            }
            Err(e)
        }
    }
}

// ----- approval without publishing -----------------------------------------------------------

/// Whether the publication row is the approval of a meeting that was sent nowhere: it has a
/// time although no operation of the outbox carried anything.
pub fn is_local_approval(publication: &Publication, ops: &[OutboxOp]) -> bool {
    publication.published_unix_ms.is_some() && ops.iter().all(|o| o.state == OpState::Cancelled)
}

/// Approves a meeting of a project that publishes nowhere: freezes the same snapshot as
/// publishing and records it. Nothing is queued, so nothing is ever sent. Returns the
/// snapshot, relative to the snapshot root. The caller has checked that the meeting has no
/// operation in the outbox.
pub fn approve_locally(store: &Store, p: &Prepared<'_>) -> Result<String, StartError> {
    let frozen = freeze_with_people(
        &p.env.snapshot_root().join(p.meeting_rel),
        &SnapshotInput {
            draft: p.draft,
            report_md: p.report_md,
            transcript_md: p.transcript_md,
            images: p.images,
        },
        p.header_people,
    )
    .map_err(|e| StartError::Files(e.to_string()))?;
    let snapshot_dir = format!(
        "{}/{SNAPSHOT_DIR}/{}",
        p.meeting_rel.trim_end_matches('/'),
        frozen.n
    );
    let stored = store.put_publication(&Publication {
        meeting_id: p.meeting_id.to_string(),
        cycle_id: p.ctx.cycle.id.clone(),
        folder: None,
        repo_key: None,
        commit_sha: None,
        report_url: None,
        snapshot_dir: snapshot_dir.clone(),
        published_unix_ms: Some(p.env.now_ms()),
    });
    if let Err(e) = stored {
        let _ = fs::remove_dir_all(&frozen.dir);
        return Err(e.into());
    }
    Ok(snapshot_dir)
}

// ----- corrections ---------------------------------------------------------------------------

/// What the application knows when a correction is published (or when it is written under an
/// `auto` rule).
pub struct PreparedCorrection<'a> {
    pub meeting_id: &'a str,
    /// The meeting folder, relative to the snapshot root of the environment.
    pub meeting_rel: &'a str,
    /// `YYYY-MM-DD`, the day of the meeting that is corrected.
    pub meeting_date: &'a str,
    pub ctx: &'a RepoContext,
    pub correction: &'a Correction,
    pub trigger: Trigger,
}

/// Where the rendered correction files are written, relative to the snapshot root.
pub fn correction_out_dir(meeting_rel: &str) -> String {
    format!("{}/work/corrections-out", meeting_rel.trim_end_matches('/'))
}

fn correction_input<'a>(
    env: &dyn Env,
    p: &'a PreparedCorrection<'a>,
    facts: &'a RepoFacts,
    existing: &'a [OutboxOp],
    out_dir: &'a str,
    in_repository: bool,
    discord_post_exists: bool,
) -> CorrectionPlanInput<'a> {
    let discord_bot_token_set = matches!(
        p.ctx.cycle.targets.discord.as_ref().and_then(|d| d.mode()),
        Some(DiscordMode::Bot(b)) if env.discord_bot_token(&b.token).is_some()
    );
    CorrectionPlanInput {
        meeting_id: p.meeting_id,
        meeting_date: p.meeting_date,
        cycle: &p.ctx.cycle,
        global_rules: env.global_publish_rules(),
        correction: p.correction,
        repo: facts,
        existing,
        trigger: p.trigger,
        out_dir,
        in_repository,
        discord_post_exists,
        discord_bot_token_set,
    }
}

/// Whether the commit of the meeting reached the repository: from then on a decision on a
/// status change goes out with "Update published...".
pub fn in_repository(store: &Store, meeting_id: &str) -> Result<bool, StoreError> {
    Ok(store.list_ops(Some(meeting_id))?.iter().any(|o| {
        o.op_key == COMMIT_KEY && o.state == OpState::Done && !plan::is_unpushed_local_commit(o)
    }))
}

/// The meeting is in the repository (its commit landed) or its commit is still on its way.
fn meeting_in_repository(
    store: &Store,
    meeting_id: &str,
    existing: &[OutboxOp],
) -> Result<bool, StoreError> {
    let landed = store
        .get_publication(meeting_id)?
        .is_some_and(|row| row.folder.is_some());
    let on_its_way = existing
        .iter()
        .any(|o| o.op_key == COMMIT_KEY && o.state != OpState::Cancelled);
    Ok(landed || on_its_way)
}

/// A Discord bot post is stored in `external_refs` (`post`), or a `post_discord` operation is
/// still live in the outbox.
fn meeting_has_discord_post(
    store: &Store,
    meeting_id: &str,
    existing: &[OutboxOp],
) -> Result<bool, StoreError> {
    let stored = store
        .get_external_ref(meeting_id, RefTarget::Discord, DISCORD_POST_REF_KEY)?
        .is_some();
    let live = existing
        .iter()
        .any(|o| o.op_key == DISCORD_KEY && o.state != OpState::Cancelled);
    Ok(stored || live)
}

/// What publishing the correction would do, without queueing anything. Asks GitHub for the
/// visibility of the repository.
pub fn preview_correction(
    env: &dyn Env,
    store: &Store,
    p: &PreparedCorrection<'_>,
) -> Result<CorrectionPlan, StoreError> {
    preview_correction_with_visibility(env, store, p, probe_visibility(env, p.ctx))
}

/// [`preview_correction`] with the visibility of the repository already known (database
/// reads and a pure plan only).
pub fn preview_correction_with_visibility(
    env: &dyn Env,
    store: &Store,
    p: &PreparedCorrection<'_>,
    visibility: RepoVisibility,
) -> Result<CorrectionPlan, StoreError> {
    let facts = repo_facts_with_visibility(store, p.ctx, visibility)?;
    let existing = store.list_ops(Some(p.meeting_id))?;
    let in_repository = meeting_in_repository(store, p.meeting_id, &existing)?;
    let discord_post_exists = meeting_has_discord_post(store, p.meeting_id, &existing)?;
    let out_dir = correction_out_dir(p.meeting_rel);
    Ok(correction::build(&correction_input(
        env,
        p,
        &facts,
        &existing,
        &out_dir,
        in_repository,
        discord_post_exists,
    )))
}

/// What a queued correction did.
pub struct CorrectionOutcome {
    pub plan: CorrectionPlan,
    /// Each operation and whether it is new.
    pub ops: Vec<(OutboxOp, bool)>,
}

/// Plans and queues the operations of a correction. A refused plan queues nothing. Queueing
/// the same correction twice changes nothing; one the user cancelled is queued again.
pub fn publish_correction(
    env: &dyn Env,
    store: &Store,
    p: &PreparedCorrection<'_>,
) -> Result<CorrectionOutcome, StartError> {
    publish_correction_with_visibility(env, store, p, probe_visibility(env, p.ctx))
}

/// [`publish_correction`] with the visibility of the repository already known.
pub fn publish_correction_with_visibility(
    env: &dyn Env,
    store: &Store,
    p: &PreparedCorrection<'_>,
    visibility: RepoVisibility,
) -> Result<CorrectionOutcome, StartError> {
    let plan = preview_correction_with_visibility(env, store, p, visibility)?;
    if plan.is_blocked() {
        return Err(StartError::Blocked(plan.blocks.clone()));
    }
    let mut ops = Vec::new();
    for op in &plan.ops {
        ops.push(store.enqueue_op(op, env.now_ms())?);
    }
    Ok(CorrectionOutcome { plan, ops })
}

/// Records that the user confirmed publishing to the repository, with the visibility it has
/// now, and lets the operations the check had refused run again. Returns the visibility and
/// the number of operations that were released.
pub fn confirm_public_repo(
    store: &Store,
    env: &dyn Env,
    ctx: &RepoContext,
) -> Result<(RepoVisibility, usize), StoreError> {
    confirm_public_repo_with_visibility(store, env, ctx, probe_visibility(env, ctx))
}

/// [`confirm_public_repo`] with the visibility just found by the caller (database only).
pub fn confirm_public_repo_with_visibility(
    store: &Store,
    env: &dyn Env,
    ctx: &RepoContext,
    visibility: RepoVisibility,
) -> Result<(RepoVisibility, usize), StoreError> {
    let Some(key) = ctx.repo_key() else {
        return Ok((RepoVisibility::NotPublic, 0));
    };
    let facts = repo_facts_with_visibility(store, ctx, visibility)?;
    store.confirm_repo(&key, facts.visibility.as_str(), env.now_ms())?;
    let mut released = 0;
    for op in store.list_ops(None)? {
        let refused = op.state == OpState::Failed
            && op
                .last_error
                .as_deref()
                .is_some_and(|e| e.starts_with(gate::PUBLIC_REPO_CODE));
        if refused {
            store.retry_op(op.id, env.now_ms())?;
            released += 1;
        }
    }
    Ok((facts.visibility, released))
}

// ----- meeting updates (N-14) ----------------------------------------------------------------

/// What the application knows when updating an already published meeting across its targets.
pub struct PreparedMeetingUpdate<'a> {
    pub meeting_id: &'a str,
    /// The meeting folder, relative to the snapshot root of the environment.
    pub meeting_rel: &'a str,
    pub draft: &'a Draft,
    pub ctx: &'a RepoContext,
    /// The current rendered GitHub report (override or generated).
    pub report_md: &'a str,
    /// The detected people the report header lists; empty when nobody was detected.
    pub header_people: &'a [String],
    /// Anchor in the published transcript, by item id.
    pub anchors: &'a BTreeMap<String, String>,
    /// The report is a hand edit (the report override exists).
    pub report_edited: bool,
    /// Update the report file only (the older "update published report" command).
    pub report_only: bool,
}

/// What a queued meeting update did.
pub struct UpdateOutcome {
    pub plan: UpdatePlan,
    /// Each operation and whether it is new.
    pub ops: Vec<(OutboxOp, bool)>,
    /// Light snapshot frozen for this update group, when operations were queued.
    pub snapshot_dir: Option<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum UpdateError {
    #[error("an update is already being sent; wait for it to finish")]
    UpdateInProgress,
    #[error("the meeting is still being published; wait for it to finish")]
    PublicationInProgress,
    #[error("something is being sent for this meeting; wait for it to finish")]
    Sending,
    #[error(transparent)]
    Start(#[from] StartError),
}

struct UpdateBaseline {
    draft: Draft,
    report: String,
    original_date: String,
    original_snapshot: String,
    /// The detected people of the baseline snapshot; `None` when it did not record them.
    people: Option<Vec<String>>,
}

/// Reads the files of the baseline of an update (no store: `publication` is its row).
fn load_update_baseline(
    env: &dyn Env,
    publication: Option<Publication>,
    existing: &[OutboxOp],
) -> Option<UpdateBaseline> {
    let pub_row = publication?;
    let root = env.snapshot_root();
    let orig_dir = root.join(&pub_row.snapshot_dir);
    let Ok(orig_draft_text) = fs::read_to_string(orig_dir.join("meeting.json")) else {
        return None;
    };
    let Ok(orig_draft) = Draft::from_json_str(&orig_draft_text) else {
        return None;
    };
    let orig_report = fs::read_to_string(orig_dir.join("report.md")).unwrap_or_default();
    let original_date = orig_draft.date.clone();
    let original_snapshot = pub_row.snapshot_dir;
    let original_people = read_people(&orig_dir);

    let legacy = update::legacy_report_baseline_op(existing);
    if let Some((snap_id, snap_rel)) = update::baseline_snapshot_op(existing) {
        let snap_dir = root.join(&snap_rel);
        let draft = fs::read_to_string(snap_dir.join("meeting.json"))
            .ok()
            .and_then(|t| Draft::from_json_str(&t).ok())
            .unwrap_or(orig_draft);
        let mut report = fs::read_to_string(snap_dir.join("report.md")).unwrap_or(orig_report);
        // A report-only update newer than that group is what the repository holds as the report.
        if let Some((legacy_id, text)) = legacy {
            if legacy_id > snap_id {
                report = text;
            }
        }
        return Some(UpdateBaseline {
            draft,
            report,
            original_date,
            original_snapshot,
            people: read_people(&snap_dir),
        });
    }

    let report = legacy.map(|(_, r)| r).unwrap_or(orig_report);
    Some(UpdateBaseline {
        draft: orig_draft,
        report,
        original_date,
        original_snapshot,
        people: original_people,
    })
}

/// What the database says that a meeting update preview needs (see [`gather_update`]).
pub struct UpdateData {
    existing: Vec<OutboxOp>,
    publication: Option<Publication>,
    existing_refs: Vec<ExternalRef>,
    in_repository: bool,
    locally_done: Vec<String>,
    other_ops: Vec<OutboxOp>,
}

/// The status, commit and report update operations of the other meetings that reach the
/// same project or repository: they say whether somebody acted on an issue or topic since.
fn ops_of_other_meetings(
    store: &Store,
    meeting_id: &str,
    ctx: &RepoContext,
) -> Result<Vec<OutboxOp>, StoreError> {
    let repo_key = ctx.repo_key();
    let mut out = Vec::new();
    for op in store.list_ops(None)? {
        let relevant = matches!(
            op.kind,
            OutboxKind::SetIssueState | OutboxKind::CommitMeeting | OutboxKind::CommitCorrection
        );
        if op.meeting_id == meeting_id || !relevant {
            continue;
        }
        let same_project = serde_json::from_str::<serde_json::Value>(&op.payload)
            .ok()
            .is_some_and(|v| v.get("cycle").and_then(|c| c.as_str()) == Some(&ctx.cycle.id));
        let same_repo = || -> Result<bool, StoreError> {
            Ok(repo_key.is_some()
                && store
                    .get_publication(&op.meeting_id)?
                    .is_some_and(|row| row.repo_key == repo_key))
        };
        if same_project || same_repo()? {
            out.push(op);
        }
    }
    Ok(out)
}

/// Whether an approved status change is really on its way to GitHub, or has arrived: the
/// newest live operation that carries proposal `proposal_id` for `target` says `open`. What
/// an application records about a change (a task as done) follows this, not the decision.
pub fn status_change_queued(ops: &[OutboxOp], proposal_id: &str, target: &str, open: bool) -> bool {
    let number = plan::issue_number(target);
    ops.iter()
        .filter(|op| {
            let confirmed = || {
                op.result
                    .as_deref()
                    .and_then(|r| serde_json::from_str::<serde_json::Value>(r).ok())
                    .is_some_and(|v| v.get("changed").and_then(|c| c.as_bool()) == Some(true))
            };
            matches!(op.state, OpState::Queued | OpState::Running | OpState::Done)
                || (op.kind == OutboxKind::SetIssueState && confirmed())
        })
        // `(sequence, carries the change in this direction)`.
        .filter_map(|op| {
            if op.kind == OutboxKind::SetIssueState {
                let ours = op.op_key == plan::status_key(proposal_id)
                    || (correction::is_status_update_key(&op.op_key)
                        && update::status::proposal_of_key(&op.op_key) == Some(proposal_id));
                let p: plan::StatusPayload = serde_json::from_str(&op.payload).ok()?;
                (ours && Some(p.number) == number).then(|| {
                    let seq = correction::update_key_seq(&op.op_key).unwrap_or(0);
                    (seq, p.open == open && !p.withdrawn)
                })
            } else if number.is_some() {
                None
            } else if op.op_key == COMMIT_KEY && !update::status::left_unsent(op, target) {
                let p: plan::CommitPayload = serde_json::from_str(&op.payload).ok()?;
                let set = p.topics_set.iter().find(|t| t.id == target)?;
                Some((0, set.open == open))
            } else if correction::is_report_update_key(&op.op_key) {
                let p: correction::ReportUpdatePayload = serde_json::from_str(&op.payload).ok()?;
                let change = p.topics.iter().find(|t| t.proposal_id == proposal_id)?;
                Some((p.seq, change.open == open && !change.withdrawn))
            } else {
                None
            }
        })
        .max_by_key(|(seq, _)| *seq)
        .is_some_and(|(_, carries)| carries)
}

/// A commit that still waits keeps its payload when it is queued again: an explicit
/// publication puts the topic decisions of now into it, or they would silently not be sent.
fn refresh_waiting_commit(
    store: &Store,
    plan: &PublishPlan,
    ops: &[(OutboxOp, bool)],
) -> Result<(), StoreError> {
    let Some(wanted) = plan.commit_payload() else {
        return Ok(());
    };
    for (op, created) in ops {
        if *created || op.op_key != COMMIT_KEY {
            continue;
        }
        if !matches!(op.state, OpState::Queued | OpState::Failed) {
            continue;
        }
        let Ok(mut commit) = serde_json::from_str::<plan::CommitPayload>(&op.payload) else {
            continue;
        };
        if commit.topics_set != wanted.topics_set {
            commit.topics_set = wanted.topics_set.clone();
            store.replace_op_payload(op.id, &plan::to_json(&commit))?;
        }
    }
    Ok(())
}

/// Takes a decision on a status change out of everything that waits in the outbox and would
/// still carry out an earlier one: queued and failed status operations are cancelled, and
/// queued and failed commits and report updates lose their change of the topic. What an
/// earlier attempt may have sent stays on record in the operation, so that the next update
/// can offer to take it back.
/// `open` is the approved status (`Some(true)` reopens), `None` when nothing is approved.
/// Call with the store held from before the edit of the draft, so nothing is claimed in
/// between. Returns how many operations were changed.
pub fn cancel_outdated_status_ops(
    store: &Store,
    meeting_id: &str,
    proposal_id: &str,
    target: &str,
    open: Option<bool>,
    now_ms: i64,
) -> Result<usize, StoreError> {
    let mut changed = 0;
    for op in store.list_ops(Some(meeting_id))? {
        if !matches!(op.state, OpState::Queued | OpState::Failed) {
            continue;
        }
        if op.kind == OutboxKind::SetIssueState {
            let ours = op.op_key == plan::status_key(proposal_id)
                || (correction::is_status_update_key(&op.op_key)
                    && update::status::proposal_of_key(&op.op_key) == Some(proposal_id));
            if !ours {
                continue;
            }
            let Ok(p) = serde_json::from_str::<plan::StatusPayload>(&op.payload) else {
                continue;
            };
            let fits = if p.withdrawn {
                open.is_none()
            } else {
                open == Some(p.open)
            };
            if !fits {
                store.cancel_op_releasing_dependents(op.id, now_ms)?;
                changed += 1;
            }
        } else if op.op_key == COMMIT_KEY {
            let Ok(mut commit) = serde_json::from_str::<plan::CommitPayload>(&op.payload) else {
                continue;
            };
            let (keep, withdrawn): (Vec<_>, Vec<_>) = commit
                .topics_set
                .into_iter()
                .partition(|t| t.id != target || open == Some(t.open));
            if withdrawn.is_empty() {
                continue;
            }
            commit.topics_set = keep;
            commit.topics_withdrawn.extend(withdrawn);
            store.replace_op_payload(op.id, &plan::to_json(&commit))?;
            changed += 1;
        } else if correction::is_report_update_key(&op.op_key) {
            let Ok(mut report) =
                serde_json::from_str::<correction::ReportUpdatePayload>(&op.payload)
            else {
                continue;
            };
            let before = report.topics.len();
            report.topics.retain(|t| {
                t.proposal_id != proposal_id
                    || if t.withdrawn {
                        open.is_none()
                    } else {
                        open == Some(t.open)
                    }
            });
            if report.topics.len() == before {
                continue;
            }
            store.replace_op_payload(op.id, &plan::to_json(&report))?;
            changed += 1;
        }
    }
    Ok(changed)
}

/// The database part of a meeting update preview: the only part that needs the store.
pub fn gather_update(
    store: &Store,
    p: &PreparedMeetingUpdate<'_>,
) -> Result<UpdateData, StoreError> {
    let existing = store.list_ops(Some(p.meeting_id))?;
    let publication = store.get_publication(p.meeting_id)?;
    let existing_refs = store.list_external_refs(p.meeting_id)?;
    let in_repository = meeting_in_repository(store, p.meeting_id, &existing)?;
    let locally_done = locally_done_items(store, &p.ctx.cycle.id, p.meeting_id)?;
    Ok(UpdateData {
        existing,
        publication,
        existing_refs,
        in_repository,
        locally_done,
        other_ops: ops_of_other_meetings(store, p.meeting_id, p.ctx)?,
    })
}

/// The files part of a meeting update preview (the snapshots on disk) and the plan: no store.
/// `Ok(None)`-like `None` when no publication snapshot exists on disk.
pub fn build_update_preview(
    env: &dyn Env,
    p: &PreparedMeetingUpdate<'_>,
    facts: &RepoFacts,
    data: UpdateData,
) -> Option<UpdatePlan> {
    let baseline = load_update_baseline(env, data.publication, &data.existing)?;
    Some(build_update_plan(
        env,
        p,
        facts,
        &data.existing,
        &data.existing_refs,
        &baseline,
        data.in_repository,
        &data.locally_done,
        &data.other_ops,
        "",
    ))
}

#[allow(clippy::too_many_arguments)]
fn build_update_plan(
    env: &dyn Env,
    p: &PreparedMeetingUpdate<'_>,
    facts: &RepoFacts,
    existing: &[OutboxOp],
    existing_refs: &[ExternalRef],
    baseline: &UpdateBaseline,
    in_repository: bool,
    locally_done: &[String],
    other_ops: &[OutboxOp],
    snapshot_dir: &str,
) -> UpdatePlan {
    let discord_mode = p.ctx.cycle.targets.discord.as_ref().and_then(|d| d.mode());
    let discord_webhook_set =
        matches!(discord_mode, Some(DiscordMode::Webhook(r)) if env.webhook(r).is_some());
    let discord_bot_token_set = matches!(
        discord_mode,
        Some(DiscordMode::Bot(b)) if env.discord_bot_token(&b.token).is_some()
    );
    let notion_token_set = p
        .ctx
        .cycle
        .targets
        .notion
        .as_ref()
        .is_some_and(|n| env.notion_token(&n.token).is_some());
    let out_dir = correction_out_dir(p.meeting_rel);
    update::build(&UpdatePlanInput {
        meeting_id: p.meeting_id,
        cycle: &p.ctx.cycle,
        global_rules: env.global_publish_rules(),
        repo: facts,
        discord_webhook_set,
        discord_bot_token_set,
        notion_token_set,
        existing,
        other_ops,
        existing_refs,
        baseline_draft: &baseline.draft,
        baseline_report: &baseline.report,
        original_date: Some(&baseline.original_date),
        original_snapshot: Some(&baseline.original_snapshot),
        current_draft: p.draft,
        current_report: p.report_md,
        snapshot_dir,
        out_dir: &out_dir,
        in_repository,
        anchors: p.anchors,
        locally_done,
        report_edited: p.report_edited,
        report_only: p.report_only,
        // Only when the report text differs too: a template without the list has nothing
        // new to send.
        people_changed: baseline
            .people
            .as_deref()
            .is_some_and(|before| before != p.header_people)
            && baseline.report != p.report_md,
    })
}

/// What updating a published meeting would do, reusing pre-fetched repository facts.
/// Returns `Ok(None)` when no publication snapshot exists on disk. Reads the snapshot files
/// with the store in hand: the application uses [`gather_update`] and [`build_update_preview`]
/// to read them with the database free.
pub fn preview_meeting_update_with_facts(
    env: &dyn Env,
    store: &Store,
    p: &PreparedMeetingUpdate<'_>,
    facts: &RepoFacts,
) -> Result<Option<UpdatePlan>, StoreError> {
    let data = gather_update(store, p)?;
    Ok(build_update_preview(env, p, facts, data))
}

/// What updating a published meeting would do, without freezing or queueing anything.
pub fn preview_meeting_update(
    env: &dyn Env,
    store: &Store,
    p: &PreparedMeetingUpdate<'_>,
) -> Result<Option<UpdatePlan>, StoreError> {
    let facts = repo_facts(env, store, p.ctx)?;
    preview_meeting_update_with_facts(env, store, p, &facts)
}

/// Freezes a light snapshot (`images: &[]`, `transcript_md: None`), supersedes any queued or
/// failed operations of earlier update groups, and enqueues the planned update operations.
/// Leaves the `publication` row unchanged; cleans up the frozen snapshot on error.
pub fn publish_meeting_update(
    env: &dyn Env,
    store: &Store,
    p: &PreparedMeetingUpdate<'_>,
) -> Result<UpdateOutcome, UpdateError> {
    publish_meeting_update_with_visibility(env, store, p, probe_visibility(env, p.ctx))
}

/// [`publish_meeting_update`] with the visibility of the repository already known.
pub fn publish_meeting_update_with_visibility(
    env: &dyn Env,
    store: &Store,
    p: &PreparedMeetingUpdate<'_>,
    visibility: RepoVisibility,
) -> Result<UpdateOutcome, UpdateError> {
    let existing = store
        .list_ops(Some(p.meeting_id))
        .map_err(StartError::Store)?;
    match update::check_busy(&existing) {
        Ok(()) => {}
        Err(BusyReason::UpdateInProgress) => return Err(UpdateError::UpdateInProgress),
        Err(BusyReason::PublicationInProgress) => return Err(UpdateError::PublicationInProgress),
        Err(BusyReason::Sending) => return Err(UpdateError::Sending),
    }
    let publication = store
        .get_publication(p.meeting_id)
        .map_err(StartError::Store)?;
    let baseline = load_update_baseline(env, publication, &existing).ok_or_else(|| {
        StartError::Files("the publication snapshot of the meeting is missing".into())
    })?;
    let facts = repo_facts_with_visibility(store, p.ctx, visibility).map_err(StartError::Store)?;
    let existing_refs = store
        .list_external_refs(p.meeting_id)
        .map_err(StartError::Store)?;
    let in_repository =
        meeting_in_repository(store, p.meeting_id, &existing).map_err(StartError::Store)?;
    let locally_done =
        locally_done_items(store, &p.ctx.cycle.id, p.meeting_id).map_err(StartError::Store)?;

    let other_ops = ops_of_other_meetings(store, p.meeting_id, p.ctx).map_err(StartError::Store)?;

    let preview = build_update_plan(
        env,
        p,
        &facts,
        &existing,
        &existing_refs,
        &baseline,
        in_repository,
        &locally_done,
        &other_ops,
        "",
    );
    if !preview.diff.has_changes() {
        return Ok(UpdateOutcome {
            plan: preview,
            ops: Vec::new(),
            snapshot_dir: None,
        });
    }
    if preview.is_blocked() {
        return Err(StartError::Blocked(preview.blocks).into());
    }
    if preview.ops.is_empty() && preview.cancel_ids.is_empty() {
        return Ok(UpdateOutcome {
            plan: preview,
            ops: Vec::new(),
            snapshot_dir: None,
        });
    }

    // Freeze a light snapshot (no transcript, no screenshots) for this update group. A
    // report-only update has none: it is not a version of the tasks, so it must not become the
    // baseline the tasks are compared with.
    let (plan, frozen_dir, snapshot_rel) = if p.report_only {
        (preview, None, String::new())
    } else {
        let frozen = freeze_with_people(
            &env.snapshot_root().join(p.meeting_rel),
            &SnapshotInput {
                draft: p.draft,
                report_md: p.report_md,
                transcript_md: None,
                images: &[],
            },
            p.header_people,
        )
        .map_err(|e| StartError::Files(e.to_string()))?;
        let snapshot_rel = format!(
            "{}/{SNAPSHOT_DIR}/{}",
            p.meeting_rel.trim_end_matches('/'),
            frozen.n
        );
        let plan = build_update_plan(
            env,
            p,
            &facts,
            &existing,
            &existing_refs,
            &baseline,
            in_repository,
            &locally_done,
            &other_ops,
            &snapshot_rel,
        );
        (plan, Some(frozen.dir), snapshot_rel)
    };
    let discard_snapshot = |dir: &Option<PathBuf>| {
        if let Some(dir) = dir {
            let _ = fs::remove_dir_all(dir);
        }
    };
    if plan.is_blocked() {
        discard_snapshot(&frozen_dir);
        return Err(StartError::Blocked(plan.blocks).into());
    }

    // Cancelling the earlier operations whose work moved into this group and queueing it is a
    // single transaction: a failure leaves the outbox as it was. Only then is the frozen folder
    // removed, because no operation can point to it; once the operations are queued it is never
    // deleted. Superseded work this group did not re-plan stays queued or failed.
    let now = env.now_ms();
    let ops = match store.enqueue_ops_superseding(&plan.cancel_ids, &plan.ops, now) {
        Ok(ops) => ops,
        Err(e) => {
            discard_snapshot(&frozen_dir);
            return Err(StartError::Store(e).into());
        }
    };

    Ok(UpdateOutcome {
        plan,
        ops,
        snapshot_dir: (!snapshot_rel.is_empty()).then_some(snapshot_rel),
    })
}

#[cfg(test)]
mod tests;
