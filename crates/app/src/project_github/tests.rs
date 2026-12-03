//! The GitHub step of the wizard against the fake GitHub: no real host, no real token.

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use publishers::http::HttpClient;
use publishers::testing::{FakeGithub, Visibility};
use store::Store;

use super::*;
use crate::secrets::MemorySecrets;

const TOKEN: &str = "ghp_fake0123456789abcdefghij";

fn client() -> HttpClient {
    HttpClient::with_timeouts(Duration::from_secs(2), Duration::from_secs(5))
}

fn secrets_for(api: &str, token: Option<&str>) -> MemorySecrets {
    let secrets = MemorySecrets::default();
    if let Some(token) = token {
        secrets
            .set(&secrets::github_token_entry(api).unwrap(), token)
            .unwrap();
    }
    secrets
}

fn github_request(owner: Option<&str>, confirmed: bool) -> GithubRepoRequestDto {
    GithubRepoRequestDto {
        name: "rover".into(),
        owner: owner.map(str::to_string),
        confirmed,
    }
}

fn wizard_request(github_repo: Option<&str>) -> WizardCreateProjectDto {
    WizardCreateProjectDto {
        mode: "auto".into(),
        repo_path: None,
        remote_url: None,
        id: "ROVER".into(),
        name: "Nomad Rover".into(),
        output_language: Some("en".into()),
        default_report_mode: None,
        github_repo: github_repo.map(str::to_string),
        discord_webhook_ref: None,
        local_save_enabled: None,
        local_save_dir: None,
    }
}

struct World {
    dir: test_tmp::TestDir,
    store: Store,
    settings: Settings,
}

impl World {
    fn new(name: &str) -> World {
        World {
            dir: test_tmp::TestDir::new(name),
            store: Store::open_in_memory().unwrap(),
            settings: Settings::default(),
        }
    }

    fn project_dir(&self) -> std::path::PathBuf {
        self.dir.path().join("projects").join("ROVER")
    }

    fn run(
        &mut self,
        req: WizardCreateProjectDto,
        attempt: Attempt,
    ) -> IpcResult<WizardCreateResultDto> {
        finish_in(
            &mut self.settings,
            &self.store,
            &self.store,
            self.dir.path(),
            req,
            attempt,
        )
    }
}

fn origin_of(dir: &Path) -> Option<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["remote", "get-url", "origin"])
        .output()
        .unwrap();
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn assert_local_only(world: &World, result: &WizardCreateResultDto, reason: GithubFallbackReason) {
    assert_eq!(result.github.status, GithubOutcomeStatus::LocalOnly);
    assert_eq!(result.github.reason, Some(reason));
    assert!(result.github.repo.is_none());
    assert!(world.project_dir().join(".git").exists());
    assert_eq!(origin_of(&world.project_dir()), None);
    assert_eq!(world.settings.cycle_repos.len(), 1);
    assert_eq!(world.settings.cycle_repos[0].remote, None);
    assert_eq!(world.settings.cycle_repos[0].github_repo, None);
    assert!(!result.github.message.contains(TOKEN));
    assert!(result.github.message.contains("local project folder"));
}

#[test]
fn the_status_only_says_whether_a_token_is_saved() {
    let api = "http://127.0.0.1:9";
    let none = secrets_for(api, None);
    let status = repo_status_in(&none, api).unwrap();
    assert!(!status.token_set);
    assert_eq!(status.host, "127.0.0.1");
    let some = secrets_for(api, Some(TOKEN));
    let status = repo_status_in(&some, api).unwrap();
    assert!(status.token_set);
    assert!(!format!("{status:?}").contains(TOKEN));
}

#[test]
fn a_confirmed_request_with_a_token_creates_a_private_repository_and_links_it() {
    let gh = FakeGithub::start();
    gh.require_token(TOKEN);
    let secrets = secrets_for(&gh.api_base(), Some(TOKEN));
    let attempt = attempt_create(
        &secrets,
        &gh.api_base(),
        client(),
        &github_request(None, true),
    );
    let mut world = World::new("wizard-gh-created");
    // A link typed into the wizard is replaced by the repository that was really created.
    let result = world
        .run(wizard_request(Some("typed/elsewhere")), attempt)
        .unwrap();

    assert_eq!(result.github.status, GithubOutcomeStatus::Created);
    assert_eq!(result.github.reason, None);
    assert_eq!(result.github.repo.as_deref(), Some("fake-bot/rover"));
    assert!(result.github.message.contains("private"));
    assert!(!result.github.message.contains(TOKEN));
    assert_eq!(result.cycle.id, "ROVER");
    assert!(result.cycle.targets.github.is_some());

    assert_eq!(
        gh.visibility_of("fake-bot/rover"),
        Some(Visibility::Private)
    );
    let sent = gh.requests_to("POST", "/user/repos");
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].json().unwrap()["private"], true);

    let clone_url = format!("{}/fake-bot/rover.git", gh.api_base());
    assert_eq!(
        origin_of(&world.project_dir()).as_deref(),
        Some(clone_url.as_str())
    );
    let entry = &world.settings.cycle_repos[0];
    assert_eq!(entry.remote.as_deref(), Some(clone_url.as_str()));
    assert_eq!(entry.github_repo.as_deref(), Some("fake-bot/rover"));
    assert_eq!(entry.github_api.as_deref(), Some(gh.api_base().as_str()));
}

#[test]
fn an_organization_owner_uses_the_organization_endpoint_and_the_own_login_does_not() {
    let gh = FakeGithub::start();
    gh.add_organization("nomad-org");
    let secrets = secrets_for(&gh.api_base(), Some(TOKEN));

    let attempt = attempt_create(
        &secrets,
        &gh.api_base(),
        client(),
        &github_request(Some("nomad-org"), true),
    );
    let mut world = World::new("wizard-gh-org");
    let result = world.run(wizard_request(None), attempt).unwrap();
    assert_eq!(result.github.repo.as_deref(), Some("nomad-org/rover"));
    assert_eq!(gh.requests_to("POST", "/orgs/nomad-org/repos").len(), 1);

    // The token's own login is the personal account (`/user/repos`), whatever the case.
    let gh = FakeGithub::start();
    let secrets = secrets_for(&gh.api_base(), Some(TOKEN));
    let attempt = attempt_create(
        &secrets,
        &gh.api_base(),
        client(),
        &github_request(Some("Fake-Bot"), true),
    );
    let mut world = World::new("wizard-gh-own-login");
    let result = world.run(wizard_request(None), attempt).unwrap();
    assert_eq!(result.github.repo.as_deref(), Some("fake-bot/rover"));
    assert_eq!(gh.requests_to("POST", "/user/repos").len(), 1);
    assert_eq!(gh.requests_to("POST", "/orgs/").len(), 0);
}

#[test]
fn without_a_token_nothing_is_sent_and_the_project_is_local_only() {
    let gh = FakeGithub::start();
    let secrets = secrets_for(&gh.api_base(), None);
    let attempt = attempt_create(
        &secrets,
        &gh.api_base(),
        client(),
        &github_request(None, true),
    );
    let mut world = World::new("wizard-gh-no-token");
    let result = world
        .run(wizard_request(Some("typed/elsewhere")), attempt)
        .unwrap();
    assert_local_only(&world, &result, GithubFallbackReason::NoToken);
    assert!(result.github.message.contains("Settings > Connectors"));
    assert_eq!(gh.request_count(), 0);
}

#[test]
fn nothing_is_sent_before_the_confirmation() {
    let gh = FakeGithub::start();
    let secrets = secrets_for(&gh.api_base(), Some(TOKEN));
    let attempt = attempt_create(
        &secrets,
        &gh.api_base(),
        client(),
        &github_request(None, false),
    );
    let mut world = World::new("wizard-gh-unconfirmed");
    let result = world.run(wizard_request(None), attempt).unwrap();
    assert_local_only(&world, &result, GithubFallbackReason::NotConfirmed);
    assert_eq!(gh.request_count(), 0);
}

#[test]
fn a_bad_repository_name_is_refused_before_the_network() {
    let gh = FakeGithub::start();
    let secrets = secrets_for(&gh.api_base(), Some(TOKEN));
    let mut request = github_request(None, true);
    request.name = "not a name".into();
    let attempt = attempt_create(&secrets, &gh.api_base(), client(), &request);
    let mut world = World::new("wizard-gh-bad-name");
    let result = world.run(wizard_request(None), attempt).unwrap();
    assert_local_only(&world, &result, GithubFallbackReason::InvalidName);
    assert_eq!(gh.request_count(), 0);
}

#[test]
fn a_rejected_token_falls_back_to_a_local_project_without_leaking_the_token() {
    let gh = FakeGithub::start();
    gh.require_token("ghp_the-right-one-0123456789");
    let secrets = secrets_for(&gh.api_base(), Some(TOKEN));
    let attempt = attempt_create(
        &secrets,
        &gh.api_base(),
        client(),
        &github_request(None, true),
    );
    let mut world = World::new("wizard-gh-401");
    let result = world.run(wizard_request(None), attempt).unwrap();
    assert_local_only(&world, &result, GithubFallbackReason::Failed);
    assert!(result.github.message.contains("rejected the saved token"));
    assert_eq!(gh.visibility_of("fake-bot/rover"), None);
}

#[test]
fn a_taken_name_falls_back_with_a_clear_message() {
    let gh = FakeGithub::start();
    gh.add_repo("fake-bot/rover", Visibility::Private);
    let secrets = secrets_for(&gh.api_base(), Some(TOKEN));
    let attempt = attempt_create(
        &secrets,
        &gh.api_base(),
        client(),
        &github_request(None, true),
    );
    let mut world = World::new("wizard-gh-422");
    let result = world.run(wizard_request(None), attempt).unwrap();
    assert_local_only(&world, &result, GithubFallbackReason::Failed);
    assert!(result
        .github
        .message
        .contains("already has a repository named rover"));
}

#[test]
fn a_forbidden_token_and_an_unknown_organization_fall_back() {
    let gh = FakeGithub::start();
    let secrets = secrets_for(&gh.api_base(), Some(TOKEN));
    let attempt = attempt_create(
        &secrets,
        &gh.api_base(),
        client(),
        &github_request(Some("ghost-org"), true),
    );
    let mut world = World::new("wizard-gh-404");
    let result = world.run(wizard_request(None), attempt).unwrap();
    assert_local_only(&world, &result, GithubFallbackReason::Failed);
    assert!(result.github.message.contains("ghost-org"));

    gh.forbid_repo_creation();
    let attempt = attempt_create(
        &secrets,
        &gh.api_base(),
        client(),
        &github_request(None, true),
    );
    let mut world = World::new("wizard-gh-403");
    let result = world.run(wizard_request(None), attempt).unwrap();
    assert_local_only(&world, &result, GithubFallbackReason::Failed);
    assert!(result
        .github
        .message
        .contains("not allowed to create repositories"));
}

#[test]
fn an_unreachable_github_falls_back_to_a_local_project() {
    let api = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        format!("http://{}", l.local_addr().unwrap())
    };
    let secrets = secrets_for(&api, Some(TOKEN));
    let attempt = attempt_create(&secrets, &api, client(), &github_request(None, true));
    let mut world = World::new("wizard-gh-offline");
    let result = world.run(wizard_request(None), attempt).unwrap();
    assert_local_only(&world, &result, GithubFallbackReason::Failed);
    assert!(result.github.message.contains("could not be reached"));
}

#[test]
fn only_a_new_project_folder_can_be_combined_with_a_new_repository() {
    let mut world = World::new("wizard-gh-existing");
    let mut req = wizard_request(None);
    req.mode = "existing".into();
    let attempt = fallback(GithubFallbackReason::NoToken, "x");
    assert_eq!(world.run(req, attempt.clone()).unwrap_err().code, "invalid");
    let mut req = wizard_request(None);
    req.id = "not valid!".into();
    assert_eq!(world.run(req, attempt).unwrap_err().code, "invalid");
    assert!(world.settings.cycle_repos.is_empty());
}

// ----- the repository of an existing project --------------------------------------------------

const ALL_TICKS: [&str; 3] = ["#12", "#3", "2026-11-10/t1"];

fn created_in(gh: &FakeGithub, name: &str) -> Attempt {
    let secrets = secrets_for(&gh.api_base(), Some(TOKEN));
    let mut req = github_request(None, true);
    req.name = name.into();
    attempt_create(&secrets, &gh.api_base(), client(), &req)
}

fn cache_file(world: &World) -> std::path::PathBuf {
    Repo::open(world.project_dir())
        .unwrap()
        .issue_cache_path("ROVER")
        .unwrap()
}

/// A project created as `fake-bot/rover`, with an issue cache file and three local ticks.
fn linked_world(gh: &FakeGithub, name: &str) -> World {
    let mut world = World::new(name);
    world
        .run(wizard_request(None), created_in(gh, "rover"))
        .unwrap();
    assert_eq!(
        world.settings.cycle_repos[0].github_repo.as_deref(),
        Some("fake-bot/rover")
    );
    for key in ALL_TICKS {
        world
            .store
            .set_task_done("ROVER", key, true, None, 1)
            .unwrap();
    }
    std::fs::write(cache_file(&world), "{}").unwrap();
    world
}

fn ticks(world: &World) -> Vec<String> {
    let mut keys: Vec<String> = world
        .store
        .list_task_completions("ROVER")
        .unwrap()
        .into_iter()
        .map(|c| c.task_key)
        .collect();
    keys.sort();
    keys
}

fn assert_untouched(world: &World) {
    let mut all = ALL_TICKS.map(str::to_string).to_vec();
    all.sort();
    assert_eq!(ticks(world), all);
    assert!(cache_file(world).exists());
}

fn start_recording(world: &World) {
    let m = store::Meeting {
        id: "m1".into(),
        title: "Standup".into(),
        started_unix_ms: 1,
        duration_ms: None,
        state: store::MeetingState::Recording,
        dir: "m1".into(),
    };
    world.store.create_meeting(&m).unwrap();
    world
        .store
        .set_report_settings(
            "m1",
            &store::ReportSettings {
                cycle_id: Some("ROVER".into()),
                report_mode: None,
                report_template: None,
                meeting_type: None,
                output_language: None,
                detail_level: None,
            },
        )
        .unwrap();
}

fn finish(world: &mut World, attempt: Attempt) -> IpcResult<GithubOutcomeDto> {
    finish_create_in(&mut world.settings, &world.store, "ROVER", None, attempt)
}

fn set_link(
    world: &mut World,
    repo: Option<&str>,
    api: Option<&str>,
) -> IpcResult<(CycleRepoSetting, Option<String>)> {
    let id = world.settings.cycle_repos[0].id.clone();
    set_github_repo_in(&world.store, &mut world.settings, &id, repo, api, None)
}

#[test]
fn creating_a_new_repository_for_a_linked_project_clears_the_old_issue_state() {
    let gh = FakeGithub::start();
    let mut world = linked_world(&gh, "p10b-switch");
    let outcome = finish(&mut world, created_in(&gh, "rover-two")).unwrap();
    assert_eq!(outcome.status, GithubOutcomeStatus::Created);
    assert!(outcome.linked);
    assert_eq!(outcome.repo.as_deref(), Some("fake-bot/rover-two"));
    assert!(!outcome.message.contains(TOKEN));

    let entry = &world.settings.cycle_repos[0];
    assert_eq!(entry.github_repo.as_deref(), Some("fake-bot/rover-two"));
    let clone_url = format!("{}/fake-bot/rover-two.git", gh.api_base());
    assert_eq!(
        origin_of(&world.project_dir()).as_deref(),
        Some(clone_url.as_str())
    );
    // The old cache and the ticks of the old issues are gone; other ticks stay.
    assert!(!cache_file(&world).exists());
    assert_eq!(ticks(&world), ["2026-11-10/t1"]);
}

#[test]
fn the_first_repository_of_a_local_project_keeps_every_tick() {
    let gh = FakeGithub::start();
    let mut world = World::new("p10b-first");
    world
        .run(
            wizard_request(None),
            fallback(GithubFallbackReason::NoToken, "x"),
        )
        .unwrap();
    world
        .store
        .set_task_done("ROVER", "#5", true, None, 1)
        .unwrap();
    std::fs::write(cache_file(&world), "{}").unwrap();

    let outcome = finish(&mut world, created_in(&gh, "rover")).unwrap();
    assert_eq!(outcome.status, GithubOutcomeStatus::Created);
    assert_eq!(ticks(&world), ["#5"]);
    assert!(cache_file(&world).exists());
}

#[test]
fn a_fallback_for_an_existing_project_changes_nothing() {
    let gh = FakeGithub::start();
    let mut world = linked_world(&gh, "p10b-fallback");
    let before = world.settings.cycle_repos.clone();
    let calls = gh.request_count();

    let secrets = secrets_for(&gh.api_base(), None);
    let attempt = attempt_create(
        &secrets,
        &gh.api_base(),
        client(),
        &github_request(None, true),
    );
    let outcome = finish(&mut world, attempt).unwrap();
    assert_eq!(outcome.status, GithubOutcomeStatus::LocalOnly);
    assert_eq!(outcome.reason, Some(GithubFallbackReason::NoToken));
    assert!(!outcome.message.contains("local project folder"));
    assert_eq!(world.settings.cycle_repos, before);
    assert_untouched(&world);

    // Not confirmed: nothing is sent either.
    let secrets = secrets_for(&gh.api_base(), Some(TOKEN));
    let attempt = attempt_create(
        &secrets,
        &gh.api_base(),
        client(),
        &github_request(None, false),
    );
    let outcome = finish(&mut world, attempt).unwrap();
    assert_eq!(outcome.reason, Some(GithubFallbackReason::NotConfirmed));
    assert_eq!(gh.request_count(), calls);
    assert_untouched(&world);

    // A refusal by GitHub keeps its reason and ends with the project being unchanged.
    let attempt = attempt_create(
        &secrets,
        &gh.api_base(),
        client(),
        &github_request(None, true),
    );
    let outcome = finish(&mut world, attempt).unwrap();
    assert_eq!(outcome.reason, Some(GithubFallbackReason::Failed));
    assert!(outcome.message.contains("already has a repository named"));
    assert!(outcome.message.ends_with(". The project was not changed."));
    assert!(!outcome.message.contains("local project folder"));
    assert_untouched(&world);
}

#[test]
fn a_cloned_project_cannot_get_a_new_repository() {
    let gh = FakeGithub::start();
    let mut world = linked_world(&gh, "p10b-clone");
    world.settings.cycle_repos[0].kind = RepoKind::Clone;
    let err =
        precheck_create_in(&world.store, &world.settings.cycle_repos, "ROVER", None).unwrap_err();
    assert_eq!(err.code, "invalid");
    // The repository was created already: the outcome says it was not linked, no error.
    let outcome = finish(&mut world, created_in(&gh, "x")).unwrap();
    assert!(!outcome.linked);
    assert_eq!(outcome.status, GithubOutcomeStatus::Created);
    assert_eq!(outcome.repo.as_deref(), Some("fake-bot/x"));
    assert_untouched(&world);
    let err =
        precheck_create_in(&world.store, &world.settings.cycle_repos, "GHOST", None).unwrap_err();
    assert_eq!(err.code, "not_found");
}

#[test]
fn a_project_that_became_busy_after_the_repository_was_created_is_reported_not_failed() {
    let gh = FakeGithub::start();
    let mut world = linked_world(&gh, "p10b-busy");
    // Before anything is sent the precheck refuses.
    start_recording(&world);
    let err =
        precheck_create_in(&world.store, &world.settings.cycle_repos, "ROVER", None).unwrap_err();
    assert_eq!(err.code, "busy");
    // The repository exists on GitHub, so the answer is an outcome with the URL, not an error.
    let outcome = finish(&mut world, created_in(&gh, "rover-two")).unwrap();
    assert_eq!(outcome.status, GithubOutcomeStatus::Created);
    assert!(!outcome.linked);
    assert_eq!(outcome.repo.as_deref(), Some("fake-bot/rover-two"));
    assert!(outcome.url.is_some());
    assert!(outcome.message.contains("fake-bot/rover-two"));
    assert!(outcome.message.contains("not linked"));
    assert!(outcome.message.contains("Use another existing repository"));
    assert_eq!(
        world.settings.cycle_repos[0].github_repo.as_deref(),
        Some("fake-bot/rover")
    );
    assert_untouched(&world);
}

#[test]
fn a_repository_that_cannot_be_linked_is_reported_not_failed() {
    let gh = FakeGithub::start();
    let mut world = linked_world(&gh, "p10b-nolink");
    let attempt = created_in(&gh, "rover-two");
    std::fs::remove_dir_all(world.project_dir()).unwrap();
    let outcome = finish(&mut world, attempt).unwrap();
    assert_eq!(outcome.status, GithubOutcomeStatus::Created);
    assert!(!outcome.linked);
    assert!(outcome.message.contains("not linked"));
    assert!(outcome.url.is_some());
    assert_eq!(
        world.settings.cycle_repos[0].github_repo.as_deref(),
        Some("fake-bot/rover")
    );
}

#[test]
fn the_busy_check_includes_the_meeting_the_recorder_works_on() {
    let gh = FakeGithub::start();
    let mut world = linked_world(&gh, "p10b-recorder");
    start_recording(&world);
    world
        .store
        .set_meeting_state("m1", store::MeetingState::Stopped, None)
        .unwrap();
    let repos = world.settings.cycle_repos.clone();
    assert!(precheck_create_in(&world.store, &repos, "ROVER", None).is_ok());
    let err = precheck_create_in(&world.store, &repos, "ROVER", Some("m1")).unwrap_err();
    assert_eq!(err.code, "busy");
    let id = repos[0].id.clone();
    let err = set_github_repo_in(
        &world.store,
        &mut world.settings,
        &id,
        Some("o/b"),
        Some(&gh.api_base()),
        Some("m1"),
    )
    .unwrap_err();
    assert_eq!(err.code, "busy");
    assert_untouched(&world);
}

#[test]
fn switching_the_linked_repository_clears_the_issue_state_and_refuses_when_busy() {
    let gh = FakeGithub::start();
    let mut world = linked_world(&gh, "p10b-set");
    let api = gh.api_base();

    // The same repository (any case) keeps everything.
    set_link(&mut world, Some("FAKE-BOT/rover"), Some(&api)).unwrap();
    assert_untouched(&world);

    // A switch while busy is refused and changes nothing.
    start_recording(&world);
    let err = set_link(&mut world, Some("o/b"), Some(&api)).unwrap_err();
    assert_eq!(err.code, "busy");
    assert_eq!(
        world.settings.cycle_repos[0].github_repo.as_deref(),
        Some("FAKE-BOT/rover")
    );
    assert_untouched(&world);

    // Idle again: the switch goes through and clears.
    world
        .store
        .set_meeting_state("m1", store::MeetingState::Stopped, None)
        .unwrap();
    let (setting, warning) = set_link(&mut world, Some("o/b"), Some(&api)).unwrap();
    assert!(warning.is_none());
    assert_eq!(setting.github_repo.as_deref(), Some("o/b"));
    assert_eq!(ticks(&world), ["2026-11-10/t1"]);
    assert!(!cache_file(&world).exists());
}

#[test]
fn a_disconnect_then_a_link_to_another_repository_does_not_keep_the_old_ticks() {
    let gh = FakeGithub::start();
    let mut world = linked_world(&gh, "p10b-none");
    let api = gh.api_base();

    // A to nothing already forgets what belonged to A.
    set_link(&mut world, None, Some(&api)).unwrap();
    assert_eq!(world.settings.cycle_repos[0].github_repo, None);
    assert_eq!(ticks(&world), ["2026-11-10/t1"]);
    assert!(!cache_file(&world).exists());

    // Nothing of A is left when B is linked: B's #12 is not A's #12.
    set_link(&mut world, Some("o/b"), Some(&api)).unwrap();
    assert_eq!(ticks(&world), ["2026-11-10/t1"]);

    // The first link of a project that was never linked is not destructive.
    let mut fresh = World::new("p10b-never");
    fresh
        .run(
            wizard_request(None),
            fallback(GithubFallbackReason::NoToken, "x"),
        )
        .unwrap();
    fresh
        .store
        .set_task_done("ROVER", "#5", true, None, 1)
        .unwrap();
    std::fs::write(cache_file(&fresh), "{}").unwrap();
    set_link(&mut fresh, Some("o/a"), Some(&api)).unwrap();
    assert_eq!(ticks(&fresh), ["#5"]);
    assert!(cache_file(&fresh).exists());
}

#[test]
fn a_link_derived_from_the_remote_counts_as_the_old_repository() {
    let gh = FakeGithub::start();
    let mut world = linked_world(&gh, "p10b-remote");
    // The project is not linked by `githubRepo` but its remote is on github.com.
    {
        let entry = &mut world.settings.cycle_repos[0];
        entry.github_repo = None;
        entry.github_api = None;
        entry.remote = Some("https://github.com/someone/old.git".into());
    }
    let setting = world.settings.cycle_repos[0].clone();
    // A disconnect that leaves the remote in place changes nothing.
    assert!(!is_repo_switch(&setting, None, None));
    assert!(is_repo_switch(&setting, Some("o/new"), None));
    assert!(!is_repo_switch(&setting, Some("someone/OLD"), None));
    set_link(&mut world, Some("o/new"), None).unwrap();
    assert_eq!(ticks(&world), ["2026-11-10/t1"]);
    assert!(!cache_file(&world).exists());
}

#[test]
fn a_cloned_project_switching_repository_clears_too() {
    let gh = FakeGithub::start();
    let mut world = linked_world(&gh, "p10b-clone-switch");
    world.settings.cycle_repos[0].kind = RepoKind::Clone;
    set_link(&mut world, Some("o/b"), Some(&gh.api_base())).unwrap();
    assert_eq!(ticks(&world), ["2026-11-10/t1"]);
    assert!(!cache_file(&world).exists());
}

#[test]
fn every_project_of_the_repository_is_cleared() {
    let gh = FakeGithub::start();
    let api = gh.api_base();
    let mut lab = crate::cycles::tests::Lab::new();
    lab.make_cycle("NOMAD");
    lab.make_cycle("OTHER");
    let id = lab.settings.cycle_repos[0].id.clone();
    publish_secrets::set_github_repo(&mut lab.settings.cycle_repos, &id, Some("o/a"), Some(&api))
        .unwrap();
    let repo = lab.repo();
    for cycle in ["NOMAD", "OTHER"] {
        lab.store
            .set_task_done(cycle, "#12", true, None, 1)
            .unwrap();
        lab.store
            .set_task_done(cycle, "2026-11-10/t1", true, None, 1)
            .unwrap();
        std::fs::write(repo.issue_cache_path(cycle).unwrap(), "{}").unwrap();
    }
    let preview = preview_change_in(
        &lab.store,
        &lab.settings.cycle_repos,
        &id,
        Some("o/b"),
        Some(&api),
        false,
    )
    .unwrap();
    assert!(preview.clears);
    assert_eq!(preview.forgotten_ticks, 2);

    let (_, warning) = set_github_repo_in(
        &lab.store,
        &mut lab.settings,
        &id,
        Some("o/b"),
        Some(&api),
        None,
    )
    .unwrap();
    assert!(warning.is_none());
    for cycle in ["NOMAD", "OTHER"] {
        let keys: Vec<String> = lab
            .store
            .list_task_completions(cycle)
            .unwrap()
            .into_iter()
            .map(|c| c.task_key)
            .collect();
        assert_eq!(keys, ["2026-11-10/t1"], "{cycle}");
        assert!(!repo.issue_cache_path(cycle).unwrap().exists(), "{cycle}");
    }
}

#[test]
fn a_failing_clear_is_a_warning_and_the_new_link_stays() {
    let gh = FakeGithub::start();
    let mut world = linked_world(&gh, "p10b-clear-fails");
    // A directory where the cache file is cannot be removed as a file.
    let cache = cache_file(&world);
    std::fs::remove_file(&cache).unwrap();
    std::fs::create_dir(&cache).unwrap();

    let (setting, warning) = set_link(&mut world, Some("o/b"), Some(&gh.api_base())).unwrap();
    assert_eq!(setting.github_repo.as_deref(), Some("o/b"));
    assert_eq!(
        world.settings.cycle_repos[0].github_repo.as_deref(),
        Some("o/b")
    );
    let warning = warning.expect("a warning");
    assert!(warning.contains("could not be fully cleared"));
    assert!(!warning.contains(TOKEN));
    // The ticks were still forgotten: they belong to the old repository.
    assert_eq!(ticks(&world), ["2026-11-10/t1"]);

    // The same for creating a repository: the outcome is linked, with the warning in it.
    let gh = FakeGithub::start();
    let mut world = linked_world(&gh, "p10b-clear-fails-create");
    let cache = cache_file(&world);
    std::fs::remove_file(&cache).unwrap();
    std::fs::create_dir(&cache).unwrap();
    let outcome = finish(&mut world, created_in(&gh, "rover-three")).unwrap();
    assert!(outcome.linked);
    assert!(outcome.message.contains("could not be fully cleared"));
    assert_eq!(
        world.settings.cycle_repos[0].github_repo.as_deref(),
        Some("fake-bot/rover-three")
    );
}

#[test]
fn nothing_is_deleted_when_the_link_is_refused() {
    let gh = FakeGithub::start();
    let mut world = linked_world(&gh, "p10b-refused");
    let err = set_link(&mut world, Some("not a repo"), Some(&gh.api_base())).unwrap_err();
    assert_eq!(err.code, "invalid");
    assert_untouched(&world);
}

#[test]
fn the_preview_counts_what_would_be_forgotten() {
    let gh = FakeGithub::start();
    let world = linked_world(&gh, "p10b-preview");
    let id = world.settings.cycle_repos[0].id.clone();
    let repos = &world.settings.cycle_repos;
    let api = gh.api_base();
    let p = preview_change_in(&world.store, repos, &id, Some("o/b"), Some(&api), false).unwrap();
    assert_eq!((p.clears, p.forgotten_ticks), (true, 2));
    let p = preview_change_in(&world.store, repos, &id, None, Some(&api), false).unwrap();
    assert_eq!((p.clears, p.forgotten_ticks), (true, 2));
    let p = preview_change_in(&world.store, repos, &id, None, None, true).unwrap();
    assert_eq!((p.clears, p.forgotten_ticks), (true, 2));
    let same = Some("FAKE-BOT/rover");
    let p = preview_change_in(&world.store, repos, &id, same, Some(&api), false).unwrap();
    assert_eq!((p.clears, p.forgotten_ticks), (false, 0));
    assert_untouched(&world);
}

#[test]
fn only_a_change_of_the_effective_repository_is_a_switch() {
    let mut setting = CycleRepoSetting {
        id: "r".into(),
        path: String::new(),
        remote: None,
        kind: RepoKind::Local,
        github_repo: None,
        github_api: None,
    };
    // Never linked: nothing to lose.
    assert!(!is_repo_switch(&setting, Some("o/a"), None));
    setting.github_repo = Some("o/a".into());
    assert!(!is_repo_switch(&setting, Some("O/A"), None));
    assert!(!is_repo_switch(&setting, Some("not a repo"), None));
    assert!(is_repo_switch(&setting, Some("o/b"), None));
    // A to nothing is a change too.
    assert!(is_repo_switch(&setting, None, None));
    assert!(is_repo_switch(&setting, Some(""), None));
    assert!(is_repo_switch(
        &setting,
        Some("o/a"),
        Some("https://ghe.example.com/api/v3")
    ));
}

#[test]
fn the_issue_list_ignores_a_cache_of_another_repository() {
    let gh = FakeGithub::start();
    let world = linked_world(&gh, "p10b-stale-cache");
    let located = cycles::locate(&world.settings.cycle_repos, "ROVER")
        .unwrap()
        .unwrap();
    let cache = cycle_store::IssueCache {
        repo: "someone/else".into(),
        label: "cycle:ROVER".into(),
        fetched_unix_ms: Some(1),
        issues: vec![cycle_store::OpenIssue {
            number: 12,
            title: "Old".into(),
            assignee: None,
            url: Some("u".into()),
        }],
        ..Default::default()
    };
    cache.save(&cache_file(&world)).unwrap();
    assert!(crate::publishing::tasks_of(&located, "ROVER")
        .unwrap()
        .open
        .is_empty());
    let own = cycle_store::IssueCache {
        repo: "FAKE-BOT/rover".into(),
        ..cache
    };
    own.save(&cache_file(&world)).unwrap();
    assert_eq!(
        crate::publishing::tasks_of(&located, "ROVER")
            .unwrap()
            .open
            .len(),
        1
    );
}
