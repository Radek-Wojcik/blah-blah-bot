//! Reading the state of a cycle's GitHub issues into the cache the briefing uses: which are
//! open, which were closed (by a person or by an approved status change) and which issue was
//! made from which item. Free of Tauri; the network and the credential store are parameters.
//!
//! A failure never stops anything: the briefing then uses the last cached state, as it did
//! before issues were read at all. A transient failure is retried a few times first; what is
//! reported is a short sentence, the full detail goes to the log only.

use cycle_store::issues::MAX_PAGES;
use cycle_store::{apply_fetch, IssueList, Repo};
use publishers::github::Github;
use publishers::http::{ErrorKind, HttpClient, HttpError};
use std::time::Duration;
use store::Failure;

use crate::publish_secrets::github_identity;
use crate::secrets::{self, SecretStore};
use crate::settings::CycleRepoSetting;

/// A client that does not hold up a briefing for long when the network is gone.
pub fn quick_client() -> HttpClient {
    HttpClient::with_timeouts(Duration::from_secs(5), Duration::from_secs(20))
}

/// How often a transient failure is tried again.
const RETRIES: usize = 2;

/// The waits before the attempts that follow a transient failure.
#[derive(Debug, Clone, Copy)]
pub struct Backoff {
    /// The wait before each retry.
    pub delays: [Duration; RETRIES],
    /// The longest wait, whatever the server asks for.
    pub max_wait: Duration,
}

impl Default for Backoff {
    /// Short and bounded; tests do not wait.
    fn default() -> Self {
        if cfg!(test) {
            return Self {
                delays: [Duration::ZERO; RETRIES],
                max_wait: Duration::ZERO,
            };
        }
        Self {
            delays: [Duration::from_millis(500), Duration::from_millis(1500)],
            max_wait: Duration::from_secs(3),
        }
    }
}

impl Backoff {
    /// The wait before retry number `retry` (from 0); `None`: do not try again.
    fn wait(&self, retry: usize, failure: Failure) -> Option<Duration> {
        let Failure::Transient { retry_after_ms } = failure else {
            return None;
        };
        let delay = *self.delays.get(retry)?;
        let asked = retry_after_ms.map_or(Duration::ZERO, |ms| {
            Duration::from_millis(u64::try_from(ms).unwrap_or(0))
        });
        Some(delay.max(asked).min(self.max_wait))
    }
}

/// Runs `attempt` again after a transient failure, as long as `backoff` allows.
fn with_retries<T>(
    backoff: &Backoff,
    mut sleep: impl FnMut(Duration),
    mut attempt: impl FnMut() -> Result<T, HttpError>,
) -> Result<T, HttpError> {
    let mut retry = 0;
    loop {
        let error = match attempt() {
            Ok(value) => return Ok(value),
            Err(error) => error,
        };
        let Some(wait) = backoff.wait(retry, error.failure()) else {
            return Err(error);
        };
        tracing::info!(detail = %error.message, "reading GitHub failed, trying again");
        sleep(wait);
        retry += 1;
    }
}

/// The sentence shown to the user; the detail of `error` belongs in the log.
fn human_message(error: &HttpError) -> String {
    match (error.kind, error.status) {
        (ErrorKind::RateLimited, _) => {
            "GitHub's rate limit was reached. Try again later.".to_string()
        }
        (ErrorKind::Connection | ErrorKind::Timeout, _) => {
            "GitHub could not be reached.".to_string()
        }
        (ErrorKind::Tls, _) => "A secure connection to GitHub could not be made.".to_string(),
        (ErrorKind::Redirect, _) => {
            "GitHub redirected the request. Check the repository address.".to_string()
        }
        (ErrorKind::Body, _) => "GitHub sent an answer that could not be read.".to_string(),
        (_, Some(503)) => "GitHub is temporarily unavailable (HTTP 503).".to_string(),
        (_, Some(408)) => "GitHub did not answer in time (HTTP 408).".to_string(),
        (_, Some(status @ (401 | 403))) => {
            format!("GitHub did not accept the access (HTTP {status}). Check your GitHub token.")
        }
        (_, Some(404)) => "GitHub could not find the repository (HTTP 404). Check the repository \
                           address and your GitHub token."
            .to_string(),
        (_, Some(status)) if status >= 500 => {
            format!("GitHub had a server error (HTTP {status}).")
        }
        (_, Some(status)) => format!("GitHub refused the request (HTTP {status})."),
        (_, None) => "The request to GitHub could not be made.".to_string(),
    }
}

/// Fetches the issues (all states, the most recently updated 500) of `cycle_id` from the
/// GitHub repository the registered repository points to, and stores them in the cache next
/// to the clone. `None` when the repository is not linked to GitHub (nothing to do). With no
/// token stored the request is anonymous, which reads a public repository.
///
/// Returns the list that is now in effect: fresh, or from the cache with the reason.
pub fn refresh_cycle_issues(
    store: &dyn SecretStore,
    setting: &CycleRepoSetting,
    repo: &Repo,
    cycle_id: &str,
    client: HttpClient,
) -> Option<IssueList> {
    refresh_cycle_issues_with(store, setting, repo, cycle_id, client, Backoff::default())
}

/// [`refresh_cycle_issues`] with the waits between attempts given.
pub fn refresh_cycle_issues_with(
    store: &dyn SecretStore,
    setting: &CycleRepoSetting,
    repo: &Repo,
    cycle_id: &str,
    client: HttpClient,
    backoff: Backoff,
) -> Option<IssueList> {
    // The Inbox never reads GitHub.
    if cycle_store::is_inbox(cycle_id) {
        return None;
    }
    let (github_repo, api) = github_identity(setting).ok()?;
    let host = publishers::github::api_host(&api)?;
    let token = store
        .get(&secrets::endpoint_key(secrets::GITHUB_TOKEN, &host))
        .unwrap_or_default();
    let cache_path = repo.issue_cache_path(cycle_id).ok()?;
    let fetched = Github::with_client(client, &api, &token)
        .and_then(|github| {
            with_retries(&backoff, std::thread::sleep, || {
                github.list_cycle_issues(&github_repo, cycle_id, MAX_PAGES)
            })
        })
        .map_err(|e| {
            tracing::warn!(
                cycle = cycle_id,
                status = ?e.status,
                detail = %e.message,
                "reading the issues failed"
            );
            human_message(&e)
        });
    Some(apply_fetch(
        fetched,
        &github_repo.full_name(),
        "",
        cycle_id,
        &cache_path,
    ))
}

/// [`refresh_cycle_issues`] for every cycle of a repository; returns one note per cycle whose
/// issues could not be refreshed (the cache stays in use).
pub fn refresh_repo_issues(
    store: &dyn SecretStore,
    setting: &CycleRepoSetting,
    client: impl Fn() -> HttpClient,
) -> Vec<String> {
    let Ok(repo) = Repo::open(&setting.path) else {
        return Vec::new();
    };
    let Ok(entries) = repo.list_cycles() else {
        return Vec::new();
    };
    let mut notes = Vec::new();
    for entry in entries.iter().filter(|e| e.is_valid()) {
        if let Some(list) = refresh_cycle_issues(store, setting, &repo, &entry.dir_name, client()) {
            if let Some(why) = list.error {
                notes.push(format!(
                    "the issues of {} could not be refreshed (the last known state is used): {why}",
                    entry.dir_name
                ));
            }
        }
    }
    notes
}

#[cfg(test)]
mod tests {
    use publishers::testing::{FakeGithub, Fault, Reply, Visibility};

    use super::*;
    use crate::cycles::load_cycle_data;
    use crate::cycles::tests::Lab;
    use crate::publish_secrets::{set_github_repo, set_github_token};
    use crate::secrets::MemorySecrets;

    const REPO: &str = "owner/rover";
    const TOKEN: &str = "ghp_MockTokenValue0123456789";

    fn client() -> HttpClient {
        HttpClient::with_timeouts(Duration::from_secs(2), Duration::from_secs(5))
    }

    fn linked(gh: &FakeGithub) -> Lab {
        let mut lab = Lab::new();
        lab.make_cycle("NOMAD");
        let id = lab.settings.cycle_repos[0].id.clone();
        set_github_repo(
            &mut lab.settings.cycle_repos,
            &id,
            Some(REPO),
            Some(&gh.api_base()),
        )
        .unwrap();
        lab
    }

    #[test]
    fn closed_issues_and_item_links_reach_the_next_briefing() {
        let gh = FakeGithub::start();
        gh.add_repo(REPO, Visibility::Private);
        gh.require_token(TOKEN);
        let lab = linked(&gh);
        let store = MemorySecrets::default();
        set_github_token(&store, Some(&gh.api_base()), TOKEN).unwrap();

        // Two issues made by the bot; a person closes one of them on GitHub.
        let api = Github::with_client(client(), &gh.api_base(), TOKEN).unwrap();
        let repo_ref = publishers::github::RepoRef::parse(REPO).unwrap();
        let open_one = gh_issue(&api, &repo_ref, "i1");
        let closed_one = gh_issue(&api, &repo_ref, "i2");
        gh.close_issue(REPO, closed_one);
        gh.add_issue(REPO, "By hand", &[]);

        let repo = lab.repo();
        let list = refresh_cycle_issues(&store, &lab.repos()[0], &repo, "NOMAD", client()).unwrap();
        assert!(!list.from_cache && list.error.is_none(), "{list:?}");
        assert_eq!(list.closed, [closed_one]);

        // The context data of the next meeting has them.
        let data = load_cycle_data(lab.repos(), "NOMAD", false)
            .unwrap()
            .unwrap();
        assert_eq!(data.closed_issue_ids, [closed_one.to_string()]);
        assert_eq!(data.issues.len(), 2, "the two open issues");
        let by_item = |item: &str| {
            data.issue_links
                .iter()
                .find(|l| l.item == item)
                .unwrap_or_else(|| panic!("no link for {item}"))
        };
        assert_eq!(by_item("i1").number, open_one);
        assert!(by_item("i1").open);
        assert!(!by_item("i2").open);
        assert_eq!(by_item("i2").meeting, "20261113-140501");

        // Reopened on GitHub: the next refresh sees it.
        gh.reopen_issue(REPO, closed_one);
        refresh_cycle_issues(&store, &lab.repos()[0], &repo, "NOMAD", client()).unwrap();
        let data = load_cycle_data(lab.repos(), "NOMAD", false)
            .unwrap()
            .unwrap();
        assert!(data.closed_issue_ids.is_empty());
        assert!(by_open(&data, "i2"));
    }

    fn by_open(data: &queue::context::CycleData, item: &str) -> bool {
        data.issue_links.iter().any(|l| l.item == item && l.open)
    }

    fn gh_issue(api: &Github, repo: &publishers::github::RepoRef, item: &str) -> u64 {
        api.publish_issue(
            repo,
            &publishers::github::IssueSpec {
                cycle_id: "NOMAD".into(),
                meeting_id: "20261113-140501".into(),
                item_id: item.into(),
                title: format!("Task {item}"),
                assignee: None,
                assignees: Vec::new(),
                due: None,
                meeting_date: "2026-11-13".into(),
                report_url: None,
                transcript_url: None,
                transcript_anchor: None,
                time_ms: None,
                quote: None,
                details: None,
            },
            false,
        )
        .unwrap()
        .number
    }

    #[test]
    fn a_failed_refresh_keeps_the_cached_state_and_says_why() {
        let gh = FakeGithub::start();
        gh.add_repo(REPO, Visibility::Private);
        gh.require_token(TOKEN);
        let lab = linked(&gh);
        let store = MemorySecrets::default();
        set_github_token(&store, Some(&gh.api_base()), TOKEN).unwrap();
        let first = gh.add_issue(REPO, "Closed later", &[]);
        gh.close_issue(REPO, first);
        let repo = lab.repo();
        refresh_cycle_issues(&store, &lab.repos()[0], &repo, "NOMAD", client()).unwrap();

        gh.go_offline();
        let list = refresh_cycle_issues(&store, &lab.repos()[0], &repo, "NOMAD", client()).unwrap();
        assert!(list.from_cache);
        assert_eq!(list.closed, [first], "the cached state stays in effect");
        let why = list.error.unwrap();
        assert!(!why.is_empty() && !why.contains(TOKEN), "{why}");
        let notes = refresh_repo_issues(&store, &lab.repos()[0], client);
        assert_eq!(notes.len(), 1);
        assert!(
            notes[0].contains("NOMAD") && !notes[0].contains(TOKEN),
            "{notes:?}"
        );
        let data = load_cycle_data(lab.repos(), "NOMAD", false)
            .unwrap()
            .unwrap();
        assert_eq!(data.closed_issue_ids, [first.to_string()]);

        // A wrong token is reported without the token.
        gh.go_online();
        set_github_token(
            &store,
            Some(&gh.api_base()),
            "ghp_WrongTokenValue9999999999",
        )
        .unwrap();
        let list = refresh_cycle_issues(&store, &lab.repos()[0], &repo, "NOMAD", client()).unwrap();
        assert!(list.from_cache);
        assert!(!list.error.unwrap().contains("WrongTokenValue"));
    }

    #[test]
    fn a_passing_outage_is_retried_and_a_lasting_one_is_told_in_plain_words() {
        let gh = FakeGithub::start();
        gh.add_repo(REPO, Visibility::Public);
        gh.add_issue(REPO, "Open", &[]);
        let lab = linked(&gh);
        let store = MemorySecrets::default();
        let repo = lab.repo();
        let refresh =
            || refresh_cycle_issues(&store, &lab.repos()[0], &repo, "NOMAD", client()).unwrap();

        gh.inject(Fault::Reply(Reply::empty(503)), 2);
        let list = refresh();
        assert!(!list.from_cache && list.error.is_none(), "{list:?}");

        gh.inject(Fault::Reply(Reply::empty(503)), 3);
        let before = gh.requests().len();
        let list = refresh();
        assert_eq!(
            list.error.as_deref(),
            Some("GitHub is temporarily unavailable (HTTP 503).")
        );
        assert_eq!(gh.requests().len() - before, 3, "two retries");

        gh.inject(Fault::Reply(Reply::empty(401)), 1);
        let before = gh.requests().len();
        let why = refresh().error.unwrap();
        assert!(why.contains("HTTP 401") && why.contains("token"), "{why}");
        assert_eq!(gh.requests().len() - before, 1, "not retried");
    }

    #[test]
    fn the_wait_follows_the_server_up_to_the_cap() {
        let backoff = Backoff {
            delays: [Duration::from_millis(500), Duration::from_millis(1500)],
            max_wait: Duration::from_secs(3),
        };
        let transient = |retry_after_ms| Failure::Transient { retry_after_ms };
        assert_eq!(
            backoff.wait(0, transient(None)),
            Some(Duration::from_millis(500))
        );
        assert_eq!(
            backoff.wait(1, transient(Some(2_000))),
            Some(Duration::from_secs(2))
        );
        assert_eq!(
            backoff.wait(0, transient(Some(90_000))),
            Some(Duration::from_secs(3))
        );
        assert_eq!(backoff.wait(2, transient(None)), None);
        assert_eq!(backoff.wait(0, Failure::Permanent), None);
    }

    #[test]
    fn a_repository_that_is_not_on_github_is_left_alone() {
        let lab = Lab::new();
        lab.make_cycle("NOMAD");
        let store = MemorySecrets::default();
        let repo = lab.repo();
        assert!(refresh_cycle_issues(&store, &lab.repos()[0], &repo, "NOMAD", client()).is_none());
        assert!(refresh_repo_issues(&store, &lab.repos()[0], client).is_empty());
    }

    #[test]
    fn a_public_repository_is_read_without_a_token() {
        let gh = FakeGithub::start();
        gh.add_repo(REPO, Visibility::Public);
        let lab = linked(&gh);
        let store = MemorySecrets::default();
        gh.add_issue(REPO, "Open", &[]);
        let repo = lab.repo();
        let list = refresh_cycle_issues(&store, &lab.repos()[0], &repo, "NOMAD", client()).unwrap();
        assert!(!list.from_cache, "{list:?}");
        assert_eq!(list.issues.len(), 1);
        assert!(gh
            .requests()
            .iter()
            .all(|r| r.header("authorization").is_none()));
    }
}
