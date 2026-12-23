//! The outbox dispatcher: takes the operations the store holds, runs them and records what
//! happened.
//!
//! One operation at a time, oldest first (the store decides which is due: its retry time has
//! come, the operation it follows is done, and for a Discord post the issues of its meeting
//! are settled). Each run goes through the same steps:
//!
//! 1. The operation is claimed (`running`). Nothing but the database is locked, and only for
//!    each call; the network and Git run without any lock held.
//! 2. For everything that goes to the repository the public-repository check is made again
//!    ([`crate::gate`]), whatever the plan said when the operation was queued.
//! 3. The operation is executed from its payload and the frozen snapshot.
//! 4. The outcome is stored: `done` with a result, back to `queued` with a backoff (or the
//!    server's `Retry-After`) for a transient failure, or `failed` for one that needs the
//!    user. Every text that is stored passes through [`Env::scrub`].
//!
//! **Offline.** A request that gets no answer pauses the other operations of that target
//! until the next tick, so a dead network costs one timeout per tick, not one per operation.
//! The paused targets are reported by [`Dispatcher::offline_targets`].
//!
//! **Crash recovery.** [`Dispatcher::recover`] puts operations left `running` by a crash back
//! to `queued`. Every operation is safe to run twice: the commit finds its folder in the
//! tip, an issue is searched by its marker first, a status change reads the state and the
//! comment markers, and a Discord post resumes after the messages that are out.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use cycle_store::publish::{
    AddFileRequest, GitAuth, MeetingJson, MeetingJsonUpdate, MeetingUpdated, NewFile,
    PublishErrorKind, PublishFile, PublishRequest, Pushing, TopicEdit, TopicEdited,
    UpdateMeetingRequest,
};
use cycle_store::{Correction, Cycle, DiscordMode, Draft, Repo};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use store::{
    ExternalRef, Failure, OpState, OutboxKind, OutboxOp, OutboxTarget, Publication, RefTarget,
    Store,
};

use crate::addr;
use crate::correction::{file_key, CorrectionPayload, ReportUpdatePayload};
use crate::discord::{self, Attachment, OutMessage, Pacing};
use crate::discord_bot::{self, DiscordBot, EditOutcome};
use crate::export::{self, Assignee, ExternalTask, TaskKey, TaskRecord, UpsertOutcome};
use crate::gate::{self, RepoVisibility};
use crate::github::{
    CorrectionSpec, Github, IssueSpec, StatusChanged, StatusSpec, Withdrawal, WRITE_PACING,
};
use crate::http::{HttpClient, HttpError};
use crate::notion::{self, Notion, NotionTasks};
use crate::plan::{
    apply_topics, issue_key, notion_ref_key, CommitPayload, DiscordBotPayload, DiscordPayload,
    GithubIdentity, IssuePayload, NotionPayload, StatusPayload, COMMIT_KEY, DISCORD_POST_REF_KEY,
};
use crate::update::status::UNSENT_TOPICS;
use crate::update::DiscordUpdatePayload;
use crate::webhook::Webhook;

/// How long a visibility answer is trusted.
const VISIBILITY_TTL_MS: i64 = 30_000;
/// The longest wait between two ticks.
pub const TICK_MS: i64 = 30_000;

/// The cycle repository an operation works on.
pub struct RepoContext {
    pub repo: Repo,
    pub cycle: Cycle,
    /// Where issues go; `None` for a repository that is not linked to GitHub.
    pub github: Option<GithubIdentity>,
    /// The address of the remote, when the repository has one (for the key that a
    /// confirmation is stored under, when the remote is not on GitHub).
    pub remote_url: Option<String>,
    pub has_remote: bool,
}

impl RepoContext {
    /// The key a confirmation of this repository is stored under; `None` for a repository
    /// without a remote, which nothing leaves.
    pub fn repo_key(&self) -> Option<String> {
        if !self.has_remote && self.github.is_none() {
            return None;
        }
        match &self.github {
            Some(g) => Some(addr::repo_key_of(g)),
            None => self
                .remote_url
                .as_deref()
                .and_then(addr::remote_key)
                .or_else(|| Some(store::repo_key("local", "unknown"))),
        }
    }
}

/// Everything the dispatcher needs from its surroundings; the application implements it with
/// the registered repositories and the credential store, tests with folders and fakes.
pub trait Env: Send + Sync {
    fn now_ms(&self) -> i64;
    /// The repository of a cycle.
    fn context(&self, cycle_id: &str) -> Result<RepoContext, String>;
    /// The GitHub token for the API at `api`.
    fn github_token(&self, api: &str) -> Option<String>;
    /// The webhook URL behind a `cred:` reference.
    fn webhook(&self, reference: &str) -> Option<String>;
    /// The global publish rules of the preferences: what a target does in every project that
    /// has no rule of its own for it.
    fn global_publish_rules(&self) -> crate::rules::GlobalPublishRules {
        crate::rules::GlobalPublishRules::default()
    }
    /// Cosine similarity threshold (0.50..=1.00) at or above which auto-matched voices count as confirmed.
    fn speaker_recognition_threshold(&self) -> f32 {
        0.75
    }
    /// The Notion integration token behind a `cred:` reference.
    fn notion_token(&self, _reference: &str) -> Option<String> {
        None
    }
    /// The Discord bot token behind a `cred:` reference.
    fn discord_bot_token(&self, _reference: &str) -> Option<String> {
        None
    }
    /// The Notion API base address; tests point it to `FakeNotion`.
    fn notion_api(&self) -> String {
        notion::DEFAULT_API.to_string()
    }
    /// The Discord API base address; tests point it to `FakeDiscordBot`.
    fn discord_api(&self) -> String {
        discord_bot::DEFAULT_API.to_string()
    }
    /// The folder the snapshot paths of the operations are relative to.
    fn snapshot_root(&self) -> PathBuf;
    /// An HTTP client with the timeouts of the application.
    fn client(&self) -> HttpClient {
        HttpClient::new()
    }
    /// `text` with every secret the application holds masked: applied to each error that is
    /// stored or logged.
    fn scrub(&self, text: &str) -> String;
    fn sleep(&self, duration: Duration) {
        std::thread::sleep(duration);
    }
    fn pacing(&self) -> Pacing {
        Pacing::default()
    }
    /// An operation changed state.
    fn outbox_changed(&self) {}
    /// Files of the cycle repository changed (a commit landed in the clone).
    fn repo_changed(&self, _cycle_id: &str) {}
    /// Right before each push of a commit (attempts count from 1). A seam for tests of a
    /// remote that changes under the publisher's feet; the application does nothing here.
    fn before_push(&self, _attempt: u32) {}
}

/// What one tick did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TickReport {
    pub done: usize,
    /// Operations that failed and will be tried again by themselves.
    pub retrying: usize,
    /// Operations that failed for good and wait for the user.
    pub failed: usize,
}

impl TickReport {
    pub fn ran(&self) -> usize {
        self.done + self.retrying + self.failed
    }
}

/// A failed attempt, before it is stored.
#[derive(Debug)]
struct OpError {
    failure: Failure,
    message: String,
    /// The host could not be reached.
    offline: bool,
}

impl OpError {
    fn permanent(message: impl Into<String>) -> Self {
        Self {
            failure: Failure::Permanent,
            message: message.into(),
            offline: false,
        }
    }

    fn transient(message: impl Into<String>) -> Self {
        Self {
            failure: Failure::Transient {
                retry_after_ms: None,
            },
            message: message.into(),
            offline: false,
        }
    }
}

impl From<HttpError> for OpError {
    fn from(e: HttpError) -> Self {
        Self {
            offline: e.is_offline(),
            failure: e.failure(),
            message: e.message,
        }
    }
}

impl From<store::StoreError> for OpError {
    fn from(e: store::StoreError) -> Self {
        Self::transient(format!("database: {e}"))
    }
}

type OpResult = Result<Value, OpError>;

/// What a Discord message is rendered from, read from a snapshot and the publication.
struct DiscordInputs {
    draft: Draft,
    /// Body of the cycle template, when the target names one.
    template: Option<String>,
    report_link: String,
    title: String,
    /// The detected people of the snapshot; empty when it has none.
    header_people: Vec<String>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// One side of a `topics.yaml` conflict, as the screens show it.
fn topic_version(t: &cycle_store::Topic) -> Value {
    json!({ "text": t.text, "status": t.status })
}

/// `targets.github.path`, the folder of the meetings in the repository; the publisher refuses a
/// value that is not a safe folder.
fn meetings_path(ctx: &RepoContext) -> &str {
    ctx.cycle
        .targets
        .github
        .as_ref()
        .map_or(cycle_store::cycle::DEFAULT_MEETINGS_PATH, |g| {
            g.path.as_str()
        })
}

/// The lines that link the issues that the operations of a meeting made (`Issues:` and a
/// list, safe to post), deduplicated by issue number (the latest title wins when an issue
/// was updated); empty when there are none yet. Used by both the real post and the preview.
pub fn issue_links_text(ops: &[OutboxOp]) -> String {
    issue_links_text_of(ops, None)
}

/// Like [`issue_links_text`], and with `only_items` only the issues of those task items (a
/// task removed from the meeting does not keep its link in an update).
pub fn issue_links_text_of(
    ops: &[OutboxOp],
    only_items: Option<&std::collections::HashSet<String>>,
) -> String {
    let mut seen: HashMap<u64, usize> = HashMap::new();
    let mut lines: Vec<String> = Vec::new();
    for op in ops
        .iter()
        .filter(|o| o.kind == OutboxKind::CreateIssue && o.state == OpState::Done)
    {
        if let Some(keep) = only_items {
            let item = serde_json::from_str::<Value>(&op.payload)
                .ok()
                .and_then(|v| v.get("item_id").and_then(Value::as_str).map(String::from));
            if !item.is_some_and(|id| keep.contains(&id)) {
                continue;
            }
        }
        let Some(result) = op
            .result
            .as_deref()
            .and_then(|r| serde_json::from_str::<Value>(r).ok())
        else {
            continue;
        };
        let (Some(number), Some(url)) = (
            result.get("number").and_then(Value::as_u64),
            result.get("url").and_then(Value::as_str),
        ) else {
            continue;
        };
        let title: String = result
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .replace(['[', ']', '\n', '\r'], " ");
        let title: String = title.chars().take(100).collect();
        let line = format!("- [#{number} {}]({url})", title.trim());
        if let Some(&idx) = seen.get(&number) {
            lines[idx] = line;
        } else {
            seen.insert(number, lines.len());
            lines.push(line);
        }
    }
    if lines.is_empty() {
        return String::new();
    }
    let text = format!("Issues:\n{}", lines.join("\n"));
    cycle_store::neutralise_mentions(&cycle_store::defuse_discord_mentions(&text))
}

/// Maps each task `item_id` to its latest `Done` GitHub issue reference (`number` and `url`)
/// from the meeting's outbox operations.
pub fn item_issue_refs(ops: &[OutboxOp]) -> HashMap<String, discord::IssueRef> {
    let mut map = HashMap::new();
    for op in ops
        .iter()
        .filter(|o| o.kind == OutboxKind::CreateIssue && o.state == OpState::Done)
    {
        let Some(item_id) = serde_json::from_str::<Value>(&op.payload)
            .ok()
            .and_then(|v| v.get("item_id").and_then(Value::as_str).map(String::from))
        else {
            continue;
        };
        let Some(result) = op
            .result
            .as_deref()
            .and_then(|r| serde_json::from_str::<Value>(r).ok())
        else {
            continue;
        };
        let (Some(number), Some(url)) = (
            result.get("number").and_then(Value::as_u64),
            result.get("url").and_then(Value::as_str),
        ) else {
            continue;
        };
        map.insert(
            item_id,
            discord::IssueRef {
                number,
                url: url.to_string(),
            },
        );
    }
    map
}

/// A failed Git publication as the outbox sees it: a transient one that is not just a remote
/// that kept changing means the remote could not be reached.
fn git_error(e: cycle_store::PublishError) -> OpError {
    OpError {
        offline: e.kind == PublishErrorKind::Transient && !e.message.contains("kept changing"),
        failure: match e.kind {
            PublishErrorKind::Transient => Failure::Transient {
                retry_after_ms: None,
            },
            PublishErrorKind::Permanent => Failure::Permanent,
        },
        message: e.message,
    }
}

fn payload<T: DeserializeOwned>(op: &OutboxOp) -> Result<T, OpError> {
    serde_json::from_str(&op.payload)
        .map_err(|e| OpError::permanent(format!("the operation cannot be read: {e}")))
}

/// A fingerprint of a token for the client caches: the caches keep one client per API
/// address and replace it when the token changes, so no raw token is a map key and a rotated
/// token does not leave the old client behind.
fn token_fingerprint(token: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    token.hash(&mut hasher);
    hasher.finish()
}

/// The pushes of an operation that change the status of topics, kept in its result before each
/// one goes out: whatever becomes of the attempt, what may have arrived stays known.
struct TopicPushes(Vec<Value>);

impl TopicPushes {
    fn of(op: &OutboxOp) -> Self {
        Self(
            op.result
                .as_deref()
                .and_then(|r| serde_json::from_str::<Value>(r).ok())
                .and_then(|v| v.get("pushes").and_then(Value::as_array).cloned())
                .unwrap_or_default(),
        )
    }

    fn record(&mut self, dispatcher: &Dispatcher, op: &OutboxOp, pushing: &Pushing) {
        if pushing.topics.is_empty() {
            return;
        }
        let topics: Vec<Value> = pushing
            .topics
            .iter()
            .map(|t| {
                json!({
                    "id": t.id,
                    "open": t.open,
                    "previous_closed_in": t.previous_closed_in,
                })
            })
            .collect();
        self.0
            .push(json!({ "commit": pushing.commit, "topics": topics }));
        let progress = json!({ "pushes": self.0 }).to_string();
        let now = dispatcher.env.now_ms();
        if let Err(e) = lock(&dispatcher.store).set_op_progress(op.id, &progress, now) {
            tracing::warn!(error = %e, "the record of a push was not stored");
        }
    }

    /// The topic changes of the pushes that arrived, and of `earlier` operations' commits
    /// (`(topic, open, commits)`) that did.
    fn landed(
        &self,
        ctx: &RepoContext,
        earlier: &[(&str, bool, &[String])],
    ) -> Result<Vec<Value>, OpError> {
        let mut out: Vec<Value> = Vec::new();
        for push in &self.0 {
            let commit = push
                .get("commit")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if cycle_store::publish::landed(&ctx.repo, commit).map_err(git_error)? {
                let topics = push.get("topics").and_then(Value::as_array);
                out.extend(topics.into_iter().flatten().cloned());
            }
        }
        for (id, open, commits) in earlier {
            if out.iter().any(|t| t["id"] == *id) {
                continue;
            }
            for commit in *commits {
                if cycle_store::publish::landed(&ctx.repo, commit).map_err(git_error)? {
                    out.push(json!({ "id": id, "open": open }));
                    break;
                }
            }
        }
        Ok(out)
    }
}

/// Runs the operations of the outbox.
pub struct Dispatcher {
    store: Arc<Mutex<Store>>,
    env: Arc<dyn Env>,
    /// Targets that could not be reached, with the time of the failure.
    offline: Mutex<HashMap<OutboxTarget, i64>>,
    github: Mutex<HashMap<String, (u64, Arc<Github>)>>,
    notion: Mutex<HashMap<String, (u64, Arc<Notion>)>>,
    discord_bot: Mutex<HashMap<String, (u64, Arc<DiscordBot>)>>,
    visibility: Mutex<HashMap<String, (i64, RepoVisibility)>>,
}

impl Dispatcher {
    pub fn new(store: Arc<Mutex<Store>>, env: Arc<dyn Env>) -> Self {
        Self {
            store,
            env,
            offline: Mutex::new(HashMap::new()),
            github: Mutex::new(HashMap::new()),
            notion: Mutex::new(HashMap::new()),
            discord_bot: Mutex::new(HashMap::new()),
            visibility: Mutex::new(HashMap::new()),
        }
    }

    fn with_store<T>(&self, f: impl FnOnce(&Store) -> store::Result<T>) -> Result<T, OpError> {
        Ok(f(&lock(&self.store))?)
    }

    /// Call once at start: what a crash left `running` is queued again. Returns the ids.
    pub fn recover(&self) -> store::Result<Vec<i64>> {
        let ids = lock(&self.store).reset_running_ops(self.env.now_ms())?;
        if !ids.is_empty() {
            tracing::warn!(
                count = ids.len(),
                "publishing operations resumed after a restart"
            );
            self.env.outbox_changed();
        }
        Ok(ids)
    }

    /// Targets that did not answer in the last tick that tried them.
    pub fn offline_targets(&self) -> Vec<OutboxTarget> {
        let mut v: Vec<_> = lock(&self.offline).keys().copied().collect();
        v.sort_by_key(|t| t.as_str());
        v
    }

    /// Forgets that a target was unreachable (the user asked to retry now).
    pub fn clear_offline(&self) {
        lock(&self.offline).clear();
    }

    /// When the next waiting operation is due, in milliseconds on the clock of [`Env`].
    pub fn next_due_ms(&self) -> Option<i64> {
        lock(&self.store).next_retry_unix_ms().ok().flatten()
    }

    /// Runs every operation that is due, then returns.
    pub fn tick(&self) -> TickReport {
        let mut report = TickReport::default();
        let mut skip: Vec<OutboxTarget> = Vec::new();
        loop {
            let now = self.env.now_ms();
            let claimed = lock(&self.store).claim_next_op(now, &skip);
            let op = match claimed {
                Ok(Some(op)) => op,
                Ok(None) => break,
                Err(e) => {
                    tracing::error!(error = %e, "the outbox cannot be read");
                    break;
                }
            };
            self.env.outbox_changed();
            let outcome = self.execute(&op);
            let now = self.env.now_ms();
            let stored = match outcome {
                Ok(result) => {
                    lock(&self.offline).remove(&op.target);
                    report.done += 1;
                    lock(&self.store).complete_op(op.id, &result.to_string(), now)
                }
                Err(e) => {
                    let message = self.env.scrub(&e.message);
                    if e.offline {
                        lock(&self.offline).insert(op.target, now);
                        skip.push(op.target);
                    }
                    tracing::warn!(op = %op.op_key, meeting = %op.meeting_id, error = %message, "publishing operation failed");
                    match lock(&self.store).fail_op(op.id, e.failure, &message, now) {
                        Ok(OpState::Queued) => {
                            report.retrying += 1;
                            Ok(())
                        }
                        Ok(_) => {
                            report.failed += 1;
                            Ok(())
                        }
                        Err(e) => Err(e),
                    }
                }
            };
            if let Err(e) = stored {
                tracing::error!(error = %e, op = op.id, "the outcome of an operation was not stored");
                break;
            }
            self.env.outbox_changed();
        }
        report
    }

    fn execute(&self, op: &OutboxOp) -> OpResult {
        match op.kind {
            OutboxKind::CommitMeeting => self.commit(op),
            OutboxKind::CreateIssue => self.create_issue(op),
            OutboxKind::SetIssueState => self.set_issue_state(op),
            OutboxKind::PostDiscord => self.post_discord(op),
            OutboxKind::CommitCorrection => self.commit_correction(op),
            OutboxKind::CommentCorrection => self.comment_correction(op),
            OutboxKind::ExportNotion => self.export_notion(op),
            OutboxKind::EditDiscord => self.edit_discord(op),
        }
    }

    // ----- shared pieces ------------------------------------------------------------------

    fn context(&self, cycle_id: &str) -> Result<RepoContext, OpError> {
        self.env.context(cycle_id).map_err(OpError::permanent)
    }

    fn github(&self, api: &str) -> Result<(Arc<Github>, String), OpError> {
        let token = self.env.github_token(api).unwrap_or_default();
        let fingerprint = token_fingerprint(&token);
        if let Some((fp, found)) = lock(&self.github).get(api) {
            if *fp == fingerprint {
                return Ok((found.clone(), token));
            }
        }
        let client = self.env.client();
        let github = Arc::new(Github::with_client(client, api, &token)?);
        lock(&self.github).insert(api.to_string(), (fingerprint, github.clone()));
        Ok((github, token))
    }

    fn notion(&self, token: &str) -> Result<Arc<Notion>, OpError> {
        let api = self.env.notion_api();
        let fingerprint = token_fingerprint(token);
        if let Some((fp, found)) = lock(&self.notion).get(&api) {
            if *fp == fingerprint {
                return Ok(found.clone());
            }
        }
        let client = self.env.client();
        let notion = Arc::new(Notion::with_client(client, &api, token)?);
        lock(&self.notion).insert(api, (fingerprint, notion.clone()));
        Ok(notion)
    }

    fn discord_bot(&self, token: &str) -> Result<Arc<DiscordBot>, OpError> {
        let api = self.env.discord_api();
        let fingerprint = token_fingerprint(token);
        if let Some((fp, found)) = lock(&self.discord_bot).get(&api) {
            if *fp == fingerprint {
                return Ok(found.clone());
            }
        }
        let client = self.env.client();
        let bot = Arc::new(DiscordBot::with_client(client, &api, token)?);
        lock(&self.discord_bot).insert(api, (fingerprint, bot.clone()));
        Ok(bot)
    }

    /// The public-repository check, made right before anything goes to the repository.
    fn gate(&self, ctx: &RepoContext) -> Result<(), OpError> {
        let Some(key) = ctx.repo_key() else {
            return Ok(());
        };
        let now = self.env.now_ms();
        let cached = lock(&self.visibility)
            .get(&key)
            .filter(|(at, _)| now - at < VISIBILITY_TTL_MS)
            .map(|(_, v)| *v);
        let visibility = match cached {
            Some(v) => v,
            None => {
                let (v, why) = match &ctx.github {
                    Some(g) => {
                        let (github, _) = self.github(&g.api)?;
                        gate::probe_with_error(&github, &g.repo)
                    }
                    None => (RepoVisibility::Unknown, None),
                };
                // An answer that is only missing because the network is down is not kept,
                // and not final: see below.
                let transient = why
                    .as_ref()
                    .is_some_and(|e| matches!(e.failure(), Failure::Transient { .. }));
                if !transient {
                    lock(&self.visibility).insert(key.clone(), (now, v));
                }
                if let (RepoVisibility::Unknown, Some(e), true) = (v, why, transient) {
                    let confirmed = self
                        .with_store(|s| s.get_repo_confirmation(&key))?
                        .is_some();
                    if !confirmed {
                        // Not a refusal: the repository may well be private. Wait for the
                        // network instead of asking the user about it.
                        let mut err = OpError::from(e);
                        err.message = format!(
                            "cannot check whether the repository is public yet: {}",
                            err.message
                        );
                        return Err(err);
                    }
                }
                v
            }
        };
        let confirmed = self
            .with_store(|s| s.get_repo_confirmation(&key))?
            .is_some();
        gate::require(visibility, confirmed).map_err(|e| OpError::permanent(e.to_string()))
    }

    fn publication(&self, op: &OutboxOp) -> Result<Option<store::Publication>, OpError> {
        self.with_store(|s| s.get_publication(&op.meeting_id))
    }

    // ----- commit ---------------------------------------------------------------------------

    fn commit(&self, op: &OutboxOp) -> OpResult {
        let p: CommitPayload = payload(op)?;
        let ctx = self.context(&p.cycle)?;
        let expects_remote = ctx.github.is_some() || ctx.remote_url.is_some();
        if expects_remote && !ctx.has_remote {
            return Err(OpError::permanent(
                "this project is linked to a remote repository, but its local Git folder has no remote configured; re-link the repository in Project Settings and retry",
            ));
        }
        self.gate(&ctx)?;
        let snapshot = self.env.snapshot_root().join(&p.snapshot);
        let mut files = Vec::new();
        for rel in &p.files {
            let path = snapshot.join(rel);
            if !path.is_file() {
                return Err(OpError::permanent(format!(
                    "the snapshot of the meeting lost {rel}: cancel the operation and publish again"
                )));
            }
            files.push(PublishFile {
                rel: rel.clone(),
                path,
            });
        }
        // topics.yaml is touched only when the meeting changes a topic.
        let topics = if p.topics_add.is_empty() && p.topics_set.is_empty() {
            None
        } else {
            let local = ctx
                .repo
                .load_topics(&p.cycle)
                .map_err(|e| OpError::permanent(format!("topics.yaml cannot be read: {e}")))?;
            Some(apply_topics(&local, &p.topics_add, &p.topics_set, &p.date))
        };
        let auth = self.git_auth(&ctx);
        let existing_folder = self.publication(op)?.and_then(|pub_row| pub_row.folder);
        let message = if existing_folder.is_some() {
            format!("Update meeting {}/{{folder}}", p.cycle)
        } else {
            format!("Add meeting {}/{{folder}}", p.cycle)
        };
        let base_path = meetings_path(&ctx);
        let request = PublishRequest {
            cycle_id: &p.cycle,
            base_path,
            date: &p.date,
            files: &files,
            topics: topics.as_deref(),
            message: &message,
            auth: auth.as_ref(),
            update_folder: existing_folder.as_deref(),
        };
        let mut pushes = TopicPushes::of(op);
        let published =
            cycle_store::publish::publish_meeting_tracked(&ctx.repo, &request, &mut |pushing| {
                pushes.record(self, op, pushing);
                self.env.before_push(pushing.attempt)
            })
            .map_err(git_error)?;
        if (expects_remote || ctx.has_remote) && !published.pushed {
            return Err(OpError::permanent(
                "the commit was not pushed to the remote repository",
            ));
        }

        let report_url = match (&ctx.github, published.pushed) {
            (Some(g), true) => Some(addr::report_url(
                &addr::web_base(&g.api),
                &g.repo.full_name(),
                &published.branch,
                base_path,
                &p.cycle,
                &published.folder,
            )),
            _ => None,
        };
        let now = self.env.now_ms();
        self.with_store(|s| {
            if let Some(mut row) = s.get_publication(&op.meeting_id)? {
                row.folder = Some(published.folder.clone());
                row.commit_sha = Some(published.commit.clone());
                row.report_url = report_url.clone();
                row.repo_key = ctx.repo_key();
                row.published_unix_ms = Some(now);
                s.put_publication(&row)?;
            }
            Ok(())
        })?;
        self.env.repo_changed(&p.cycle);
        let (local, behind) = match &published.local {
            cycle_store::LocalSync::Updated => ("updated", None),
            cycle_store::LocalSync::Behind(why) => ("behind", Some(why.clone())),
        };
        // Which topic changes are the application's: those of a push that arrived.
        let ours = pushes.landed(&ctx, &[])?;
        // The meeting was there already (a push arrived and its answer was lost): nothing of
        // this attempt was applied. A topic change asked for since then is still unsent.
        let unsent: Vec<&str> = p
            .topics_set
            .iter()
            .filter(|t| {
                let landed = ours.iter().rev().find(|o| o["id"] == t.id.as_str());
                published.already_published && landed.is_none_or(|o| o["open"] != t.open)
            })
            .map(|t| t.id.as_str())
            .collect();
        Ok(json!({
            "folder": published.folder,
            "commit": published.commit,
            "branch": published.branch,
            "pushed": published.pushed,
            "already_published": published.already_published,
            "attempts": published.attempts,
            "local": local,
            "local_note": behind,
            "report_url": report_url,
            "ours": ours,
            (UNSENT_TOPICS): unsent,
            "topics": published.topics.as_ref().map(|t| json!({
                "added": t.diff.added.len(),
                "changed": t.diff.changed.len(),
                "removed": t.diff.removed.len(),
                "conflicts": t.conflicts.iter().map(|c| c.id.clone()).collect::<Vec<_>>(),
                // Both versions, so the screen can show what the last write replaced.
                "conflict_details": t.conflicts.iter().map(|c| json!({
                    "id": c.id,
                    "theirs": c.theirs.as_ref().map(topic_version),
                    "ours": c.ours.as_ref().map(topic_version),
                })).collect::<Vec<_>>(),
            })),
        }))
    }

    // ----- issues ---------------------------------------------------------------------------

    fn repository_for_issues(
        &self,
        op: &OutboxOp,
        cycle: &str,
    ) -> Result<(RepoContext, GithubIdentity, Arc<Github>, Option<String>), OpError> {
        let ctx = self.context(cycle)?;
        let identity = ctx.github.clone().ok_or_else(|| {
            OpError::permanent("this repository is not linked to a GitHub repository")
        })?;
        self.gate(&ctx)?;
        let host = crate::github::api_host(&identity.api).unwrap_or_default();
        if self.env.github_token(&identity.api).is_none() {
            return Err(OpError::permanent(format!(
                "no GitHub token is stored for {host}: add it in the publishing settings, then retry"
            )));
        }
        let (github, _) = self.github(&identity.api)?;
        let report = self.publication(op)?.and_then(|p| p.report_url);
        Ok((ctx, identity, github, report))
    }

    fn create_issue(&self, op: &OutboxOp) -> OpResult {
        let p: IssuePayload = payload(op)?;
        let (ctx, identity, github, report_url) = self.repository_for_issues(op, &p.cycle)?;
        let transcript_url = p
            .anchor
            .as_ref()
            .and(report_url.as_deref())
            .and_then(addr::transcript_url);
        let spec = IssueSpec {
            cycle_id: p.cycle.clone(),
            meeting_id: op.meeting_id.clone(),
            item_id: p.item_id.clone(),
            title: p.title.clone(),
            assignee: p.assignee.clone(),
            assignees: p.assignees.clone(),
            due: p.due.clone(),
            meeting_date: p.date.clone(),
            report_url,
            transcript_url,
            transcript_anchor: p.anchor.clone(),
            time_ms: p.time_ms,
            quote: p.quote.clone(),
            details: p.details.clone(),
        };
        // Always look for the issue first: a crash or a lost answer may have created it. The
        // number of a created issue is kept as progress at once, so a retry fetches that issue
        // instead of relying on a list, which can trail the creation by seconds.
        let known = op
            .result
            .as_deref()
            .and_then(|r| serde_json::from_str::<Value>(r).ok())
            .and_then(|v| v.get("issue_number").and_then(Value::as_u64));
        // An update or republish has no progress of its own: the number comes from the
        // meeting's finished `issue:<item>` op, so the issue is fetched directly instead of
        // being searched for among all issues of the repository.
        let known = match known {
            Some(n) => Some(n),
            None => self
                .with_store(|s| s.get_op_by_key(&op.meeting_id, &issue_key(&p.item_id)))?
                .filter(|o| o.state == OpState::Done)
                .and_then(|o| o.result)
                .and_then(|r| serde_json::from_str::<Value>(&r).ok())
                .and_then(|v| v.get("number").and_then(Value::as_u64)),
        };
        let store = &self.store;
        let env = &self.env;
        let mut on_created = |number: u64| {
            let progress = json!({ "issue_number": number }).to_string();
            if let Err(e) = lock(store).set_op_progress(op.id, &progress, env.now_ms()) {
                tracing::warn!(error = %e, "the number of a created issue was not stored");
            }
        };
        // Same signal as the commit: the meeting already has a published folder.
        let is_republish = self
            .publication(op)?
            .is_some_and(|row| row.folder.is_some());
        let outcome = github.publish_issue_tracked_with_update(
            &identity.repo,
            &spec,
            true,
            known,
            is_republish,
            &mut on_created,
        )?;
        if let Ok(cache_path) = ctx.repo.issue_cache_path(&p.cycle) {
            let _guard = ctx.repo.lock();
            let mut cache = cycle_store::IssueCache::load(&cache_path);
            if cache.fetched_unix_ms.is_some() {
                // A retry or republish finds the existing issue and keeps its state on GitHub,
                // so an issue the cache knows as closed must stay closed. Only a freshly
                // created issue is certainly open.
                let known_closed = !outcome.created
                    && (cache.closed.contains(&outcome.number)
                        || cache.links.iter().any(|l| {
                            l.number == outcome.number
                                && l.meeting == op.meeting_id
                                && l.item == p.item_id
                                && !l.open
                        }));
                if known_closed {
                    if !cache.closed.contains(&outcome.number) {
                        cache.closed.push(outcome.number);
                    }
                } else {
                    cache.closed.retain(|&n| n != outcome.number);
                    if !cache.issues.iter().any(|i| i.number == outcome.number) {
                        cache.issues.push(cycle_store::OpenIssue {
                            number: outcome.number,
                            title: p.title.clone(),
                            assignee: outcome.assigned.clone(),
                            url: Some(outcome.url.clone()),
                        });
                    }
                }
                if let Some(link) = cache.links.iter_mut().find(|l| {
                    l.number == outcome.number && l.meeting == op.meeting_id && l.item == p.item_id
                }) {
                    link.open = !known_closed;
                } else {
                    cache.links.push(cycle_store::IssueLink {
                        number: outcome.number,
                        meeting: op.meeting_id.clone(),
                        item: p.item_id.clone(),
                        open: !known_closed,
                    });
                }
                if let Err(e) = cache.save(&cache_path) {
                    tracing::warn!(error = %e, "could not update local issue cache after create");
                }
            }
        }
        if outcome.created || is_republish {
            self.env.sleep(WRITE_PACING);
        }
        Ok(json!({
            "number": outcome.number,
            "url": outcome.url,
            "title": p.title,
            "created": outcome.created,
            "assigned": outcome.assigned,
            "assignee_dropped": outcome.assignee_dropped,
            "due": format!("{:?}", outcome.due),
        }))
    }

    fn set_issue_state(&self, op: &OutboxOp) -> OpResult {
        let p: StatusPayload = payload(op)?;
        let (ctx, identity, github, report_url) = self.repository_for_issues(op, &p.cycle)?;
        let transcript_url = p
            .anchor
            .as_ref()
            .and(report_url.as_deref())
            .and_then(addr::transcript_url);
        let spec = StatusSpec {
            meeting_id: op.meeting_id.clone(),
            proposal_id: p.proposal_id.clone(),
            open: p.open,
            reason: p.reason.clone(),
            quote: p.quote.clone(),
            meeting_date: p.date.clone(),
            report_url,
            transcript_url,
            transcript_anchor: p.anchor.clone(),
            time_ms: p.time_ms,
            withdrawal: p.withdrawn.then(|| Withdrawal {
                expected_closed_at: p.expected_closed_at.clone(),
            }),
        };
        // What an earlier attempt of this operation changed: kept so that a crash before the
        // comment neither changes the state twice nor forgets who changed it.
        let earlier = op
            .result
            .as_deref()
            .and_then(|r| serde_json::from_str::<Value>(r).ok())
            .filter(|v| v.get("changed").and_then(Value::as_bool) == Some(true))
            .map(|v| StatusChanged {
                closed_at: v.get("closed_at").and_then(Value::as_str).map(String::from),
            });
        if p.withdrawn && earlier.is_none() && self.changed_since(&ctx, &p)? {
            return Ok(json!({
                "number": p.number,
                "open": p.open,
                "changed": false,
                "commented": false,
                "skipped": "the issue was changed again after this meeting",
            }));
        }
        let store = &self.store;
        let env = &self.env;
        let mut on_changed = |change: &StatusChanged| {
            let mut progress = json!({ "changed": true });
            if !p.open {
                progress["closed_at"] = json!(change.closed_at);
            }
            if let Err(e) = lock(store).set_op_progress(op.id, &progress.to_string(), env.now_ms())
            {
                tracing::warn!(error = %e, "the change of an issue was not stored");
            }
        };
        let written = github.write_status(
            &identity.repo,
            p.number,
            &spec,
            earlier.as_ref(),
            &mut on_changed,
        )?;
        let (outcome, issue) = (written.outcome, written.issue);
        if let Ok(cache_path) = ctx.repo.issue_cache_path(&p.cycle) {
            let _guard = ctx.repo.lock();
            let mut cache = cycle_store::IssueCache::load(&cache_path);
            if cache.fetched_unix_ms.is_some() {
                if !written.open {
                    cache.issues.retain(|i| i.number != p.number);
                    if !cache.closed.contains(&p.number) {
                        cache.closed.push(p.number);
                    }
                    for link in &mut cache.links {
                        if link.number == p.number {
                            link.open = false;
                        }
                    }
                } else {
                    cache.closed.retain(|&n| n != p.number);
                    if !cache.issues.iter().any(|i| i.number == p.number) {
                        if let Some(open_issue) = issue {
                            cache.issues.push(open_issue);
                        }
                    }
                    for link in &mut cache.links {
                        if link.number == p.number {
                            link.open = true;
                        }
                    }
                }
                let _ = cache.save(&cache_path);
            }
        }
        if outcome.changed || outcome.commented {
            self.env.sleep(WRITE_PACING);
        }
        let mut result = json!({
            "number": p.number,
            "open": p.open,
            "changed": outcome.changed,
            "commented": outcome.commented,
        });
        if outcome.changed && !p.open {
            result["closed_at"] = json!(written.closed_at);
        }
        if written.foreign {
            result["skipped"] = json!("the issue was closed by somebody else since");
        }
        Ok(result)
    }

    /// Whether a newer status operation of somebody else exists for the issue of `p`, a
    /// change that takes an earlier one back.
    fn changed_since(&self, ctx: &RepoContext, p: &StatusPayload) -> Result<bool, OpError> {
        let Some(since) = p.since_op else {
            return Ok(false);
        };
        let Some(since) = self.with_store(|s| s.get_op(since))? else {
            return Ok(false);
        };
        let repo_key = ctx.repo_key();
        let ops = self.with_store(|s| {
            let mut out = Vec::new();
            for o in s.list_ops(None)? {
                let same_project = serde_json::from_str::<StatusPayload>(&o.payload)
                    .is_ok_and(|other| other.cycle == p.cycle);
                let same_repo = repo_key.is_some()
                    && s.get_publication(&o.meeting_id)?
                        .is_some_and(|row| row.repo_key == repo_key);
                if same_project || same_repo {
                    out.push(o);
                }
            }
            Ok(out)
        })?;
        let proposal = crate::update::status::proposal_of_key(&since.op_key).unwrap_or_default();
        Ok(crate::update::status::newer_status_op(
            &ops, &since, proposal, p.number,
        ))
    }

    // ----- corrections ----------------------------------------------------------------------

    /// Adds the correction as a new file to the meeting's folder in the repository.
    fn commit_correction(&self, op: &OutboxOp) -> OpResult {
        if crate::correction::is_report_update_key(&op.op_key) {
            return self.commit_report_update(op);
        }
        let p: CorrectionPayload = payload(op)?;
        let ctx = self.context(&p.cycle)?;
        let expects_remote = ctx.github.is_some() || ctx.remote_url.is_some();
        if expects_remote && !ctx.has_remote {
            return Err(OpError::permanent(
                "this project is linked to a remote repository, but its local Git folder has no remote configured; re-link the repository in Project Settings and retry",
            ));
        }
        self.gate(&ctx)?;
        let folder = self
            .publication(op)?
            .and_then(|row| row.folder)
            .ok_or_else(|| {
                OpError::permanent(
                    "the meeting is not in the repository yet: publish it first, then retry",
                )
            })?;
        let text = cycle_store::corrections::render_markdown(
            &p.cycle,
            &op.meeting_id,
            &p.meeting_date,
            &p.correction,
        )
        .ok_or_else(|| {
            OpError::permanent("the correction cannot be written: an id is not usable")
        })?;
        // Rendered next to the meeting, so what was published can be looked at afterwards.
        let out = self.env.snapshot_root().join(&p.out_dir);
        std::fs::create_dir_all(&out)
            .map_err(|e| OpError::permanent(format!("the correction cannot be written: {e}")))?;
        let path = out.join(format!("{}.md", p.correction.id));
        std::fs::write(&path, text.as_bytes())
            .map_err(|e| OpError::permanent(format!("the correction cannot be written: {e}")))?;
        let auth = self.git_auth(&ctx);
        let base_path = meetings_path(&ctx);
        let message = format!("Add a correction to meeting {}/{folder}", p.cycle);
        let request = AddFileRequest {
            cycle_id: &p.cycle,
            base_path,
            folder: &folder,
            stem: cycle_store::corrections::FILE_STEM,
            ext: cycle_store::corrections::FILE_EXT,
            path: &path,
            message: &message,
            auth: auth.as_ref(),
        };
        let added = cycle_store::publish::add_file_observed(&ctx.repo, &request, &mut |attempt| {
            self.env.before_push(attempt)
        })
        .map_err(git_error)?;
        if (expects_remote || ctx.has_remote) && !added.pushed {
            return Err(OpError::permanent(
                "the correction was not pushed to the remote repository",
            ));
        }
        let url = match (&ctx.github, added.pushed) {
            (Some(g), true) => Some(format!(
                "{}/{}/blob/{}/{}",
                addr::web_base(&g.api),
                g.repo.full_name(),
                added.branch,
                added.repo_path
            )),
            _ => None,
        };
        self.env.repo_changed(&p.cycle);
        let (local, note) = match &added.local {
            cycle_store::LocalSync::Updated => ("updated", None),
            cycle_store::LocalSync::Behind(why) => ("behind", Some(why.clone())),
        };
        Ok(json!({
            "file": added.file,
            "path": added.repo_path,
            "commit": added.commit,
            "branch": added.branch,
            "pushed": added.pushed,
            "already_published": added.already_published,
            "attempts": added.attempts,
            "local": local,
            "local_note": note,
            "url": url,
        }))
    }

    /// Brings a published meeting up to date in one commit. The edited report goes to its folder
    /// as a new file (`report-update.md`, `report-update-2.md`, ...): the report of the meeting
    /// is not replaced and nothing is cut. `meeting.json` is replaced by the one of the
    /// snapshot of the update, unless somebody edited it by hand.
    fn commit_report_update(&self, op: &OutboxOp) -> OpResult {
        let p: ReportUpdatePayload = payload(op)?;
        let ctx = self.context(&p.cycle)?;
        let expects_remote = ctx.github.is_some() || ctx.remote_url.is_some();
        if expects_remote && !ctx.has_remote {
            return Err(OpError::permanent(
                "this project is linked to a remote repository, but its local Git folder has no remote configured; re-link the repository in Project Settings and retry",
            ));
        }
        self.gate(&ctx)?;
        let pub_row = self.publication(op)?;
        let folder = pub_row
            .as_ref()
            .and_then(|row| row.folder.clone())
            .ok_or_else(|| {
                OpError::permanent(
                    "the meeting is not in the repository yet: publish it first, then retry",
                )
            })?;
        let report_url = pub_row.as_ref().and_then(|row| row.report_url.clone());
        let out = self.env.snapshot_root().join(&p.out_dir);
        std::fs::create_dir_all(&out).map_err(|e| {
            OpError::permanent(format!("the updated report cannot be written: {e}"))
        })?;
        // The name follows the number, so a text published again never lands on an older file.
        let stem = crate::correction::report_update_stem(p.seq);
        let path = out.join(format!("{stem}.md"));
        let title = p.title.as_deref().map(str::trim).filter(|t| !t.is_empty());
        if p.write_report {
            let file_content = match title {
                Some(t) => {
                    let heading = format!("# {t}");
                    let trimmed = p.report_markdown.trim_start();
                    let already_headed = trimmed.strip_prefix(&heading).is_some_and(|rest| {
                        rest.is_empty() || rest.starts_with('\n') || rest.starts_with("\r\n")
                    });
                    if already_headed {
                        p.report_markdown.clone()
                    } else {
                        let mline = p
                            .meeting_line
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(String::from)
                            .unwrap_or_else(|| {
                                format!(
                                    "{} - Meeting {} {}",
                                    ctx.cycle.name, p.cycle, p.meeting_date
                                )
                            });
                        let mline = cycle_store::neutralise_mentions(&mline);
                        let meta = match report_url
                            .as_deref()
                            .map(str::trim)
                            .filter(|u| !u.is_empty())
                        {
                            Some(url) => format!("Meeting: {mline}, report: {url}"),
                            None => format!("Meeting: {mline}"),
                        };
                        format!("{heading}\n\n{meta}\n\n{}", p.report_markdown)
                    }
                }
                None => p.report_markdown.clone(),
            };
            std::fs::write(&path, file_content.as_bytes()).map_err(|e| {
                OpError::permanent(format!("the updated report cannot be written: {e}"))
            })?;
        }
        let auth = self.git_auth(&ctx);
        let base_path = meetings_path(&ctx);
        let message = match title {
            Some(t) => t.to_string(),
            None => format!("Update the report of meeting {}/{folder}", p.cycle),
        };
        let data = if p.meeting_json {
            let data = p
                .snapshot
                .as_deref()
                .map(|s| self.env.snapshot_root().join(s).join("meeting.json"))
                .filter(|path| path.is_file())
                .ok_or_else(|| {
                    OpError::permanent(
                        "the snapshot of the update is gone: cancel the operation and update again",
                    )
                })?;
            let known = self.known_meeting_json(op, &p, pub_row.as_ref())?;
            Some((data, known))
        } else {
            None
        };
        let edits: Vec<TopicEdit> = p
            .topics
            .iter()
            .map(|t| TopicEdit {
                id: t.id.clone(),
                open: t.open,
                only_if_closed_in: t.only_if_closed_in.clone(),
                closed_in: t.closed_in.clone(),
                only_if_landed: t.only_if_landed.clone(),
            })
            .collect();
        let mut pushes = TopicPushes::of(op);
        let mut edited: Vec<TopicEdited> = Vec::new();
        let sent = match &data {
            // Without `meeting.json` this is the addition of one file, as it always was.
            None => {
                let request = AddFileRequest {
                    cycle_id: &p.cycle,
                    base_path,
                    folder: &folder,
                    stem: &stem,
                    ext: "md",
                    path: &path,
                    message: &message,
                    auth: auth.as_ref(),
                };
                let added =
                    cycle_store::publish::add_file_observed(&ctx.repo, &request, &mut |attempt| {
                        self.env.before_push(attempt)
                    })
                    .map_err(git_error)?;
                MeetingUpdated {
                    file: Some(added.file),
                    repo_path: Some(added.repo_path),
                    meeting_json: None,
                    commit: added.commit,
                    branch: added.branch,
                    remote: added.remote,
                    pushed: added.pushed,
                    already_published: added.already_published,
                    attempts: added.attempts,
                    local: added.local,
                }
            }
            Some((data, known)) => {
                let request = UpdateMeetingRequest {
                    cycle_id: &p.cycle,
                    base_path,
                    folder: &folder,
                    add: p.write_report.then_some(NewFile {
                        stem: &stem,
                        ext: "md",
                        path: &path,
                    }),
                    meeting_json: Some(MeetingJsonUpdate { path: data, known }),
                    message: &message,
                    auth: auth.as_ref(),
                };
                let (sent, done) = cycle_store::publish::update_meeting_with_topics(
                    &ctx.repo,
                    &request,
                    &edits,
                    &mut |pushing| {
                        pushes.record(self, op, pushing);
                        self.env.before_push(pushing.attempt)
                    },
                )
                .map_err(git_error)?;
                edited = done;
                sent
            }
        };
        if (expects_remote || ctx.has_remote) && !sent.pushed {
            return Err(OpError::permanent(
                "the updated report was not pushed to the remote repository",
            ));
        }
        if sent.meeting_json == Some(MeetingJson::KeptForeign) {
            tracing::warn!(
                op = %op.op_key,
                "meeting.json was changed outside the application and is left as it is"
            );
        }
        let url = match (&ctx.github, sent.pushed, &sent.repo_path) {
            (Some(g), true, Some(repo_path)) => Some(format!(
                "{}/{}/blob/{}/{repo_path}",
                addr::web_base(&g.api),
                g.repo.full_name(),
                sent.branch,
            )),
            _ => None,
        };
        self.env.repo_changed(&p.cycle);
        let (local, note) = match &sent.local {
            cycle_store::LocalSync::Updated => ("updated", None),
            cycle_store::LocalSync::Behind(why) => ("behind", Some(why.clone())),
        };
        let mut result = json!({
            "file": sent.file,
            "path": sent.repo_path,
            "commit": sent.commit,
            "branch": sent.branch,
            "pushed": sent.pushed,
            "already_published": sent.already_published,
            "attempts": sent.attempts,
            "local": local,
            "local_note": note,
            "url": url,
        });
        if let Some(state) = sent.meeting_json {
            result["meeting_json"] = json!(state.as_str());
        }
        if !p.topics.is_empty() || !pushes.0.is_empty() {
            let earlier: Vec<(&str, bool, &[String])> = p
                .topics
                .iter()
                .map(|t| (t.id.as_str(), t.open, t.earlier.as_slice()))
                .collect();
            result["ours"] = json!(pushes.landed(&ctx, &earlier)?);
        }
        if !edited.is_empty() {
            result["topic_changes"] = edited
                .iter()
                .map(|t| {
                    json!({
                        "id": t.id,
                        "outcome": t.outcome.as_str(),
                        "previous_closed_in": t.previous_closed_in,
                    })
                })
                .collect();
        }
        Ok(result)
    }

    /// Every `meeting.json` the application wrote, or may have written, to the folder of the
    /// meeting of `op`: the publication itself and the updates before this one, whatever their
    /// outcome. All of these snapshots are the application's own content, and a push may have
    /// arrived while its answer was lost.
    fn known_meeting_json(
        &self,
        op: &OutboxOp,
        p: &ReportUpdatePayload,
        publication: Option<&Publication>,
    ) -> Result<Vec<PathBuf>, OpError> {
        let mut snapshots: Vec<String> = publication
            .map(|row| row.snapshot_dir.clone())
            .into_iter()
            .collect();
        for other in self.with_store(|s| s.list_ops(Some(&op.meeting_id)))? {
            if other.op_key == COMMIT_KEY && other.state == OpState::Done {
                snapshots.extend(crate::update::op_snapshot(&other));
                continue;
            }
            if !crate::correction::is_report_update_key(&other.op_key) {
                continue;
            }
            let Ok(earlier) = serde_json::from_str::<ReportUpdatePayload>(&other.payload) else {
                continue;
            };
            if earlier.meeting_json && earlier.seq < p.seq {
                snapshots.extend(earlier.snapshot);
            }
        }
        let root = self.env.snapshot_root();
        Ok(snapshots
            .iter()
            .map(|s| root.join(s).join("meeting.json"))
            .collect())
    }

    /// The issue a correction is about: the one it names, or the issue made from its item.
    /// `Ok(None)` when there is none (the comment is skipped); an issue that is still being
    /// created is a transient failure.
    fn correction_issue(
        &self,
        op: &OutboxOp,
        correction: &cycle_store::Correction,
    ) -> Result<Option<u64>, OpError> {
        if let Some(n) = correction.issue_number() {
            return Ok(Some(n));
        }
        let Some(item) = &correction.item else {
            return Ok(None);
        };
        let made = self.with_store(|s| s.get_op_by_key(&op.meeting_id, &issue_key(item)))?;
        match made {
            Some(o) if o.state == OpState::Done => Ok(o
                .result
                .as_deref()
                .and_then(|r| serde_json::from_str::<Value>(r).ok())
                .and_then(|v| v.get("number").and_then(Value::as_u64))),
            Some(o) if matches!(o.state, OpState::Queued | OpState::Running) => Err(
                OpError::transient("the issue of the item is not created yet; waiting for it"),
            ),
            _ => Ok(None),
        }
    }

    /// Comments the correction on the issue it is about, once.
    fn comment_correction(&self, op: &OutboxOp) -> OpResult {
        let p: CorrectionPayload = payload(op)?;
        let Some(number) = self.correction_issue(op, &p.correction)? else {
            return Ok(json!({ "skipped": "no issue was made for this item" }));
        };
        let (_, identity, github, report_url) = self.repository_for_issues(op, &p.cycle)?;
        let file_url = self
            .with_store(|s| s.get_op_by_key(&op.meeting_id, &file_key(&p.correction.id)))?
            .and_then(|o| o.result)
            .and_then(|r| serde_json::from_str::<Value>(&r).ok())
            .and_then(|v| v.get("url").and_then(Value::as_str).map(String::from));
        let spec = CorrectionSpec {
            cycle_id: p.cycle.clone(),
            meeting_id: op.meeting_id.clone(),
            correction_id: p.correction.id.clone(),
            meeting_date: p.meeting_date.clone(),
            correction_date: p.correction.date.clone(),
            text: p.correction.text.clone(),
            report_url,
            file_url,
        };
        let commented = github.comment_correction(&identity.repo, number, &spec)?;
        if commented {
            self.env.sleep(WRITE_PACING);
        }
        Ok(json!({ "number": number, "commented": commented }))
    }

    fn git_auth(&self, ctx: &RepoContext) -> Option<GitAuth> {
        ctx.github.as_ref().and_then(|g| {
            let token = self.env.github_token(&g.api)?;
            Some(GitAuth {
                base_url: format!("{}/", addr::web_base(&g.api)),
                token,
            })
        })
    }

    // ----- notion ---------------------------------------------------------------------------

    fn export_notion(&self, op: &OutboxOp) -> OpResult {
        let p: NotionPayload = payload(op)?;
        let ctx = self.context(&p.cycle)?;
        let target = ctx
            .cycle
            .targets
            .notion
            .as_ref()
            .ok_or_else(|| OpError::permanent("this project has no Notion target"))?;
        let token = self.env.notion_token(&target.token).ok_or_else(|| {
            OpError::permanent(
                "no Notion token is stored for this project: add it in the publishing settings, then retry",
            )
        })?;
        let notion = self.notion(&token)?;
        let tasks = NotionTasks::prepare(
            &notion,
            &target.database,
            target.data_source.as_deref(),
            &target.properties,
        )?;
        let report_url = self.publication(op)?.and_then(|r| r.report_url);
        let transcript_url = p
            .anchor
            .as_ref()
            .and(report_url.as_deref())
            .and_then(addr::transcript_url);
        let assignees: Vec<Assignee> = if !p.assignee_names.is_empty() {
            p.assignee_names
                .iter()
                .enumerate()
                .map(|(idx, name)| Assignee {
                    participant_id: if idx == 0 {
                        p.assignee_id.clone().unwrap_or_default()
                    } else {
                        String::new()
                    },
                    name: name.clone(),
                    github: None,
                })
                .collect()
        } else if let Some(name) = &p.assignee_name {
            vec![Assignee {
                participant_id: p.assignee_id.clone().unwrap_or_default(),
                name: name.clone(),
                github: None,
            }]
        } else {
            Vec::new()
        };
        let assignee = assignees.first().cloned();
        let record = TaskRecord {
            key: TaskKey {
                cycle: p.cycle.clone(),
                meeting: op.meeting_id.clone(),
                item: p.item_id.clone(),
            },
            title: p.title.clone(),
            assignee,
            assignees,
            assign_everyone: p.assign_everyone,
            due: p.due.clone(),
            meeting_date: p.date.clone(),
            cycle_name: p.cycle_name.clone(),
            report_url,
            transcript_url,
            transcript_anchor: p.anchor.clone(),
            quote: p.quote.clone(),
            time_ms: p.time_ms,
        };
        let ref_key = notion_ref_key(&p.item_id);
        let known = self
            .with_store(|s| s.get_external_ref(&op.meeting_id, RefTarget::Notion, &ref_key))?
            .map(|r| r.external_id);
        let store = &self.store;
        let env = &self.env;
        let meeting_id = op.meeting_id.as_str();
        let ref_key_str = ref_key.as_str();
        let mut persist_ref = |task: &ExternalTask| {
            let row = ExternalRef {
                meeting_id: meeting_id.to_string(),
                target: RefTarget::Notion,
                ref_key: ref_key_str.to_string(),
                external_id: task.id.clone(),
                url: task.url.clone(),
                extra: "{}".to_string(),
                updated_unix_ms: env.now_ms(),
            };
            if let Err(e) = lock(store).put_external_ref(&row) {
                tracing::warn!(error = %e, "the Notion page reference was not stored");
            }
        };
        let upserted = export::upsert(&tasks, &record, known.as_deref(), true, &mut persist_ref)?;
        if let UpsertOutcome::Updated(task) = &upserted.outcome {
            persist_ref(task);
        }
        if matches!(
            upserted.outcome,
            UpsertOutcome::Created(_) | UpsertOutcome::Updated(_)
        ) {
            self.env.sleep(notion::WRITE_PACING);
        }
        let (page_id, url, created, updated, removed) = match &upserted.outcome {
            UpsertOutcome::Created(t) => (t.id.as_str(), t.url.as_deref(), true, false, false),
            UpsertOutcome::Updated(t) => (t.id.as_str(), t.url.as_deref(), false, true, false),
            UpsertOutcome::Unchanged(t) => (t.id.as_str(), t.url.as_deref(), false, false, false),
            UpsertOutcome::Removed { id } => (id.as_str(), None, false, false, true),
        };
        Ok(json!({
            "page_id": page_id,
            "url": url,
            "title": p.title,
            "created": created,
            "updated": updated,
            "removed": removed,
            "duplicates": upserted.duplicates,
        }))
    }

    // ----- discord --------------------------------------------------------------------------

    /// The lines that link the issues made for this meeting, deduplicated by issue number
    /// (keeping the latest title when an issue was updated).
    fn issue_links(&self, meeting_id: &str) -> Result<String, OpError> {
        self.issue_links_of(meeting_id, None)
    }

    /// Like [`Self::issue_links`], and with `only_items` only the issues of those task items
    /// (a task removed from the meeting does not keep its link in an update).
    fn issue_links_of(
        &self,
        meeting_id: &str,
        only_items: Option<&std::collections::HashSet<String>>,
    ) -> Result<String, OpError> {
        let ops = self.with_store(|s| s.list_ops(Some(meeting_id)))?;
        Ok(issue_links_text_of(&ops, only_items))
    }

    fn load_discord_inputs(
        &self,
        op: &OutboxOp,
        ctx: &RepoContext,
        cycle: &str,
        snapshot_rel: &str,
        template_name: Option<&str>,
    ) -> Result<DiscordInputs, OpError> {
        let snapshot = self.env.snapshot_root().join(snapshot_rel);
        let draft_text = std::fs::read_to_string(snapshot.join("meeting.json"))
            .map_err(|e| OpError::permanent(format!("the snapshot of the meeting is gone: {e}")))?;
        let draft = Draft::from_json_str(&draft_text)
            .map_err(|_| OpError::permanent("the snapshot of the meeting cannot be read"))?;
        let template = match template_name {
            Some(name) => Some(
                ctx.repo
                    .read_template(cycle, name)
                    .map_err(|e| {
                        OpError::permanent(format!("the Discord template cannot be read: {e}"))
                    })?
                    .body,
            ),
            None => None,
        };
        let report_link = self
            .publication(op)?
            .and_then(|r| r.report_url)
            .unwrap_or_default();
        let title = discord::meeting_title(&draft);
        Ok(DiscordInputs {
            header_people: crate::flow::read_people(&snapshot).unwrap_or_default(),
            draft,
            template,
            report_link,
            title,
        })
    }

    fn post_discord(&self, op: &OutboxOp) -> OpResult {
        let p: DiscordPayload = payload(op)?;
        if let Some(bot_cfg) = p.bot.clone() {
            return self.post_discord_bot(op, &p, &bot_cfg);
        }
        let ctx = self.context(&p.cycle)?;
        let value = self.env.webhook(&p.reference).ok_or_else(|| {
            OpError::permanent("no Discord webhook is stored for this project: add it in the publishing settings, then retry")
        })?;
        let hook = Webhook::parse(&value).map_err(|why| {
            OpError::permanent(format!("the stored webhook is not usable: {why}"))
        })?;
        let client = self
            .env
            .client()
            .with_secret(&hook.url())
            .with_secret(hook.token());

        let DiscordInputs {
            draft,
            template,
            report_link,
            title,
            header_people,
        } = self.load_discord_inputs(op, &ctx, &p.cycle, &p.snapshot, p.template.as_deref())?;
        let snapshot = self.env.snapshot_root().join(&p.snapshot);
        let links = self.issue_links(&op.meeting_id)?;
        let mut files = Vec::new();
        for rel in &p.files {
            if let Ok(bytes) = std::fs::read(snapshot.join(rel)) {
                let name = rel.rsplit('/').next().unwrap_or(rel);
                files.push(Attachment::new(name, bytes));
            }
        }
        if !discord::is_absolute_http_url(&report_link)
            && !files.iter().any(|f| f.filename == "report.md")
        {
            if let Ok(bytes) = std::fs::read(snapshot.join("report.md")) {
                files.push(Attachment::new("report.md", bytes));
            }
        }
        let report_attached = files.iter().any(|f| f.filename == "report.md");
        let (messages, skipped_files) = discord::meeting_messages(
            &discord::TextSpec {
                draft: &draft,
                participants: &ctx.cycle.participants,
                header_people: &header_people,
                template_body: template.as_deref(),
                title: &title,
                report_link: &report_link,
                issue_links: &links,
                report_attached,
            },
            false,
            files,
        )
        .map_err(|issues| {
            OpError::permanent(format!(
                "the Discord message cannot be rendered: {}",
                issues.first().map_or_else(String::new, ToString::to_string)
            ))
        })?;
        let start = op
            .result
            .as_deref()
            .and_then(|r| serde_json::from_str::<Value>(r).ok())
            .and_then(|v| v.get("sent_chunks").and_then(Value::as_u64))
            .unwrap_or(0) as usize;

        let store = &self.store;
        let env = &self.env;
        let mut on_sent = |count: usize, _id: &str| {
            let progress = json!({ "sent_chunks": count }).to_string();
            if let Err(e) = lock(store).set_op_progress(op.id, &progress, env.now_ms()) {
                tracing::warn!(error = %e, "the progress of a Discord post was not stored");
            }
        };
        let report = discord::send_messages(
            &client,
            &hook,
            &messages,
            start,
            &self.env.pacing(),
            &mut on_sent,
        )
        .map_err(|f| {
            let mut e = OpError::from(f.error);
            e.message = format!(
                "{} ({} of {} messages sent)",
                e.message,
                f.sent,
                messages.len()
            );
            e
        })?;
        Ok(json!({
            "sent_chunks": report.sent,
            "messages": messages.len(),
            "skipped_files": skipped_files,
        }))
    }

    fn post_discord_bot(
        &self,
        op: &OutboxOp,
        p: &DiscordPayload,
        bot_cfg: &DiscordBotPayload,
    ) -> OpResult {
        let ctx = self.context(&p.cycle)?;
        let token = self.env.discord_bot_token(&bot_cfg.token).ok_or_else(|| {
            OpError::permanent(
                "no Discord bot token is stored for this project: add it in the publishing settings, then retry",
            )
        })?;
        let bot = self.discord_bot(&token)?;
        let DiscordInputs {
            draft,
            template,
            report_link,
            title,
            header_people,
        } = self.load_discord_inputs(op, &ctx, &p.cycle, &p.snapshot, p.template.as_deref())?;
        let snapshot = self.env.snapshot_root().join(&p.snapshot);
        let links = self.issue_links(&op.meeting_id)?;
        let mut files = Vec::new();
        for rel in &p.files {
            if let Ok(bytes) = std::fs::read(snapshot.join(rel)) {
                let name = rel.rsplit('/').next().unwrap_or(rel);
                files.push(Attachment::new(name, bytes));
            }
        }
        if !discord::is_absolute_http_url(&report_link)
            && !files.iter().any(|f| f.filename == "report.md")
        {
            if let Ok(bytes) = std::fs::read(snapshot.join("report.md")) {
                files.push(Attachment::new("report.md", bytes));
            }
        }
        let report_attached = files.iter().any(|f| f.filename == "report.md");
        let (all_messages, skipped_files) = discord::meeting_messages(
            &discord::TextSpec {
                draft: &draft,
                participants: &ctx.cycle.participants,
                header_people: &header_people,
                template_body: template.as_deref(),
                title: &title,
                report_link: &report_link,
                issue_links: &links,
                report_attached,
            },
            bot_cfg.thread,
            files,
        )
        .map_err(|issues| {
            OpError::permanent(format!(
                "the Discord message cannot be rendered: {}",
                issues.first().map_or_else(String::new, ToString::to_string)
            ))
        })?;

        let existing_ref = self.with_store(|s| {
            s.get_external_ref(&op.meeting_id, RefTarget::Discord, DISCORD_POST_REF_KEY)
        })?;
        let mut post = existing_ref
            .as_ref()
            .and_then(|r| serde_json::from_str::<DiscordPostExtra>(&r.extra).ok())
            .filter(|e| e.channel_id == bot_cfg.channel)
            .unwrap_or_else(|| DiscordPostExtra {
                channel_id: bot_cfg.channel.clone(),
                thread_id: None,
                message_ids: Vec::new(),
            });
        let pacing = self.env.pacing();
        let total = all_messages.len();

        let persist = |post: &DiscordPostExtra| {
            let now = self.env.now_ms();
            if let Some(first_id) = post.message_ids.first() {
                let row = ExternalRef {
                    meeting_id: op.meeting_id.clone(),
                    target: RefTarget::Discord,
                    ref_key: DISCORD_POST_REF_KEY.to_string(),
                    external_id: first_id.clone(),
                    url: Some(format!(
                        "https://discord.com/channels/{}/{}/{first_id}",
                        bot_cfg.guild, post.channel_id
                    )),
                    extra: serde_json::to_string(post).unwrap_or_else(|_| "{}".to_string()),
                    updated_unix_ms: now,
                };
                if let Err(e) = lock(&self.store).put_external_ref(&row) {
                    tracing::warn!(error = %e, "the Discord post reference was not stored");
                }
            }
            let progress = json!({
                "sent_chunks": post.message_ids.len(),
                "channel_id": post.channel_id,
                "thread_id": post.thread_id,
                "message_ids": post.message_ids,
            })
            .to_string();
            if let Err(e) = lock(&self.store).set_op_progress(op.id, &progress, now) {
                tracing::warn!(error = %e, "the progress of a Discord bot post was not stored");
            }
        };

        let map_bot_err = |err: HttpError, sent: usize| -> OpError {
            let explained =
                bot.explain_denied(err, &bot_cfg.guild, &bot_cfg.channel, bot_cfg.thread);
            let mut e = OpError::from(explained);
            if sent > 0 && sent < total {
                e.message = format!("{} ({sent} of {total} messages sent)", e.message);
            }
            e
        };

        // 1. Summary message in the channel.
        if post.message_ids.is_empty() && !all_messages.is_empty() {
            let n = discord_bot::nonce(&op.meeting_id, &op.op_key, 0);
            let posted = bot
                .post_message(&bot_cfg.channel, &all_messages[0], &n, &pacing)
                .map_err(|e| map_bot_err(e, 0))?;
            post.message_ids.push(posted.id);
            persist(&post);
            if let Some(wait) = posted.wait {
                self.env.sleep(wait);
            }
        }

        // 2. Public thread under the summary message (handles 160004 as already created).
        if bot_cfg.thread && post.thread_id.is_none() {
            if let Some(first_id) = post.message_ids.first().cloned() {
                let tid = bot
                    .create_thread(&bot_cfg.channel, &first_id, &title, &pacing)
                    .map_err(|e| map_bot_err(e, post.message_ids.len()))?;
                post.thread_id = Some(tid);
                persist(&post);
            }
        }

        // 3. Remaining text chunks, issue links and screenshots in the thread (or channel).
        for (idx, message) in all_messages.iter().enumerate().skip(post.message_ids.len()) {
            let dest = post.thread_id.as_deref().unwrap_or(&bot_cfg.channel);
            let n = discord_bot::nonce(&op.meeting_id, &op.op_key, idx);
            let posted = bot
                .post_message(dest, message, &n, &pacing)
                .map_err(|e| map_bot_err(e, post.message_ids.len()))?;
            post.message_ids.push(posted.id);
            persist(&post);
            if let Some(wait) = posted.wait {
                self.env.sleep(wait);
            }
        }

        Ok(json!({
            "sent_chunks": post.message_ids.len(),
            "messages": total,
            "skipped_files": skipped_files,
            "channel_id": post.channel_id,
            "thread_id": post.thread_id,
            "message_ids": post.message_ids,
        }))
    }

    fn edit_discord(&self, op: &OutboxOp) -> OpResult {
        if crate::correction::is_discord_update_key(&op.op_key) {
            return self.post_discord_update(op);
        }
        let p: CorrectionPayload = payload(op)?;
        let ctx = self.context(&p.cycle)?;
        let Some(target) = ctx.cycle.targets.discord.as_ref() else {
            return Ok(json!({
                "edited": false,
                "replied": false,
                "skipped": "this project has no Discord target",
            }));
        };
        let Some(DiscordMode::Bot(bot_cfg)) = target.mode() else {
            return Ok(json!({
                "edited": false,
                "replied": false,
                "skipped": "Discord is not configured in bot mode",
            }));
        };
        let Some(post_ref) = self.with_store(|s| {
            s.get_external_ref(&op.meeting_id, RefTarget::Discord, DISCORD_POST_REF_KEY)
        })?
        else {
            return Ok(json!({
                "edited": false,
                "replied": false,
                "skipped": "no Discord post is recorded for this meeting",
            }));
        };
        let post: DiscordPostExtra =
            serde_json::from_str(&post_ref.extra).unwrap_or_else(|_| DiscordPostExtra {
                channel_id: bot_cfg.channel.clone(),
                thread_id: None,
                message_ids: vec![post_ref.external_id.clone()],
            });
        let channel_id = if post.channel_id.is_empty() {
            bot_cfg.channel.as_str()
        } else {
            post.channel_id.as_str()
        };
        let token = self.env.discord_bot_token(&bot_cfg.token).ok_or_else(|| {
            OpError::permanent(
                "no Discord bot token is stored for this project: add it in the publishing settings, then retry",
            )
        })?;
        let bot = self.discord_bot(&token)?;
        // The summary shows the newest version that went out: the snapshot of the latest sent
        // update when there is one, the published version otherwise.
        let snapshot_dir = match self.latest_sent_update_snapshot(&op.meeting_id)? {
            Some(dir) => dir,
            None => self
                .publication(op)?
                .map(|r| r.snapshot_dir)
                .ok_or_else(|| {
                    OpError::permanent(
                        "the publication snapshot of the meeting is missing: cannot re-render the Discord summary",
                    )
                })?,
        };
        let DiscordInputs {
            draft,
            template,
            report_link,
            title,
            header_people,
        } = self.load_discord_inputs(
            op,
            &ctx,
            &p.cycle,
            &snapshot_dir,
            target.template.as_deref(),
        )?;
        let links = if post.thread_id.is_some() {
            String::new()
        } else {
            self.issue_links(&op.meeting_id)?
        };
        let rendered = discord::render_text(&discord::TextSpec {
            draft: &draft,
            participants: &ctx.cycle.participants,
            header_people: &header_people,
            template_body: template.as_deref(),
            title: &title,
            report_link: &report_link,
            issue_links: &links,
            report_attached: false,
        })
        .map_err(|issues| {
            OpError::permanent(format!(
                "the Discord message cannot be rendered: {}",
                issues.first().map_or_else(String::new, ToString::to_string)
            ))
        })?;
        let base_summary = discord::split_content(rendered.trim(), discord::MAX_CONTENT_UNITS)
            .into_iter()
            .next()
            .unwrap_or_else(|| title.clone());

        let corrections = self.meeting_corrections_up_to(op, &p.correction)?;
        let edited_content = discord_bot::append_corrections(&base_summary, &corrections);
        let allowed_mentions = discord::allowed_mentions(&edited_content, &ctx.cycle.participants);
        let pacing = self.env.pacing();

        let already_edited = op
            .result
            .as_deref()
            .and_then(|r| serde_json::from_str::<Value>(r).ok())
            .and_then(|v| v.get("edited").and_then(Value::as_bool))
            .unwrap_or(false);
        if !already_edited {
            let outcome = bot
                .edit_message(
                    channel_id,
                    &post_ref.external_id,
                    &edited_content,
                    &allowed_mentions,
                    &pacing,
                )
                .map_err(|e| {
                    OpError::from(bot.explain_denied(e, &bot_cfg.guild, channel_id, bot_cfg.thread))
                })?;
            if outcome == EditOutcome::Deleted {
                return Ok(json!({
                    "edited": false,
                    "replied": false,
                    "skipped": "the Discord message was deleted",
                }));
            }
            let progress = json!({ "edited": true }).to_string();
            if let Err(e) = lock(&self.store).set_op_progress(op.id, &progress, self.env.now_ms()) {
                tracing::warn!(error = %e, "the progress of a Discord edit was not stored");
            }
        }

        if let Some(thread_id) = post.thread_id.as_deref() {
            let file_url = self
                .with_store(|s| s.get_op_by_key(&op.meeting_id, &file_key(&p.correction.id)))?
                .and_then(|o| o.result)
                .and_then(|r| serde_json::from_str::<Value>(&r).ok())
                .and_then(|v| v.get("url").and_then(Value::as_str).map(String::from));
            let reply_text =
                discord_bot::format_correction_reply(&p.correction, file_url.as_deref());
            let reply_msg = OutMessage {
                content: reply_text,
                allowed_mentions: json!({"parse": []}),
                embeds: Vec::new(),
                files: Vec::new(),
            };
            let reply_nonce = discord_bot::nonce(&op.meeting_id, &op.op_key, 0);
            let posted = bot
                .post_message(thread_id, &reply_msg, &reply_nonce, &pacing)
                .map_err(|e| {
                    OpError::from(bot.explain_denied(e, &bot_cfg.guild, channel_id, true))
                })?;
            Ok(json!({
                "edited": true,
                "replied": true,
                "thread_id": thread_id,
                "reply_message_id": posted.id,
            }))
        } else {
            Ok(json!({
                "edited": true,
                "replied": false,
            }))
        }
    }

    /// Sends a meeting update (`discord-update:<seq>`) to Discord:
    /// - webhook mode: posts `**<title>**\n<meeting line>\n\n<rendered>` with `sent_chunks` progress
    ///   so retries resume without duplicating already-posted chunks.
    /// - bot mode: posts the same update message in the thread if one exists, else in the channel
    ///   (idempotent via nonce); when `edit_on_correction` is enabled, also edits the original
    ///   summary message to the new render (skipping cleanly if the message was deleted).
    fn post_discord_update(&self, op: &OutboxOp) -> OpResult {
        let p: DiscordUpdatePayload = payload(op)?;
        let ctx = self.context(&p.cycle)?;
        let Some(target) = ctx.cycle.targets.discord.as_ref() else {
            return Ok(json!({
                "skipped": "this project has no Discord target",
            }));
        };
        let DiscordInputs {
            draft,
            template,
            report_link: pub_report_link,
            title: default_title,
            header_people,
        } = self.load_discord_inputs(op, &ctx, &p.cycle, &p.snapshot, p.template.as_deref())?;
        let all_ops = self.with_store(|s| s.list_ops(Some(&op.meeting_id)))?;
        let task_ids: std::collections::HashSet<String> = draft
            .items
            .iter()
            .filter(|i| i.item_type == cycle_store::ItemType::Task)
            .map(|i| i.id.clone())
            .collect();
        let links = issue_links_text_of(&all_ops, Some(&task_ids));
        // The text is fixed on the first attempt and stored with the progress: a retry sends
        // exactly the same text, so resuming at `sent_chunks` can never misalign the chunks.
        let stored_text = op
            .result
            .as_deref()
            .and_then(|r| serde_json::from_str::<Value>(r).ok())
            .and_then(|v| v.get("text").and_then(Value::as_str).map(String::from));
        let first_attempt = stored_text.is_none();
        let update_text = match stored_text {
            Some(text) => text,
            None => {
                let update_report_url = all_ops
                    .iter()
                    .find(|o| {
                        o.op_key == crate::correction::report_update_key(p.seq)
                            && o.state == OpState::Done
                    })
                    .and_then(|o| o.result.as_deref())
                    .and_then(|r| serde_json::from_str::<Value>(r).ok())
                    .and_then(|v| {
                        v.get("url")
                            .and_then(Value::as_str)
                            .filter(|u| !u.trim().is_empty())
                            .map(String::from)
                    });
                let report_link = update_report_url.unwrap_or_else(|| pub_report_link.clone());
                let mline = p
                    .meeting_line
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from)
                    .unwrap_or_else(|| crate::update::meeting_line(&ctx.cycle, &draft));
                let baseline_draft = match p.baseline_snapshot.as_deref().filter(|s| !s.is_empty())
                {
                    Some(rel) => {
                        let path = self.env.snapshot_root().join(rel).join("meeting.json");
                        match std::fs::read_to_string(&path)
                            .ok()
                            .and_then(|t| Draft::from_json_str(&t).ok())
                        {
                            Some(d) => Some(d),
                            None => {
                                tracing::warn!(
                                    meeting = %op.meeting_id,
                                    snapshot = %rel,
                                    "baseline snapshot for Discord update is missing; falling back to current summary"
                                );
                                None
                            }
                        }
                    }
                    None => {
                        tracing::warn!(
                            meeting = %op.meeting_id,
                            "Discord update payload has no baseline_snapshot; falling back to current summary"
                        );
                        None
                    }
                };
                if let Some(baseline) = baseline_draft {
                    let item_issues = item_issue_refs(&all_ops);
                    discord::render_update_changelog(&discord::UpdateChangelogSpec {
                        baseline: &baseline,
                        current: &draft,
                        participants: &ctx.cycle.participants,
                        title: &p.title,
                        meeting_line: &mline,
                        item_issues: &item_issues,
                        report_changed: p.report_changed,
                        report_link: &report_link,
                    })
                } else {
                    let safe_title = cycle_store::neutralise_mentions(
                        &cycle_store::defuse_discord_mentions(&p.title),
                    );
                    let safe_mline = cycle_store::neutralise_mentions(
                        &cycle_store::defuse_discord_mentions(&mline),
                    );
                    let rendered = discord::render_text(&discord::TextSpec {
                        draft: &draft,
                        participants: &ctx.cycle.participants,
                        header_people: &header_people,
                        template_body: template.as_deref(),
                        title: &default_title,
                        report_link: &report_link,
                        issue_links: &links,
                        report_attached: false,
                    })
                    .map_err(|issues| {
                        OpError::permanent(format!(
                            "the Discord message cannot be rendered: {}",
                            issues.first().map_or_else(String::new, ToString::to_string)
                        ))
                    })?;
                    let mut text = format!(
                        "**{}**\n{}\n\n{}",
                        safe_title.trim(),
                        safe_mline.trim(),
                        rendered.trim()
                    );
                    if discord::is_absolute_http_url(&report_link) && !text.contains(&report_link) {
                        let label = if draft.language == cycle_store::Language::Pl {
                            "Zaktualizowany raport"
                        } else {
                            "Updated report"
                        };
                        text.push_str(&format!("\n\n[{label}]({report_link})"));
                    }
                    text
                }
            }
        };
        // An earlier update of this meeting that was cancelled after posting part of this very
        // text (it was superseded by this one): continue after what is already out.
        let adopted = if first_attempt {
            self.earlier_partial_progress(op, &update_text)?
        } else {
            None
        };
        // An update never pings anybody again (the people were told when the meeting was
        // published), as with the correction replies: no participant is allowed to be mentioned.
        let no_participants: &[cycle_store::Participant] = &[];

        match target.mode() {
            Some(DiscordMode::Webhook(webhook_ref)) => {
                let value = self.env.webhook(webhook_ref).ok_or_else(|| {
                    OpError::permanent(
                        "no Discord webhook is stored for this project: add it in the publishing settings, then retry",
                    )
                })?;
                let hook = Webhook::parse(&value).map_err(|why| {
                    OpError::permanent(format!("the stored webhook is not usable: {why}"))
                })?;
                let client = self
                    .env
                    .client()
                    .with_secret(&hook.url())
                    .with_secret(hook.token());
                let plan =
                    discord::build_plan(&update_text, Vec::new(), Vec::new(), no_participants);
                let sent_of = |v: &Value| v.get("sent_chunks").and_then(Value::as_u64).unwrap_or(0);
                let start = if first_attempt {
                    adopted.as_ref().map_or(0, sent_of) as usize
                } else {
                    op.result
                        .as_deref()
                        .and_then(|r| serde_json::from_str::<Value>(r).ok())
                        .map_or(0, |v| sent_of(&v)) as usize
                };
                if first_attempt {
                    let progress = json!({ "sent_chunks": start, "text": update_text }).to_string();
                    self.with_store(|s| s.set_op_progress(op.id, &progress, self.env.now_ms()))?;
                }
                let store = &self.store;
                let env = &self.env;
                let mut on_sent = |count: usize, _id: &str| {
                    let progress = json!({ "sent_chunks": count, "text": update_text }).to_string();
                    if let Err(e) = lock(store).set_op_progress(op.id, &progress, env.now_ms()) {
                        tracing::warn!(error = %e, "the progress of a Discord update was not stored");
                    }
                };
                let report = discord::send_messages(
                    &client,
                    &hook,
                    &plan.messages,
                    start,
                    &self.env.pacing(),
                    &mut on_sent,
                )
                .map_err(|f| {
                    let mut e = OpError::from(f.error);
                    e.message = format!(
                        "{} ({} of {} messages sent)",
                        e.message,
                        f.sent,
                        plan.messages.len()
                    );
                    e
                })?;
                Ok(json!({
                    "sent_chunks": report.sent,
                    "messages": plan.messages.len(),
                }))
            }
            Some(DiscordMode::Bot(bot_cfg)) => {
                let token = self.env.discord_bot_token(&bot_cfg.token).ok_or_else(|| {
                    OpError::permanent(
                        "no Discord bot token is stored for this project: add it in the publishing settings, then retry",
                    )
                })?;
                let bot = self.discord_bot(&token)?;
                let post_ref = self.with_store(|s| {
                    s.get_external_ref(&op.meeting_id, RefTarget::Discord, DISCORD_POST_REF_KEY)
                })?;
                let post: Option<DiscordPostExtra> = post_ref.as_ref().map(|r| {
                    serde_json::from_str(&r.extra).unwrap_or_else(|_| DiscordPostExtra {
                        channel_id: bot_cfg.channel.clone(),
                        thread_id: None,
                        message_ids: vec![r.external_id.clone()],
                    })
                });
                let channel_id = post
                    .as_ref()
                    .map(|pe| pe.channel_id.as_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or(bot_cfg.channel.as_str());
                let thread_id = post.as_ref().and_then(|pe| pe.thread_id.as_deref());
                let dest = thread_id.unwrap_or(channel_id);
                let plan =
                    discord::build_plan(&update_text, Vec::new(), Vec::new(), no_participants);
                let prev = if first_attempt {
                    adopted.clone()
                } else {
                    op.result
                        .as_deref()
                        .and_then(|r| serde_json::from_str::<Value>(r).ok())
                };
                if first_attempt {
                    let ids = prev
                        .as_ref()
                        .and_then(|v| v.get("message_ids").cloned())
                        .unwrap_or_else(|| json!([]));
                    let sent = ids.as_array().map_or(0, Vec::len);
                    let progress = json!({
                        "sent_chunks": sent,
                        "edited": false,
                        "message_ids": ids,
                        "text": update_text,
                    })
                    .to_string();
                    self.with_store(|s| s.set_op_progress(op.id, &progress, self.env.now_ms()))?;
                }
                let pacing = self.env.pacing();
                let mut message_ids: Vec<String> = prev
                    .as_ref()
                    .and_then(|v| v.get("message_ids").and_then(Value::as_array))
                    .map(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .map(String::from)
                            .collect()
                    })
                    .unwrap_or_default();
                let mut edited = !first_attempt
                    && prev
                        .as_ref()
                        .and_then(|v| v.get("edited").and_then(Value::as_bool))
                        .unwrap_or(false);
                let total = plan.messages.len();
                for (idx, msg) in plan.messages.iter().enumerate().skip(message_ids.len()) {
                    let n = discord_bot::nonce(&op.meeting_id, &op.op_key, idx);
                    let posted = bot.post_message(dest, msg, &n, &pacing).map_err(|err| {
                        let explained = bot.explain_denied(
                            err,
                            &bot_cfg.guild,
                            channel_id,
                            thread_id.is_some(),
                        );
                        let mut e = OpError::from(explained);
                        let sent = message_ids.len();
                        if sent > 0 && sent < total {
                            e.message = format!("{} ({sent} of {total} messages sent)", e.message);
                        }
                        e
                    })?;
                    message_ids.push(posted.id);
                    let progress = json!({
                        "sent_chunks": message_ids.len(),
                        "edited": edited,
                        "message_ids": message_ids,
                        "text": update_text,
                    })
                    .to_string();
                    if let Err(e) =
                        lock(&self.store).set_op_progress(op.id, &progress, self.env.now_ms())
                    {
                        tracing::warn!(error = %e, "the progress of a Discord bot update was not stored");
                    }
                    if let Some(wait) = posted.wait {
                        self.env.sleep(wait);
                    }
                }

                let mut deleted = false;
                let mut summary_chunks = 0usize;
                if bot_cfg.edit_on_correction && !edited {
                    if let Some(post_ref) = post_ref.as_ref() {
                        let summary_links = if thread_id.is_some() { "" } else { &links };
                        let summary_rendered = discord::render_text(&discord::TextSpec {
                            draft: &draft,
                            participants: &ctx.cycle.participants,
                            header_people: &header_people,
                            template_body: template.as_deref(),
                            title: &default_title,
                            // The summary is the message of the published report.
                            report_link: &pub_report_link,
                            issue_links: summary_links,
                            report_attached: false,
                        })
                        .map_err(|issues| {
                            OpError::permanent(format!(
                                "the Discord message cannot be rendered: {}",
                                issues.first().map_or_else(String::new, ToString::to_string)
                            ))
                        })?;
                        // Only the first message of a split summary is edited (as for a correction);
                        // the number of chunks is recorded in the result.
                        let chunks = discord::split_content(
                            summary_rendered.trim(),
                            discord::MAX_CONTENT_UNITS,
                        );
                        summary_chunks = chunks.len();
                        let base_summary = chunks
                            .into_iter()
                            .next()
                            .unwrap_or_else(|| default_title.clone());
                        // The corrections of the meeting queued so far stay on the summary.
                        let corrections = self.corrections_queued_up_to(op)?;
                        let new_summary =
                            discord_bot::append_corrections(&base_summary, &corrections);
                        let allowed_mentions =
                            discord::allowed_mentions(&new_summary, no_participants);
                        let outcome = bot
                            .edit_message(
                                channel_id,
                                &post_ref.external_id,
                                &new_summary,
                                &allowed_mentions,
                                &pacing,
                            )
                            .map_err(|e| {
                                OpError::from(bot.explain_denied(
                                    e,
                                    &bot_cfg.guild,
                                    channel_id,
                                    bot_cfg.thread,
                                ))
                            })?;
                        match outcome {
                            EditOutcome::Edited => edited = true,
                            EditOutcome::Deleted => deleted = true,
                        }
                    }
                }
                Ok(json!({
                    "sent_chunks": message_ids.len(),
                    "messages": total,
                    "dest": dest,
                    "thread_id": thread_id,
                    "edited": edited,
                    "deleted": deleted,
                    "summary_chunks": summary_chunks,
                    "message_ids": message_ids,
                }))
            }
            None => Ok(json!({
                "skipped": "Discord target is not configured",
            })),
        }
    }

    /// The progress (with the stored text) of the newest cancelled `discord-update:<n>` operation
    /// that posted part of exactly `text`, if any.
    fn earlier_partial_progress(
        &self,
        op: &OutboxOp,
        text: &str,
    ) -> Result<Option<Value>, OpError> {
        let ops = self.with_store(|s| s.list_ops(Some(&op.meeting_id)))?;
        Ok(ops
            .iter()
            .filter(|o| {
                o.id < op.id
                    && o.state == OpState::Cancelled
                    && crate::correction::is_discord_update_key(&o.op_key)
            })
            .filter_map(|o| {
                o.result
                    .as_deref()
                    .and_then(|r| serde_json::from_str::<Value>(r).ok())
            })
            .rfind(|v| {
                v.get("text").and_then(Value::as_str) == Some(text)
                    && (v.get("sent_chunks").and_then(Value::as_u64).unwrap_or(0) > 0
                        || v.get("message_ids")
                            .and_then(Value::as_array)
                            .is_some_and(|a| !a.is_empty()))
            }))
    }

    /// Snapshot folder of the newest `discord-update:<n>` operation that is done, if any.
    fn latest_sent_update_snapshot(&self, meeting_id: &str) -> Result<Option<String>, OpError> {
        let ops = self.with_store(|s| s.list_ops(Some(meeting_id)))?;
        Ok(ops
            .iter()
            .filter(|o| {
                o.state == OpState::Done && crate::correction::is_discord_update_key(&o.op_key)
            })
            .max_by_key(|o| o.id)
            .and_then(crate::update::op_snapshot))
    }

    /// All non-cancelled corrections of the meeting queued up to `op`, plus `current`,
    /// deduplicated by correction id in creation order.
    fn meeting_corrections_up_to(
        &self,
        op: &OutboxOp,
        current: &Correction,
    ) -> Result<Vec<Correction>, OpError> {
        let mut out = self.corrections_queued_up_to(op)?;
        if !out.iter().any(|c| c.id == current.id) {
            out.push(current.clone());
        }
        Ok(out)
    }

    /// The non-cancelled corrections of the meeting queued up to `op`, in creation order.
    fn corrections_queued_up_to(&self, op: &OutboxOp) -> Result<Vec<Correction>, OpError> {
        let ops = self.with_store(|s| s.list_ops(Some(&op.meeting_id)))?;
        let mut out: Vec<Correction> = Vec::new();
        for o in ops.iter().filter(|o| {
            o.id <= op.id
                && o.state != OpState::Cancelled
                && !crate::correction::is_update_key(&o.op_key)
                && matches!(
                    o.kind,
                    OutboxKind::EditDiscord | OutboxKind::CommitCorrection
                )
        }) {
            if let Ok(cp) = serde_json::from_str::<CorrectionPayload>(&o.payload) {
                if !out.iter().any(|c| c.id == cp.correction.id) {
                    out.push(cp.correction);
                }
            }
        }
        Ok(out)
    }
}

/// Stored in `external_refs.extra` for `(RefTarget::Discord, "post")`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct DiscordPostExtra {
    channel_id: String,
    #[serde(default)]
    thread_id: Option<String>,
    #[serde(default)]
    message_ids: Vec<String>,
}

#[cfg(test)]
mod tests;
