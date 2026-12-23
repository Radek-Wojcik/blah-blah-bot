//! Issues: creating one per task item, writing a status change back, and reading the state of
//! the cycle's issues.
//!
//! * An issue carries no label, the participant's GitHub login as assignee
//!   (GitHub drops a login that cannot be assigned; the outcome says so), the due date, a
//!   link to the report and to the passage of the transcript, the quote, and a hidden marker
//!   `<!-- bbb:v1 cycle=.. meeting=.. item=.. t=.. -->` that ties it to its item.
//! * **No duplicates.** A request that was sent but whose answer was lost may have created
//!   the issue. A retry therefore looks for the marker among the cycle's issues first
//!   (`scan_first`) and reuses what it finds. GitHub's lists trail a write by a few seconds
//!   (measured against the real service, filtered or not), so a scan right after a creation
//!   can miss the new issue. Two things keep that from making a duplicate: the number of a
//!   created issue is handed to the caller at once (`publish_issue_tracked`) and a retry
//!   that knows it fetches that issue directly, which is consistent; and a retry after a
//!   lost answer comes after the outbox's back-off, which is longer than the lag.
//! * **Due date.** For a repository of an organisation that has an issue field named
//!   [`DUE_FIELD_NAME`] of type `date` the date is written to that field. Everything else
//!   (a personal repository, no such field, any error) gets a `Due: YYYY-MM-DD` line in the
//!   body. The field endpoints are the documented ones (`GET /orgs/{org}/issue-fields`,
//!   `PUT /repos/{o}/{r}/issues/{n}/issue-field-values`); their preview status and token
//!   permission could not be checked against a real server, which is why the line is the
//!   fallback for every failure.
//! * **Status.** Closing or reopening is a `PATCH` (skipped when the issue is already in that
//!   state) followed by a comment that carries a hidden marker; a retry finds the marker and
//!   does not comment twice.
//! * **Corrections.** A correction to a published meeting is a comment on the issue of the
//!   item it is about, with its own marker and the same comment-once rule. It never changes the
//!   state of the issue.

use std::time::Duration;

use cycle_store::issues::{
    belongs_to_cycle, parse_issue_record, IssueRecord, ItemMarker, StatusMarker, MAX_PAGES,
};
use cycle_store::CorrectionMarker;
use serde_json::{json, Value};

use super::{Github, RepoRef};
use crate::http::{ErrorKind, HttpError, Request};

/// The name of the organisation issue field a due date goes to.
pub const DUE_FIELD_NAME: &str = "Target date";
/// GitHub asks clients that create content in bulk to pace themselves; the dispatcher waits
/// this long between two writes to the same repository.
pub const WRITE_PACING: Duration = Duration::from_secs(1);
/// The API version the issue field endpoints are documented for.
const FIELDS_API_VERSION: &str = "2026-03-10";
const PER_PAGE: usize = 100;
const TITLE_CHARS: usize = 200;

fn invalid(message: impl Into<String>) -> HttpError {
    HttpError {
        kind: ErrorKind::InvalidRequest,
        message: message.into(),
        status: None,
        failure: store::Failure::Permanent,
    }
}

// ----- text ---------------------------------------------------------------------------------------

/// Keeps `@name` in text from the transcript from notifying anybody: a zero width space
/// after the `@` stops GitHub from reading it as a mention.
pub fn defuse_mentions(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        out.push(c);
        if c == '@'
            && chars
                .peek()
                .is_some_and(|n| n.is_alphanumeric() || *n == '_')
        {
            out.push('\u{200b}');
        }
    }
    out
}

fn clock(ms: u64) -> String {
    let s = ms / 1000;
    format!("{:02}:{:02}:{:02}", s / 3600, (s / 60) % 60, s % 60)
}

fn one_line(text: &str, max_chars: usize) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= max_chars {
        return flat;
    }
    let cut: String = flat.chars().take(max_chars.saturating_sub(3)).collect();
    format!("{}...", cut.trim_end())
}

fn quote_block(quote: &str) -> String {
    quote
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(|l| format!("> {}", defuse_mentions(l)))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The place of the meeting a comment or an issue points back to:
/// `From [meeting 2026-11-13](report) at [00:12:25](transcript#anchor)`.
fn origin_line(
    date: &str,
    report_url: Option<&str>,
    transcript_url: Option<&str>,
    anchor: Option<&str>,
    time_ms: Option<u64>,
) -> String {
    let meeting = match report_url {
        Some(url) => format!("[meeting {date}]({url})"),
        None => format!("meeting {date}"),
    };
    let at = time_ms.map(|t| {
        let time = clock(t);
        match (transcript_url, anchor) {
            (Some(url), Some(a)) => format!("[{time}]({url}#{a})"),
            (Some(url), None) => format!("[{time}]({url})"),
            _ => time,
        }
    });
    match at {
        Some(at) => format!("From {meeting} at {at}"),
        None => format!("From {meeting}"),
    }
}

// ----- creating an issue ----------------------------------------------------------------------

/// What an issue is made of.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssueSpec {
    pub cycle_id: String,
    pub meeting_id: String,
    pub item_id: String,
    pub title: String,
    /// Primary GitHub login of the assignee.
    pub assignee: Option<String>,
    /// Additional or full list of GitHub logins to assign to the issue.
    pub assignees: Vec<String>,
    /// `YYYY-MM-DD`.
    pub due: Option<String>,
    /// `YYYY-MM-DD`, the day of the meeting.
    pub meeting_date: String,
    /// Address of the published report.
    pub report_url: Option<String>,
    /// Address of the published `transcript.md`.
    pub transcript_url: Option<String>,
    /// `t-hh-mm-ss`, from `queue::transcript::anchor_at`.
    pub transcript_anchor: Option<String>,
    /// Where in the recording the item was said.
    pub time_ms: Option<u64>,
    pub quote: Option<String>,
    /// Description of the task, written at the top of the body.
    pub details: Option<String>,
}

impl IssueSpec {
    fn marker(&self) -> ItemMarker {
        ItemMarker {
            cycle: self.cycle_id.clone(),
            meeting: self.meeting_id.clone(),
            item: self.item_id.clone(),
            t_ms: self.time_ms,
        }
    }
}

/// The description of a task as it goes into an issue: nobody is notified by it, and no
/// HTML comment in it can pose as the marker of an item (the first marker of a body counts).
/// Line breaks are kept.
fn details_block(details: &str) -> String {
    defuse_mentions(details.trim()).replace("<!--", "<\u{200b}!--")
}

/// The body of an issue. `due_line` writes the due date as `Due: YYYY-MM-DD` (when the date
/// goes to an issue field it is left out).
pub fn issue_body(spec: &IssueSpec, due_line: bool) -> Result<String, HttpError> {
    let marker = spec
        .marker()
        .to_comment()
        .ok_or_else(|| invalid("the item cannot be linked to an issue: an id is not usable"))?;
    let mut parts: Vec<String> = Vec::new();
    if let Some(details) = spec
        .details
        .as_deref()
        .map(details_block)
        .filter(|d| !d.is_empty())
    {
        parts.push(details);
    }
    if let (true, Some(due)) = (due_line, &spec.due) {
        parts.push(format!("Due: {due}"));
    }
    parts.push(origin_line(
        &spec.meeting_date,
        spec.report_url.as_deref(),
        spec.transcript_url.as_deref(),
        spec.transcript_anchor.as_deref(),
        spec.time_ms,
    ));
    if let Some(q) = spec
        .quote
        .as_deref()
        .map(quote_block)
        .filter(|q| !q.is_empty())
    {
        parts.push(q);
    }
    parts.push(marker);
    Ok(parts.join("\n\n") + "\n")
}

/// How the due date was written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DueOutcome {
    /// The item has no due date.
    NotRequested,
    /// To the organisation's issue field.
    Field,
    /// As a `Due:` line in the body.
    Line,
    /// Neither worked (the issue exists without a date).
    Missing,
    /// The issue was already there; its date was not touched.
    Existing,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssueOutcome {
    pub number: u64,
    pub url: String,
    /// False when the issue was found by its marker instead of being created.
    pub created: bool,
    /// The login that ended up assigned.
    pub assigned: Option<String>,
    /// An assignee was asked for and GitHub did not take it (not a collaborator).
    pub assignee_dropped: bool,
    pub due: DueOutcome,
}

fn validate_cycle_id(cycle_id: &str) -> Result<(), HttpError> {
    let ok = !cycle_id.is_empty()
        && cycle_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'));
    if ok {
        Ok(())
    } else {
        Err(invalid("the project id is not usable"))
    }
}

fn login_of(user: &Value) -> Option<&str> {
    user.get("login").and_then(Value::as_str)
}

impl Github {
    fn repo_path(&self, repo: &RepoRef) -> String {
        format!("{}/repos/{}/{}", self.api, repo.owner, repo.name)
    }

    fn send_json(&self, request: Request) -> Result<Value, HttpError> {
        self.client.send(&self.authorised(request))?.json()
    }

    // ----- reading ---------------------------------------------------------------------------

    /// The cycle's issues of every state: the open ones first, then the closed ones, each
    /// most recently updated first, over at most `max_pages` pages of 100 per state (never
    /// more than [`MAX_PAGES`]). Pull requests are left out.
    ///
    /// Open and closed issues are queried separately, so closed issues and merged pull
    /// requests can never push an open issue out of the budget. Issues are queried without
    /// a `labels=` filter and matched client-side: an issue is kept when its hidden
    /// [`ItemMarker`] belongs to `cycle_id`, or when it has no marker at all and no
    /// `cycle:<other>` label of an earlier version (so hand-made issues remain visible in
    /// briefings). Known limit: a state with more than `MAX_PAGES` pages of issues is
    /// read only in part (the 500 most recently updated).
    pub fn list_cycle_issues(
        &self,
        repo: &RepoRef,
        cycle_id: &str,
        max_pages: u32,
    ) -> Result<Vec<IssueRecord>, HttpError> {
        self.scan_cycle_issues(repo, cycle_id, max_pages, &|_| false)
    }

    /// [`Github::list_cycle_issues`] that stops reading as soon as `stop` accepts a record,
    /// which is then the last one returned.
    fn scan_cycle_issues(
        &self,
        repo: &RepoRef,
        cycle_id: &str,
        max_pages: u32,
        stop: &dyn Fn(&IssueRecord) -> bool,
    ) -> Result<Vec<IssueRecord>, HttpError> {
        validate_cycle_id(cycle_id)?;
        let mut out = Vec::new();
        for state in ["open", "closed"] {
            for page in 1..=max_pages.clamp(1, MAX_PAGES) {
                let url = format!(
                    "{}/issues?state={state}&sort=updated&direction=desc&per_page={PER_PAGE}&page={page}",
                    self.repo_path(repo),
                );
                let value = self.send_json(Request::get(url))?;
                let list = value
                    .as_array()
                    .ok_or_else(|| invalid("the list of issues is malformed"))?;
                for entry in list {
                    let Some(record) = parse_issue_record(entry) else {
                        continue;
                    };
                    if !belongs_to_cycle(entry, record.marker.as_ref(), cycle_id) {
                        continue;
                    }
                    let done = stop(&record);
                    out.push(record);
                    if done {
                        return Ok(out);
                    }
                }
                if list.len() < PER_PAGE {
                    break;
                }
            }
        }
        Ok(out)
    }

    /// The issue made from this item, found by its marker among the issues of the
    /// repository (up to [`MAX_PAGES`] pages per state, most recently updated first; the
    /// scan ends at the first match). A list can miss an issue that was created seconds
    /// ago; a caller that knows the number should use [`Github::find_known_issue`].
    pub fn find_issue_by_marker(
        &self,
        repo: &RepoRef,
        marker: &ItemMarker,
    ) -> Result<Option<IssueRecord>, HttpError> {
        let is_it = |r: &IssueRecord| {
            r.marker.as_ref().is_some_and(|m| {
                m.cycle == marker.cycle && m.meeting == marker.meeting && m.item == marker.item
            })
        };
        let scanned = self.scan_cycle_issues(repo, &marker.cycle, MAX_PAGES, &is_it)?;
        Ok(scanned.into_iter().find(|r| is_it(r)))
    }

    /// The issue with this number, when it carries the marker of this item; `None` when it
    /// is gone or is something else. A direct fetch has no listing lag.
    fn find_known_issue(
        &self,
        repo: &RepoRef,
        number: u64,
        marker: &ItemMarker,
    ) -> Result<Option<IssueRecord>, HttpError> {
        let url = format!("{}/issues/{number}", self.repo_path(repo));
        let value = match self.send_json(Request::get(url)) {
            Ok(v) => v,
            Err(e) if matches!(e.status, Some(404 | 410)) => return Ok(None),
            Err(e) => return Err(e),
        };
        Ok(parse_issue_record(&value).filter(|r| {
            r.marker.as_ref().is_some_and(|m| {
                m.cycle == marker.cycle && m.meeting == marker.meeting && m.item == marker.item
            })
        }))
    }

    // ----- the due date field ------------------------------------------------------------------

    /// The id of the due date field of the organisation that owns `repo`, if it has one.
    /// A personal repository, a missing field and every refusal give `None`; a network
    /// failure gives `None` too but is asked again next time.
    fn due_field(&self, repo: &RepoRef) -> Option<u64> {
        let key = repo.owner.to_ascii_lowercase();
        if let Some(known) = self
            .due_fields
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key)
        {
            return *known;
        }
        let url = format!("{}/orgs/{}/issue-fields", self.api, repo.owner);
        let request = Request::get(url).header("X-GitHub-Api-Version", FIELDS_API_VERSION);
        let (answer, definitive) = match self.client.send(&self.authorised_with_version(request)) {
            Ok(response) => (response.json().ok(), true),
            Err(e) => (
                None,
                e.status
                    .is_some_and(|s| (400..500).contains(&s) && s != 429 && s != 408),
            ),
        };
        let id = answer.as_ref().and_then(|v| {
            v.as_array()?.iter().find_map(|f| {
                let named = f
                    .get("name")
                    .and_then(Value::as_str)
                    .is_some_and(|n| n.eq_ignore_ascii_case(DUE_FIELD_NAME));
                let date = f.get("data_type").and_then(Value::as_str) == Some("date");
                (named && date)
                    .then(|| f.get("id").and_then(Value::as_u64))
                    .flatten()
            })
        });
        if definitive {
            self.due_fields
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(key, id);
        }
        id
    }

    /// Like `authorised`, for a request that sets its own `X-GitHub-Api-Version`.
    fn authorised_with_version(&self, request: Request) -> Request {
        self.with_token(request.header("Accept", "application/vnd.github+json"))
    }

    // ----- creating -----------------------------------------------------------------------------

    /// Creates the issue of an item (or, with `scan_first`, reuses the one a lost answer
    /// left behind). Set `scan_first` on every attempt but the first.
    pub fn publish_issue(
        &self,
        repo: &RepoRef,
        spec: &IssueSpec,
        scan_first: bool,
    ) -> Result<IssueOutcome, HttpError> {
        self.publish_issue_tracked(repo, spec, scan_first, None, &mut |_| {})
    }

    /// [`Github::publish_issue`] for a caller that keeps a record of its own.
    ///
    /// `known` is the number an earlier attempt handed to `on_created`: that issue is
    /// fetched directly (no list is involved, so no listing lag) and reused when it carries
    /// this item's marker. `on_created` is called with the number as soon as GitHub has
    /// answered the creation, before anything else is written to the issue, so that a crash
    /// from then on cannot lead to a second issue.
    pub fn publish_issue_tracked(
        &self,
        repo: &RepoRef,
        spec: &IssueSpec,
        scan_first: bool,
        known: Option<u64>,
        on_created: &mut dyn FnMut(u64),
    ) -> Result<IssueOutcome, HttpError> {
        self.publish_issue_tracked_with_update(repo, spec, scan_first, known, false, on_created)
    }

    /// Like [`Github::publish_issue_tracked`], and when `update_existing` is `true` and an
    /// issue carrying this item's marker already exists, updates its title, body and assignees
    /// in place without creating a duplicate and without ever changing its open/closed state.
    pub fn publish_issue_tracked_with_update(
        &self,
        repo: &RepoRef,
        spec: &IssueSpec,
        scan_first: bool,
        known: Option<u64>,
        update_existing: bool,
        on_created: &mut dyn FnMut(u64),
    ) -> Result<IssueOutcome, HttpError> {
        validate_cycle_id(&spec.cycle_id)?;
        let title = one_line(&defuse_mentions(&spec.title), TITLE_CHARS);
        if title.is_empty() {
            return Err(invalid("the issue has no title"));
        }
        let marker = spec.marker();
        let mut existing = match known {
            Some(number) => self.find_known_issue(repo, number, &marker)?,
            None => None,
        };
        if existing.is_none() && scan_first {
            existing = self.find_issue_by_marker(repo, &marker)?;
        }
        let mut requested_logins: Vec<String> = Vec::new();
        if let Some(login) = &spec.assignee {
            let trimmed = login.trim();
            if !trimmed.is_empty() {
                requested_logins.push(trimmed.to_string());
            }
        }
        for login in &spec.assignees {
            let trimmed = login.trim();
            if !trimmed.is_empty()
                && !requested_logins
                    .iter()
                    .any(|existing| existing.eq_ignore_ascii_case(trimmed))
            {
                requested_logins.push(trimmed.to_string());
            }
        }
        if let Some(found) = existing {
            if !update_existing {
                return Ok(IssueOutcome {
                    number: found.number,
                    url: found.url.unwrap_or_default(),
                    created: false,
                    assigned: found.assignee,
                    assignee_dropped: false,
                    due: DueOutcome::Existing,
                });
            }
            let field = spec.due.as_ref().and_then(|_| self.due_field(repo));
            let due_line = spec.due.is_some() && field.is_none();
            let mut patch_body = json!({
                "title": title,
                "body": issue_body(spec, due_line)?,
            });
            if !requested_logins.is_empty() {
                patch_body["assignees"] = json!(requested_logins);
            }
            let patch_url = format!("{}/issues/{}", self.repo_path(repo), found.number);
            let patched = match self.send_json(Request::patch_json(patch_url.clone(), &patch_body))
            {
                Err(e) if e.status == Some(422) && !requested_logins.is_empty() => {
                    if let Some(fields) = patch_body.as_object_mut() {
                        fields.remove("assignees");
                    }
                    self.send_json(Request::patch_json(patch_url, &patch_body))?
                }
                other => other?,
            };
            let url = patched
                .get("html_url")
                .and_then(Value::as_str)
                .map(String::from)
                .or(found.url)
                .unwrap_or_default();
            let returned_logins: Vec<String> = patched
                .get("assignees")
                .and_then(Value::as_array)
                .map(|list| list.iter().filter_map(login_of).map(String::from).collect())
                .unwrap_or_default();
            let assigned = returned_logins.first().cloned().or(found.assignee);
            let assignee_dropped = requested_logins.iter().any(|req| {
                !returned_logins
                    .iter()
                    .any(|got| got.eq_ignore_ascii_case(req))
            });
            // A due date held in a custom field is not part of the body: write it there too.
            let due = match (&spec.due, field) {
                (Some(date), Some(field_id)) => {
                    if self
                        .set_due_field(repo, found.number, field_id, date)
                        .is_ok()
                    {
                        DueOutcome::Field
                    } else {
                        // The field did not take it: write the line after all.
                        let with_line = issue_body(spec, true)?;
                        let patch = Request::patch_json(
                            format!("{}/issues/{}", self.repo_path(repo), found.number),
                            &json!({ "body": with_line }),
                        );
                        if self.send_json(patch).is_ok() {
                            DueOutcome::Line
                        } else {
                            DueOutcome::Missing
                        }
                    }
                }
                (Some(_), None) => DueOutcome::Line,
                (None, _) => DueOutcome::NotRequested,
            };
            return Ok(IssueOutcome {
                number: found.number,
                url,
                created: false,
                assigned,
                assignee_dropped,
                due,
            });
        }
        // Where the due date goes: the field when the organisation has one, else the body.
        let field = spec.due.as_ref().and_then(|_| self.due_field(repo));
        let due_line = spec.due.is_some() && field.is_none();
        let mut body = json!({
            "title": title,
            "body": issue_body(spec, due_line)?,
        });
        if !requested_logins.is_empty() {
            body["assignees"] = json!(requested_logins);
        }
        let url = format!("{}/issues", self.repo_path(repo));
        let created = match self.send_json(Request::post_json(url.clone(), &body)) {
            // A login that does not exist is refused with 422 (one that exists but cannot be
            // assigned is dropped silently): the issue is worth more than its assignee, so
            // it is made without one and the outcome says so.
            Err(e) if e.status == Some(422) && !requested_logins.is_empty() => {
                if let Some(fields) = body.as_object_mut() {
                    fields.remove("assignees");
                }
                self.send_json(Request::post_json(url, &body))?
            }
            other => other?,
        };
        let number = created
            .get("number")
            .and_then(Value::as_u64)
            .ok_or_else(|| invalid("the answer of GitHub has no issue number"))?;
        on_created(number);
        let url = created
            .get("html_url")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let returned_logins: Vec<String> = created
            .get("assignees")
            .and_then(Value::as_array)
            .map(|list| list.iter().filter_map(login_of).map(String::from).collect())
            .unwrap_or_default();
        let assigned = returned_logins.first().cloned();
        let assignee_dropped = requested_logins.iter().any(|req| {
            !returned_logins
                .iter()
                .any(|got| got.eq_ignore_ascii_case(req))
        });

        let due = match (&spec.due, field) {
            (None, _) => DueOutcome::NotRequested,
            (Some(_), None) => DueOutcome::Line,
            (Some(date), Some(field_id)) => {
                if self.set_due_field(repo, number, field_id, date).is_ok() {
                    DueOutcome::Field
                } else {
                    // The field did not take it: write the line after all.
                    let with_line = issue_body(spec, true)?;
                    let patch = Request::patch_json(
                        format!("{}/issues/{number}", self.repo_path(repo)),
                        &json!({ "body": with_line }),
                    );
                    if self.send_json(patch).is_ok() {
                        DueOutcome::Line
                    } else {
                        DueOutcome::Missing
                    }
                }
            }
        };
        Ok(IssueOutcome {
            number,
            url,
            created: true,
            assigned,
            assignee_dropped,
            due,
        })
    }

    fn set_due_field(
        &self,
        repo: &RepoRef,
        number: u64,
        field_id: u64,
        date: &str,
    ) -> Result<(), HttpError> {
        let url = format!(
            "{}/issues/{number}/issue-field-values",
            self.repo_path(repo)
        );
        let body = json!({"issue_field_values": [{"field_id": field_id, "value": date}]});
        let request = Request::new(crate::http::Method::Put, url)
            .json(&body)
            .header("X-GitHub-Api-Version", FIELDS_API_VERSION);
        self.client.send(&self.authorised_with_version(request))?;
        Ok(())
    }

    // ----- status write-back ---------------------------------------------------------------------

    /// Closes (done) or reopens an issue and comments why, once. See the module notes.
    pub fn set_issue_status(
        &self,
        repo: &RepoRef,
        number: u64,
        spec: &StatusSpec,
    ) -> Result<StatusOutcome, HttpError> {
        self.set_issue_status_with_issue(repo, number, spec)
            .map(|(outcome, _)| outcome)
    }

    /// Same as [`Self::set_issue_status`], also returning the parsed [`cycle_store::OpenIssue`]
    /// from the GitHub response so callers can refresh their local issue cache without an extra
    /// HTTP round-trip.
    pub fn set_issue_status_with_issue(
        &self,
        repo: &RepoRef,
        number: u64,
        spec: &StatusSpec,
    ) -> Result<(StatusOutcome, Option<cycle_store::OpenIssue>), HttpError> {
        self.write_status(repo, number, spec, None, &mut |_| {})
            .map(|w| (w.outcome, w.issue))
    }

    /// Writes a status change back. `earlier` is what an earlier attempt at the same change
    /// reported to `on_changed`: the state is then not touched again and only the comment is
    /// owed. `on_changed` is called as soon as GitHub confirmed a change of state, before
    /// the comment, so that a crash in between cannot lose the fact that the application made
    /// it.
    ///
    /// A withdrawal ([`StatusSpec::withdrawal`]) is careful: an issue that is in the wanted
    /// state already gets no change and no comment, and an issue is reopened only when
    /// nobody closed it since the application did.
    pub fn write_status(
        &self,
        repo: &RepoRef,
        number: u64,
        spec: &StatusSpec,
        earlier: Option<&StatusChanged>,
        on_changed: &mut dyn FnMut(&StatusChanged),
    ) -> Result<StatusWrite, HttpError> {
        let marker = StatusMarker {
            meeting: spec.meeting_id.clone(),
            proposal: spec.proposal_id.clone(),
        };
        let marker_comment = marker
            .to_comment()
            .ok_or_else(|| invalid("the status change cannot be linked: an id is not usable"))?;
        let issue_url = format!("{}/issues/{number}", self.repo_path(repo));

        let current = self.send_json(Request::get(issue_url.clone()))?;
        let is_open = current.get("state").and_then(Value::as_str) != Some("closed");
        let mut changed = earlier.is_some();
        let mut closed_at = earlier.and_then(|e| e.closed_at.clone());
        let mut latest = current;
        if earlier.is_none() {
            if is_open == spec.open {
                if spec.withdrawal.is_some() {
                    return Ok(StatusWrite::untouched(&latest, false));
                }
            } else {
                if let (Some(withdrawal), true) = (&spec.withdrawal, spec.open) {
                    let not_planned =
                        latest.get("state_reason").and_then(Value::as_str) == Some("not_planned");
                    let closed_again = withdrawal.expected_closed_at.as_deref().is_some_and(|at| {
                        latest.get("closed_at").and_then(Value::as_str) != Some(at)
                    });
                    if not_planned || closed_again {
                        return Ok(StatusWrite::untouched(&latest, true));
                    }
                }
                let body = if spec.open {
                    json!({"state": "open", "state_reason": "reopened"})
                } else {
                    json!({"state": "closed", "state_reason": "completed"})
                };
                latest = self.send_json(Request::patch_json(issue_url.clone(), &body))?;
                changed = true;
                if !spec.open {
                    closed_at = closed_at_of(&latest);
                    if closed_at.is_none() {
                        closed_at = self
                            .send_json(Request::get(issue_url))
                            .ok()
                            .as_ref()
                            .and_then(closed_at_of);
                    }
                }
                on_changed(&StatusChanged {
                    closed_at: closed_at.clone(),
                });
            }
        }
        let issue = open_issue_of(&latest);
        let open = latest.get("state").and_then(Value::as_str) != Some("closed");

        let commented = self.comment_once(
            repo,
            number,
            &format!("{}\n\n{marker_comment}\n", spec.comment_text()),
            |body| StatusMarker::parse(body).is_some_and(|m| m == marker),
        )?;
        Ok(StatusWrite {
            outcome: StatusOutcome { changed, commented },
            issue,
            open,
            closed_at,
            foreign: false,
        })
    }

    /// Posts `text` as a comment on issue `number` unless a comment that `is_ours` accepts is
    /// there already (an earlier attempt posted it and its answer was lost). Returns whether a
    /// comment was posted now.
    fn comment_once(
        &self,
        repo: &RepoRef,
        number: u64,
        text: &str,
        is_ours: impl Fn(&str) -> bool,
    ) -> Result<bool, HttpError> {
        for page in 1..=MAX_PAGES {
            let url = format!(
                "{}/issues/{number}/comments?per_page={PER_PAGE}&page={page}",
                self.repo_path(repo)
            );
            let value = self.send_json(Request::get(url))?;
            let list = value.as_array().cloned().unwrap_or_default();
            if list
                .iter()
                .any(|c| c.get("body").and_then(Value::as_str).is_some_and(&is_ours))
            {
                return Ok(false);
            }
            if list.len() < PER_PAGE {
                break;
            }
        }
        self.send_json(Request::post_json(
            format!("{}/issues/{number}/comments", self.repo_path(repo)),
            &json!({ "body": text }),
        ))?;
        Ok(true)
    }

    // ----- corrections ---------------------------------------------------------------------------

    /// Comments a correction on the issue, once: a retry finds the comment by its marker.
    /// Returns whether a comment was posted now.
    pub fn comment_correction(
        &self,
        repo: &RepoRef,
        number: u64,
        spec: &CorrectionSpec,
    ) -> Result<bool, HttpError> {
        let marker = CorrectionMarker::short(&spec.cycle_id, &spec.meeting_id, &spec.correction_id);
        let comment = marker
            .to_comment()
            .ok_or_else(|| invalid("the correction cannot be linked: an id is not usable"))?;
        let text = format!("{}\n\n{comment}\n", spec.comment_text());
        self.comment_once(repo, number, &text, |body| {
            CorrectionMarker::parse(body).is_some_and(|m| m == marker)
        })
    }
}

/// A correction to post on the issue of an item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CorrectionSpec {
    pub cycle_id: String,
    pub meeting_id: String,
    /// The id of the correction (`c1`).
    pub correction_id: String,
    /// `YYYY-MM-DD`, the day of the meeting that is corrected.
    pub meeting_date: String,
    /// `YYYY-MM-DD`, the day the correction was written.
    pub correction_date: String,
    pub text: String,
    /// Address of the published report of the meeting.
    pub report_url: Option<String>,
    /// Address of the published correction file.
    pub file_url: Option<String>,
}

impl CorrectionSpec {
    /// The visible part of the comment.
    fn comment_text(&self) -> String {
        let meeting = match &self.report_url {
            Some(url) => format!("[meeting {}]({url})", self.meeting_date),
            None => format!("meeting {}", self.meeting_date),
        };
        let mut parts = vec![format!(
            "Correction to the {meeting}, written on {}:",
            self.correction_date
        )];
        let quoted = quote_block(&self.text);
        if !quoted.is_empty() {
            parts.push(quoted);
        }
        if let Some(url) = &self.file_url {
            parts.push(format!("[The correction note in the repository]({url})"));
        }
        parts.join("\n\n")
    }
}

/// A status change to write back to an issue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusSpec {
    pub meeting_id: String,
    /// The id of the proposal (`s2`).
    pub proposal_id: String,
    /// True reopens, false closes as done.
    pub open: bool,
    /// Why, in the words of the meeting; the user may have edited it.
    pub reason: String,
    pub quote: Option<String>,
    pub meeting_date: String,
    pub report_url: Option<String>,
    pub transcript_url: Option<String>,
    pub transcript_anchor: Option<String>,
    pub time_ms: Option<u64>,
    /// Set when this change takes back an earlier one whose approval was withdrawn.
    pub withdrawal: Option<Withdrawal>,
}

/// What a change that takes an earlier one back knows about it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Withdrawal {
    /// `closed_at` of GitHub right after the application closed the issue; `None` when it is
    /// not known (a change sent by an earlier version) or the change was a reopening.
    pub expected_closed_at: Option<String>,
}

/// A change of state that GitHub confirmed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusChanged {
    /// `closed_at` after closing; `None` after reopening or when GitHub did not say.
    pub closed_at: Option<String>,
}

/// What [`Github::write_status`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusWrite {
    pub outcome: StatusOutcome,
    pub issue: Option<cycle_store::OpenIssue>,
    /// The state of the issue as GitHub last reported it.
    pub open: bool,
    pub closed_at: Option<String>,
    /// A withdrawal was not carried out because somebody else changed the issue since.
    pub foreign: bool,
}

impl StatusWrite {
    fn untouched(latest: &Value, foreign: bool) -> Self {
        Self {
            outcome: StatusOutcome {
                changed: false,
                commented: false,
            },
            issue: open_issue_of(latest),
            open: latest.get("state").and_then(Value::as_str) != Some("closed"),
            closed_at: None,
            foreign,
        }
    }
}

fn closed_at_of(issue: &Value) -> Option<String> {
    issue
        .get("closed_at")
        .and_then(Value::as_str)
        .map(String::from)
}

fn open_issue_of(value: &Value) -> Option<cycle_store::OpenIssue> {
    parse_issue_record(value).map(|r| cycle_store::OpenIssue {
        number: r.number,
        title: r.title,
        assignee: r.assignee,
        url: r.url,
    })
}

impl StatusSpec {
    /// The visible part of the comment.
    fn comment_text(&self) -> String {
        if self.withdrawal.is_some() {
            let origin = origin_line(
                &self.meeting_date,
                self.report_url.as_deref(),
                self.transcript_url.as_deref(),
                self.transcript_anchor.as_deref(),
                self.time_ms,
            );
            return format!(
                "The approval of this change was withdrawn after the meeting of {}.\n\n{origin}",
                self.meeting_date
            );
        }
        let verb = if self.open {
            "Reopened"
        } else {
            "Marked as done"
        };
        let mut parts = vec![format!(
            "{verb} after the meeting of {}: {}",
            self.meeting_date,
            one_line(&defuse_mentions(&self.reason), 500)
        )];
        if let Some(q) = self
            .quote
            .as_deref()
            .map(quote_block)
            .filter(|q| !q.is_empty())
        {
            parts.push(q);
        }
        parts.push(origin_line(
            &self.meeting_date,
            self.report_url.as_deref(),
            self.transcript_url.as_deref(),
            self.transcript_anchor.as_deref(),
            self.time_ms,
        ));
        parts.join("\n\n")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StatusOutcome {
    /// The state was changed (false: the issue was in that state already).
    pub changed: bool,
    /// A comment was posted (false: an earlier attempt had posted it).
    pub commented: bool,
}

#[cfg(test)]
mod tests;
