//! Open issues of a cycle (GitHub Issues), read-only, with a cache so
//! the briefing still works offline.
//!
//! The token is a parameter of [`fetch_open_issues`]; nothing here reads it from disk or
//! the environment.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::briefing::TaskItem;
use crate::error::{CycleError, Result};
use crate::fsutil::write_atomic;
use crate::time::{format_utc_date, is_iso_date, now_unix_ms};

/// Pages of 100 issues fetched at most (500 most recently updated issues in the repository).
pub const MAX_PAGES: u32 = 5;
const PER_PAGE: usize = 100;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenIssue {
    pub number: u64,
    pub title: String,
    #[serde(default)]
    pub assignee: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
}

impl OpenIssue {
    /// The id used in the cycle context, for example `#12`.
    pub fn id(&self) -> String {
        format!("#{}", self.number)
    }
}

/// The cached list for one repository (and optional legacy label).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IssueCache {
    #[serde(default)]
    pub repo: String,
    #[serde(default)]
    pub label: String,
    /// When the list was fetched.
    #[serde(default)]
    pub fetched_unix_ms: Option<u64>,
    #[serde(default)]
    pub issues: Vec<OpenIssue>,
    /// Numbers of the cycle's issues that are closed (among the most recently updated ones).
    /// Old cache files have none.
    #[serde(default)]
    pub closed: Vec<u64>,
    /// True when `closed` came from a fetch of all states. A cache written before `closed`
    /// existed (or by an open-only fetch) has it false and an empty `closed`: it says nothing
    /// about which issues are closed.
    #[serde(default)]
    pub closed_known: bool,
    /// The issues created from meeting items, found by their marker, open or closed.
    #[serde(default)]
    pub links: Vec<IssueLink>,
    /// The `Due:` line of the issues made from meeting items, by number, open or closed.
    /// Publishing keeps it current also when it no longer overwrites a `meeting.json` that
    /// was edited by hand.
    #[serde(default)]
    pub dues: BTreeMap<u64, String>,
}

impl IssueCache {
    /// Gives every task that is (or was made into) an issue the due date of that issue: it
    /// wins over the date of the `meeting.json`. An issue without one leaves the task as it is.
    pub fn apply_dues(&self, tasks: &mut [TaskItem]) {
        for task in tasks {
            if let Some(due) = task.issue.and_then(|n| self.dues.get(&n)) {
                task.due = Some(due.clone());
            }
        }
    }

    /// Whether `closed` is trustworthy: it was read from GitHub (or holds numbers, which only
    /// such a read produces).
    pub fn closed_is_known(&self) -> bool {
        self.closed_known || !self.closed.is_empty()
    }

    /// Reads a cache file. A missing or unreadable file is an empty cache: the cache is only
    /// ever a fallback.
    pub fn load(path: &Path) -> IssueCache {
        fs::read_to_string(path)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        let text =
            serde_json::to_string_pretty(self).map_err(|e| CycleError::Other(e.to_string()))?;
        write_atomic(path, text.as_bytes())
    }
}

/// An issue created from an item of a meeting, found again through its hidden marker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IssueLink {
    pub number: u64,
    /// The meeting id (`20261113-140501`).
    pub meeting: String,
    /// The id of the item in that meeting's draft.
    pub item: String,
    #[serde(default)]
    pub open: bool,
}

// ----- markers --------------------------------------------------------------------------------

pub(crate) const MARKER_START: &str = "<!-- bbb:v1 ";
pub(crate) const MARKER_END: &str = " -->";

pub(crate) fn marker_value(v: &str) -> bool {
    !v.is_empty()
        && v.len() <= 64
        && v.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// The hidden comment of an issue body that ties the issue to the item it was made from:
/// `<!-- bbb:v1 cycle=NOMAD meeting=20261113-140501 item=i3 t=745000 -->`. It is how a retry
/// finds an issue that was created but not acknowledged, and how the next briefing knows an
/// item has an issue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemMarker {
    pub cycle: String,
    pub meeting: String,
    pub item: String,
    /// Where in the recording the item was said, in milliseconds.
    pub t_ms: Option<u64>,
}

impl ItemMarker {
    /// The comment, or `None` when a value could not be written safely.
    pub fn to_comment(&self) -> Option<String> {
        if !(marker_value(&self.cycle) && marker_value(&self.meeting) && marker_value(&self.item)) {
            return None;
        }
        let mut out = format!(
            "{MARKER_START}cycle={} meeting={} item={}",
            self.cycle, self.meeting, self.item
        );
        if let Some(t) = self.t_ms {
            out.push_str(&format!(" t={t}"));
        }
        out.push_str(MARKER_END);
        Some(out)
    }

    /// The first item marker in `text`.
    pub fn parse(text: &str) -> Option<ItemMarker> {
        markers(text).find_map(|tokens| {
            let get = |k: &str| {
                tokens
                    .iter()
                    .find_map(|t| t.strip_prefix(k).and_then(|v| v.strip_prefix('=')))
            };
            let (cycle, meeting, item) = (get("cycle")?, get("meeting")?, get("item")?);
            if ![cycle, meeting, item].iter().all(|v| marker_value(v)) {
                return None;
            }
            Some(ItemMarker {
                cycle: cycle.to_string(),
                meeting: meeting.to_string(),
                item: item.to_string(),
                t_ms: get("t").and_then(|t| t.parse().ok()),
            })
        })
    }
}

/// The hidden comment of a status comment: `<!-- bbb:v1 status meeting=.. proposal=s2 -->`.
/// A retry looks for it before commenting again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusMarker {
    pub meeting: String,
    pub proposal: String,
}

impl StatusMarker {
    pub fn to_comment(&self) -> Option<String> {
        if !(marker_value(&self.meeting) && marker_value(&self.proposal)) {
            return None;
        }
        Some(format!(
            "{MARKER_START}status meeting={} proposal={}{MARKER_END}",
            self.meeting, self.proposal
        ))
    }

    pub fn parse(text: &str) -> Option<StatusMarker> {
        markers(text).find_map(|tokens| {
            if tokens.first() != Some(&"status") {
                return None;
            }
            let get = |k: &str| {
                tokens
                    .iter()
                    .find_map(|t| t.strip_prefix(k).and_then(|v| v.strip_prefix('=')))
            };
            let (meeting, proposal) = (get("meeting")?, get("proposal")?);
            (marker_value(meeting) && marker_value(proposal)).then(|| StatusMarker {
                meeting: meeting.to_string(),
                proposal: proposal.to_string(),
            })
        })
    }
}

/// The tokens of every `<!-- bbb:v1 ... -->` comment in `text`.
pub(crate) fn markers(text: &str) -> impl Iterator<Item = Vec<&str>> {
    let mut rest = text;
    std::iter::from_fn(move || {
        let start = rest.find(MARKER_START)?;
        let after = &rest[start + MARKER_START.len()..];
        match after.find(MARKER_END) {
            Some(end) => {
                rest = &after[end + MARKER_END.len()..];
                Some(after[..end].split_whitespace().collect())
            }
            None => {
                rest = "";
                None
            }
        }
    })
}

// ----- records ----------------------------------------------------------------------------------

/// An issue as the list endpoint returns it, reduced to what the cycle needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssueRecord {
    pub number: u64,
    pub title: String,
    pub assignee: Option<String>,
    pub url: Option<String>,
    pub open: bool,
    /// The marker of the body, when the issue was made from a meeting item.
    pub marker: Option<ItemMarker>,
    /// The date of the `Due:` line of such an issue.
    pub due: Option<String>,
}

/// The date of the last `Due: YYYY-MM-DD` line of a body: the publisher writes it below the
/// description, and quoted lines start with `>`.
fn due_line(body: &str) -> Option<String> {
    body.lines()
        .rev()
        .filter_map(|l| l.trim_end().strip_prefix("Due: "))
        .find(|d| is_iso_date(d))
        .map(String::from)
}

/// Reads one entry of the list of issues; pull requests and malformed entries give `None`.
pub fn parse_issue_record(entry: &Value) -> Option<IssueRecord> {
    if entry.get("pull_request").is_some() {
        return None;
    }
    let issue = parse_issue(entry)?;
    let body = entry.get("body").and_then(Value::as_str);
    let marker = body.and_then(ItemMarker::parse);
    let due = marker.as_ref().and(body).and_then(due_line);
    Some(IssueRecord {
        number: issue.number,
        title: issue.title,
        assignee: issue.assignee,
        url: issue.url,
        open: entry.get("state").and_then(Value::as_str) != Some("closed"),
        marker,
        due,
    })
}

/// Whether a listed entry belongs to `cycle_id`: its marker names that cycle, or it has no
/// marker (a hand-made issue) and no `cycle:<other>` label from the time cycles were
/// labels. A legacy issue labelled `cycle:<other>` stays with that other cycle.
pub fn belongs_to_cycle(entry: &Value, marker: Option<&ItemMarker>, cycle_id: &str) -> bool {
    if let Some(m) = marker {
        return m.cycle == cycle_id;
    }
    let names: Vec<&str> = entry
        .get("labels")
        .and_then(Value::as_array)
        .map(|labels| {
            labels
                .iter()
                .filter_map(|l| l.get("name").and_then(Value::as_str).or_else(|| l.as_str()))
                .filter_map(|n| n.strip_prefix("cycle:"))
                .collect()
        })
        .unwrap_or_default();
    names.is_empty() || names.contains(&cycle_id)
}

impl IssueCache {
    /// The cache for a fetch of all states: open issues, closed numbers and the links of the
    /// issues that carry a marker of `cycle_id`.
    pub fn from_records(
        repo: &str,
        label: &str,
        cycle_id: &str,
        fetched_unix_ms: u64,
        records: &[IssueRecord],
    ) -> IssueCache {
        let mut cache = IssueCache {
            repo: repo.to_string(),
            label: label.trim().to_string(),
            fetched_unix_ms: Some(fetched_unix_ms),
            closed_known: true,
            ..IssueCache::default()
        };
        for r in records {
            // Records of another cycle (shared repository) never enter this cycle's cache.
            if r.marker.as_ref().is_some_and(|m| m.cycle != cycle_id) {
                continue;
            }
            if r.open {
                cache.issues.push(OpenIssue {
                    number: r.number,
                    title: r.title.clone(),
                    assignee: r.assignee.clone(),
                    url: r.url.clone(),
                });
            } else {
                cache.closed.push(r.number);
            }
            if let Some(due) = &r.due {
                cache.dues.insert(r.number, due.clone());
            }
            if let Some(m) = r.marker.as_ref().filter(|m| m.cycle == cycle_id) {
                cache.links.push(IssueLink {
                    number: r.number,
                    meeting: m.meeting.clone(),
                    item: m.item.clone(),
                    open: r.open,
                });
            }
        }
        cache
    }
}

/// Stores the outcome of a fetch of all issues of a cycle (`fetched`, from
/// `publishers::github::Github::list_cycle_issues`) in the cache at `cache_path`. A failure
/// returns the cached state for the same repository (accepting both unlabeled caches and
/// legacy `cycle:<id>` caches when `label` is empty) with its date and the reason, and
/// leaves the cache untouched.
pub fn apply_fetch(
    fetched: std::result::Result<Vec<IssueRecord>, String>,
    repo: &str,
    label: &str,
    cycle_id: &str,
    cache_path: &Path,
) -> IssueList {
    match fetched {
        Ok(records) => {
            let now = now_unix_ms();
            let cache = IssueCache::from_records(repo, label, cycle_id, now, &records);
            let error = cache
                .save(cache_path)
                .err()
                .map(|e| format!("cannot write the issue cache: {e}"));
            IssueList {
                issues: cache.issues,
                as_of_unix_ms: Some(now),
                from_cache: false,
                error,
                closed: cache.closed,
                links: cache.links,
            }
        }
        Err(message) => cached_list(cache_path, repo, label, Some(cycle_id), message),
    }
}

/// Whether `cache_label` matches the requested `label` (and optional `cycle_id`).
///
/// When `label` is empty, both caches written without a label and legacy caches that stored
/// `cycle:<cycle_id>` (or any `cycle:` label when `cycle_id` is not given) are accepted so
/// upgrading does not discard cached issue state.
fn cache_label_matches(cache_label: &str, label: &str, cycle_id: Option<&str>) -> bool {
    let (cache_label, label) = (cache_label.trim(), label.trim());
    if !label.is_empty() {
        return cache_label == label;
    }
    if cache_label.is_empty() {
        return true;
    }
    match cycle_id {
        Some(id) => cache_label == format!("cycle:{id}"),
        None => cache_label.starts_with("cycle:"),
    }
}

/// The cached list for `repo` and `label`, marked as such, with the reason it is used.
fn cached_list(
    cache_path: &Path,
    repo: &str,
    label: &str,
    cycle_id: Option<&str>,
    message: String,
) -> IssueList {
    let cache = IssueCache::load(cache_path);
    if cache.repo == repo && cache_label_matches(&cache.label, label, cycle_id) {
        IssueList {
            issues: cache.issues,
            as_of_unix_ms: cache.fetched_unix_ms,
            from_cache: true,
            error: Some(message),
            closed: cache.closed,
            links: cache.links,
        }
    } else {
        IssueList {
            issues: Vec::new(),
            as_of_unix_ms: None,
            from_cache: true,
            error: Some(message),
            closed: Vec::new(),
            links: Vec::new(),
        }
    }
}

/// The result of asking for the open issues.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssueList {
    pub issues: Vec<OpenIssue>,
    /// When the list was fetched (now for a fresh list, the cache date otherwise); `None`
    /// when there is neither a fetch nor a cache.
    pub as_of_unix_ms: Option<u64>,
    /// True when the network request failed and the cache was returned.
    pub from_cache: bool,
    /// Why the request failed.
    pub error: Option<String>,
    /// Numbers of closed issues (only a fetch of all states knows them).
    pub closed: Vec<u64>,
    /// Issues created from meeting items.
    pub links: Vec<IssueLink>,
}

impl IssueList {
    pub fn as_of_date(&self) -> Option<String> {
        self.as_of_unix_ms.map(format_utc_date)
    }
}

/// Fetches the open issues of `repo` (`owner/name`) from a GitHub-style REST API at
/// `api_base`, skipping pull requests, over at most [`MAX_PAGES`] pages (500 most recently
/// updated issues when `label` is empty). When `label` is non-empty, the query filters by
/// `labels=<label>`. With an empty label the result is repo-wide: it can hold the open
/// issues of every cycle of a shared repository; use [`fetch_open_issues_of_cycle`] to keep
/// one cycle. On success the list is stored in the cache file at `cache_path`. On any
/// failure (network, status, malformed body) the cached list for the same repository (and
/// matching label, accepting any legacy `cycle:` cache when `label` is empty) is returned
/// with its date and the reason.
pub fn fetch_open_issues(
    api_base: &str,
    repo: &str,
    label: &str,
    token: Option<&str>,
    cache_path: &Path,
) -> IssueList {
    fetch_open_issues_impl(api_base, repo, label, None, token, cache_path)
}

/// Like [`fetch_open_issues`] for the cycle `cycle_id`: with an empty `label`, issues whose
/// marker names another cycle (and legacy ones labelled `cycle:<other>`) are left out, and
/// a failure accepts only unlabeled caches and the legacy cache of this cycle.
pub fn fetch_open_issues_of_cycle(
    api_base: &str,
    repo: &str,
    label: &str,
    cycle_id: &str,
    token: Option<&str>,
    cache_path: &Path,
) -> IssueList {
    fetch_open_issues_impl(api_base, repo, label, Some(cycle_id), token, cache_path)
}

fn fetch_open_issues_impl(
    api_base: &str,
    repo: &str,
    label: &str,
    cycle_id: Option<&str>,
    token: Option<&str>,
    cache_path: &Path,
) -> IssueList {
    let label = label.trim();
    match fetch_all(api_base, repo, label, cycle_id, token) {
        Ok(issues) => {
            let now = now_unix_ms();
            let cache = IssueCache {
                repo: repo.to_string(),
                label: label.to_string(),
                fetched_unix_ms: Some(now),
                issues: issues.clone(),
                ..IssueCache::default()
            };
            let error = cache
                .save(cache_path)
                .err()
                .map(|e| format!("cannot write the issue cache: {e}"));
            IssueList {
                issues,
                as_of_unix_ms: Some(now),
                from_cache: false,
                error,
                closed: Vec::new(),
                links: Vec::new(),
            }
        }
        Err(message) => cached_list(cache_path, repo, label, cycle_id, message),
    }
}

fn valid_repo(repo: &str) -> bool {
    let ok = |s: &str| {
        !s.is_empty()
            && s != "."
            && s != ".."
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    };
    matches!(repo.split_once('/'), Some((owner, name)) if ok(owner) && ok(name))
}

fn percent_encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn validate_api_base(api_base: &str) -> std::result::Result<(), String> {
    let (scheme, rest) = api_base
        .split_once("://")
        .ok_or_else(|| "API address must be a URL".to_string())?;
    let scheme = scheme.to_ascii_lowercase();
    if scheme != "https" && scheme != "http" {
        return Err("API address must use https://".to_string());
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.contains('@') {
        return Err("API address must not contain credentials".to_string());
    }
    let host = if let Some(v6) = authority.strip_prefix('[') {
        v6.split(']').next().unwrap_or("")
    } else {
        authority.split(':').next().unwrap_or("")
    };
    if host.is_empty() {
        return Err("API address has no host".to_string());
    }
    let is_loopback = host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback());
    if scheme == "http" && !is_loopback {
        return Err("plain http:// is only allowed for loopback hosts; use https://".to_string());
    }
    Ok(())
}

fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(20)))
        .max_redirects(0)
        .max_redirects_will_error(false)
        .tls_config(
            ureq::tls::TlsConfig::builder()
                .provider(ureq::tls::TlsProvider::NativeTls)
                // Without roots ureq's native-tls connector panics on the first https request.
                .root_certs(ureq::tls::RootCerts::PlatformVerifier)
                .build(),
        )
        .build()
        .into()
}

fn fetch_all(
    api_base: &str,
    repo: &str,
    label: &str,
    cycle_id: Option<&str>,
    token: Option<&str>,
) -> std::result::Result<Vec<OpenIssue>, String> {
    validate_api_base(api_base)?;
    if !valid_repo(repo) {
        return Err(format!(
            "invalid repository name {repo:?}, expected owner/name"
        ));
    }
    let base = api_base.trim_end_matches('/');
    let agent = agent();
    let mut issues = Vec::new();
    for page in 1..=MAX_PAGES {
        let url = if label.is_empty() {
            format!(
                "{base}/repos/{repo}/issues?state=open&sort=updated&direction=desc&per_page={PER_PAGE}&page={page}"
            )
        } else {
            format!(
                "{base}/repos/{repo}/issues?state=open&labels={}&per_page={PER_PAGE}&page={page}",
                percent_encode(label)
            )
        };
        let mut request = agent
            .get(&url)
            .header("Accept", "application/vnd.github+json")
            .header("User-Agent", "blah-blah-bot")
            .header("X-GitHub-Api-Version", "2022-11-28");
        if let Some(token) = token.filter(|t| !t.is_empty()) {
            request = request.header("Authorization", &format!("Bearer {token}"));
        }
        let mut response = request.call().map_err(|e| format!("request failed: {e}"))?;
        let body = response
            .body_mut()
            .read_to_string()
            .map_err(|e| format!("cannot read the response: {e}"))?;
        let value: Value =
            serde_json::from_str(&body).map_err(|e| format!("malformed response: {e}"))?;
        let list = value
            .as_array()
            .ok_or_else(|| "malformed response: expected a list".to_string())?;
        for entry in list {
            // The issues endpoint also lists pull requests.
            if entry.get("pull_request").is_some() {
                continue;
            }
            if let Some(cycle) = cycle_id.filter(|_| label.is_empty()) {
                let marker = entry
                    .get("body")
                    .and_then(Value::as_str)
                    .and_then(ItemMarker::parse);
                if !belongs_to_cycle(entry, marker.as_ref(), cycle) {
                    continue;
                }
            }
            if let Some(issue) = parse_issue(entry) {
                issues.push(issue);
            }
        }
        if list.len() < PER_PAGE {
            break;
        }
    }
    Ok(issues)
}

fn parse_issue(entry: &Value) -> Option<OpenIssue> {
    let assignee = entry
        .pointer("/assignee/login")
        .or_else(|| entry.pointer("/assignees/0/login"))
        .and_then(Value::as_str)
        .map(String::from);
    Some(OpenIssue {
        number: entry.get("number")?.as_u64()?,
        title: entry.get("title")?.as_str()?.to_string(),
        assignee,
        url: entry
            .get("html_url")
            .and_then(Value::as_str)
            .map(String::from),
    })
}

#[cfg(test)]
pub(crate) mod mock {
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::sync::{Arc, Mutex};
    use std::thread::JoinHandle;

    /// Path and lower-cased headers of one request.
    pub type Request = (String, Vec<(String, String)>);

    /// A local HTTP server that answers each request with the next scripted response.
    pub struct MockServer {
        pub base: String,
        pub requests: Arc<Mutex<Vec<Request>>>,
        handle: Option<JoinHandle<()>>,
    }

    impl MockServer {
        /// `responses`: (status, body) per expected request, in order.
        pub fn start(responses: Vec<(u16, String)>) -> MockServer {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let base = format!("http://{}", listener.local_addr().unwrap());
            let requests = Arc::new(Mutex::new(Vec::new()));
            let log = Arc::clone(&requests);
            let handle = std::thread::spawn(move || {
                for (status, body) in responses {
                    let Ok((stream, _)) = listener.accept() else {
                        return;
                    };
                    serve(stream, status, &body, &log);
                }
            });
            MockServer {
                base,
                requests,
                handle: Some(handle),
            }
        }

        pub fn finish(mut self) -> Vec<Request> {
            if let Some(h) = self.handle.take() {
                h.join().unwrap();
            }
            self.requests.lock().unwrap().clone()
        }
    }

    fn serve(mut stream: TcpStream, status: u16, body: &str, log: &Mutex<Vec<Request>>) {
        let mut buf = Vec::new();
        let mut chunk = [0u8; 1024];
        while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
            match stream.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) => buf.extend_from_slice(&chunk[..n]),
            }
        }
        let text = String::from_utf8_lossy(&buf).into_owned();
        let mut lines = text.split("\r\n");
        let path = lines
            .next()
            .unwrap_or("")
            .split(' ')
            .nth(1)
            .unwrap_or("")
            .to_string();
        let headers = lines
            .take_while(|l| !l.is_empty())
            .filter_map(|l| l.split_once(": "))
            .map(|(k, v)| (k.to_ascii_lowercase(), v.to_string()))
            .collect();
        log.lock().unwrap().push((path, headers));
        let response = format!(
            "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let _ = stream.write_all(response.as_bytes());
        let _ = stream.flush();
    }
}

#[cfg(test)]
mod tests {
    use super::mock::MockServer;
    use super::*;
    use serde_json::json;

    #[test]
    fn agent_uses_the_platform_verifier() {
        let agent = agent();
        let tls = agent.config().tls_config();
        assert_eq!(tls.provider(), ureq::tls::TlsProvider::NativeTls);
        assert!(matches!(
            tls.root_certs(),
            ureq::tls::RootCerts::PlatformVerifier
        ));
    }

    /// A real TLS handshake with this agent (an unauthenticated HEAD of a public page);
    /// reaches the Internet, so it is not run in CI (docs/TESTING.md, section 14).
    #[test]
    #[ignore = "reaches the Internet: cargo test -p cycle-store https_handshake -- --ignored"]
    fn https_handshake_with_the_issues_agent() {
        let response = agent().head("https://github.com").call().expect("https");
        assert!(response.status().as_u16() < 500);
    }

    fn issue_json(n: u64, title: &str, assignee: Option<&str>, pr: bool) -> Value {
        let mut v = json!({
            "number": n,
            "title": title,
            "html_url": format!("https://example.invalid/issues/{n}"),
            "assignee": assignee.map(|a| json!({"login": a})),
        });
        if pr {
            v["pull_request"] = json!({"url": "x"});
        }
        v
    }

    fn page(items: Vec<Value>) -> (u16, String) {
        (200, Value::Array(items).to_string())
    }

    #[test]
    fn fetches_filters_pull_requests_and_caches() {
        let dir = test_tmp::TestDir::new("issues");
        let cache_path = dir.path().join("issues.json");
        let server = MockServer::start(vec![page(vec![
            issue_json(12, "Order the battery", Some("alex-example"), false),
            issue_json(13, "A pull request", None, true),
            issue_json(14, "Wiring", None, false),
        ])]);
        let list = fetch_open_issues(
            &server.base,
            "owner/rover",
            "",
            Some("secret-token"),
            &cache_path,
        );
        let requests = server.finish();
        assert!(!list.from_cache && list.error.is_none(), "{list:?}");
        assert_eq!(list.issues.len(), 2);
        assert_eq!(list.issues[0].id(), "#12");
        assert_eq!(list.issues[0].assignee.as_deref(), Some("alex-example"));
        assert_eq!(list.issues[1].assignee, None);
        assert!(list.as_of_date().unwrap().starts_with("20"));

        // Request shape: path without labels filter, token only in the header.
        assert_eq!(requests.len(), 1);
        let (path, headers) = &requests[0];
        assert_eq!(
            path,
            "/repos/owner/rover/issues?state=open&sort=updated&direction=desc&per_page=100&page=1"
        );
        let header = |name: &str| {
            headers
                .iter()
                .find(|(k, _)| k == name)
                .map(|(_, v)| v.as_str())
        };
        assert_eq!(header("authorization"), Some("Bearer secret-token"));
        assert_eq!(header("user-agent"), Some("blah-blah-bot"));
        assert!(!path.contains("secret-token"));

        // The cache holds the fresh list, and not the token.
        let cache_text = fs::read_to_string(&cache_path).unwrap();
        assert!(!cache_text.contains("secret-token"));
        let cache = IssueCache::load(&cache_path);
        assert_eq!(cache.issues, list.issues);
        assert_eq!(cache.label, "");
    }

    #[test]
    fn no_token_means_no_authorization_header() {
        let dir = test_tmp::TestDir::new("issues");
        let server = MockServer::start(vec![page(vec![])]);
        let list = fetch_open_issues(
            &server.base,
            "owner/rover",
            "",
            None,
            &dir.path().join("c.json"),
        );
        let requests = server.finish();
        assert!(list.issues.is_empty() && !list.from_cache);
        assert!(requests[0].1.iter().all(|(k, _)| k != "authorization"));
    }

    #[test]
    fn follows_pages_up_to_the_limit() {
        let dir = test_tmp::TestDir::new("issues");
        let full = |start: u64| {
            page(
                (start..start + 100)
                    .map(|n| issue_json(n, "t", None, false))
                    .collect(),
            )
        };
        let server = MockServer::start(vec![
            full(1),
            full(101),
            page(vec![issue_json(500, "last", None, false)]),
        ]);
        let list = fetch_open_issues(&server.base, "o/r", "", None, &dir.path().join("c.json"));
        let requests = server.finish();
        assert_eq!(list.issues.len(), 201);
        assert_eq!(requests.len(), 3);
        assert!(requests[2].0.ends_with("page=3"));

        // Never more than MAX_PAGES requests even when every page is full.
        let responses = (0..MAX_PAGES as u64).map(|p| full(p * 100 + 1)).collect();
        let server = MockServer::start(responses);
        let list = fetch_open_issues(&server.base, "o/r", "", None, &dir.path().join("d.json"));
        assert_eq!(server.finish().len(), MAX_PAGES as usize);
        assert_eq!(list.issues.len(), 100 * MAX_PAGES as usize);
    }

    #[test]
    fn failures_return_the_cache_with_its_date() {
        let dir = test_tmp::TestDir::new("issues");
        let cache_path = dir.path().join("issues.json");
        let cached = IssueCache {
            repo: "owner/rover".into(),
            label: String::new(),
            fetched_unix_ms: Some(1_794_000_000_000),
            issues: vec![OpenIssue {
                number: 7,
                title: "Cached".into(),
                assignee: None,
                url: None,
            }],
            ..IssueCache::default()
        };
        cached.save(&cache_path).unwrap();

        // Server error.
        let server = MockServer::start(vec![(500, "{}".into())]);
        let list = fetch_open_issues(&server.base, "owner/rover", "", None, &cache_path);
        server.finish();
        assert!(list.from_cache);
        assert_eq!(list.issues, cached.issues);
        assert_eq!(list.as_of_unix_ms, Some(1_794_000_000_000));
        assert!(list.error.as_deref().unwrap().contains("request failed"));

        // Malformed body.
        let server = MockServer::start(vec![(200, "not json".into())]);
        let list = fetch_open_issues(&server.base, "owner/rover", "", None, &cache_path);
        server.finish();
        assert!(list.from_cache && list.error.as_deref().unwrap().contains("malformed"));

        // Not a list (an API error object with status 200).
        let server = MockServer::start(vec![(200, "{\"message\":\"x\"}".into())]);
        let list = fetch_open_issues(&server.base, "owner/rover", "", None, &cache_path);
        server.finish();
        assert!(list.from_cache && list.issues == cached.issues);

        // Nothing is listening: connect the port, then close it.
        let closed = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            format!("http://{}", l.local_addr().unwrap())
        };
        let list = fetch_open_issues(&closed, "owner/rover", "", None, &cache_path);
        assert!(list.from_cache && list.issues == cached.issues && list.error.is_some());

        // The cache survives all failures untouched.
        assert_eq!(IssueCache::load(&cache_path), cached);
    }

    #[test]
    fn cache_for_another_label_is_not_used() {
        let dir = test_tmp::TestDir::new("issues");
        let cache_path = dir.path().join("issues.json");
        IssueCache {
            repo: "owner/rover".into(),
            label: "tag:other".into(),
            fetched_unix_ms: Some(1),
            issues: vec![OpenIssue {
                number: 1,
                title: "x".into(),
                assignee: None,
                url: None,
            }],
            ..IssueCache::default()
        }
        .save(&cache_path)
        .unwrap();
        let closed = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            format!("http://{}", l.local_addr().unwrap())
        };
        let list = fetch_open_issues(&closed, "owner/rover", "tag:alpha", None, &cache_path);
        assert!(list.issues.is_empty() && list.as_of_unix_ms.is_none() && list.error.is_some());
    }

    fn marker() -> ItemMarker {
        ItemMarker {
            cycle: "NOMAD".into(),
            meeting: "20261113-140501".into(),
            item: "i3".into(),
            t_ms: Some(745_000),
        }
    }

    #[test]
    fn the_item_marker_round_trips_inside_a_body() {
        let comment = marker().to_comment().unwrap();
        assert_eq!(
            comment,
            "<!-- bbb:v1 cycle=NOMAD meeting=20261113-140501 item=i3 t=745000 -->"
        );
        let body = format!("Order the battery\n\nFrom meeting.\n\n{comment}\n");
        assert_eq!(ItemMarker::parse(&body), Some(marker()));
        // Without a time.
        let mut m = marker();
        m.t_ms = None;
        assert_eq!(ItemMarker::parse(&m.to_comment().unwrap()), Some(m));
        // Not a marker: plain text, another version, a status marker, a missing key.
        for text in [
            "no marker here",
            "<!-- bbb:v2 cycle=A meeting=B item=c -->",
            "<!-- bbb:v1 status meeting=20261113-140501 proposal=s2 -->",
            "<!-- bbb:v1 cycle=A meeting=B -->",
            "<!-- bbb:v1 cycle=A meeting=B item=c",
            "<!-- other cycle=A meeting=B item=c -->",
            "",
        ] {
            assert_eq!(ItemMarker::parse(text), None, "{text}");
        }
        // Values that could break the comment are refused when writing and reading.
        let mut bad = marker();
        bad.item = "i3 -->".into();
        assert_eq!(bad.to_comment(), None);
        assert_eq!(
            ItemMarker::parse("<!-- bbb:v1 cycle=A meeting=B item=c<d -->"),
            None
        );
    }

    #[test]
    fn the_first_marker_wins_and_a_quoted_marker_still_counts_once() {
        let body =
            "<!-- bbb:v1 cycle=A meeting=M1 item=x -->\n<!-- bbb:v1 cycle=A meeting=M2 item=y -->";
        assert_eq!(ItemMarker::parse(body).unwrap().meeting, "M1");
    }

    #[test]
    fn the_status_marker_round_trips_and_is_not_an_item_marker() {
        let m = StatusMarker {
            meeting: "20261113-140501".into(),
            proposal: "s2".into(),
        };
        let comment = m.to_comment().unwrap();
        assert_eq!(
            comment,
            "<!-- bbb:v1 status meeting=20261113-140501 proposal=s2 -->"
        );
        assert_eq!(StatusMarker::parse(&format!("Done.\n{comment}")), Some(m));
        assert_eq!(StatusMarker::parse(&marker().to_comment().unwrap()), None);
        assert_eq!(ItemMarker::parse(&comment), None);
    }

    fn entry(n: u64, state: &str, body: &str, pr: bool) -> Value {
        let mut v = json!({
            "number": n,
            "title": format!("Issue {n}"),
            "state": state,
            "body": body,
            "html_url": format!("https://example.invalid/issues/{n}"),
            "assignee": {"login": "alex-example"},
        });
        if pr {
            v["pull_request"] = json!({"url": "x"});
        }
        v
    }

    #[test]
    fn records_split_into_open_closed_and_links() {
        let marked = |item: &str| {
            ItemMarker {
                item: item.into(),
                ..marker()
            }
            .to_comment()
            .unwrap()
        };
        let other_cycle = ItemMarker {
            cycle: "ROVER".into(),
            ..marker()
        }
        .to_comment()
        .unwrap();
        let entries = [
            entry(1, "open", &format!("text\n{}", marked("i1")), false),
            entry(2, "closed", &marked("i2"), false),
            entry(3, "open", "made by hand", false),
            entry(4, "closed", "", false),
            entry(5, "open", &marked("i5"), true),
            entry(6, "open", &other_cycle, false),
        ];
        let records: Vec<IssueRecord> = entries.iter().filter_map(parse_issue_record).collect();
        assert_eq!(records.len(), 5, "pull requests are skipped");
        let cache = IssueCache::from_records("o/r", "", "NOMAD", 7, &records);
        assert_eq!(
            cache.issues.iter().map(|i| i.number).collect::<Vec<_>>(),
            [1, 3],
            "issue 6 belongs to another cycle"
        );
        assert_eq!(cache.closed, [2, 4]);
        assert_eq!(
            cache.links,
            [
                IssueLink {
                    number: 1,
                    meeting: "20261113-140501".into(),
                    item: "i1".into(),
                    open: true
                },
                IssueLink {
                    number: 2,
                    meeting: "20261113-140501".into(),
                    item: "i2".into(),
                    open: false
                },
            ],
            "only issues with a marker of this cycle are linked"
        );
        assert_eq!(cache.fetched_unix_ms, Some(7));
    }

    #[test]
    fn an_old_cache_file_still_loads() {
        let dir = test_tmp::TestDir::new("issues");
        let path = dir.path().join("issues.json");
        fs::write(
            &path,
            r#"{"repo":"o/r","label":"cycle:A","fetched_unix_ms":5,"issues":[{"number":1,"title":"t"}]}"#,
        )
        .unwrap();
        let cache = IssueCache::load(&path);
        assert_eq!(cache.issues.len(), 1);
        assert!(cache.closed.is_empty() && cache.links.is_empty());
        // And a new one round-trips (without a label).
        let full = IssueCache::from_records(
            "o/r",
            "",
            "A",
            9,
            &[IssueRecord {
                number: 2,
                title: "x".into(),
                assignee: None,
                url: None,
                open: false,
                due: Some("2027-02-01".into()),
                marker: Some(ItemMarker {
                    cycle: "A".into(),
                    meeting: "M".into(),
                    item: "i".into(),
                    t_ms: None,
                }),
            }],
        );
        full.save(&path).unwrap();
        assert_eq!(IssueCache::load(&path), full);
    }

    #[test]
    fn a_cycle_fetch_without_label_leaves_out_other_cycles_and_whitespace_label_is_empty() {
        let dir = test_tmp::TestDir::new("issues");
        let cache_path = dir.path().join("issues.json");
        let mine = ItemMarker {
            item: "i1".into(),
            ..marker()
        }
        .to_comment()
        .unwrap();
        let theirs = ItemMarker {
            cycle: "ROVER".into(),
            ..marker()
        }
        .to_comment()
        .unwrap();
        let mut legacy = issue_json(4, "Legacy rover", None, false);
        legacy["labels"] = json!([{"name": "cycle:ROVER"}]);
        let mut a = issue_json(1, "Mine", None, false);
        a["body"] = json!(mine);
        let mut b = issue_json(2, "Theirs", None, false);
        b["body"] = json!(theirs);
        let server = MockServer::start(vec![page(vec![
            a,
            b,
            issue_json(3, "By hand", None, false),
            legacy,
        ])]);
        let list = fetch_open_issues_of_cycle(
            &server.base,
            "owner/rover",
            "  ",
            "NOMAD",
            None,
            &cache_path,
        );
        server.finish();
        let numbers: Vec<u64> = list.issues.iter().map(|i| i.number).collect();
        assert_eq!(numbers, [1, 3]);
        assert_eq!(IssueCache::load(&cache_path).label, "", "label is trimmed");

        // Offline: the cache of this cycle is accepted, the legacy cache of another is not.
        let offline = fetch_open_issues_of_cycle(
            "http://127.0.0.1:9",
            "owner/rover",
            " ",
            "NOMAD",
            None,
            &cache_path,
        );
        assert!(offline.from_cache && offline.as_of_unix_ms.is_some());
        assert!(cache_label_matches("cycle:NOMAD", "", Some("NOMAD")));
        assert!(!cache_label_matches("cycle:ROVER", " ", Some("NOMAD")));
        assert!(cache_label_matches(" ", "", Some("NOMAD")));
    }

    #[test]
    fn apply_fetch_stores_a_success_and_falls_back_to_the_cache_on_failure() {
        let dir = test_tmp::TestDir::new("issues");
        let path = dir.path().join("issues.json");
        let record = IssueRecord {
            number: 3,
            title: "Closed one".into(),
            assignee: None,
            url: None,
            open: false,
            marker: None,
            due: None,
        };
        let list = apply_fetch(Ok(vec![record]), "o/r", "", "A", &path);
        assert!(!list.from_cache && list.error.is_none());
        assert_eq!(list.closed, [3]);
        assert!(list.as_of_unix_ms.is_some());

        let failed = apply_fetch(Err("offline".into()), "o/r", "", "A", &path);
        assert!(failed.from_cache);
        assert_eq!(failed.error.as_deref(), Some("offline"));
        assert_eq!(failed.closed, [3], "the closed issues come from the cache");
        assert_eq!(failed.as_of_unix_ms, list.as_of_unix_ms);

        let other_repo = apply_fetch(Err("offline".into()), "o/other", "", "A", &path);
        assert!(other_repo.closed.is_empty() && other_repo.as_of_unix_ms.is_none());
    }

    #[test]
    fn legacy_cycle_label_cache_is_accepted_on_upgrade() {
        let dir = test_tmp::TestDir::new("issues");
        let path = dir.path().join("issues.json");
        fs::write(
            &path,
            r#"{"repo":"o/r","label":"cycle:NOMAD","fetched_unix_ms":5,"issues":[{"number":7,"title":"Old"}],"closed":[2],"closed_known":true}"#,
        )
        .unwrap();

        // Matching cycle accepts the legacy cache when fetching without a label.
        let hit = apply_fetch(Err("offline".into()), "o/r", "", "NOMAD", &path);
        assert!(hit.from_cache);
        assert_eq!(hit.issues.len(), 1);
        assert_eq!(hit.issues[0].number, 7);
        assert_eq!(hit.closed, [2]);
        assert_eq!(hit.as_of_unix_ms, Some(5));

        // A different cycle does not reuse another cycle's legacy cache.
        let miss = apply_fetch(Err("offline".into()), "o/r", "", "ROVER", &path);
        assert!(miss.issues.is_empty() && miss.as_of_unix_ms.is_none());

        // fetch_open_issues with empty label also accepts the legacy cache on failure.
        let closed = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            format!("http://{}", l.local_addr().unwrap())
        };
        let open_hit = fetch_open_issues(&closed, "o/r", "", None, &path);
        assert!(open_hit.from_cache);
        assert_eq!(open_hit.issues.len(), 1);
        assert_eq!(open_hit.issues[0].number, 7);
    }

    #[test]
    fn invalid_repo_names_never_reach_the_network() {
        let dir = test_tmp::TestDir::new("issues");
        for bad in ["rover", "a/b/c", "../x", "owner/na me", "/x", "owner/"] {
            let list = fetch_open_issues(
                "http://127.0.0.1:1",
                bad,
                "",
                None,
                &dir.path().join("c.json"),
            );
            assert!(
                list.error
                    .as_deref()
                    .unwrap()
                    .contains("invalid repository"),
                "{bad}"
            );
        }
    }

    #[test]
    fn non_loopback_plain_http_and_bad_schemes_are_refused() {
        let dir = test_tmp::TestDir::new("issues");
        for bad in [
            "http://api.github.com",
            "http://example.com:8080",
            "file:///etc/passwd",
            "ftp://example.com",
            "https://user:pass@api.github.com",
            "not-a-url",
        ] {
            let list = fetch_open_issues(
                bad,
                "owner/rover",
                "",
                Some("tok"),
                &dir.path().join("c.json"),
            );
            assert!(list.from_cache || list.error.is_some(), "{bad}");
            assert!(list.error.is_some(), "expected error for {bad}");
        }
        assert!(validate_api_base("https://api.github.com").is_ok());
        assert!(validate_api_base("http://127.0.0.1:8080").is_ok());
        assert!(validate_api_base("http://localhost:8080").is_ok());
    }
}
