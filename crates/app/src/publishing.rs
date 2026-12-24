//! Publishing, glued to the application: the environment the dispatcher runs in (registered
//! repositories, the credential store, the recordings folder), the background thread, and
//! the operations behind the publish commands. Free of Tauri: the commands in
//! `publish_commands.rs` are thin wrappers, and the events go through a callback.
//!
//! What publishing does, in short: the user presses Publish (or a cycle's `auto` rule fires
//! when a draft is complete); the draft, its report and transcript are frozen into a
//! snapshot; the plan (`publishers::plan`) becomes operations in the outbox; the dispatcher
//! thread runs them, retries what failed for a reason that passes, and tells the UI after
//! every change. See `publishers/src/outbox.rs` for the rules of running them.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, Weak};
use std::time::Duration;

use cycle_store::issues::IssueCache;
use cycle_store::time::{format_utc_date, now_unix_ms};
use cycle_store::{Decision, Draft, ProposedStatus, Variant};
use knowledge::sources::Protected;
use publishers::flow::{self, Prepared, StartError, VisibilityCache};
use publishers::gate::RepoVisibility;
use publishers::http::HttpClient;
use publishers::outbox::{Dispatcher, Env, RepoContext, TICK_MS};
use publishers::plan::{GithubIdentity, PlanSummary, PublishPlan};
use publishers::rules::{PublishTarget, Trigger};
use queue::draft::DraftFiles;
use queue::transcript::{self, TranscriptFiles, TranscriptView};
use serde::Serialize;
use serde_json::Value;
use store::{OpState, OutboxKind, OutboxOp, OutboxTarget, Store};

use crate::cycles::{self, Located};
use crate::draft_commands::{draft_error, ensure_draft_idle, ReportPeople};
use crate::ipc::{IpcError, IpcResult};
use crate::publish_secrets::{github_identity, scrub};
use crate::secrets::{self, SecretStore};
use crate::settings::CycleRepoSetting;

/// Event with the whole state of the outbox, after every change.
pub const EVENT_OUTBOX: &str = "outbox-changed";

// ----- the environment ------------------------------------------------------------------------

/// What the environment tells the application.
pub enum Notice {
    /// An operation changed state.
    Outbox,
    /// Files of this cycle changed in the clone.
    Cycle(String),
}

type Repos = Box<dyn Fn() -> Vec<CycleRepoSetting> + Send + Sync>;
type GlobalRules = Box<dyn Fn() -> publishers::rules::GlobalPublishRules + Send + Sync>;
type Notify = Box<dyn Fn(Notice) + Send + Sync>;

/// The [`Env`] of the application.
pub struct AppEnv {
    repos: Repos,
    root: Box<dyn Fn() -> PathBuf + Send + Sync>,
    secrets: Arc<dyn SecretStore + Send + Sync>,
    global_rules: Option<GlobalRules>,
    speaker_threshold: Option<Box<dyn Fn() -> f32 + Send + Sync>>,
    notify: OnceLock<Notify>,
    notion_api: String,
    discord_api: String,
}

impl AppEnv {
    pub fn new(
        repos: impl Fn() -> Vec<CycleRepoSetting> + Send + Sync + 'static,
        root: impl Fn() -> PathBuf + Send + Sync + 'static,
        secrets: Arc<dyn SecretStore + Send + Sync>,
    ) -> Self {
        Self {
            repos: Box::new(repos),
            root: Box::new(root),
            secrets,
            global_rules: None,
            speaker_threshold: None,
            notify: OnceLock::new(),
            notion_api: publishers::notion::DEFAULT_API.to_string(),
            discord_api: publishers::discord_bot::DEFAULT_API.to_string(),
        }
    }

    /// Where the global publish rules of the preferences are read from (defaults without it).
    pub fn with_global_rules(
        mut self,
        rules: impl Fn() -> publishers::rules::GlobalPublishRules + Send + Sync + 'static,
    ) -> Self {
        self.global_rules = Some(Box::new(rules));
        self
    }

    /// Where the speaker recognition threshold is read from (defaults to 0.75 without it).
    pub fn with_speaker_threshold(
        mut self,
        threshold: impl Fn() -> f32 + Send + Sync + 'static,
    ) -> Self {
        self.speaker_threshold = Some(Box::new(threshold));
        self
    }

    #[cfg(test)]
    pub fn with_notion_api(mut self, api: impl Into<String>) -> Self {
        self.notion_api = api.into();
        self
    }

    #[cfg(test)]
    pub fn with_discord_api(mut self, api: impl Into<String>) -> Self {
        self.discord_api = api.into();
        self
    }

    /// Where notices go; set once.
    pub fn set_notify(&self, notify: impl Fn(Notice) + Send + Sync + 'static) {
        let _ = self.notify.set(Box::new(notify));
    }

    fn notice(&self, notice: Notice) {
        if let Some(n) = self.notify.get() {
            n(notice);
        }
    }

    pub fn repos(&self) -> Vec<CycleRepoSetting> {
        (self.repos)()
    }
}

impl Env for AppEnv {
    fn now_ms(&self) -> i64 {
        now_unix_ms() as i64
    }

    fn context(&self, cycle_id: &str) -> Result<RepoContext, String> {
        let located = cycles::locate(&self.repos(), cycle_id)
            .map_err(|e| e.message)?
            .ok_or_else(|| format!("the project {cycle_id} is not in any registered repository"))?;
        context_of(located)
    }

    fn github_token(&self, api: &str) -> Option<String> {
        let host = publishers::github::api_host(api)?;
        self.secrets
            .get(&secrets::endpoint_key(secrets::GITHUB_TOKEN, &host))
    }

    fn webhook(&self, reference: &str) -> Option<String> {
        secrets::resolve_cred(self.secrets.as_ref(), reference)
    }

    fn global_publish_rules(&self) -> publishers::rules::GlobalPublishRules {
        self.global_rules.as_ref().map(|f| f()).unwrap_or_default()
    }

    fn notion_token(&self, reference: &str) -> Option<String> {
        secrets::resolve_cred(self.secrets.as_ref(), reference)
    }

    fn discord_bot_token(&self, reference: &str) -> Option<String> {
        secrets::resolve_cred(self.secrets.as_ref(), reference)
    }

    fn notion_api(&self) -> String {
        self.notion_api.clone()
    }

    fn discord_api(&self) -> String {
        self.discord_api.clone()
    }

    fn speaker_recognition_threshold(&self) -> f32 {
        self.speaker_threshold.as_ref().map_or(
            crate::settings::DEFAULT_SPEAKER_RECOGNITION_THRESHOLD,
            |f| f(),
        )
    }

    #[cfg(test)]
    fn sleep(&self, _duration: Duration) {}

    #[cfg(test)]
    fn pacing(&self) -> publishers::discord::Pacing {
        publishers::discord::Pacing {
            sleep: Box::new(|_| {}),
            ..publishers::discord::Pacing::default()
        }
    }

    fn snapshot_root(&self) -> PathBuf {
        (self.root)()
    }

    fn client(&self) -> HttpClient {
        HttpClient::new()
    }

    fn scrub(&self, text: &str) -> String {
        scrub(self.secrets.as_ref(), &self.repos(), text)
    }

    fn outbox_changed(&self) {
        self.notice(Notice::Outbox);
    }

    fn repo_changed(&self, cycle_id: &str) {
        self.notice(Notice::Cycle(cycle_id.to_string()));
    }
}

fn context_of(located: Located) -> Result<RepoContext, String> {
    let cycle = located
        .entry
        .cycle
        .clone()
        .ok_or_else(|| format!("the project {} cannot be read", located.entry.dir_name))?;
    let github = github_identity(&located.setting)
        .ok()
        .map(|(repo, api)| GithubIdentity { repo, api });
    let has_remote = located.repo.status().map(|s| s.has_remote).unwrap_or(false);
    Ok(RepoContext {
        remote_url: located.setting.remote.clone(),
        repo: located.repo,
        cycle,
        github,
        has_remote,
    })
}

// ----- payloads -------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TargetDto {
    /// `github`, `discord` or `notion`.
    pub target: &'static str,
    /// `auto`, `on-approval` or `off`; `None` when the cycle has no such target.
    pub mode: Option<&'static str>,
    /// Where the rule comes from: `project` (its own `publish`) or `global` (the preferences).
    pub source: &'static str,
    /// The global rule for this target (what `mode` is while the project follows it).
    pub global: &'static str,
    /// An explicit publication may use it.
    pub available: bool,
    /// Whether the target has the required configuration (GitHub remote/repo, Discord webhook/bot channel, Notion database).
    pub configured: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BlockDto {
    pub code: &'static str,
    pub message: String,
    /// For `public_repo_unconfirmed`: `public` or `unknown`.
    pub visibility: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RepoPublishDto {
    /// The key a confirmation is stored under.
    pub key: Option<String>,
    /// `owner/name` of the GitHub repository, when linked.
    pub github: Option<String>,
    pub has_remote: bool,
    /// `public`, `private` or `unknown`.
    pub visibility: &'static str,
    pub confirmed: bool,
}

/// Preview of what `publish_meeting_update` would send for an already published meeting.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdatePreviewDto {
    pub unsent_changes: bool,
    pub diff: publishers::update::UpdateDiff,
    pub title: String,
    /// Display targets receiving operations (`github`, `discord`, `notion`).
    pub targets: Vec<&'static str>,
    pub lines: Vec<publishers::update::UpdateTargetLine>,
    pub blocks: Vec<BlockDto>,
    pub notes: Vec<String>,
    /// Non-null when an update cannot start right now (`update_in_progress` or `publication_in_progress`).
    pub busy_code: Option<&'static str>,
    pub busy_message: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscordPreviewDto {
    /// `webhook` or `bot`.
    pub mode: &'static str,
    /// Masked webhook address or `#<channel_id>`.
    pub destination: String,
    /// The whole message text, the messages joined by a blank line.
    pub text: String,
    /// The messages exactly as a publish would send them (each within the Discord limit); in
    /// thread mode the first is the summary and the rest go into the thread.
    pub messages: Vec<String>,
    /// Bot mode: the issue links and files go into a thread under the summary.
    pub thread: bool,
    /// The report address in the message is not known yet: the commit that a publish makes
    /// first provides it, so the text shows a placeholder address.
    pub report_link_pending: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanDto {
    pub meeting_id: String,
    pub cycle_id: String,
    pub targets: Vec<TargetDto>,
    /// Enabled targets (mode other than off) that cannot publish yet: not configured, or a Discord
    /// bot without a stored token.
    pub not_connected: Vec<&'static str>,
    /// Preview of the Discord message when Discord is configured and enabled.
    pub discord_preview: Option<DiscordPreviewDto>,
    pub summary: PlanSummary,
    pub blocks: Vec<BlockDto>,
    pub notes: Vec<String>,
    pub repo: RepoPublishDto,
    /// The draft is read-only because operations exist for it.
    pub locked: bool,
    /// A newer draft waits for a decision: publish after choosing one.
    pub new_draft_pending: bool,
    /// The outbox operations of the meeting, in order.
    pub ops: Vec<OutboxOpDto>,
    /// Preview of unsent edits for an already published meeting (`None` before publication).
    pub update: Option<UpdatePreviewDto>,
    /// Set when the project publishes nowhere: the meeting is approved on this computer.
    pub approval: Option<ApprovalDto>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ApprovalDto {
    /// `None` while the meeting is not approved.
    pub approved_unix_ms: Option<i64>,
    /// The report or the transcript differs from what was approved.
    pub changed: bool,
    /// The local folder of the project that gets a copy, when one is chosen.
    pub folder: Option<String>,
    /// Targets the project has, switched on, that cannot be used because they are not
    /// connected. Empty for a project that publishes nowhere by its settings.
    pub disconnected: Vec<&'static str>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ApproveResultDto {
    pub plan: PlanDto,
    /// Where the approved files were copied to.
    pub copied_to: Option<String>,
    /// Why they were not copied although a folder is chosen; the approval holds anyway.
    pub folder_problem: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OutboxOpDto {
    pub id: i64,
    pub meeting_id: String,
    pub target: &'static str,
    pub kind: &'static str,
    pub op_key: String,
    /// What the operation does, for a list.
    pub label: String,
    pub state: &'static str,
    pub attempts: u32,
    pub next_attempt_unix_ms: Option<i64>,
    pub last_error: Option<String>,
    pub result: Option<Value>,
    pub after_id: Option<i64>,
    pub created_unix_ms: i64,
    pub updated_unix_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OutboxStateDto {
    pub ops: Vec<OutboxOpDto>,
    /// Targets that did not answer: operations for them wait until the network is back.
    pub offline: Vec<&'static str>,
    pub now_unix_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PublishResultDto {
    pub plan: PlanDto,
    /// Operations that were queued by this call (the others were queued already).
    pub queued: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfirmDto {
    pub key: Option<String>,
    pub visibility: &'static str,
    /// Operations the check had refused that run again.
    pub released: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskDto {
    pub number: u64,
    pub title: String,
    pub assignee: Option<String>,
    pub url: Option<String>,
    /// The meeting the issue was made in, when it was made from an item.
    pub meeting: Option<String>,
    /// A done task ticked before the archive boundary of the briefing; `false` for open tasks.
    pub archived: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CycleTasksDto {
    pub cycle_id: String,
    /// `owner/name`, when the repository is linked to GitHub.
    pub repo: Option<String>,
    /// `YYYY-MM-DD` of the last successful read of the issues; `None` when never read.
    pub as_of: Option<String>,
    pub open: Vec<TaskDto>,
    pub done: Vec<TaskDto>,
}

fn state_name(s: OpState) -> &'static str {
    s.as_str()
}

/// What an operation does, in words, from its payload.
fn label_of(op: &OutboxOp) -> String {
    let payload: Value = serde_json::from_str(&op.payload).unwrap_or(Value::Null);
    let text = |key: &str| payload.get(key).and_then(Value::as_str).unwrap_or_default();
    match op.kind {
        OutboxKind::CommitMeeting => "Add the report and transcript to the repository".to_string(),
        OutboxKind::CreateIssue if publishers::correction::is_issue_update_key(&op.op_key) => {
            format!("Update the issue: {}", text("title"))
        }
        OutboxKind::CreateIssue => format!("Create the issue: {}", text("title")),
        OutboxKind::SetIssueState => {
            let verb = if payload.get("open").and_then(Value::as_bool) == Some(true) {
                "Reopen"
            } else {
                "Close"
            };
            let number = payload.get("number").and_then(Value::as_u64).unwrap_or(0);
            format!("{verb} issue #{number}")
        }
        OutboxKind::PostDiscord => "Post the summary to Discord".to_string(),
        OutboxKind::CommitCorrection
            if publishers::correction::is_report_update_key(&op.op_key) =>
        {
            if payload.get("write_report").and_then(Value::as_bool) == Some(false) {
                "Update meeting.json in the repository".to_string()
            } else {
                "Add the updated report to the repository".to_string()
            }
        }
        OutboxKind::CommitCorrection => {
            let id = payload
                .pointer("/correction/id")
                .and_then(Value::as_str)
                .unwrap_or_default();
            format!("Add the correction {id} to the repository")
        }
        OutboxKind::CommentCorrection => "Comment the correction on its issue".to_string(),
        OutboxKind::ExportNotion if publishers::correction::is_notion_reexport_key(&op.op_key) => {
            format!("Update the task in Notion: {}", text("title"))
        }
        OutboxKind::ExportNotion => format!("Export the task to Notion: {}", text("title")),
        OutboxKind::EditDiscord if publishers::correction::is_discord_update_key(&op.op_key) => {
            "Post the meeting update to Discord".to_string()
        }
        OutboxKind::EditDiscord => {
            let id = payload
                .pointer("/correction/id")
                .and_then(Value::as_str)
                .unwrap_or_default();
            format!("Update the Discord message for the correction {id}")
        }
    }
}

fn target_name(t: OutboxTarget) -> &'static str {
    t.as_str()
}

impl From<&OutboxOp> for OutboxOpDto {
    fn from(op: &OutboxOp) -> Self {
        Self {
            id: op.id,
            meeting_id: op.meeting_id.clone(),
            target: target_name(op.target),
            kind: op.kind.as_str(),
            op_key: op.op_key.clone(),
            label: label_of(op),
            state: state_name(op.state),
            attempts: op.attempts,
            next_attempt_unix_ms: op.next_attempt_unix_ms,
            last_error: op.last_error.clone(),
            result: op
                .result
                .as_deref()
                .and_then(|r| serde_json::from_str(r).ok()),
            after_id: op.after_id,
            created_unix_ms: op.created_unix_ms,
            updated_unix_ms: op.updated_unix_ms,
        }
    }
}

pub(crate) fn mode_name(mode: cycle_store::PublishMode) -> &'static str {
    match mode {
        cycle_store::PublishMode::Auto => "auto",
        cycle_store::PublishMode::OnApproval => "on-approval",
        cycle_store::PublishMode::Off => "off",
    }
}

fn block_dto(b: &publishers::plan::Block) -> BlockDto {
    BlockDto {
        code: b.code(),
        message: b.message(),
        visibility: match b {
            publishers::plan::Block::PublicRepoUnconfirmed { visibility } => {
                Some(visibility.clone())
            }
            _ => None,
        },
    }
}

fn parse_targets(names: &[String]) -> IpcResult<Vec<PublishTarget>> {
    let mut out = Vec::new();
    for name in names {
        let t = PublishTarget::parse(name.trim()).ok_or_else(|| {
            IpcError::new(
                "invalid",
                format!("{name} is not a target (github, discord or notion)"),
            )
        })?;
        if !out.contains(&t) {
            out.push(t);
        }
    }
    Ok(out)
}

fn start_error(e: StartError) -> IpcError {
    match e {
        StartError::Blocked(blocks) => {
            let first = blocks.first();
            let code = first.map_or("nothing_to_publish", publishers::plan::Block::code);
            IpcError::new(code, first.map(|b| b.message()).unwrap_or_default())
        }
        StartError::Files(m) => IpcError::new("io", m),
        StartError::Store(e) => e.into(),
    }
}

// ----- the service ----------------------------------------------------------------------------

enum Command {
    /// Look at the outbox now.
    Wake,
    /// A draft was completed: apply the `auto` rules to it.
    Auto(String),
}

/// What is loaded to plan or publish a meeting.
struct Loaded {
    dir: PathBuf,
    meeting_rel: String,
    draft: Draft,
    located: Located,
    ctx: RepoContext,
    view: Option<TranscriptView>,
    /// The voice profiles and the meeting's voices the report names people from.
    people: ReportPeople,
    screenshots: Vec<store::Screenshot>,
    new_draft_pending: bool,
}

/// The files and anchors the snapshot is made of.
struct Material {
    report_md: String,
    /// The detected people the report header lists; empty when nobody was detected.
    header_people: Vec<String>,
    transcript_md: Option<String>,
    images: Vec<(String, PathBuf)>,
    anchors: BTreeMap<String, String>,
}

/// How the visibility of a repository is found out (replaced in tests).
type ProbeFn = Arc<dyn Fn(&dyn Env, &RepoContext) -> RepoVisibility + Send + Sync>;

pub struct Publishing {
    store: Arc<Mutex<Store>>,
    env: Arc<AppEnv>,
    dispatcher: Dispatcher,
    /// What GitHub said about the visibility of a repository in the last 30 seconds, so that
    /// the publish panel asking for its plan again does not ask GitHub again. Only previews
    /// read it: whatever queues or confirms asks GitHub afresh. The dispatcher
    /// keeps its own memory for the check before sending; it is not shared (it lives inside
    /// the outbox, and keeps transient failures apart).
    visibility: VisibilityCache,
    probe: Mutex<ProbeFn>,
    tx: Mutex<Option<Sender<Command>>>,
    /// Serialises reading and writing the corrections file of a meeting.
    corrections_lock: Mutex<()>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Publishing {
    pub fn new(store: Arc<Mutex<Store>>, env: Arc<AppEnv>) -> Arc<Self> {
        let dispatcher = Dispatcher::new(store.clone(), env.clone());
        Arc::new(Self {
            store,
            env,
            dispatcher,
            visibility: VisibilityCache::default(),
            probe: Mutex::new(Arc::new(|env, ctx| flow::probe_visibility(env, ctx))),
            tx: Mutex::new(None),
            corrections_lock: Mutex::new(()),
        })
    }

    /// Hooks the events of the environment to `emit` (called with the whole new state of the
    /// outbox) and `cycle_changed`.
    pub fn connect(
        self: &Arc<Self>,
        emit: impl Fn(&OutboxStateDto) + Send + Sync + 'static,
        cycle_changed: impl Fn(&str) + Send + Sync + 'static,
    ) {
        let weak: Weak<Publishing> = Arc::downgrade(self);
        self.env.set_notify(move |notice| match notice {
            Notice::Outbox => {
                if let Some(p) = weak.upgrade() {
                    if let Ok(state) = p.state() {
                        emit(&state);
                    }
                }
            }
            Notice::Cycle(id) => cycle_changed(&id),
        });
    }

    /// Starts the background thread: crash recovery first, then a tick every 30 seconds, or
    /// sooner when a retry comes due or something wakes it.
    pub fn start(self: &Arc<Self>) {
        let (tx, rx) = mpsc::channel();
        *lock(&self.tx) = Some(tx);
        let this = self.clone();
        let spawned = std::thread::Builder::new()
            .name("publishing".into())
            .spawn(move || {
                if let Err(e) = this.dispatcher.recover() {
                    tracing::error!(error = %e, "could not resume the publishing operations");
                }
                match this.cleanup_unsent_local_ops() {
                    Ok(0) => {}
                    Ok(n) => tracing::info!(
                        cancelled = n,
                        "cancelled stale unsent local-only publishing operations on startup"
                    ),
                    Err(e) => tracing::warn!(
                        error = %e.message,
                        "could not clean up unsent local-only publishing operations"
                    ),
                }
                loop {
                    let now = this.env.now_ms();
                    let wait = this
                        .dispatcher
                        .next_due_ms()
                        .map_or(TICK_MS, |due| (due - now).clamp(100, TICK_MS));
                    match rx.recv_timeout(Duration::from_millis(wait as u64)) {
                        Ok(Command::Auto(meeting)) => {
                            if let Err(e) = this.auto_publish(&meeting) {
                                tracing::warn!(meeting = %meeting, error = %e, "automatic publishing did not start");
                            }
                        }
                        Ok(Command::Wake) | Err(RecvTimeoutError::Timeout) => {}
                        Err(RecvTimeoutError::Disconnected) => break,
                    }
                    this.dispatcher.tick();
                }
            });
        if let Err(e) = spawned {
            tracing::error!(error = %e, "could not start the publishing thread");
        }
    }

    /// Ends the background thread (its channel is closed). For tests that start the service
    /// and must not leave it running over files that are about to be removed.
    #[cfg(test)]
    pub fn stop(&self) {
        *lock(&self.tx) = None;
    }

    fn send(&self, command: Command) {
        if let Some(tx) = lock(&self.tx).as_ref() {
            let _ = tx.send(command);
        }
    }

    /// Look at the outbox now.
    pub fn wake(&self) {
        self.send(Command::Wake);
    }

    /// A draft was completed: the `auto` rules of its cycle apply (on the publishing thread).
    pub fn draft_completed(&self, meeting_id: &str) {
        self.send(Command::Auto(meeting_id.to_string()));
    }

    /// Idempotent startup cleanup: cancels queued or failed local-only commit operations
    /// whose project has neither a Git remote nor a linked GitHub repository, so stale unsent
    /// local operations from before target gating do not run or linger in the outbox. Done and
    /// running operations and other projects are never touched; operations that waited for a
    /// cancelled commit stop waiting for it. A failing cancellation is skipped, not fatal.
    pub fn cleanup_unsent_local_ops(&self) -> IpcResult<usize> {
        let ops = self.with_store(|s| s.list_ops(None))?;
        let mut cancelled = 0;
        for op in ops {
            if !matches!(op.state, OpState::Queued | OpState::Failed)
                || !matches!(
                    op.kind,
                    OutboxKind::CommitMeeting | OutboxKind::CommitCorrection
                )
            {
                continue;
            }
            let Some(cycle_id) = serde_json::from_str::<Value>(&op.payload)
                .ok()
                .and_then(|v| v.get("cycle").and_then(Value::as_str).map(String::from))
            else {
                continue;
            };
            let Ok(ctx) = self.env.context(&cycle_id) else {
                continue;
            };
            if ctx.has_remote || ctx.github.is_some() {
                continue;
            }
            let now = self.env.now_ms();
            match self.with_store(|s| s.cancel_op_releasing_dependents(op.id, now)) {
                Ok(()) => cancelled += 1,
                Err(e) => tracing::warn!(
                    op = op.id,
                    error = %e.message,
                    "could not cancel an unsent local-only operation"
                ),
            }
        }
        if cancelled > 0 {
            self.env.outbox_changed();
        }
        Ok(cancelled)
    }

    // ----- loading ---------------------------------------------------------------------------

    fn with_store<T>(&self, f: impl FnOnce(&Store) -> store::Result<T>) -> IpcResult<T> {
        Ok(f(&lock(&self.store))?)
    }

    /// The visibility of the repository, from the 30-second memory or from GitHub. For
    /// previews only: anything that queues or confirms uses [`Self::visibility_now`]. Never
    /// call this with the store locked: the answer may take the network's time.
    fn visibility_of(&self, ctx: &RepoContext) -> RepoVisibility {
        let probe = lock(&self.probe).clone();
        self.visibility
            .visibility(self.env.as_ref(), ctx, |env, ctx| probe(env, ctx))
    }

    /// Asks GitHub now (something is about to be queued or confirmed: a repository that just
    /// became public must be seen), and remembers the answer. Never call this with the store
    /// locked.
    fn visibility_now(&self, ctx: &RepoContext) -> RepoVisibility {
        let probe = lock(&self.probe).clone();
        self.visibility
            .refresh(self.env.as_ref(), ctx, |env, ctx| probe(env, ctx))
    }

    /// The plan of publishing `loaded` for a repository of the given `visibility`, with the
    /// store locked for its database reads only (the files of the repository and git run
    /// without it). Returns the facts of the repository too, for the screen.
    fn preview_plan(
        &self,
        loaded: &Loaded,
        material: &Material,
        trigger: Trigger,
        targets: &[PublishTarget],
        visibility: RepoVisibility,
    ) -> IpcResult<(PublishPlan, publishers::plan::RepoFacts)> {
        let prepared = self.prepared(loaded, material, trigger, targets);
        let data = self.with_store(|s| flow::gather_preview(s, &prepared, visibility))?;
        let plan = flow::build_preview(&prepared, &data);
        Ok((plan, data.facts))
    }

    fn load(&self, meeting_id: &str) -> IpcResult<Loaded> {
        let details = self
            .with_store(|s| s.get_meeting(meeting_id))?
            .ok_or_else(|| IpcError::new("not_found", "meeting not found"))?;
        let root = self.env.snapshot_root();
        let dir = root.join(&details.meeting.dir);
        let files = DraftFiles::new(&dir);
        let mut draft = files.load().map_err(draft_error)?;
        let (skip_tasks, voices, participants, sync_bundle) = self.with_store(|s| {
            let skip_tasks = s.meeting_skip_tasks(meeting_id)?;
            let voices = s.list_meeting_voices(meeting_id)?;
            let participants = s.list_participants()?;
            let sync_bundle =
                crate::speaker_commands::collect_meeting_sync_bundle(s, meeting_id, &root);
            Ok((skip_tasks, voices, participants, sync_bundle))
        })?;
        if let Some(bundle) = sync_bundle.as_ref() {
            crate::speaker_commands::refresh_draft_from_bundle(bundle, &mut draft);
        }
        if skip_tasks {
            queue::draft::filter_tasks_from_draft(&mut draft);
        }
        let repos = self.env.repos();
        let located = cycles::locate(&repos, &draft.cycle)?.ok_or_else(|| {
            IpcError::new(
                "not_found",
                format!(
                    "the project {} is not in any registered repository",
                    draft.cycle
                ),
            )
        })?;
        let ctx = self
            .env
            .context(&draft.cycle)
            .map_err(|m| IpcError::new("not_found", m))?;
        let mut view = TranscriptFiles::new(&dir).view().ok();
        if let Some(v) = view.as_mut() {
            let names = queue::voices::speaker_names(&voices, &participants);
            queue::voices::apply_names(v, &voices, &names);
        }
        Ok(Loaded {
            meeting_rel: details.meeting.dir.clone(),
            screenshots: details.screenshots,
            new_draft_pending: files.has_new_draft(),
            dir,
            draft,
            located,
            ctx,
            view,
            people: ReportPeople {
                profiles: participants,
                voices,
            },
        })
    }

    fn material(&self, loaded: &Loaded) -> IpcResult<Material> {
        let report_md =
            if let Some(custom) = crate::draft_commands::load_report_override(&loaded.dir)? {
                // The same rule as a generated report: nobody is pinged by a pasted mention.
                cycle_store::neutralise_mentions(&custom)
            } else {
                crate::draft_commands::render(
                    Some(&loaded.located),
                    &loaded.people,
                    loaded.view.as_ref(),
                    &loaded.draft,
                    Variant::Markdown,
                )?
                .0
            };
        let view = loaded.view.as_ref();
        let transcript_md = view.map(transcript::published_markdown);
        let mut anchors = BTreeMap::new();
        if let Some(view) = view {
            let at = |t: u64| transcript::anchor_at(view, t);
            for item in &loaded.draft.items {
                if let Some(a) = item.source.as_ref().and_then(|s| at(s.t_start_ms)) {
                    anchors.insert(item.id.clone(), a);
                }
            }
            for p in &loaded.draft.status_proposals {
                if let Some(a) = p.source.as_ref().and_then(|s| at(s.t_start_ms)) {
                    anchors.insert(p.id.clone(), a);
                }
            }
        }
        // A screenshot taken during a passage the user excluded is not published either.
        let images = loaded
            .screenshots
            .iter()
            .filter(|s| {
                view.is_none_or(|v| !transcript::excluded_at(v, s.offset_ms.max(0.0) as u64))
            })
            .filter_map(|s| {
                let name = s.file.strip_prefix("img/")?.to_string();
                Some((name, loaded.dir.join(&s.file)))
            })
            .collect();
        let header_people = cycle_store::dedupe_participant_names(queue::voices::meeting_people(
            view,
            &loaded.people.voices,
            &loaded.people.profiles,
        ));
        Ok(Material {
            report_md,
            header_people,
            transcript_md,
            images,
            anchors,
        })
    }

    fn prepared<'a>(
        &'a self,
        loaded: &'a Loaded,
        material: &'a Material,
        trigger: Trigger,
        targets: &'a [PublishTarget],
    ) -> Prepared<'a> {
        Prepared {
            env: self.env.as_ref(),
            meeting_id: &loaded.draft.meeting_id,
            meeting_rel: &loaded.meeting_rel,
            draft: &loaded.draft,
            ctx: &loaded.ctx,
            report_md: &material.report_md,
            header_people: &material.header_people,
            transcript_md: material.transcript_md.as_deref(),
            images: &material.images,
            anchors: &material.anchors,
            trigger,
            targets,
        }
    }

    fn ensure_publishable(&self, meeting_id: &str, loaded: &Loaded) -> IpcResult<()> {
        // The Inbox is local only: its meetings are never sent to GitHub, Discord or Notion.
        if cycle_store::is_inbox(&loaded.draft.cycle) {
            return Err(IpcError::new(
                "inbox",
                format!(
                    "meetings of the {} project stay on this computer and are not published",
                    cycle_store::INBOX_NAME
                ),
            ));
        }
        self.ensure_draft_ready(meeting_id, loaded)
    }

    fn ensure_draft_ready(&self, meeting_id: &str, loaded: &Loaded) -> IpcResult<()> {
        self.with_store_ipc(|s| ensure_draft_idle(s, meeting_id))?;
        if loaded.draft.meeting_id != meeting_id {
            return Err(IpcError::new(
                "draft_invalid",
                "the draft belongs to another meeting",
            ));
        }
        if loaded.new_draft_pending {
            return Err(IpcError::new(
                "new_draft_pending",
                "a newer draft waits for a decision: accept it or keep yours, then publish",
            ));
        }
        Ok(())
    }

    fn with_store_ipc<T>(&self, f: impl FnOnce(&Store) -> IpcResult<T>) -> IpcResult<T> {
        f(&lock(&self.store))
    }

    // ----- approval without publishing --------------------------------------------------------

    /// Whether the meeting's project publishes nowhere. Reads settings only, never the network.
    fn publishes_nowhere(&self, loaded: &Loaded) -> bool {
        if cycle_store::is_inbox(&loaded.draft.cycle) {
            return true;
        }
        let rules = flow::target_rules(self.env.as_ref(), &loaded.ctx);
        ![
            PublishTarget::Github,
            PublishTarget::Discord,
            PublishTarget::Notion,
        ]
        .into_iter()
        .any(|t| rules.allows(t, Trigger::Explicit))
    }

    /// The local folder the user chose for the project.
    fn local_folder(&self, cycle_id: &str) -> IpcResult<Option<String>> {
        let prefs = self.with_store(|s| s.get_project_prefs(cycle_id))?;
        let folder = prefs.local_save_dir.trim();
        Ok((!folder.is_empty()).then(|| folder.to_string()))
    }

    /// Whether what publishing would freeze now differs from the approved snapshot.
    fn changed_since(&self, loaded: &Loaded, material: &Material, snapshot: &str) -> bool {
        let dir = self.env.snapshot_root().join(snapshot);
        let read = |name: &str| std::fs::read_to_string(dir.join(name)).ok();
        let draft = read("meeting.json").and_then(|t| serde_json::from_str::<Value>(&t).ok());
        draft != Some(loaded.draft.to_value())
            || read("report.md").as_deref() != Some(material.report_md.as_str())
            || read("transcript.md") != material.transcript_md
    }

    fn disconnected(&self, loaded: &Loaded) -> Vec<&'static str> {
        if cycle_store::is_inbox(&loaded.draft.cycle) {
            return Vec::new();
        }
        let rules = flow::target_rules(self.env.as_ref(), &loaded.ctx);
        let targets = &loaded.ctx.cycle.targets;
        [
            (PublishTarget::Github, targets.github.is_some()),
            (PublishTarget::Discord, targets.discord.is_some()),
            (PublishTarget::Notion, targets.notion.is_some()),
        ]
        .into_iter()
        .filter(|&(t, exists)| {
            exists
                && !rules.is_configured(t)
                && rules.mode(t) != Some(cycle_store::PublishMode::Off)
        })
        .map(|(t, _)| t.as_str())
        .collect()
    }

    /// `None` when the project publishes, or the meeting has operations in the outbox.
    fn approval_dto(
        &self,
        loaded: &Loaded,
        material: &Material,
        ops: &[OutboxOp],
    ) -> IpcResult<Option<ApprovalDto>> {
        if !self.publishes_nowhere(loaded) || ops.iter().any(|o| o.state != OpState::Cancelled) {
            return Ok(None);
        }
        let approved = self
            .with_store(|s| s.get_publication(&loaded.draft.meeting_id))?
            .filter(|p| flow::is_local_approval(p, ops));
        Ok(Some(ApprovalDto {
            approved_unix_ms: approved.as_ref().and_then(|p| p.published_unix_ms),
            changed: approved
                .is_some_and(|p| self.changed_since(loaded, material, &p.snapshot_dir)),
            folder: self.local_folder(&loaded.ctx.cycle.id)?,
            disconnected: self.disconnected(loaded),
        }))
    }

    fn snapshot_draft(&self, snapshot_dir: &str) -> Option<Draft> {
        let file = self.env.snapshot_root().join(snapshot_dir);
        let text = std::fs::read_to_string(file.join("meeting.json")).ok()?;
        Draft::from_json_str(&text).ok()
    }

    /// The draft as the meeting was approved or published last.
    fn approved_draft(&self, meeting_id: &str) -> IpcResult<Option<Draft>> {
        Ok(self
            .with_store(|s| s.get_publication(meeting_id))?
            .and_then(|p| self.snapshot_draft(&p.snapshot_dir)))
    }

    /// Approves a meeting of a project that publishes nowhere: freezes the report, the
    /// transcript and `meeting.json` as publishing would, sends nothing, and copies them to
    /// the local folder of the project when one is chosen (never over an existing file).
    /// `protected` are the folders no copy may go to; when they cannot be told, the meeting
    /// is approved and only the copy is left out.
    pub fn approve(
        &self,
        meeting_id: &str,
        protected: IpcResult<Protected>,
    ) -> IpcResult<ApproveResultDto> {
        let loaded = self.load(meeting_id)?;
        if !self.publishes_nowhere(&loaded) {
            return Err(IpcError::new(
                "publishes",
                "this project publishes its meetings: publish the meeting instead",
            ));
        }
        self.ensure_draft_ready(meeting_id, &loaded)?;
        let material = self.material(&loaded)?;
        let targets: &[PublishTarget] = &[];
        // What the approval before this one marked as finished; read before the new one.
        let earlier = self.approved_draft(meeting_id)?;
        let snapshot = {
            let store = lock(&self.store);
            if store
                .list_ops(Some(meeting_id))?
                .iter()
                .any(|o| o.state != OpState::Cancelled)
            {
                return Err(IpcError::new(
                    "published",
                    "this meeting already has publishing operations: cancel them first",
                ));
            }
            flow::approve_locally(
                &store,
                &self.prepared(&loaded, &material, Trigger::Explicit, targets),
            )
            .map_err(start_error)?
        };
        let (mut copied_to, mut folder_problem) = (None, None);
        if let Some(folder) = self.local_folder(&loaded.ctx.cycle.id)? {
            let from = self.env.snapshot_root().join(snapshot);
            let copied = protected
                .and_then(|p| crate::local_export::copy_approved(&from, &folder, meeting_id, &p));
            match copied {
                Ok(to) => copied_to = Some(to.display().to_string()),
                Err(e) => folder_problem = Some(e.message),
            }
        }
        // Approving confirms the finished tasks and topics, as pressing Publish does. There
        // is nothing to queue them for, so every approved change counts.
        let now = self.env.now_ms();
        if let Err(e) = self.with_store(|s| {
            if let Some(earlier) = &earlier {
                // What another approved meeting of that day finished too stays done.
                let mut others = Vec::new();
                for meeting in s.list_meetings_by_cycle(&earlier.cycle)? {
                    if meeting.id == meeting_id {
                        continue;
                    }
                    if let Some(publication) = s.get_publication(&meeting.id)? {
                        match self.snapshot_draft(&publication.snapshot_dir) {
                            Some(draft) => others.push(draft),
                            // It is not known what that one finished.
                            None => return record_completions(s, &loaded.draft, now, |_| true),
                        }
                    }
                }
                withdraw_completions(s, earlier, &loaded.draft, &others)?;
            }
            record_completions(s, &loaded.draft, now, |_| true)
        }) {
            tracing::warn!(error = %e.message, "could not record the completed tasks");
        }
        self.learn_project_style(&loaded);
        // Never asks GitHub: a project that publishes nowhere has no repository to ask about.
        let (plan, facts) = self.preview_plan(
            &loaded,
            &material,
            Trigger::Explicit,
            targets,
            RepoVisibility::Unknown,
        )?;
        Ok(ApproveResultDto {
            plan: self.plan_dto(&loaded, &material, &plan, &facts)?,
            copied_to,
            folder_problem,
        })
    }

    // ----- plan and publish -------------------------------------------------------------------

    fn targets_dto(
        plan: &PublishPlan,
        global: &publishers::rules::GlobalPublishRules,
    ) -> Vec<TargetDto> {
        [
            PublishTarget::Github,
            PublishTarget::Discord,
            PublishTarget::Notion,
        ]
        .into_iter()
        .map(|t| {
            let mode = plan.rules.mode(t);
            TargetDto {
                target: t.as_str(),
                mode: mode.map(mode_name),
                source: match plan.rules.source(t) {
                    publishers::rules::RuleSource::Project => "project",
                    publishers::rules::RuleSource::Global => "global",
                },
                global: mode_name(global.get(t)),
                available: plan.rules.allows(t, Trigger::Explicit),
                configured: plan.rules.is_configured(t),
            }
        })
        .collect()
    }

    /// The Discord message(s) a publish of `plan` would send now. `None` unless the plan
    /// itself posts to Discord (so a target filter, an off rule, a missing secret or an
    /// already queued or posted message all give no preview). The ordering of the real flow is
    /// mirrored: the commit comes before the post, so when it will provide the report address
    /// the text carries a placeholder address and no "attached" note.
    fn discord_preview(
        &self,
        loaded: &Loaded,
        plan: &PublishPlan,
        ops: &[OutboxOp],
        report_url: &str,
        header_people: &[String],
        notes: &mut Vec<String>,
    ) -> Option<DiscordPreviewDto> {
        if !plan.summary.discord
            || ops.iter().any(|o| {
                o.kind == OutboxKind::PostDiscord
                    && !matches!(o.state, OpState::Failed | OpState::Cancelled)
            })
        {
            return None;
        }
        let target = loaded.ctx.cycle.targets.discord.as_ref()?;
        let mode = target.mode()?;
        let (mode_name, destination, thread) = match mode {
            cycle_store::DiscordMode::Webhook(webhook_ref) => {
                let raw = self.env.webhook(webhook_ref)?;
                match publishers::webhook::Webhook::parse(&raw) {
                    Ok(hook) => ("webhook", hook.masked(), false),
                    Err(_) => {
                        notes.push("the stored Discord webhook is not usable".into());
                        return None;
                    }
                }
            }
            cycle_store::DiscordMode::Bot(bot) => {
                self.env.discord_bot_token(&bot.token)?;
                let channel = bot.channel.trim().trim_start_matches('#');
                ("bot", format!("#{channel}"), bot.thread)
            }
        };
        let template_body = match target.template.as_deref() {
            Some(name) => match loaded.ctx.repo.read_template(&loaded.ctx.cycle.id, name) {
                Ok(t) => Some(t.body),
                Err(_) => {
                    notes.push("the Discord template cannot be read".into());
                    return None;
                }
            },
            None => None,
        };
        let placeholder;
        let mut report_link = report_url;
        let mut report_link_pending = false;
        if !publishers::discord::is_absolute_http_url(report_link) && plan.summary.commit {
            if let (Some(g), true) = (loaded.ctx.github.as_ref(), plan.summary.pushes) {
                placeholder = publishers::addr::report_url(
                    &publishers::addr::web_base(&g.api),
                    &g.repo.full_name(),
                    "<branch>",
                    loaded
                        .ctx
                        .cycle
                        .targets
                        .github
                        .as_ref()
                        .map_or(cycle_store::cycle::DEFAULT_MEETINGS_PATH, |t| {
                            t.path.as_str()
                        }),
                    &loaded.ctx.cycle.id,
                    "<folder>",
                );
                report_link = &placeholder;
                report_link_pending = true;
            }
        }
        let title = publishers::discord::meeting_title(&loaded.draft);
        let issue_links = publishers::outbox::issue_links_text(ops);
        let spec = publishers::discord::TextSpec {
            draft: &loaded.draft,
            participants: &loaded.ctx.cycle.participants,
            header_people,
            template_body: template_body.as_deref(),
            title: &title,
            report_link,
            issue_links: &issue_links,
            // Same rule as the real post: report.md is attached when there is no address.
            report_attached: !publishers::discord::is_absolute_http_url(report_link),
        };
        let messages = match publishers::discord::meeting_messages(&spec, thread, Vec::new()) {
            Ok((messages, _)) => messages
                .into_iter()
                .map(|m| m.content)
                .collect::<Vec<String>>(),
            Err(issues) => {
                let why = issues
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join("; ");
                notes.push(if why.is_empty() {
                    "the Discord preview cannot be rendered".into()
                } else {
                    format!("the Discord preview cannot be rendered: {why}")
                });
                return None;
            }
        };
        Some(DiscordPreviewDto {
            mode: mode_name,
            destination,
            text: messages.join("\n\n"),
            messages,
            thread,
            report_link_pending,
        })
    }

    fn plan_dto(
        &self,
        loaded: &Loaded,
        material: &Material,
        plan: &PublishPlan,
        facts: &publishers::plan::RepoFacts,
    ) -> IpcResult<PlanDto> {
        let meeting_id = loaded.draft.meeting_id.clone();
        let (ops, publication) = self.with_store(|s| {
            Ok((
                s.list_ops(Some(&meeting_id))?,
                s.get_publication(&meeting_id)?,
            ))
        })?;
        let locked = flow::ops_lock_draft(&ops);
        let update = if locked {
            self.build_update_preview(loaded, material, facts, &ops)
        } else {
            None
        };
        let targets = Self::targets_dto(plan, &self.env.global_publish_rules());
        let bot_token_missing = matches!(
            loaded.ctx.cycle.targets.discord.as_ref().and_then(|d| d.mode()),
            Some(cycle_store::DiscordMode::Bot(b)) if self.env.discord_bot_token(&b.token).is_none()
        );
        let not_connected = targets
            .iter()
            .filter(|t| matches!(t.mode, Some("auto" | "on-approval")))
            .filter(|t| !t.configured || (t.target == "discord" && bot_token_missing))
            .map(|t| t.target)
            .collect();
        let report_url = publication.and_then(|p| p.report_url).unwrap_or_default();
        let mut notes = plan.notes.clone();
        let discord_preview = self.discord_preview(
            loaded,
            plan,
            &ops,
            &report_url,
            &material.header_people,
            &mut notes,
        );
        let approval = self.approval_dto(loaded, material, &ops)?;
        Ok(PlanDto {
            approval,
            meeting_id,
            cycle_id: loaded.ctx.cycle.id.clone(),
            targets,
            not_connected,
            discord_preview,
            summary: plan.summary.clone(),
            blocks: plan.blocks.iter().map(block_dto).collect(),
            notes,
            repo: RepoPublishDto {
                key: loaded.ctx.repo_key(),
                github: loaded.ctx.github.as_ref().map(|g| g.repo.full_name()),
                has_remote: loaded.ctx.has_remote,
                visibility: facts.visibility.as_str(),
                confirmed: facts.confirmed,
            },
            locked,
            new_draft_pending: loaded.new_draft_pending,
            ops: ops.iter().map(Into::into).collect(),
            update,
        })
    }

    fn build_update_preview(
        &self,
        loaded: &Loaded,
        material: &Material,
        facts: &publishers::plan::RepoFacts,
        ops: &[OutboxOp],
    ) -> Option<UpdatePreviewDto> {
        let prepared = flow::PreparedMeetingUpdate {
            meeting_id: &loaded.draft.meeting_id,
            meeting_rel: &loaded.meeting_rel,
            draft: &loaded.draft,
            ctx: &loaded.ctx,
            report_md: &material.report_md,
            header_people: &material.header_people,
            anchors: &material.anchors,
            report_edited: crate::draft_commands::load_report_override(&loaded.dir)
                .map(|o| o.is_some())
                .unwrap_or(false),
            report_only: false,
        };
        // The store is locked for the database reads only; the snapshot files are read after.
        let data = match self.with_store(|s| flow::gather_update(s, &prepared)) {
            Ok(data) => data,
            Err(e) => {
                tracing::warn!(error = %e.message, "the update preview of a published meeting was not built");
                return None;
            }
        };
        let Some(plan) = flow::build_update_preview(self.env.as_ref(), &prepared, facts, data)
        else {
            tracing::warn!("the update preview of a published meeting has no publication snapshot");
            return None;
        };
        let (busy_code, busy_message) = match publishers::update::check_busy(ops) {
            Ok(()) => (None, None),
            Err(reason) => (Some(reason.code()), Some(reason.message().to_string())),
        };
        Some(UpdatePreviewDto {
            // Only what can be sent counts: changes for targets that are off or not connected
            // are explained by the notes and do not keep the "unsent" mark on.
            unsent_changes: plan.diff.has_changes() && !plan.ops.is_empty(),
            diff: plan.diff,
            title: plan.title,
            targets: plan.targets,
            lines: plan.lines,
            blocks: plan.blocks.iter().map(block_dto).collect(),
            notes: plan.notes,
            busy_code,
            busy_message,
        })
    }

    /// What publishing to `targets` (all the cycle's targets when empty) would do. Asks GitHub
    /// for the visibility of the repository (or remembers it for 30 seconds); nothing is
    /// changed.
    pub fn plan(&self, meeting_id: &str, targets: &[String]) -> IpcResult<PlanDto> {
        let loaded = self.load(meeting_id)?;
        let mut wanted = parse_targets(targets)?;
        if wanted.is_empty() {
            wanted = vec![
                PublishTarget::Github,
                PublishTarget::Discord,
                PublishTarget::Notion,
            ];
        }
        let material = self.material(&loaded)?;
        let visibility = self.visibility_of(&loaded.ctx);
        let (plan, facts) =
            self.preview_plan(&loaded, &material, Trigger::Explicit, &wanted, visibility)?;
        self.plan_dto(&loaded, &material, &plan, &facts)
    }

    /// Queues the publication of the meeting to `targets`. A repository that is public, or
    /// whose visibility is unknown, is refused with `public_repo_unconfirmed` until the user
    /// confirms it; the plan is checked here before anything is frozen, and once more by
    /// the queueing itself.
    pub fn publish(&self, meeting_id: &str, targets: &[String]) -> IpcResult<PublishResultDto> {
        let loaded = self.load(meeting_id)?;
        self.ensure_publishable(meeting_id, &loaded)?;
        let wanted = parse_targets(targets)?;
        if wanted.is_empty() {
            return Err(IpcError::new("invalid", "choose where to publish"));
        }
        let material = self.material(&loaded)?;
        // The command's own check, with the same rule as the plan and the dispatcher.
        let visibility = self.visibility_now(&loaded.ctx);
        let (preview, facts) =
            self.preview_plan(&loaded, &material, Trigger::Explicit, &wanted, visibility)?;
        if let Some(block) = preview.blocks.first() {
            return Err(start_error(StartError::Blocked(vec![block.clone()])));
        }
        // Freezing the snapshot and comparing topics.yaml still happen under the store lock,
        // together with the queueing. GitHub is not asked in there.
        let outcome = {
            let store = lock(&self.store);
            flow::publish_with_visibility(
                &store,
                &self.prepared(&loaded, &material, Trigger::Explicit, &wanted),
                facts.visibility,
            )
            .map_err(start_error)?
        };
        let queued = outcome.ops.iter().filter(|(_, created)| *created).count();
        // Pressing Publish is what confirms an automatic approval, also when an automatic
        // publication has queued everything already.
        let now = self.env.now_ms();
        if let Err(e) = self.with_store(|s| record_status_completions(s, &loaded.draft, now)) {
            tracing::warn!(error = %e.message, "could not record the completed tasks");
        }
        self.learn_project_style(&loaded);
        self.wake();
        self.env.outbox_changed();
        Ok(PublishResultDto {
            plan: self.plan_dto(&loaded, &material, &outcome.plan, &facts)?,
            queued,
        })
    }

    /// Re-exports the tasks of a published meeting to Notion: mapped properties are updated on
    /// existing pages while keeping the status a person set in Notion, and trashed pages are
    /// not recreated.
    pub fn reexport_notion(&self, meeting_id: &str) -> IpcResult<PublishResultDto> {
        let loaded = self.load(meeting_id)?;
        if !self.with_store(|s| flow::is_locked(s, meeting_id))? {
            return Err(IpcError::new(
                "not_published",
                "only a published meeting can be re-exported to Notion: publish it first",
            ));
        }
        self.ensure_publishable(meeting_id, &loaded)?;
        let wanted = [PublishTarget::Notion];
        let material = self.material(&loaded)?;
        let visibility = self.visibility_now(&loaded.ctx);
        let (preview, facts) =
            self.preview_plan(&loaded, &material, Trigger::Explicit, &wanted, visibility)?;
        if let Some(block) = preview.blocks.first() {
            return Err(start_error(StartError::Blocked(vec![block.clone()])));
        }
        let outcome = {
            let store = lock(&self.store);
            flow::reexport_notion_with_visibility(
                &store,
                &self.prepared(&loaded, &material, Trigger::Explicit, &wanted),
                facts.visibility,
            )
            .map_err(start_error)?
        };
        self.wake();
        self.env.outbox_changed();
        let queued = outcome.ops.iter().filter(|(_, created)| *created).count();
        Ok(PublishResultDto {
            plan: self.plan_dto(&loaded, &material, &outcome.plan, &facts)?,
            queued,
        })
    }

    pub fn cycle_has_auto_target(&self, cycle_id: &str) -> bool {
        if cycle_store::is_inbox(cycle_id) {
            return false;
        }
        let Ok(ctx) = self.env.context(cycle_id) else {
            return false;
        };
        let rules = flow::target_rules(self.env.as_ref(), &ctx);
        [
            PublishTarget::Github,
            PublishTarget::Discord,
            PublishTarget::Notion,
        ]
        .into_iter()
        .any(|t| rules.allows(t, Trigger::Auto))
    }

    /// The `auto` rules for a draft that was just completed: what the cycle sets to `auto`
    /// is queued, never a status change, and only when nothing waits for the user (a newer
    /// draft, a repository that was not confirmed).
    pub fn auto_publish(&self, meeting_id: &str) -> IpcResult<usize> {
        let loaded = self.load(meeting_id)?;
        if cycle_store::is_inbox(&loaded.draft.cycle) {
            return Ok(0);
        }
        let rules = flow::target_rules(self.env.as_ref(), &loaded.ctx);
        let any_auto = [
            PublishTarget::Github,
            PublishTarget::Discord,
            PublishTarget::Notion,
        ]
        .into_iter()
        .any(|t| rules.allows(t, Trigger::Auto));
        if !any_auto {
            return Ok(0);
        }
        if loaded.new_draft_pending {
            tracing::info!(
                meeting = meeting_id,
                "automatic publishing waits for the newer draft"
            );
            return Ok(0);
        }
        let material = self.material(&loaded)?;
        let targets: &[PublishTarget] = &[];
        let visibility = self.visibility_now(&loaded.ctx);
        let (preview, facts) =
            self.preview_plan(&loaded, &material, Trigger::Auto, targets, visibility)?;
        if let Some(block) = preview.blocks.first() {
            tracing::info!(
                meeting = meeting_id,
                code = block.code(),
                "automatic publishing is waiting for the user"
            );
            return Ok(0);
        }
        if preview.ops.is_empty() {
            // Nothing is configured to go anywhere: no snapshot, no publication row.
            tracing::info!(
                meeting = meeting_id,
                "automatic publishing has nothing to send"
            );
            return Ok(0);
        }
        let outcome = {
            let store = lock(&self.store);
            flow::publish_with_visibility(
                &store,
                &self.prepared(&loaded, &material, Trigger::Auto, targets),
                facts.visibility,
            )
            .map_err(start_error)?
        };
        self.learn_project_style(&loaded);
        self.env.outbox_changed();
        Ok(outcome.ops.iter().filter(|(_, created)| *created).count())
    }

    /// Learns the project's report style from the last 3 approved/published meetings
    /// (including this one) and persists it into `cycle.yaml`. Best-effort: never fails
    /// publishing if the style update cannot be written.
    fn learn_project_style(&self, loaded: &Loaded) {
        let repos = self.env.repos();
        let root = (self.env.root)();
        // The store lock covers only the database reads; the files are read without it.
        let locked = {
            let store = lock(&self.store);
            crate::cycles::locked_meeting_dirs(&store, &loaded.draft.cycle)
        };
        match crate::cycles::learn_style_from_meeting(
            &repos,
            &locked,
            &root,
            &loaded.draft.cycle,
            &loaded.draft,
        ) {
            Ok(true) => self.env.repo_changed(&loaded.draft.cycle),
            Ok(false) => {}
            Err(e) => tracing::warn!(
                cycle = %loaded.draft.cycle,
                error = %e.message,
                "could not update project report style after publishing"
            ),
        }
        // The hidden project memory learns from the approved meeting; nothing of it is logged.
        let name = loaded
            .located
            .entry
            .cycle
            .as_ref()
            .map(|c| c.name.as_str())
            .unwrap_or_default();
        if let Err(e) =
            crate::cycles::learn_memory_from_meeting(&root, &loaded.dir, name, &loaded.draft)
        {
            tracing::warn!(cycle = %loaded.draft.cycle, error = %e, "could not update the project memory");
        }
    }

    // ----- the public repository ----------------------------------------------------------------

    /// The user confirms publishing to the repository of a cycle. The operations the check
    /// had refused run again.
    pub fn confirm_public_repo(&self, cycle_id: &str) -> IpcResult<ConfirmDto> {
        let ctx = self
            .env
            .context(cycle_id)
            .map_err(|m| IpcError::new("not_found", m))?;
        // What the user confirms is what GitHub says now, asked without the store locked.
        let found = self.visibility_now(&ctx);
        let (visibility, released) = self.with_store(|s| {
            flow::confirm_public_repo_with_visibility(s, self.env.as_ref(), &ctx, found)
        })?;
        self.wake();
        self.env.outbox_changed();
        Ok(ConfirmDto {
            key: ctx.repo_key(),
            visibility: visibility.as_str(),
            released,
        })
    }

    // ----- the outbox ------------------------------------------------------------------------

    pub fn state(&self) -> IpcResult<OutboxStateDto> {
        let ops = self.with_store(|s| s.list_ops(None))?;
        Ok(OutboxStateDto {
            ops: ops.iter().map(Into::into).collect(),
            offline: self
                .dispatcher
                .offline_targets()
                .into_iter()
                .map(target_name)
                .collect(),
            now_unix_ms: self.env.now_ms(),
        })
    }

    /// Retries a failed operation (or, without an id, everything that failed or waits for
    /// its backoff) right away.
    pub fn retry(&self, id: Option<i64>) -> IpcResult<OutboxStateDto> {
        let now = self.env.now_ms();
        self.with_store(|s| match id {
            Some(id) => match s.get_op(id)? {
                Some(op) if op.state == OpState::Failed => s.retry_op(id, now),
                Some(op) if op.state == OpState::Queued => s.run_op_now(id, now),
                Some(_) => Err(store::StoreError::Invalid(format!(
                    "the operation {id} is not waiting"
                ))),
                None => Err(store::StoreError::Invalid(format!("no operation {id}"))),
            },
            None => s.retry_all_ops(now).map(|_| ()),
        })?;
        self.dispatcher.clear_offline();
        self.wake();
        self.state()
    }

    /// Drops a queued or failed operation. One that is running cannot be stopped.
    pub fn cancel(&self, id: i64) -> IpcResult<OutboxStateDto> {
        let op = self
            .with_store(|s| s.get_op(id))?
            .ok_or_else(|| IpcError::new("not_found", "this operation does not exist"))?;
        if op.state == OpState::Running {
            return Err(IpcError::new(
                "busy",
                "the operation is running; wait for it to finish",
            ));
        }
        // A meeting whose draft cannot be read has no tick to take back.
        let draft = self.load(&op.meeting_id).ok().map(|l| l.draft);
        self.with_store(|s| {
            let now = self.env.now_ms();
            // The status changes of an update wait for its report. They are cancelled with it,
            // so that the next update offers them again. What tells people about the report
            // (Discord, issue texts, Notion) stays held back.
            let waiting: Vec<OutboxOp> = if publishers::correction::is_report_update_key(&op.op_key)
            {
                s.list_ops(Some(&op.meeting_id))?
                    .into_iter()
                    .filter(|o| {
                        o.kind == OutboxKind::SetIssueState
                            && o.after_id == Some(op.id)
                            && matches!(o.state, OpState::Queued | OpState::Failed)
                    })
                    .collect()
            } else {
                Vec::new()
            };
            let cancelled: Vec<&OutboxOp> = std::iter::once(&op).chain(&waiting).collect();
            for op in &cancelled {
                s.cancel_op(op.id, now)?;
            }
            if let Some(draft) = &draft {
                for op in &cancelled {
                    forget_cancelled_completions(s, draft, op)?;
                }
            }
            Ok(())
        })?;
        self.env.outbox_changed();
        self.state()
    }

    // ----- tasks -------------------------------------------------------------------------------

    /// The tasks of a cycle as the last read of its GitHub issues has them: open issues and
    /// the done ones (closed by a person or by an approved status change).
    pub fn cycle_tasks(&self, cycle_id: &str) -> IpcResult<CycleTasksDto> {
        let located = cycles::locate(&self.env.repos(), cycle_id)?.ok_or_else(|| {
            IpcError::new(
                "not_found",
                format!("the project {cycle_id} is not in any registered repository"),
            )
        })?;
        let recordings = (self.env.root)();
        // Store queries only under the lock; the files are read below, without it.
        let (completions, draft_files) = self.with_store(|s| {
            let completions = s.list_task_completion_rows(cycle_id)?;
            let files = if completions.is_empty() {
                Vec::new()
            } else {
                crate::briefing::project_draft_files(s, &recordings, cycle_id)?
            };
            Ok((completions, files))
        })?;
        // The folder names of the meetings only matter to a task ticked in the application.
        let meetings_dir = if completions.is_empty() {
            None
        } else {
            match located
                .entry
                .cycle
                .as_ref()
                .and_then(|c| c.targets.github.as_ref())
            {
                Some(g) => located.repo.meetings_dir_at(&g.path, cycle_id).ok(),
                None => located.repo.meetings_dir(cycle_id).ok(),
            }
        };
        let mut built = build_tasks(&located, cycle_id, meetings_dir.as_deref());
        // Without a tick nothing can be archived, so no boundary is needed.
        let boundary_ms = if completions.is_empty() {
            None
        } else {
            crate::briefing::archive_boundary_ms(
                &draft_files,
                &self.env.repos(),
                cycle_id,
                self.env.now_ms(),
            )
        };
        apply_local_completions(
            &mut built.dto,
            &completions,
            &built.links,
            &built.scan.folders,
            boundary_ms,
        );
        Ok(built.dto)
    }

    /// Queues a `SetIssueState` outbox operation to close (when `done == true`) or reopen
    /// (when `done == false`) the GitHub issue backing `task_key`, when the project is linked
    /// to GitHub with issue sync enabled. Returns `true` if an operation was queued.
    pub fn sync_task_done(&self, cycle_id: &str, task_key: &str, done: bool) -> IpcResult<bool> {
        // A task of an unpublished draft has no issue, and its key holds a colon, which no
        // path built below may contain.
        if task_key.starts_with("draft:") || cycle_store::is_inbox(cycle_id) {
            return Ok(false);
        }
        let Some(located) = cycles::locate(&self.env.repos(), cycle_id)? else {
            return Ok(false);
        };
        if github_identity(&located.setting).is_err() {
            return Ok(false);
        }
        let issues_enabled = located
            .entry
            .cycle
            .as_ref()
            .and_then(|c| c.targets.github.as_ref())
            .is_none_or(|g| g.issues);
        if !issues_enabled {
            return Ok(false);
        }
        let cache = located
            .repo
            .issue_cache_path(cycle_id)
            .map(|p| IssueCache::load(&p))
            .unwrap_or_default();

        let issue_number = cycle_store::issue_number(task_key).or_else(|| {
            let (folder, item_id) = task_key.split_once('/')?;
            let meetings_dir = match located
                .entry
                .cycle
                .as_ref()
                .and_then(|c| c.targets.github.as_ref())
            {
                Some(g) => located.repo.meetings_dir_at(&g.path, cycle_id).ok()?,
                None => located.repo.meetings_dir(cycle_id).ok()?,
            };
            let text =
                std::fs::read_to_string(meetings_dir.join(folder).join("meeting.json")).ok()?;
            let draft = Draft::from_json_str(&text).ok()?;
            cache
                .links
                .iter()
                .find(|l| l.meeting == draft.meeting_id && l.item == item_id)
                .map(|l| l.number)
        });
        let Some(number) = issue_number else {
            return Ok(false);
        };

        let meeting_id = self.with_store(|s| {
            if let Some(link) = cache.links.iter().find(|l| l.number == number) {
                if s.get_meeting(&link.meeting)?.is_some() {
                    return Ok(Some(link.meeting.clone()));
                }
            }
            for op in s.list_ops(None)? {
                if op.kind == OutboxKind::CreateIssue {
                    let same_cycle = serde_json::from_str::<Value>(&op.payload)
                        .ok()
                        .and_then(|v| v.get("cycle").and_then(Value::as_str).map(str::to_owned))
                        .as_deref()
                        == Some(cycle_id);
                    let matched = same_cycle
                        && op
                            .result
                            .as_deref()
                            .and_then(|r| serde_json::from_str::<Value>(r).ok())
                            .and_then(|v| v.get("number").and_then(Value::as_u64))
                            == Some(number);
                    if matched && s.get_meeting(&op.meeting_id)?.is_some() {
                        return Ok(Some(op.meeting_id));
                    }
                }
            }
            Ok(None)
        })?;
        let Some(meeting_id) = meeting_id else {
            return Err(IpcError::new(
                "not_found",
                format!("GitHub issue #{number} is not linked to any local meeting"),
            ));
        };

        let now = self.env.now_ms();
        let action = if done { "close" } else { "reopen" };
        let prefix = format!("task-status:{number}:");
        let inserted = self.with_store_ipc(|s| {
            // Every status operation of this issue counts, also those that publishing and its
            // updates queued: after a change was taken back, ticking again has to act.
            let of_issue: Vec<_> = s
                .list_ops(None)?
                .into_iter()
                .filter(|o| o.kind == OutboxKind::SetIssueState)
                .filter(|o| {
                    serde_json::from_str::<publishers::plan::StatusPayload>(&o.payload)
                        .is_ok_and(|p| p.number == number && p.cycle == cycle_id)
                })
                .collect();
            let newest = of_issue
                .iter()
                // A failed operation of publishing changed nothing and may never be retried; a
                // failed tick still counts, as before.
                .filter(|o| match o.state {
                    OpState::Cancelled => false,
                    OpState::Failed => o.op_key.starts_with(&prefix),
                    _ => true,
                })
                // One that was left out changed nothing.
                .filter(|o| {
                    !o.result
                        .as_deref()
                        .and_then(|r| serde_json::from_str::<Value>(r).ok())
                        .is_some_and(|v| v.get("skipped").is_some())
                })
                .max_by_key(|o| o.id);
            let newest_open = newest.and_then(|o| {
                serde_json::from_str::<publishers::plan::StatusPayload>(&o.payload)
                    .ok()
                    .map(|p| p.open)
            });
            if newest_open == Some(!done) {
                return Ok(false);
            }
            let matching: Vec<_> = of_issue
                .iter()
                .filter(|o| o.meeting_id == meeting_id && o.op_key.starts_with(&prefix))
                .collect();
            let last_active = of_issue
                .iter()
                .filter(|o| o.meeting_id == meeting_id)
                .filter(|o| {
                    (o.op_key.starts_with(&prefix) && o.state != OpState::Cancelled)
                        || matches!(o.state, OpState::Queued | OpState::Running)
                })
                .max_by_key(|o| o.id);
            let prev_seq = matching
                .iter()
                .filter_map(|o| {
                    o.op_key
                        .strip_prefix(&prefix)
                        .and_then(|rest| rest.split(':').next())
                        .and_then(|n| n.parse::<u64>().ok())
                })
                .max()
                .unwrap_or(0);
            let seq = prev_seq + 1;
            let payload = publishers::plan::StatusPayload {
                cycle: cycle_id.to_string(),
                date: format_utc_date(now.max(0) as u64),
                proposal_id: format!("task-{number}-{seq}-{action}"),
                number,
                open: !done,
                reason: if done {
                    "Marked done in Blah Blah Bot".to_string()
                } else {
                    "Reopened in Blah Blah Bot".to_string()
                },
                quote: None,
                time_ms: None,
                anchor: None,
                withdrawn: false,
                expected_closed_at: None,
                since_op: None,
            };
            let payload_json = serde_json::to_string(&payload)
                .map_err(|e| IpcError::new("internal", format!("status payload: {e}")))?;
            let new_op = store::NewOp {
                meeting_id: meeting_id.clone(),
                target: OutboxTarget::Issues,
                kind: OutboxKind::SetIssueState,
                op_key: format!("task-status:{number}:{seq}:{action}"),
                payload: payload_json,
                after_op_key: last_active.map(|o| o.op_key.clone()),
            };
            let (_, inserted) = s.enqueue_op(&new_op, now)?;
            Ok(inserted)
        })?;
        if inserted {
            self.env.outbox_changed();
            self.wake();
        }
        Ok(inserted)
    }
}

/// Whether the approved "finished" change of `p` is on its way to GitHub or there.
fn completion_sent(ops: &[OutboxOp], p: &cycle_store::StatusProposal) -> bool {
    p.decision == Decision::Approved
        && p.status == ProposedStatus::Done
        && flow::status_change_queued(ops, &p.id, &p.target, false)
}

/// Records as done every task or topic whose approved change says it is finished and was
/// queued for GitHub. A completion that is there already is left as it is.
fn record_status_completions(store: &Store, draft: &Draft, now: i64) -> store::Result<()> {
    let ops = store.list_ops(Some(&draft.meeting_id))?;
    record_completions(store, draft, now, |p| completion_sent(&ops, p))
}

/// Records as done the targets of the approved "finished" changes that `counts` accepts.
fn record_completions(
    store: &Store,
    draft: &Draft,
    now: i64,
    counts: impl Fn(&cycle_store::StatusProposal) -> bool,
) -> store::Result<()> {
    let done = store.list_task_completions(&draft.cycle)?;
    for p in draft.status_proposals.iter().filter(|p| {
        p.decision == Decision::Approved && p.status == ProposedStatus::Done && counts(p)
    }) {
        if !done.iter().any(|c| c.task_key == p.target) {
            store.set_task_done(&draft.cycle, &p.target, true, Some(&draft.date), now)?;
        }
    }
    Ok(())
}

/// Opens again what the earlier approval of this meeting finished and `draft` no longer does.
/// A task the user ticked, one finished by a meeting of another day, or one that another
/// approved meeting of the same day (`others`) finishes too, stays.
fn withdraw_completions(
    store: &Store,
    earlier: &Draft,
    draft: &Draft,
    others: &[Draft],
) -> store::Result<()> {
    let finishes = |d: &Draft, target: &str| {
        d.status_proposals.iter().any(|p| {
            p.target == target
                && p.decision == Decision::Approved
                && p.status == ProposedStatus::Done
        })
    };
    if earlier.cycle != draft.cycle {
        return Ok(());
    }
    let done = store.list_task_completions(&draft.cycle)?;
    for row in done
        .iter()
        .filter(|c| c.closed_by_meeting.as_deref() == Some(&earlier.date))
    {
        let elsewhere = others
            .iter()
            .any(|o| o.date == earlier.date && finishes(o, &row.task_key));
        if finishes(earlier, &row.task_key) && !finishes(draft, &row.task_key) && !elsewhere {
            store.delete_task_completion(&draft.cycle, &row.task_key)?;
        }
    }
    Ok(())
}

/// Whether `op` is one that carries the status change of `p` out.
fn carries(op: &OutboxOp, p: &cycle_store::StatusProposal) -> bool {
    use publishers::correction::ReportUpdatePayload;
    use publishers::correction::{is_report_update_key, is_status_update_key};
    use publishers::plan::{status_key, CommitPayload, COMMIT_KEY};
    if op.kind == OutboxKind::SetIssueState {
        op.op_key == status_key(&p.id)
            || (is_status_update_key(&op.op_key)
                && op.op_key.rsplit(':').next() == Some(p.id.as_str()))
    } else if op.op_key == COMMIT_KEY {
        serde_json::from_str::<CommitPayload>(&op.payload)
            .is_ok_and(|c| c.topics_set.iter().any(|t| t.id == p.target))
    } else {
        is_report_update_key(&op.op_key)
            && serde_json::from_str::<ReportUpdatePayload>(&op.payload)
                .is_ok_and(|u| u.topics.iter().any(|t| t.proposal_id == p.id))
    }
}

/// Removes the record this meeting made for a finished change that `cancelled` carried and no
/// other operation does.
fn forget_cancelled_completions(
    store: &Store,
    draft: &Draft,
    cancelled: &OutboxOp,
) -> store::Result<()> {
    let done = store.list_task_completions(&draft.cycle)?;
    let ops = store.list_ops(Some(&draft.meeting_id))?;
    for p in draft.status_proposals.iter().filter(|p| {
        p.decision == Decision::Approved
            && p.status == ProposedStatus::Done
            && carries(cancelled, p)
            && !completion_sent(&ops, p)
    }) {
        let ours = done.iter().any(|c| {
            c.task_key == p.target && c.done && c.closed_by_meeting.as_deref() == Some(&draft.date)
        });
        if ours {
            store.delete_task_completion(&draft.cycle, &p.target)?;
        }
    }
    Ok(())
}

/// The tasks follow what an update queued: see [`record_status_completions`]. A change among
/// `sent` (proposal ids) is a new approval and also counts over an earlier withdrawal. For
/// every finished change that is not approved the record this meeting made is removed.
fn record_sent_statuses(
    store: &Store,
    draft: &Draft,
    sent: &[String],
    now: i64,
) -> store::Result<()> {
    record_status_completions(store, draft, now)?;
    let done = store.list_task_completions(&draft.cycle)?;
    let ops = store.list_ops(Some(&draft.meeting_id))?;
    for p in draft
        .status_proposals
        .iter()
        .filter(|p| p.status == ProposedStatus::Done)
    {
        let row = done.iter().find(|c| c.task_key == p.target);
        if completion_sent(&ops, p) {
            if sent.contains(&p.id) && !row.is_some_and(|c| c.done) {
                store.set_task_done(&draft.cycle, &p.target, true, Some(&draft.date), now)?;
            }
        } else if p.decision != Decision::Approved
            && row.is_some_and(|c| c.done && c.closed_by_meeting.as_deref() == Some(&draft.date))
        {
            store.delete_task_completion(&draft.cycle, &p.target)?;
        }
    }
    Ok(())
}

/// Moves the open issues the user ticked off in the application (kept in
/// `task_completions` under `#<number>`, `draft:<meeting>/<item>`, or `<folder>/<item>`) to
/// the done list, using the newest completion row when multiple keys exist. The same row
/// decides whether a done task is archived (the rule of the briefing).
fn apply_local_completions(
    dto: &mut CycleTasksDto,
    completions: &[store::TaskCompletion],
    links: &[cycle_store::issues::IssueLink],
    folders: &std::collections::HashMap<String, String>,
    boundary_ms: Option<i64>,
) {
    if completions.is_empty() {
        return;
    }
    let by_key: std::collections::HashMap<&str, &store::TaskCompletion> = completions
        .iter()
        .map(|c| (c.task_key.as_str(), c))
        .collect();
    let ticked = |number: u64| {
        let primary = format!("#{number}");
        let mut aliases: Vec<String> = Vec::new();
        for link in links.iter().filter(|l| l.number == number) {
            aliases.push(cycle_store::draft_key(&link.meeting, &link.item));
            if let Some(folder) = folders.get(&link.meeting) {
                aliases.push(format!("{folder}/{}", link.item));
            }
        }
        std::iter::once(primary.as_str())
            .chain(aliases.iter().map(String::as_str))
            .filter_map(|k| by_key.get(k).copied())
            .max_by_key(|c| (c.updated_unix_ms, c.task_key == primary))
            .filter(|c| c.done)
    };
    let (done_now, open): (Vec<_>, Vec<_>) = std::mem::take(&mut dto.open)
        .into_iter()
        .partition(|t| ticked(t.number).is_some());
    dto.open = open;
    dto.done.extend(done_now);
    for task in &mut dto.done {
        task.archived =
            ticked(task.number).is_some_and(|c| crate::briefing::is_archived_tick(c, boundary_ms));
    }
}

/// The meeting folders of a cycle, read once: the drafts by meeting id (for the text of
/// done tasks) and the folder names by meeting id (for the ticks made in the application).
#[derive(Default)]
struct MeetingScan {
    drafts: std::collections::HashMap<String, Draft>,
    folders: std::collections::HashMap<String, String>,
    /// How many `meeting.json` files were read.
    reads: usize,
}

/// Reads each `meeting.json` below `draft_dirs` and `folder_dir` once. For a meeting id found
/// twice the first one wins, as it did when each lookup scanned the folders by itself.
fn scan_meetings(draft_dirs: &[PathBuf], folder_dir: Option<&std::path::Path>) -> MeetingScan {
    let mut scan = MeetingScan::default();
    let mut dirs: Vec<&std::path::Path> = draft_dirs.iter().map(PathBuf::as_path).collect();
    if let Some(dir) = folder_dir {
        if !dirs.contains(&dir) {
            dirs.push(dir);
        }
    }
    for dir in dirs {
        let for_drafts = draft_dirs.iter().any(|d| d == dir);
        let for_folders = folder_dir == Some(dir);
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(text) = std::fs::read_to_string(entry.path().join("meeting.json")) else {
                continue;
            };
            scan.reads += 1;
            let Ok(draft) = Draft::from_json_str(&text) else {
                continue;
            };
            if for_folders {
                let folder = entry.file_name().to_string_lossy().into_owned();
                scan.folders
                    .entry(draft.meeting_id.clone())
                    .or_insert(folder);
            }
            if for_drafts {
                scan.drafts.entry(draft.meeting_id.clone()).or_insert(draft);
            }
        }
    }
    scan
}

struct TasksBuild {
    dto: CycleTasksDto,
    links: Vec<cycle_store::issues::IssueLink>,
    scan: MeetingScan,
}

/// The tasks of a cycle from the issue cache next to its clone.
pub fn tasks_of(located: &Located, cycle_id: &str) -> IpcResult<CycleTasksDto> {
    Ok(build_tasks(located, cycle_id, None).dto)
}

/// [`tasks_of`], also scanning the meeting folders for `folder_dir` (once, together with the
/// scan for the done tasks) and returning what the scan found.
fn build_tasks(
    located: &Located,
    cycle_id: &str,
    folder_dir: Option<&std::path::Path>,
) -> TasksBuild {
    // The Inbox is never linked to GitHub, even when its repository is.
    let identity = if cycle_store::is_inbox(cycle_id) {
        None
    } else {
        github_identity(&located.setting).ok()
    };
    let mut cache = located
        .repo
        .issue_cache_path(cycle_id)
        .map(|p| IssueCache::load(&p))
        .unwrap_or_default();
    // A cache of another repository (the project was moved and a refresh wrote it back, or the
    // clearing failed) must not show the old issues. An old file without a repo is kept.
    let of_this_repo = cache.repo.is_empty()
        || identity
            .as_ref()
            .is_none_or(|(r, _)| r.full_name().eq_ignore_ascii_case(&cache.repo));
    if !of_this_repo {
        cache = IssueCache::default();
    }
    let link_of = |number: u64| cache.links.iter().find(|l| l.number == number);
    // The text of an item that was made an issue, for the done list: the cache only knows
    // the numbers of closed issues. The meeting folders are read once for all of them.
    let wants_drafts = cache.closed.iter().any(|&n| link_of(n).is_some());
    let wants_folders = folder_dir.is_some() && !cache.links.is_empty();
    let scan = if wants_drafts || wants_folders {
        let dirs = if wants_drafts {
            cycles::previous_meeting_dirs(std::slice::from_ref(&located.setting), cycle_id)
        } else {
            Vec::new()
        };
        scan_meetings(&dirs, folder_dir.filter(|_| wants_folders))
    } else {
        MeetingScan::default()
    };
    let item_text = |meeting: &str, item: &str| -> Option<String> {
        scan.drafts
            .get(meeting)?
            .items
            .iter()
            .find(|i| i.id == item)
            .map(|i| i.text.clone())
    };
    let open = cache
        .issues
        .iter()
        .map(|i| TaskDto {
            number: i.number,
            title: i.title.clone(),
            assignee: i.assignee.clone(),
            url: i.url.clone(),
            meeting: link_of(i.number).map(|l| l.meeting.clone()),
            archived: false,
        })
        .collect();
    let done = cache
        .closed
        .iter()
        .map(|&number| {
            let link = link_of(number);
            let title = link
                .and_then(|l| item_text(&l.meeting, &l.item))
                .unwrap_or_else(|| format!("Issue #{number}"));
            TaskDto {
                number,
                title,
                assignee: None,
                url: None,
                meeting: link.map(|l| l.meeting.clone()),
                archived: false,
            }
        })
        .collect();
    let dto = CycleTasksDto {
        cycle_id: cycle_id.to_string(),
        repo: identity.map(|(r, _)| r.full_name()),
        as_of: cache.fetched_unix_ms.map(format_utc_date),
        open,
        done,
    };
    TasksBuild {
        dto,
        links: cache.links,
        scan,
    }
}

mod corrections;
pub use corrections::{CorrectionsDto, MeetingUpdateDto, PublishCorrectionsDto, ReportUpdateDto};

#[cfg(test)]
mod tests;
