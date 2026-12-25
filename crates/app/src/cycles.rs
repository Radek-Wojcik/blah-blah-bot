//! Cycle logic of the application, free of Tauri: the registered repositories, the payloads
//! of the cycle screens, the report mode gate, the participants of a cycle and the source
//! that gives the extraction stages their cycle.
//!
//! Functions take the list of registered repositories (`&[CycleRepoSetting]`), a `&Store`
//! and plain values, so every rule is tested against a temporary repository. The commands in
//! `cycle_commands.rs` are thin wrappers.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use cycle_store::schema::is_identifier;
use cycle_store::{
    learn_project_style, merge_manual_sections, Cycle, CycleEntry, DiscordBot, DiscordRef,
    DiscordTarget, Draft, GithubTarget, GlossaryEntry, IssueCache, LanguageSetting, Languages,
    NotionProperties, NotionTarget, Participant, ProjectStyle, PublishMode, Repo, ReportMode,
    Section, StyleSection, Template, TemplateSection, Topic, TopicStatus, ValidationIssue,
};
use knowledge::sources::SourceError;
use knowledge::state::Knowledge;
use queue::context::{CycleData, CycleSource};
use queue::RunError;
use serde::{Deserialize, Serialize};
use store::{ParticipantInfo, ReportSettings, Store, SyncOutcome};

use crate::ipc::{IpcError, IpcResult};
use crate::settings::{CycleRepoSetting, LastReport, RepoKind, Settings};

/// Id of the repository the application creates itself.
pub const DEFAULT_REPO_ID: &str = "local";
/// Folder of that repository under the application data folder.
pub const DEFAULT_REPO_DIR: &str = "cycles-repo";
/// Folder under the data folder that holds clones made by the application.
pub const CLONES_DIR: &str = "cycle-repos";

// ----- payloads ----------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IssueDto {
    pub path: String,
    pub message: String,
}

impl From<&ValidationIssue> for IssueDto {
    fn from(i: &ValidationIssue) -> Self {
        Self {
            path: i.path.clone(),
            message: i.message.clone(),
        }
    }
}

fn issue_dtos(issues: &[ValidationIssue]) -> Vec<IssueDto> {
    issues.iter().map(Into::into).collect()
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct LanguagesDto {
    pub asr: LanguageSetting,
    pub output: LanguageSetting,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DiscordRefDto {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CycleParticipantDto {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub github: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub discord: Option<DiscordRefDto>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GlossaryDto {
    pub term: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StyleSectionDto {
    pub id: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    #[serde(default)]
    pub manual: bool,
    #[serde(default)]
    pub render_empty: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectStyleDto {
    #[serde(default)]
    pub sections: Vec<StyleSectionDto>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub item_style: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub learned_from: Vec<String>,
}

impl From<&ProjectStyle> for ProjectStyleDto {
    fn from(s: &ProjectStyle) -> Self {
        Self {
            sections: s
                .sections
                .iter()
                .map(|sec| StyleSectionDto {
                    id: sec.id.clone(),
                    title: sec.title.clone(),
                    description: sec.description.clone(),
                    manual: sec.manual,
                    render_empty: sec.render_empty,
                })
                .collect(),
            item_style: s.item_style.clone(),
            learned_from: s.learned_from.clone(),
        }
    }
}

impl From<ProjectStyleDto> for ProjectStyle {
    fn from(d: ProjectStyleDto) -> Self {
        Self {
            sections: d
                .sections
                .into_iter()
                .map(|sec| StyleSection {
                    id: sec.id,
                    title: sec.title,
                    description: sec.description,
                    manual: sec.manual,
                    render_empty: sec.render_empty,
                })
                .collect(),
            item_style: d.item_style,
            learned_from: d.learned_from,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ReportDto {
    pub default_mode: ReportMode,
    pub default_template: String,
    pub instruction: String,
    /// Meeting type to template name.
    pub by_type: BTreeMap<String, String>,
    /// Whether Auto mode applies the learned project style.
    pub follow_style: bool,
    /// Learned report structure of the project; absent when not yet learned or reset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub style: Option<ProjectStyleDto>,
    /// Set by "Reset style": saving then clears the style instead of keeping the stored one.
    #[serde(skip_serializing)]
    pub reset_style: bool,
    /// How much detail the report has (Short / Standard / Detailed).
    pub detail_level: cycle_store::DetailLevel,
}

impl Default for ReportDto {
    fn default() -> Self {
        let r = cycle_store::Report::default();
        Self {
            default_mode: r.default_mode,
            default_template: r.default_template,
            instruction: r.instruction,
            by_type: r.by_type,
            follow_style: r.follow_style,
            style: r.style.as_ref().map(Into::into),
            reset_style: false,
            detail_level: r.detail_level,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GithubTargetDto {
    pub path: String,
    /// `None` (absent): the project follows the global rule of the preferences.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub publish: Option<PublishMode>,
    /// Create issues for task items and write back status changes.
    #[serde(default = "default_true")]
    pub issues: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscordTargetDto {
    /// A `cred:` reference, never the webhook URL. Exactly one of `webhook` and `bot`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub webhook: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bot: Option<DiscordBotDto>,
    /// `None` (absent): the project follows the global rule of the preferences.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub publish: Option<PublishMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub template: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscordBotDto {
    /// A `cred:` reference, never the bot token.
    pub token: String,
    pub guild: String,
    pub channel: String,
    #[serde(default = "default_true")]
    pub thread: bool,
    #[serde(default = "default_true")]
    pub edit_on_correction: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NotionTargetDto {
    /// A `cred:` reference, never the integration token.
    pub token: String,
    pub database: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_source: Option<String>,
    /// `None` (absent): the project follows the global rule of the preferences.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub publish: Option<PublishMode>,
    #[serde(default)]
    pub properties: NotionPropertiesDto,
}

/// The Notion property names of the field mapping.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct NotionPropertiesDto {
    pub title: String,
    pub key: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub assignee: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub due: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status_value: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub meeting: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cycle: Option<String>,
}

impl Default for NotionPropertiesDto {
    fn default() -> Self {
        NotionProperties::default().into()
    }
}

impl From<NotionProperties> for NotionPropertiesDto {
    fn from(p: NotionProperties) -> Self {
        Self {
            title: p.title,
            key: p.key,
            assignee: p.assignee,
            due: p.due,
            status: p.status,
            status_value: p.status_value,
            meeting: p.meeting,
            cycle: p.cycle,
        }
    }
}

impl From<NotionPropertiesDto> for NotionProperties {
    /// A name the user left empty is no name: the defaults for `title` and `key`, no property
    /// for the optional fields.
    fn from(d: NotionPropertiesDto) -> Self {
        let defaults = NotionProperties::default();
        let name = |value: String, default: String| {
            if value.trim().is_empty() {
                default
            } else {
                value
            }
        };
        let optional = |value: Option<String>| value.filter(|v| !v.trim().is_empty());
        Self {
            title: name(d.title, defaults.title),
            key: name(d.key, defaults.key),
            assignee: optional(d.assignee),
            due: optional(d.due),
            status: optional(d.status),
            status_value: optional(d.status_value),
            meeting: optional(d.meeting),
            cycle: optional(d.cycle),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TargetsDto {
    pub github: Option<GithubTargetDto>,
    pub discord: Option<DiscordTargetDto>,
    pub notion: Option<NotionTargetDto>,
}

/// `cycle.yaml` as the UI edits it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CycleDto {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub languages: LanguagesDto,
    #[serde(default)]
    pub participants: Vec<CycleParticipantDto>,
    #[serde(default)]
    pub glossary: Vec<GlossaryDto>,
    #[serde(default)]
    pub report: ReportDto,
    #[serde(default)]
    pub targets: TargetsDto,
}

impl From<&Cycle> for CycleDto {
    fn from(c: &Cycle) -> Self {
        Self {
            id: c.id.clone(),
            name: c.name.clone(),
            languages: LanguagesDto {
                asr: c.languages.asr,
                output: c.languages.output,
            },
            participants: c
                .participants
                .iter()
                .map(|p| CycleParticipantDto {
                    id: p.id.clone(),
                    name: p.name.clone(),
                    github: p.github.clone(),
                    discord: p.discord.as_ref().map(|d| DiscordRefDto {
                        user_id: d.user_id.clone(),
                        role_id: d.role_id.clone(),
                    }),
                })
                .collect(),
            glossary: c
                .glossary
                .iter()
                .map(|g| GlossaryDto {
                    term: g.term.clone(),
                    hint: g.hint.clone(),
                })
                .collect(),
            report: ReportDto {
                default_mode: c.report.default_mode,
                default_template: c.report.default_template.clone(),
                instruction: c.report.instruction.clone(),
                by_type: c.report.by_type.clone(),
                follow_style: c.report.follow_style,
                style: c.report.style.as_ref().map(Into::into),
                reset_style: false,
                detail_level: c.report.detail_level,
            },
            targets: TargetsDto {
                github: c.targets.github.as_ref().map(|t| GithubTargetDto {
                    path: t.path.clone(),
                    publish: t.publish,
                    issues: t.issues,
                }),
                discord: c.targets.discord.as_ref().map(|t| DiscordTargetDto {
                    webhook: t.webhook.clone(),
                    bot: t.bot.as_ref().map(|b| DiscordBotDto {
                        token: b.token.clone(),
                        guild: b.guild.clone(),
                        channel: b.channel.clone(),
                        thread: b.thread,
                        edit_on_correction: b.edit_on_correction,
                    }),
                    publish: t.publish,
                    template: t.template.clone(),
                }),
                notion: c.targets.notion.as_ref().map(|t| NotionTargetDto {
                    token: t.token.clone(),
                    database: t.database.clone(),
                    data_source: t.data_source.clone(),
                    publish: t.publish,
                    properties: t.properties.clone().into(),
                }),
            },
        }
    }
}

impl From<CycleDto> for Cycle {
    fn from(d: CycleDto) -> Self {
        Cycle {
            id: d.id,
            name: d.name,
            languages: Languages {
                asr: d.languages.asr,
                output: d.languages.output,
            },
            participants: d
                .participants
                .into_iter()
                .map(|p| Participant {
                    id: p.id,
                    name: p.name,
                    github: p.github.filter(|g| !g.is_empty()),
                    discord: p.discord.map(|d| DiscordRef {
                        user_id: d.user_id,
                        role_id: d.role_id,
                    }),
                })
                .collect(),
            glossary: d
                .glossary
                .into_iter()
                .map(|g| GlossaryEntry {
                    term: g.term,
                    hint: g.hint.filter(|h| !h.is_empty()),
                })
                .collect(),
            report: cycle_store::Report {
                default_mode: d.report.default_mode,
                default_template: d.report.default_template,
                instruction: d.report.instruction,
                by_type: d.report.by_type,
                follow_style: d.report.follow_style,
                style: d
                    .report
                    .style
                    .map(Into::into)
                    .filter(|s: &ProjectStyle| !s.is_empty()),
                detail_level: d.report.detail_level,
            },
            targets: cycle_store::Targets {
                github: d.targets.github.map(|t| GithubTarget {
                    path: t.path,
                    publish: t.publish,
                    issues: t.issues,
                }),
                discord: d.targets.discord.map(|t| DiscordTarget {
                    webhook: t.webhook.filter(|w| !w.is_empty()),
                    bot: t.bot.map(|b| DiscordBot {
                        token: b.token,
                        guild: b.guild,
                        channel: b.channel,
                        thread: b.thread,
                        edit_on_correction: b.edit_on_correction,
                    }),
                    publish: t.publish,
                    template: t.template.filter(|t| !t.is_empty()),
                }),
                notion: d.targets.notion.map(|t| NotionTarget {
                    token: t.token,
                    database: t.database,
                    data_source: t.data_source.filter(|s| !s.trim().is_empty()),
                    publish: t.publish,
                    properties: t.properties.into(),
                }),
            },
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TemplateSectionDto {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub description: String,
}

impl From<&TemplateSection> for TemplateSectionDto {
    fn from(s: &TemplateSection) -> Self {
        Self {
            id: s.id.clone(),
            title: s.title.clone(),
            description: s.description.clone(),
        }
    }
}

/// A template in the list: its name and the sections it declares.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TemplateSummaryDto {
    pub name: String,
    pub sections: Vec<TemplateSectionDto>,
}

/// A whole template, to edit and save.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TemplateDto {
    pub name: String,
    #[serde(default)]
    pub sections: Vec<TemplateSectionDto>,
    #[serde(default)]
    pub body: String,
}

impl From<&TemplateDto> for Template {
    fn from(t: &TemplateDto) -> Self {
        Template {
            name: t.name.clone(),
            sections: t
                .sections
                .iter()
                .map(|s| TemplateSection {
                    id: s.id.clone(),
                    title: s.title.clone(),
                    description: s.description.clone(),
                })
                .collect(),
            body: t.body.clone(),
        }
    }
}

impl From<&Template> for TemplateDto {
    fn from(t: &Template) -> Self {
        Self {
            name: t.name.clone(),
            sections: t.sections.iter().map(Into::into).collect(),
            body: t.body.clone(),
        }
    }
}

/// Result of checking or saving a template.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TemplateCheck {
    pub valid: bool,
    /// Whether the file was written (only `save_template`).
    pub saved: bool,
    pub issues: Vec<IssueDto>,
    /// The placeholders a body may use, for the editor's help.
    pub placeholders: Vec<String>,
}

fn template_check(issues: Vec<ValidationIssue>, saved: bool) -> TemplateCheck {
    TemplateCheck {
        valid: issues.is_empty(),
        saved,
        issues: issue_dtos(&issues),
        placeholders: cycle_store::PLACEHOLDERS
            .iter()
            .map(ToString::to_string)
            .collect(),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TopicDto {
    pub id: String,
    pub text: String,
    pub status: TopicStatus,
    pub opened_in: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub closed_in: Option<String>,
}

impl From<&Topic> for TopicDto {
    fn from(t: &Topic) -> Self {
        Self {
            id: t.id.clone(),
            text: t.text.clone(),
            status: t.status,
            opened_in: t.opened_in.clone(),
            closed_in: t.closed_in.clone(),
        }
    }
}

/// One line of the cycle list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CycleListItem {
    pub id: String,
    pub name: String,
    pub participants_count: u32,
    /// `None` when `cycle.yaml` could not be read at all.
    pub default_mode: Option<ReportMode>,
    /// Usable for a recording: no issues.
    pub valid: bool,
    pub issues: Vec<IssueDto>,
    pub repo_id: String,
    /// `YYYY-MM-DD` of the last successful pull or clone; `None` for a local repository.
    pub state_as_of: Option<String>,
    /// The last attempt to update the clone failed: what is shown may be stale.
    pub offline: bool,
}

/// A registered repository and what is known about its state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RepoDto {
    pub id: String,
    pub path: String,
    pub remote: Option<String>,
    pub kind: RepoKind,
    /// `owner/name` set for GitHub, when it is not the remote's.
    pub github_repo: Option<String>,
    pub github_api: Option<String>,
    /// The folder exists.
    pub available: bool,
    pub state_as_of: Option<String>,
    pub offline: bool,
    pub last_error: Option<String>,
    /// A side effect of the last change that did not work out (the old issue state was not
    /// fully cleared); the change itself is saved.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PullResult {
    pub repo: RepoDto,
    /// `updated`, `upToDate`, `noRemote` or `failed`.
    pub outcome: &'static str,
    pub error: Option<String>,
    /// Problems after an update: a cycle that no longer parses, a participant that could
    /// not be linked to its voice profile. The update itself stays.
    pub warnings: Vec<String>,
}

/// Everything the cycle editor shows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CycleDetails {
    pub cycle: CycleDto,
    pub repo_id: String,
    pub valid: bool,
    pub issues: Vec<IssueDto>,
    pub templates: Vec<TemplateSummaryDto>,
    pub topics: Vec<TopicDto>,
    /// The meeting types of `report.byType`.
    pub meeting_types: Vec<String>,
    pub state_as_of: Option<String>,
    pub offline: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SaveCycleResult {
    /// False when the cycle is invalid: nothing was written and `issues` says why.
    pub saved: bool,
    pub issues: Vec<IssueDto>,
    /// Problems after a successful write (voice profiles that could not be linked).
    pub warnings: Vec<String>,
    pub details: Option<CycleDetails>,
}

// ----- repositories ------------------------------------------------------------------------

fn state_of(repo: &Repo, setting: &CycleRepoSetting) -> (Option<String>, bool, Option<String>) {
    if setting.kind == RepoKind::Local && setting.remote.is_none() {
        return (None, false, None);
    }
    let state = repo.state();
    let error = state.last_pull_error.clone();
    (state.as_of_date(), error.is_some(), error)
}

/// The registered repositories with their state.
pub fn list_repos(repos: &[CycleRepoSetting]) -> Vec<RepoDto> {
    repos.iter().map(repo_dto).collect()
}

pub fn repo_dto(setting: &CycleRepoSetting) -> RepoDto {
    let (state_as_of, offline, last_error, available) = match Repo::open(&setting.path) {
        Ok(repo) => {
            let (a, o, e) = state_of(&repo, setting);
            (a, o, e, true)
        }
        Err(_) => (None, false, None, false),
    };
    RepoDto {
        id: setting.id.clone(),
        path: setting.path.clone(),
        remote: setting.remote.clone(),
        kind: setting.kind,
        github_repo: setting.github_repo.clone(),
        github_api: setting.github_api.clone(),
        available,
        state_as_of,
        offline,
        last_error,
        warning: None,
    }
}

fn find_setting<'a>(repos: &'a [CycleRepoSetting], id: &str) -> IpcResult<&'a CycleRepoSetting> {
    repos
        .iter()
        .find(|r| r.id == id)
        .ok_or_else(|| IpcError::new("not_found", "this project repository is not registered"))
}

/// A cycle found in a registered repository.
pub struct Located {
    pub setting: CycleRepoSetting,
    pub repo: Repo,
    pub entry: CycleEntry,
}

/// The first registered repository that has a cycle with this id. A repository whose folder
/// is gone is skipped.
pub fn locate(repos: &[CycleRepoSetting], cycle_id: &str) -> IpcResult<Option<Located>> {
    if !is_identifier(cycle_id) {
        return Ok(None);
    }
    for setting in repos {
        let Ok(repo) = Repo::open(&setting.path) else {
            continue;
        };
        if !repo.cycle_dir(cycle_id)?.join("cycle.yaml").is_file() {
            continue;
        }
        let entry = repo
            .list_cycles()?
            .into_iter()
            .find(|e| e.dir_name == cycle_id);
        if let Some(entry) = entry {
            return Ok(Some(Located {
                setting: setting.clone(),
                repo,
                entry,
            }));
        }
    }
    Ok(None)
}

fn locate_or_err(repos: &[CycleRepoSetting], cycle_id: &str) -> IpcResult<Located> {
    locate(repos, cycle_id)?.ok_or_else(|| {
        IpcError::new(
            "not_found",
            format!("the project {cycle_id} is not in any registered repository"),
        )
    })
}

/// A loaded, valid cycle, or `cycle_invalid` with the first problem.
fn load_valid(located: &Located) -> IpcResult<Cycle> {
    match (&located.entry.cycle, located.entry.issues.first()) {
        (Some(c), None) => Ok(c.clone()),
        (_, Some(first)) => Err(IpcError::new(
            "cycle_invalid",
            format!("the project cannot be used until it is fixed: {first}"),
        )),
        (None, None) => Err(IpcError::new("cycle_invalid", "the project cannot be read")),
    }
}

/// Trims, drops empty entries, and deduplicates a saved project order while keeping first
/// occurrence.
pub fn normalize_project_order(order: Vec<String>) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::with_capacity(order.len());
    for raw in order {
        let id = raw.trim();
        if !id.is_empty() && seen.insert(id.to_string()) {
            out.push(id.to_string());
        }
    }
    out
}

/// Orders `items` according to `order` (by `id`), placing any unlisted projects afterwards in
/// their default alphabetical-by-id order. An empty `order` keeps the default order unchanged.
pub fn sort_cycles_by_order(items: &mut [CycleListItem], order: &[String]) {
    sort_by_saved_order(items, order);
    // The Inbox is always first, whatever order the user saved.
    items.sort_by_key(|i| !cycle_store::is_inbox(&i.id));
}

fn sort_by_saved_order(items: &mut [CycleListItem], order: &[String]) {
    if order.is_empty() {
        items.sort_by(|a, b| a.id.cmp(&b.id));
        return;
    }
    let mut rank = std::collections::HashMap::with_capacity(order.len());
    for (idx, id) in order.iter().enumerate() {
        rank.entry(id.as_str()).or_insert(idx);
    }
    items.sort_by(
        |a, b| match (rank.get(a.id.as_str()), rank.get(b.id.as_str())) {
            (Some(ra), Some(rb)) => ra.cmp(rb),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => a.id.cmp(&b.id),
        },
    );
}

#[derive(Debug, Clone)]
struct CycleNamesCache {
    repo_paths: Vec<String>,
    names: HashMap<String, String>,
    loaded_at: std::time::Instant,
}

/// The cached map plus a generation counter bumped by every invalidation. Both live under one
/// mutex so a scan that raced with an invalidation can detect it and not store a stale map.
#[derive(Debug, Default)]
struct CycleNamesState {
    generation: u64,
    cache: Option<CycleNamesCache>,
}

/// How long a scanned map is trusted. A refresh only reads `cycle.yaml` files (no git), so it
/// is cheap and also picks up external edits, external pulls and re-cloned repositories.
const CYCLE_NAMES_TTL: std::time::Duration = std::time::Duration::from_secs(20);

#[cfg(not(test))]
fn cycle_names_cache() -> &'static Mutex<CycleNamesState> {
    static CACHE: std::sync::OnceLock<Mutex<CycleNamesState>> = std::sync::OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(CycleNamesState::default()))
}

/// In tests every thread has its own slot: tests running in parallel mutate cycles and would
/// otherwise evict or refill the entry another test is looking at.
#[cfg(test)]
fn cycle_names_cache() -> &'static Mutex<CycleNamesState> {
    thread_local! {
        static CACHE: &'static Mutex<CycleNamesState> = Box::leak(Box::default());
    }
    CACHE.with(|c| *c)
}

#[cfg(test)]
thread_local! {
    /// Scans (cache misses) performed by the current thread; thread-local so parallel tests
    /// do not disturb each other.
    static CYCLE_NAMES_MISS_COUNT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn cycle_names_miss_count() -> usize {
    CYCLE_NAMES_MISS_COUNT.with(std::cell::Cell::get)
}

/// Serialises tests that depend on the single global cache slot.
#[cfg(test)]
pub(crate) fn cycle_names_test_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Drop the cached `cycle_id -> project name` map. Called when `cycles-changed` is emitted
/// or when cycles/repositories are modified.
pub fn invalidate_cycle_names_cache() {
    if let Ok(mut guard) = cycle_names_cache().lock() {
        guard.generation = guard.generation.wrapping_add(1);
        guard.cache = None;
    }
}

/// Cached `cycle_id -> project name` map for hot paths like `Processing::queue_state`.
/// Reads only `cycle.yaml` on cache miss (never calls `Repo::state()` / `git rev-parse`)
/// and reuses the cached map until `repos` change, [`invalidate_cycle_names_cache`] is called
/// or [`CYCLE_NAMES_TTL`] elapses.
pub fn cycle_names_cached(repos: &[CycleRepoSetting]) -> HashMap<String, String> {
    let repo_paths: Vec<String> = repos.iter().map(|r| r.path.clone()).collect();
    let generation = {
        let Ok(guard) = cycle_names_cache().lock() else {
            return scan_cycle_names(repos);
        };
        if let Some(entry) = guard.cache.as_ref() {
            if entry.repo_paths == repo_paths && entry.loaded_at.elapsed() < CYCLE_NAMES_TTL {
                return entry.names.clone();
            }
        }
        guard.generation
    };
    let names = scan_cycle_names(repos);
    store_cycle_names(generation, repo_paths, &names);
    names
}

/// Stores a scan only when nothing invalidated the cache since `generation` was read, so a
/// scan that raced with a mutation cannot pin the pre-mutation names.
fn store_cycle_names(generation: u64, repo_paths: Vec<String>, names: &HashMap<String, String>) {
    if let Ok(mut guard) = cycle_names_cache().lock() {
        if guard.generation == generation {
            guard.cache = Some(CycleNamesCache {
                repo_paths,
                names: names.clone(),
                loaded_at: std::time::Instant::now(),
            });
        }
    }
}

#[cfg(test)]
fn cycle_names_generation() -> u64 {
    cycle_names_cache().lock().map_or(0, |g| g.generation)
}

fn scan_cycle_names(repos: &[CycleRepoSetting]) -> HashMap<String, String> {
    #[cfg(test)]
    CYCLE_NAMES_MISS_COUNT.with(|c| c.set(c.get() + 1));
    let mut names = HashMap::new();
    for setting in repos {
        let Ok(repo) = Repo::open(&setting.path) else {
            continue;
        };
        let Ok(entries) = repo.list_cycles() else {
            continue;
        };
        for e in entries {
            let name = e
                .cycle
                .as_ref()
                .map_or_else(|| e.dir_name.clone(), |c| c.name.clone());
            names.insert(e.dir_name, name);
        }
    }
    names
}

/// Every cycle of every registered repository.
pub fn list_cycles(repos: &[CycleRepoSetting]) -> Vec<CycleListItem> {
    let mut out = Vec::new();
    for setting in repos {
        let Ok(repo) = Repo::open(&setting.path) else {
            continue;
        };
        let Ok(entries) = repo.list_cycles() else {
            continue;
        };
        let (state_as_of, offline, _) = state_of(&repo, setting);
        for e in entries {
            out.push(CycleListItem {
                name: e
                    .cycle
                    .as_ref()
                    .map_or_else(|| e.dir_name.clone(), |c| c.name.clone()),
                participants_count: e.cycle.as_ref().map_or(0, |c| c.participants.len() as u32),
                default_mode: e.cycle.as_ref().map(|c| c.report.default_mode),
                valid: e.is_valid(),
                issues: issue_dtos(&e.issues),
                id: e.dir_name,
                repo_id: setting.id.clone(),
                state_as_of: state_as_of.clone(),
                offline,
            });
        }
    }
    out.sort_by(|a, b| a.id.cmp(&b.id));
    out
}

fn template_summaries(repo: &Repo, cycle_id: &str) -> IpcResult<Vec<TemplateSummaryDto>> {
    let mut out = Vec::new();
    for name in repo.list_templates(cycle_id)? {
        // A template that cannot be parsed is still listed (so it can be opened and fixed
        // is not possible: its sections are unknown), with no sections.
        let sections = repo
            .read_template(cycle_id, &name)
            .map(|t| t.sections.iter().map(Into::into).collect())
            .unwrap_or_default();
        out.push(TemplateSummaryDto { name, sections });
    }
    Ok(out)
}

fn details_of(located: &Located) -> IpcResult<CycleDetails> {
    let cycle = located.entry.cycle.as_ref().ok_or_else(|| {
        let first = located
            .entry
            .issues
            .first()
            .map(ToString::to_string)
            .unwrap_or_default();
        IpcError::new(
            "cycle_invalid",
            format!("cycle.yaml cannot be read: {first}"),
        )
    })?;
    let id = &located.entry.dir_name;
    let (state_as_of, offline, _) = state_of(&located.repo, &located.setting);
    Ok(CycleDetails {
        cycle: cycle.into(),
        repo_id: located.setting.id.clone(),
        valid: located.entry.is_valid(),
        issues: issue_dtos(&located.entry.issues),
        templates: template_summaries(&located.repo, id)?,
        topics: located
            .repo
            .load_topics(id)
            .unwrap_or_default()
            .iter()
            .map(Into::into)
            .collect(),
        meeting_types: cycle.report.by_type.keys().cloned().collect(),
        state_as_of,
        offline,
    })
}

pub fn get_cycle(repos: &[CycleRepoSetting], cycle_id: &str) -> IpcResult<CycleDetails> {
    details_of(&locate_or_err(repos, cycle_id)?)
}

/// The repository a new cycle goes to. Without an id that is the default local repository,
/// created now when it does not exist yet (and registered in `settings`).
pub fn resolve_target_repo(
    settings: &mut Settings,
    repo_id: Option<&str>,
    data_dir: &Path,
) -> IpcResult<CycleRepoSetting> {
    if let Some(id) = repo_id.filter(|id| !id.is_empty()) {
        return find_setting(&settings.cycle_repos, id).cloned();
    }
    if let Some(existing) = settings
        .cycle_repos
        .iter()
        .find(|r| r.id == DEFAULT_REPO_ID)
    {
        return Ok(existing.clone());
    }
    let path = data_dir.join(DEFAULT_REPO_DIR);
    Repo::init_local(&path)?;
    let setting = CycleRepoSetting {
        id: DEFAULT_REPO_ID.into(),
        path: path.to_string_lossy().into_owned(),
        remote: None,
        kind: RepoKind::Local,
        github_repo: None,
        github_api: None,
    };
    settings.cycle_repos.push(setting.clone());
    Ok(setting)
}

/// Creates a cycle (`cycle.yaml`, an empty `topics.yaml`, `templates/default.md`) in
/// `target`. The id is unique over all registered repositories.
pub fn create_cycle(
    repos: &[CycleRepoSetting],
    target: &CycleRepoSetting,
    id: &str,
    name: &str,
) -> IpcResult<CycleDetails> {
    let id = id.trim();
    let name = name.trim();
    if !is_identifier(id) {
        return Err(IpcError::new(
            "invalid",
            "the project id may contain letters, digits, - and _ and must start with a letter or digit",
        ));
    }
    if name.is_empty() || name.chars().count() > 120 {
        return Err(IpcError::new(
            "invalid",
            "enter a name of 1 to 120 characters",
        ));
    }
    if locate(repos, id)?.is_some() {
        return Err(IpcError::new(
            "duplicate",
            format!("a project with the id {id} already exists"),
        ));
    }
    let repo = Repo::open(&target.path)?;
    let mut cycle = Cycle::new(id, name);
    if cycle.is_inbox() {
        cycle.enforce_inbox_rules();
    }
    repo.create_cycle(&cycle)?;
    invalidate_cycle_names_cache();
    get_cycle(std::slice::from_ref(target), id)
}

/// Creates the default local project (`inbox`, named [`cycle_store::INBOX_NAME`]) for one-off
/// meetings in the default local repository when no project with its id exists, whatever other
/// projects there are. Returns whether it was created. It never duplicates: an existing `inbox`
/// project is migrated once (tracked via `settings.inbox_name_migrated`) from the legacy `"Inbox"`
/// name to [`cycle_store::INBOX_NAME`] (keeping any user rename, including renaming back to
/// `"Inbox"` later) and returns `Ok(false)`. A migration save error is logged as a warning and
/// does not abort startup. It cannot be deleted (see [`plan_project_deletion`]).
pub fn ensure_inbox(settings: &mut Settings, data_dir: &Path) -> IpcResult<bool> {
    if let Some(located) = locate(&settings.cycle_repos, cycle_store::INBOX_ID)? {
        if !settings.inbox_name_migrated {
            match located.entry.cycle.clone() {
                Some(mut cycle) => {
                    if cycle.name == cycle_store::LEGACY_INBOX_NAME {
                        cycle.name = cycle_store::INBOX_NAME.into();
                        cycle.enforce_inbox_rules();
                        match located.repo.save_cycle(&cycle) {
                            Ok(()) => {
                                invalidate_cycle_names_cache();
                                settings.inbox_name_migrated = true;
                            }
                            Err(e) => {
                                tracing::warn!(
                                    error = %e,
                                    "could not migrate legacy default project name; continuing startup"
                                );
                            }
                        }
                    } else {
                        settings.inbox_name_migrated = true;
                    }
                }
                None => {
                    tracing::warn!(
                        issues = located.entry.issues.len(),
                        "default project cycle.yaml could not be loaded during name migration check"
                    );
                }
            }
        }
        return Ok(false);
    }
    let target = resolve_target_repo(settings, None, data_dir)?;
    create_cycle(
        &settings.cycle_repos,
        &target,
        cycle_store::INBOX_ID,
        cycle_store::INBOX_NAME,
    )?;
    settings.inbox_name_migrated = true;
    Ok(true)
}

fn inbox_refuses(cycle_id: &str, what: &str) -> IpcResult<()> {
    if cycle_store::is_inbox(cycle_id) {
        return Err(IpcError::new(
            "inbox",
            format!("the {} project has no {what}", cycle_store::INBOX_NAME),
        ));
    }
    Ok(())
}

/// Whether two names are the same person's, ignoring case (Unicode-aware) and the space
/// around them. The store refuses two participants of a cycle with such names.
pub fn same_name(a: &str, b: &str) -> bool {
    a.trim().to_lowercase() == b.trim().to_lowercase()
}

fn name_issues(cycle: &Cycle) -> Vec<ValidationIssue> {
    let mut seen: BTreeMap<String, usize> = BTreeMap::new();
    let mut issues = Vec::new();
    for (i, p) in cycle.participants.iter().enumerate() {
        if p.name.trim().is_empty() {
            issues.push(ValidationIssue::new(
                format!("participants[{i}].name"),
                "a participant needs a name",
            ));
        } else if let Some(first) = seen.insert(p.name.trim().to_lowercase(), i) {
            issues.push(ValidationIssue::new(
                format!("participants[{i}].name"),
                format!(
                    "the name \"{}\" is used twice (first at participants[{first}])",
                    p.name
                ),
            ));
        }
    }
    issues
}

fn participant_pairs(cycle: &Cycle) -> Vec<(String, String)> {
    cycle
        .participants
        .iter()
        .map(|p| (p.id.clone(), p.name.trim().to_string()))
        .collect()
}

/// Where the participants of a cycle are kept in step with `cycle.yaml`. The database
/// implements it directly; the application state locks the database for each call only, so
/// the repository work around it never holds the lock.
pub trait ParticipantSync {
    fn sync_participants(
        &self,
        cycle_id: &str,
        participants: &[(String, String)],
    ) -> IpcResult<SyncOutcome>;
}

impl ParticipantSync for Store {
    fn sync_participants(
        &self,
        cycle_id: &str,
        participants: &[(String, String)],
    ) -> IpcResult<SyncOutcome> {
        Ok(self.sync_cycle_participants(cycle_id, participants)?)
    }
}

/// What a sync tells the user: participants that could not be stored, and ones that were
/// matched to a changed id by name.
fn sync_notes(outcome: &SyncOutcome) -> Vec<String> {
    let mut notes = outcome.warnings.clone();
    for id in &outcome.rebound {
        notes.push(format!(
            "the participant {id} has a new id in cycle.yaml: the voice profile of the person with the same name was kept"
        ));
    }
    notes
}

/// Validates and writes `cycle.yaml`, then brings the stored participants in line with it.
/// An invalid cycle is not written: the issues are returned instead.
pub fn save_cycle<S: ParticipantSync + ?Sized>(
    repos: &[CycleRepoSetting],
    store: &S,
    dto: CycleDto,
) -> IpcResult<SaveCycleResult> {
    let located = locate_or_err(repos, &dto.id)?;
    let reset_style = dto.report.reset_style;
    let mut cycle: Cycle = dto.into();
    // The style is learned in the background and the form never edits it, so a form opened
    // earlier must not overwrite a newer stored style. Only an explicit reset clears it.
    cycle.report.style = if reset_style {
        None
    } else {
        located
            .entry
            .cycle
            .as_ref()
            .and_then(|c| c.report.style.clone())
    };
    cycle.name = cycle.name.trim().to_string();
    for p in &mut cycle.participants {
        p.name = p.name.trim().to_string();
    }
    if cycle.is_inbox() {
        cycle.enforce_inbox_rules();
    }
    let templates = located.repo.list_templates(&cycle.id)?;
    let mut issues = cycle.validate(&templates);
    issues.extend(name_issues(&cycle));
    if issues.is_empty() {
        if let Err(e) = located.repo.save_cycle(&cycle) {
            issues.extend_from_slice(e.issues());
            if issues.is_empty() {
                return Err(e.into());
            }
        }
    }
    if !issues.is_empty() {
        return Ok(SaveCycleResult {
            saved: false,
            issues: issue_dtos(&issues),
            warnings: Vec::new(),
            details: None,
        });
    }
    let mut warnings = Vec::new();
    match store.sync_participants(&cycle.id, &participant_pairs(&cycle)) {
        Ok(outcome) => warnings.extend(sync_notes(&outcome)),
        Err(e) => warnings.push(format!(
            "the participants could not be linked to voice profiles: {}",
            e.message
        )),
    }
    invalidate_cycle_names_cache();
    let refreshed = locate_or_err(repos, &cycle.id)?;
    Ok(SaveCycleResult {
        saved: true,
        issues: Vec::new(),
        warnings,
        details: Some(details_of(&refreshed)?),
    })
}

/// Persists manual section edits from "Edit sections" (`before` -> `after`) into the project's
/// `cycle.yaml` style so manually added sections carry over to later meetings. Returns `true`
/// when `cycle.yaml` was updated.
pub fn record_manual_sections(
    repos: &[CycleRepoSetting],
    cycle_id: &str,
    before: &[Section],
    after: &[Section],
) -> IpcResult<bool> {
    let Some(located) = locate(repos, cycle_id)? else {
        return Ok(false);
    };
    let Some(mut cycle) = located.entry.cycle.clone() else {
        return Ok(false);
    };
    let updated = merge_manual_sections(cycle.report.style.as_ref(), before, after);
    if updated == cycle.report.style {
        return Ok(false);
    }
    cycle.report.style = updated;
    located.repo.save_cycle(&cycle)?;
    Ok(true)
}

/// The meeting directories (relative to the meetings root) of the locked (approved or
/// published) meetings of `cycle_id`, as the local store knows them. Touches only the store,
/// so a caller can release its lock before the files are read.
pub fn locked_meeting_dirs(store: &Store, cycle_id: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    if let Ok(meetings) = store.list_meetings_by_cycle(cycle_id) {
        for m in meetings {
            if publishers::flow::is_locked(store, &m.id).unwrap_or(false) {
                out.push((m.id.clone(), m.dir.clone()));
            }
        }
    }
    out
}

/// Updates the project's learned `report.style` in `cycle.yaml` from the last 3
/// approved/published meetings of `cycle_id` (starting with `current_draft`). `locked` comes
/// from `locked_meeting_dirs`. Reads only structured `meeting.json` / `draft.json` files,
/// never rendered Markdown.
pub fn learn_style_from_meeting(
    repos: &[CycleRepoSetting],
    locked: &[(String, String)],
    meeting_root: &Path,
    cycle_id: &str,
    current_draft: &Draft,
) -> IpcResult<bool> {
    // The style is only learned from and for Auto reports; the Inbox learns none.
    if current_draft.mode != ReportMode::Auto || cycle_store::is_inbox(cycle_id) {
        return Ok(false);
    }
    let Some(located) = locate(repos, cycle_id)? else {
        return Ok(false);
    };
    let Some(mut cycle) = located.entry.cycle.clone() else {
        return Ok(false);
    };

    let mut drafts: Vec<Draft> = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    seen.insert(current_draft.meeting_id.clone());

    // Collect other published meetings from the local store (locked/published drafts) and from
    // the repository's published meetings directory.
    let mut candidates: Vec<(String, String, Draft)> = Vec::new();
    for (id, dir) in locked {
        if seen.contains(id) {
            continue;
        }
        let files = queue::draft::DraftFiles::new(&meeting_root.join(dir));
        if let Ok(d) = files.load() {
            if d.mode == ReportMode::Auto && seen.insert(d.meeting_id.clone()) {
                candidates.push((d.date.clone(), d.meeting_id.clone(), d));
            }
        }
    }
    if let Ok(repo_meetings) = located
        .repo
        .meetings_dir_at(cycle.meetings_path(), &cycle.id)
    {
        if let Ok(entries) = std::fs::read_dir(&repo_meetings) {
            let mut folders: Vec<PathBuf> =
                entries.filter_map(|e| e.ok()).map(|e| e.path()).collect();
            folders.sort();
            for folder in folders {
                let file = folder.join("meeting.json");
                if !file.is_file() {
                    continue;
                }
                let Ok(text) = std::fs::read_to_string(&file) else {
                    continue;
                };
                let Ok(d) = Draft::from_json_str(&text) else {
                    continue;
                };
                if d.cycle != cycle_id
                    || d.mode != ReportMode::Auto
                    || !seen.insert(d.meeting_id.clone())
                {
                    continue;
                }
                let folder_name = folder
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("")
                    .to_string();
                candidates.push((d.date.clone(), folder_name, d));
            }
        }
    }

    // Newest meeting first; the meeting being published wins a tie on the date, and an older
    // meeting published late does not displace newer ones from the window.
    candidates.push((
        current_draft.date.clone(),
        String::new(),
        current_draft.clone(),
    ));
    drafts.clear();
    candidates.sort_by(|a, b| {
        b.0.cmp(&a.0).then_with(|| {
            let (ca, cb) = (
                a.2.meeting_id == current_draft.meeting_id,
                b.2.meeting_id == current_draft.meeting_id,
            );
            cb.cmp(&ca).then_with(|| b.1.cmp(&a.1))
        })
    });
    for (_, _, d) in candidates {
        drafts.push(d);
    }

    let updated = learn_project_style(&drafts, cycle.report.style.as_ref());
    if updated == cycle.report.style {
        return Ok(false);
    }
    cycle.report.style = updated;
    located.repo.save_cycle(&cycle)?;
    Ok(true)
}

/// Merges what an approved meeting taught into the hidden project memory (local only, in the
/// recordings folder). `meeting_dir` is the meeting's folder. Best-effort: never fails the
/// caller, and the error text never contains the memory.
pub fn learn_memory_from_meeting(
    recordings_root: &Path,
    meeting_dir: &Path,
    project_name: &str,
    draft: &Draft,
) -> Result<bool, String> {
    // Every meeting of the Inbox stands alone: nothing is remembered.
    if cycle_store::is_inbox(&draft.cycle) {
        return Ok(false);
    }
    cycle_store::memory::learn_from_meeting(
        recordings_root,
        &draft.cycle,
        project_name,
        &meeting_dir.join("work"),
        draft,
    )
}

/// "Reset project memory": forgets everything the application learned about the project.
/// Returns whether there was something to forget.
pub fn reset_project_memory(recordings_root: &Path, cycle_id: &str) -> IpcResult<bool> {
    cycle_store::memory::reset(recordings_root, cycle_id)
        .map_err(|e| IpcError::new("io", format!("could not reset the project memory: {e}")))
}

/// Clears the learned/manual `report.style` in `cycle.yaml` for `cycle_id`.
#[cfg(test)]
pub fn reset_project_style(repos: &[CycleRepoSetting], cycle_id: &str) -> IpcResult<bool> {
    let located = locate_or_err(repos, cycle_id)?;
    let Some(mut cycle) = located.entry.cycle.clone() else {
        return Ok(false);
    };
    if cycle.report.style.is_none() {
        return Ok(false);
    }
    cycle.report.style = None;
    located.repo.save_cycle(&cycle)?;
    Ok(true)
}

/// Sets the publish rule of one target of a cycle (`targets.<target>.publish` of
/// `cycle.yaml`) and nothing else, and returns the targets as they are written. `None` is
/// "use the global setting": the key is removed from the file and the global rule of the
/// preferences applies. The rules
/// are the ones of ADR 0019: `github` covers the report, the issues and the status
/// write-back, but no mode lets a status change go out without the user's approval and an
/// explicit publication; the public-repository check applies to every mode.
///
/// A cycle without `targets.github` gets one with the default folder and issues on. Discord
/// needs a webhook or bot reference and Notion a token and a database, which only the cycle
/// editor can add, so a cycle without such a target is refused (`no_target`). Nothing is
/// written when the rule is already set.
pub fn set_target_rule(
    repos: &[CycleRepoSetting],
    cycle_id: &str,
    target: &str,
    mode: Option<PublishMode>,
) -> IpcResult<TargetsDto> {
    inbox_refuses(cycle_id, "publishing integrations")?;
    let located = locate_or_err(repos, cycle_id)?;
    let mut cycle = load_valid(&located)?;
    let changed = match target {
        "github" => {
            // Inheriting on a cycle that has no GitHub target needs no target: nothing to
            // write, and the returned targets stay as they are.
            if cycle.targets.github.is_none() && mode.is_none() {
                false
            } else {
                let existed = cycle.targets.github.is_some();
                let github = cycle
                    .targets
                    .github
                    .get_or_insert_with(GithubTarget::default);
                let changed = !existed || github.publish != mode;
                github.publish = mode;
                changed
            }
        }
        "discord" => {
            let discord = cycle.targets.discord.as_mut().ok_or_else(|| {
                IpcError::new(
                    "no_target",
                    "this project has no Discord target: add one in the project settings first",
                )
            })?;
            let changed = discord.publish != mode;
            discord.publish = mode;
            changed
        }
        "notion" => {
            let notion = cycle.targets.notion.as_mut().ok_or_else(|| {
                IpcError::new(
                    "no_target",
                    "this project has no Notion target: add one in the project settings first",
                )
            })?;
            let changed = notion.publish != mode;
            notion.publish = mode;
            changed
        }
        other => {
            return Err(IpcError::new(
                "invalid",
                format!(
                    "{other} is not a target with a publishing rule (github, discord or notion)"
                ),
            ))
        }
    };
    if changed {
        located.repo.save_cycle(&cycle)?;
    }
    Ok(CycleDto::from(&cycle).targets)
}

/// Writes `targets.notion.data_source` and `targets.notion.properties` of a cycle and nothing
/// else, returning the cycle's targets as saved. `data_source: None` (or blank) clears the
/// data source choice. Rejects with `no_target` when the cycle has no Notion target.
pub fn set_notion_mapping(
    repos: &[CycleRepoSetting],
    cycle_id: &str,
    data_source: Option<&str>,
    properties: NotionPropertiesDto,
) -> IpcResult<TargetsDto> {
    inbox_refuses(cycle_id, "publishing integrations")?;
    let located = locate_or_err(repos, cycle_id)?;
    let mut cycle = load_valid(&located)?;
    let notion = cycle.targets.notion.as_mut().ok_or_else(|| {
        IpcError::new(
            "no_target",
            "this project has no Notion target: add one in the project settings first",
        )
    })?;
    let next_ds = data_source
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from);
    let next_props: NotionProperties = properties.into();
    let changed = notion.data_source != next_ds || notion.properties != next_props;
    notion.data_source = next_ds;
    notion.properties = next_props;
    let templates = located.repo.list_templates(&cycle.id)?;
    let issues = cycle.validate(&templates);
    if let Some(first) = issues.first() {
        return Err(IpcError::new("cycle_invalid", first.to_string()));
    }
    if changed {
        located.repo.save_cycle(&cycle)?;
    }
    Ok(CycleDto::from(&cycle).targets)
}

/// Writes `participants[].discord` of one participant and nothing else; `None` clears the
/// mapping. Returns the cycle as saved.
pub fn set_participant_discord(
    repos: &[CycleRepoSetting],
    cycle_id: &str,
    participant_id: &str,
    discord: Option<DiscordRefDto>,
) -> IpcResult<CycleDto> {
    let located = locate_or_err(repos, cycle_id)?;
    let mut cycle = load_valid(&located)?;
    let next = match discord {
        None => None,
        Some(d) => {
            let user_id = d
                .user_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from);
            let role_id = d
                .role_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from);
            if user_id.is_some() == role_id.is_some() {
                return Err(IpcError::new(
                    "invalid",
                    "give exactly one of a Discord user id and a role id",
                ));
            }
            let id = user_id.as_deref().or(role_id.as_deref()).unwrap_or("");
            if !cycle_store::is_discord_id(id) {
                return Err(IpcError::new(
                    "invalid",
                    format!("\"{id}\" is not a Discord id (digits only)"),
                ));
            }
            Some(DiscordRef { user_id, role_id })
        }
    };
    let person = cycle
        .participants
        .iter_mut()
        .find(|p| p.id == participant_id)
        .ok_or_else(|| IpcError::new("not_found", "this participant does not exist"))?;
    let changed = person.discord != next;
    person.discord = next;
    let templates = located.repo.list_templates(&cycle.id)?;
    let issues = cycle.validate(&templates);
    if let Some(first) = issues.first() {
        return Err(IpcError::new("cycle_invalid", first.to_string()));
    }
    if changed {
        located.repo.save_cycle(&cycle)?;
    }
    Ok(CycleDto::from(&cycle))
}

/// Brings the stored participants of a cycle in line with its `cycle.yaml`. A cycle that is
/// not available or not valid is left alone.
pub fn sync_cycle<S: ParticipantSync + ?Sized>(
    repos: &[CycleRepoSetting],
    store: &S,
    cycle_id: &str,
) -> IpcResult<()> {
    let Some(located) = locate(repos, cycle_id)? else {
        return Ok(());
    };
    let cycle = load_valid(&located)?;
    for note in sync_notes(&store.sync_participants(cycle_id, &participant_pairs(&cycle))?) {
        tracing::warn!(cycle = cycle_id, "{note}");
    }
    Ok(())
}

/// [`sync_cycle`] for every valid cycle of one repository (after a pull). One cycle that
/// cannot be synced never stops the others; what went wrong is returned as notes.
pub fn sync_repo<S: ParticipantSync + ?Sized>(
    setting: &CycleRepoSetting,
    store: &S,
) -> Vec<String> {
    let mut notes = Vec::new();
    let Ok(repo) = Repo::open(&setting.path) else {
        return notes;
    };
    for entry in repo.list_cycles().unwrap_or_default() {
        if let (true, Some(cycle)) = (entry.is_valid(), &entry.cycle) {
            match store.sync_participants(&cycle.id, &participant_pairs(cycle)) {
                Ok(outcome) => {
                    notes.extend(sync_notes(&outcome).into_iter().map(|n| {
                        tracing::warn!(cycle = %cycle.id, "{n}");
                        format!("{}: {n}", cycle.id)
                    }));
                }
                Err(e) => {
                    tracing::warn!(cycle = %cycle.id, error = %e.message, "participant sync failed");
                    notes.push(format!(
                        "{}: the participants could not be linked to voice profiles: {}",
                        cycle.id, e.message
                    ));
                }
            }
        }
    }
    notes
}

/// The folders of earlier meetings of a cycle inside one repository that exist: the folder
/// the cycle publishes to (`targets.github.path`) and, when that is another one, the default
/// `meetings/<cycle>` where meetings published before the change are.
fn meeting_dirs_in(repo: &Repo, cycle: Option<&Cycle>, cycle_id: &str) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    let configured = cycle.map(Cycle::meetings_path);
    for base in configured
        .into_iter()
        .chain([cycle_store::DEFAULT_MEETINGS_PATH])
    {
        if let Ok(dir) = repo.meetings_dir_at(base, cycle_id) {
            if dir.is_dir() && !dirs.contains(&dir) {
                dirs.push(dir);
            }
        }
    }
    dirs
}

/// The meeting folders of a cycle in the registered repositories that exist: where earlier
/// meetings of a cycle are kept besides the application's own drafts.
pub fn previous_meeting_dirs(repos: &[CycleRepoSetting], cycle_id: &str) -> Vec<PathBuf> {
    // The Inbox has no history: each meeting stands alone.
    if cycle_store::is_inbox(cycle_id) {
        return Vec::new();
    }
    repos
        .iter()
        .filter_map(|setting| Repo::open(&setting.path).ok())
        .flat_map(|repo| {
            let cycle = repo.load_cycle(cycle_id).ok();
            meeting_dirs_in(&repo, cycle.as_ref(), cycle_id)
        })
        .collect()
}

// ----- templates ---------------------------------------------------------------------------

pub fn list_templates(
    repos: &[CycleRepoSetting],
    cycle_id: &str,
) -> IpcResult<Vec<TemplateSummaryDto>> {
    let located = locate_or_err(repos, cycle_id)?;
    template_summaries(&located.repo, cycle_id)
}

pub fn get_template(
    repos: &[CycleRepoSetting],
    cycle_id: &str,
    name: &str,
) -> IpcResult<TemplateDto> {
    let located = locate_or_err(repos, cycle_id)?;
    Ok((&located.repo.read_template(cycle_id, name)?).into())
}

/// Checks the sections and the placeholders of a template without writing anything.
pub fn validate_template(t: &TemplateDto) -> TemplateCheck {
    template_check(cycle_store::validate_template(&t.into()), false)
}

/// Writes a template when it is valid; otherwise returns the issues and writes nothing.
pub fn save_template(
    repos: &[CycleRepoSetting],
    cycle_id: &str,
    t: &TemplateDto,
) -> IpcResult<TemplateCheck> {
    let located = locate_or_err(repos, cycle_id)?;
    let template: Template = t.into();
    let issues = cycle_store::validate_template(&template);
    if !issues.is_empty() {
        return Ok(template_check(issues, false));
    }
    located.repo.write_template(cycle_id, &template)?;
    Ok(template_check(Vec::new(), true))
}

// ----- report mode gate --------------------------------------------------------------------

/// The report settings the UI sends when a recording starts.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ReportChoice {
    pub cycle_id: String,
    /// `fixed`, `template`, `auto` or `by-type`.
    pub mode: String,
    pub template: Option<String>,
    pub meeting_type: Option<String>,
    /// `auto`, `pl` or `en`; absent means the cycle's setting.
    pub output_language: Option<String>,
    /// `short`, `standard` or `detailed`; absent means the cycle's setting.
    pub detail_level: Option<String>,
}

fn gate(message: impl Into<String>) -> IpcError {
    IpcError::new("report_mode_required", message)
}

/// The choice to validate: the one sent, or (when the caller allows it) the last one used.
/// Without either the recording must not start.
pub fn resolve_choice(
    sent: Option<ReportChoice>,
    use_last: bool,
    last: Option<&LastReport>,
) -> IpcResult<ReportChoice> {
    if let Some(choice) = sent {
        return Ok(choice);
    }
    match (use_last, last) {
        (true, Some(l)) => Ok(ReportChoice {
            cycle_id: l.cycle_id.clone(),
            mode: l.mode.clone(),
            template: l.template.clone(),
            meeting_type: l.meeting_type.clone(),
            output_language: None,
            detail_level: None,
        }),
        _ => Err(gate("choose a project and a report mode before recording")),
    }
}

fn parse_mode(mode: &str) -> IpcResult<ReportMode> {
    match mode {
        "fixed" => Ok(ReportMode::Fixed),
        "template" => Ok(ReportMode::Template),
        "auto" => Ok(ReportMode::Auto),
        "by-type" => Ok(ReportMode::ByType),
        "" => Err(gate("choose a report mode")),
        other => Err(gate(format!("unknown report mode {other:?}"))),
    }
}

fn mode_name(mode: ReportMode) -> &'static str {
    match mode {
        ReportMode::Fixed => "fixed",
        ReportMode::Template => "template",
        ReportMode::Auto => "auto",
        ReportMode::ByType => "by-type",
    }
}

/// Checks a report choice against the cycle and returns what to store on the meeting.
///
/// Refuses (`report_mode_required`) when the cycle is missing, unknown or not valid, the
/// mode or language is not one of the known values, `template` mode names a template the
/// cycle does not have, or `by-type` mode has no meeting type or one that `report.byType`
/// does not define.
pub fn validate_report(
    repos: &[CycleRepoSetting],
    choice: &ReportChoice,
) -> IpcResult<ReportSettings> {
    if choice.cycle_id.trim().is_empty() {
        return Err(gate("choose a project before recording"));
    }
    let mode = parse_mode(&choice.mode)?;
    let language = match choice.output_language.as_deref() {
        None => None,
        Some(l @ ("auto" | "pl" | "en")) => Some(l.to_string()),
        Some(other) => return Err(gate(format!("unknown output language {other:?}"))),
    };
    let detail_level = match choice.detail_level.as_deref() {
        None => None,
        Some(d @ ("short" | "standard" | "detailed")) => Some(d.to_string()),
        Some(other) => return Err(gate(format!("unknown detail level {other:?}"))),
    };
    let located = locate(repos, &choice.cycle_id)?
        .ok_or_else(|| gate(format!("the project {} does not exist", choice.cycle_id)))?;
    let cycle = load_valid(&located).map_err(|e| gate(e.message))?;
    let templates = located.repo.list_templates(&cycle.id)?;
    let has = |name: &str| templates.iter().any(|t| t == name);

    let mut template = choice.template.clone().filter(|t| !t.is_empty());
    if let Some(t) = &template {
        if !has(t) {
            return Err(gate(format!("the project has no template named {t:?}")));
        }
    }
    let mut meeting_type = None;
    match mode {
        ReportMode::Template => {
            let name = template
                .clone()
                .unwrap_or_else(|| cycle.report.default_template.clone());
            if !has(&name) {
                return Err(gate(format!("the project has no template named {name:?}")));
            }
            template = Some(name);
        }
        ReportMode::ByType => {
            let kind = choice
                .meeting_type
                .clone()
                .filter(|k| !k.is_empty())
                .ok_or_else(|| gate("choose the meeting type for the by-type report"))?;
            if !cycle.report.by_type.contains_key(&kind) {
                return Err(gate(format!(
                    "the project does not define the meeting type {kind:?}"
                )));
            }
            // The meeting type picks the template.
            template = None;
            meeting_type = Some(kind);
        }
        ReportMode::Fixed | ReportMode::Auto => {}
    }
    Ok(ReportSettings {
        cycle_id: Some(cycle.id),
        report_mode: Some(mode_name(mode).to_string()),
        report_template: template,
        meeting_type,
        output_language: language,
        detail_level,
    })
}

/// The report settings a recording starts with: the choice sent (or, when the caller allows
/// it, the last one), validated against the cycle. Refuses with `report_mode_required`.
pub fn prepare_recording(
    repos: &[CycleRepoSetting],
    sent: Option<ReportChoice>,
    use_last_report: bool,
    last: Option<&LastReport>,
) -> IpcResult<ReportSettings> {
    let choice = resolve_choice(sent, use_last_report, last)?;
    validate_report(repos, &choice)
}

/// What is remembered of a started recording's report settings.
pub fn last_report_of(settings: &ReportSettings) -> Option<LastReport> {
    Some(LastReport {
        cycle_id: settings.cycle_id.clone()?,
        mode: settings.report_mode.clone()?,
        template: settings.report_template.clone(),
        meeting_type: settings.meeting_type.clone(),
    })
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MeetingTypeDto {
    pub name: String,
    pub template: String,
}

/// What the report mode gate offers for a cycle.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReportDefaults {
    pub cycle_id: String,
    pub default_mode: ReportMode,
    pub default_template: String,
    pub default_meeting_type: Option<String>,
    pub output_language: LanguageSetting,
    pub detail_level: cycle_store::DetailLevel,
    pub templates: Vec<TemplateSummaryDto>,
    pub meeting_types: Vec<MeetingTypeDto>,
    /// The last choice, when it was made for this cycle.
    pub last: Option<LastReport>,
}

pub fn report_defaults(
    repos: &[CycleRepoSetting],
    cycle_id: &str,
    last: Option<&LastReport>,
) -> IpcResult<ReportDefaults> {
    let located = locate_or_err(repos, cycle_id)?;
    let cycle = load_valid(&located)?;
    Ok(ReportDefaults {
        cycle_id: cycle.id.clone(),
        default_mode: cycle.report.default_mode,
        default_template: cycle.report.default_template.clone(),
        default_meeting_type: cycle.report.by_type.keys().next().cloned(),
        output_language: cycle.languages.output,
        detail_level: cycle.report.detail_level,
        templates: template_summaries(&located.repo, &cycle.id)?,
        meeting_types: cycle
            .report
            .by_type
            .iter()
            .map(|(k, v)| MeetingTypeDto {
                name: k.clone(),
                template: v.clone(),
            })
            .collect(),
        last: last.filter(|l| l.cycle_id == cycle.id).cloned(),
    })
}

// ----- the cycle's source for the queue ---------------------------------------------------

/// Everything the context of `extract` needs about a cycle, read from the registered
/// repositories: the cycle, its templates, topics, the cached open issues and the folder of
/// earlier meetings. With `pull_first`, a cloned repository is updated first (best effort:
/// offline use keeps what is there).
pub fn load_cycle_data(
    repos: &[CycleRepoSetting],
    cycle_id: &str,
    pull_first: bool,
) -> Result<Option<CycleData>, RunError> {
    let err = |e: &dyn std::fmt::Display| RunError::new(e.to_string());
    let Some(located) = locate(repos, cycle_id).map_err(|e| err(&e))? else {
        return Ok(None);
    };
    if pull_first && located.setting.kind == RepoKind::Clone {
        log_pull(cycle_id, located.repo.pull_rebase());
        invalidate_cycle_names_cache();
    }
    // The pull may have changed the files: read them afresh.
    let repo = &located.repo;
    let cycle = repo.load_cycle(cycle_id).map_err(|e| err(&e))?;
    let mut templates = Vec::new();
    for name in repo.list_templates(cycle_id).map_err(|e| err(&e))? {
        match repo.read_template(cycle_id, &name) {
            Ok(t) => templates.push(t),
            Err(e) => {
                tracing::warn!(cycle = cycle_id, template = %name, error = %e, "template skipped")
            }
        }
    }
    let topics = repo.load_topics(cycle_id).map_err(|e| err(&e))?;
    // The cache of the last fetch of the cycle's issues: open ones, closed numbers and the
    // issues made from meeting items.
    let cache = repo
        .issue_cache_path(cycle_id)
        .map(|p| IssueCache::load(&p))
        .unwrap_or_default();
    let closed_issue_ids = cache.closed.iter().map(u64::to_string).collect();
    let previous_dirs = meeting_dirs_in(repo, Some(&cycle), cycle_id);
    Ok(Some(CycleData {
        cycle,
        templates,
        topics,
        issues: cache.issues,
        closed_issue_ids,
        issue_links: cache.links,
        previous_dirs,
    }))
}

/// [`CycleSource`] over the repositories registered in the settings.
pub struct RepoCycleSource {
    repos: Box<dyn Fn() -> Vec<CycleRepoSetting> + Send + Sync>,
}

impl RepoCycleSource {
    pub fn new(repos: impl Fn() -> Vec<CycleRepoSetting> + Send + Sync + 'static) -> Self {
        Self {
            repos: Box::new(repos),
        }
    }
}

impl CycleSource for RepoCycleSource {
    fn load(&self, cycle_id: &str) -> Result<Option<CycleData>, RunError> {
        // A clone is brought up to date before the stage starts (see `Processing`), not here:
        // this runs while the store is locked.
        load_cycle_data(&(self.repos)(), cycle_id, false)
    }

    /// Reads `cycle.yaml` only.
    fn glossary(&self, cycle_id: &str) -> Result<Option<Vec<String>>, RunError> {
        let err = |e: &dyn std::fmt::Display| RunError::new(e.to_string());
        let Some(located) = locate(&(self.repos)(), cycle_id).map_err(|e| err(&e))? else {
            return Ok(None);
        };
        let cycle = located.repo.load_cycle(cycle_id).map_err(|e| err(&e))?;
        Ok(Some(cycle.glossary.into_iter().map(|g| g.term).collect()))
    }
}

// ----- adding repositories -----------------------------------------------------------------

/// A remote address that is fit to store: not empty, not an option for `git`, not a
/// remote-helper transport such as `ext::`, and without credentials in it (a user name of an
/// `https://` address counts: tokens are put there). Credentials belong to the Git
/// credential helper, not to the settings.
pub fn validate_remote(url: &str) -> IpcResult<String> {
    let url = url.trim();
    cycle_store::check_remote_url(url).map_err(|why| IpcError::new("invalid", why))?;
    Ok(url.to_string())
}

/// A readable, unique, file-name-safe id from a name or a URL.
pub fn slug(source: &str, taken: &[String], fallback: &str) -> String {
    let last = source
        .trim_end_matches(['/', '\\'])
        .rsplit(['/', '\\', ':'])
        .next()
        .unwrap_or(source);
    let last = last.strip_suffix(".git").unwrap_or(last);
    let mut base = String::new();
    for c in last.chars() {
        let c = match c {
            'ą' | 'Ą' => 'a',
            'ć' | 'Ć' => 'c',
            'ę' | 'Ę' => 'e',
            'ł' | 'Ł' => 'l',
            'ń' | 'Ń' => 'n',
            'ó' | 'Ó' => 'o',
            'ś' | 'Ś' => 's',
            'ź' | 'Ź' | 'ż' | 'Ż' => 'z',
            c => c,
        };
        if c.is_ascii_alphanumeric() {
            base.push(c.to_ascii_lowercase());
        } else if !base.ends_with('-') && !base.is_empty() {
            base.push('-');
        }
    }
    let base = base.trim_matches('-').to_string();
    let base = if base.is_empty() {
        fallback.to_string()
    } else {
        base
    };
    let mut id = base.clone();
    let mut n = 2;
    while taken.iter().any(|t| t.eq_ignore_ascii_case(&id)) {
        id = format!("{base}-{n}");
        n += 1;
    }
    id
}

/// Where a clone of repository `id` goes.
pub fn clone_destination(data_dir: &Path, id: &str) -> PathBuf {
    data_dir.join(CLONES_DIR).join(id)
}

fn repo_ids(settings: &Settings) -> Vec<String> {
    settings.cycle_repos.iter().map(|r| r.id.clone()).collect()
}

/// Registers an existing folder as a local repository.
pub fn add_local_repo(settings: &mut Settings, path: &str) -> IpcResult<CycleRepoSetting> {
    let path = path.trim();
    if path.is_empty() {
        return Err(IpcError::new(
            "invalid",
            "choose the folder of the repository",
        ));
    }
    crate::setup::check_local_folder("Repository folder", path)
        .map_err(|p| IpcError::new("invalid", p.message))?;
    let repo =
        Repo::open(path).map_err(|_| IpcError::new("invalid", "this folder does not exist"))?;
    let canonical = repo.root().to_string_lossy().into_owned();
    if settings
        .cycle_repos
        .iter()
        .any(|r| Path::new(&r.path) == repo.root())
    {
        return Err(IpcError::new(
            "duplicate",
            "this folder is already registered",
        ));
    }
    let id = slug(&canonical, &repo_ids(settings), "repository");
    let setting = CycleRepoSetting {
        id,
        path: canonical,
        remote: None,
        kind: RepoKind::Local,
        github_repo: None,
        github_api: None,
    };
    settings.cycle_repos.push(setting.clone());
    Ok(setting)
}

/// Registers a finished clone.
pub fn register_clone(
    settings: &mut Settings,
    id: &str,
    dest: &Path,
    url: &str,
) -> CycleRepoSetting {
    let setting = CycleRepoSetting {
        id: id.to_string(),
        path: dest.to_string_lossy().into_owned(),
        remote: Some(url.to_string()),
        kind: RepoKind::Clone,
        github_repo: None,
        github_api: None,
    };
    settings.cycle_repos.push(setting.clone());
    setting
}

/// The id and the destination for cloning `url`, chosen so they collide with nothing that
/// is registered or on disk.
pub fn plan_clone(settings: &Settings, data_dir: &Path, url: &str) -> (String, PathBuf) {
    let mut taken = repo_ids(settings);
    loop {
        let id = slug(url, &taken, "repository");
        let dest = clone_destination(data_dir, &id);
        if !dest.exists() {
            return (id, dest);
        }
        taken.push(id);
    }
}

/// Logs what a pull before the briefing did; it never stops the briefing.
fn log_pull(cycle_id: &str, result: cycle_store::Result<cycle_store::PullReport>) {
    match result {
        Ok(report) => match report.outcome {
            cycle_store::PullOutcome::Failed(why) => {
                tracing::warn!(cycle = cycle_id, %why, "pull failed, using the local state");
            }
            cycle_store::PullOutcome::SkippedDirty => {
                tracing::info!(
                    cycle = cycle_id,
                    "project edits are not committed: not pulling, using the local state"
                );
            }
            other => {
                tracing::info!(cycle = cycle_id, outcome = ?other, "pulled before the briefing");
                for w in &report.warnings {
                    tracing::warn!(cycle = cycle_id, "{w}");
                }
            }
        },
        Err(e) => tracing::warn!(cycle = cycle_id, error = %e, "pull failed"),
    }
}

/// Remembers for which attempt of which job a repository was already updated, so the
/// briefing of a job pulls once however often the queue looks at it (it looks every few
/// seconds while the job waits for the GPU).
#[derive(Debug, Default)]
pub struct PullLedger {
    done: std::sync::Mutex<std::collections::HashMap<String, u32>>,
}

impl PullLedger {
    /// `true` the first time for this meeting and `attempt`; `false` afterwards. A retried
    /// stage has a new attempt number and pulls again.
    pub fn first_time(&self, meeting_id: &str, attempt: u32) -> bool {
        let Ok(mut done) = self.done.lock() else {
            return false;
        };
        match done.get(meeting_id) {
            Some(seen) if *seen == attempt => false,
            _ => {
                done.insert(meeting_id.to_string(), attempt);
                true
            }
        }
    }
}

/// Brings the clone that holds `cycle_id` up to date before the briefing, once per
/// `(meeting, attempt)`. Only clones are pulled; a failure, a conflict or uncommitted cycle
/// edits only mean the local state is used. Takes no store lock.
pub fn pull_for_briefing(
    ledger: &PullLedger,
    repos: &[CycleRepoSetting],
    meeting_id: &str,
    attempt: u32,
    cycle_id: &str,
) {
    if !ledger.first_time(meeting_id, attempt) {
        return;
    }
    if let Ok(Some(found)) = locate(repos, cycle_id) {
        if found.setting.kind == RepoKind::Clone {
            log_pull(cycle_id, found.repo.pull_rebase());
            invalidate_cycle_names_cache();
        }
        // The state of the cycle's issues: what was closed since the last meeting is done.
        if let Some(list) = crate::issue_sync::refresh_cycle_issues(
            &crate::secrets::Credentials,
            &found.setting,
            &found.repo,
            cycle_id,
            crate::issue_sync::quick_client(),
        ) {
            match list.error {
                Some(why) => {
                    tracing::warn!(cycle = cycle_id, %why, "issues not refreshed, using the last known state");
                }
                None => tracing::info!(
                    cycle = cycle_id,
                    closed = list.closed.len(),
                    "issues refreshed"
                ),
            }
        }
    }
}

/// Pulls a repository (a failure is a result, not an error). The caller refreshes the
/// stored participants with [`sync_repo`] afterwards and adds its notes to the result.
///
/// Uncommitted cycle edits are never stashed: with such edits the pull is refused with
/// `repo_dirty` (commit or discard them first).
pub fn pull_repo(setting: &CycleRepoSetting) -> IpcResult<PullResult> {
    let repo = Repo::open(&setting.path)
        .map_err(|_| IpcError::new("not_found", "the folder of this repository is missing"))?;
    let pulled = repo.pull_rebase();
    invalidate_cycle_names_cache();
    let report = pulled?;
    let (outcome, error) = match report.outcome {
        cycle_store::PullOutcome::Updated => ("updated", None),
        cycle_store::PullOutcome::UpToDate => ("upToDate", None),
        cycle_store::PullOutcome::NoRemote => ("noRemote", None),
        cycle_store::PullOutcome::Failed(why) => ("failed", Some(why)),
        cycle_store::PullOutcome::SkippedDirty => {
            return Err(IpcError::new(
                "repo_dirty",
                "the project edits in this repository are not committed yet, so it was not updated; commit or discard them (for example in your Git client) and pull again",
            ));
        }
    };
    Ok(PullResult {
        repo: repo_dto(setting),
        outcome,
        error,
        warnings: report.warnings,
    })
}

// ----- participants of a cycle -------------------------------------------------------------

/// An id for a new participant, made from the name and different from the taken ones.
pub fn participant_slug(name: &str, taken: &[String]) -> String {
    slug(name, taken, "participant")
}

/// Finds a stored participant by its row id.
pub fn find_participant(store: &Store, id: &str) -> IpcResult<Option<ParticipantInfo>> {
    Ok(store.list_participants()?.into_iter().find(|p| p.id == id))
}

/// Splits compound person names like `"Aleks i Paulina"` or `"Aleks, Paulina"` into
/// separate participant names. Single full names like `"Aleksandra Kowalska"` stay intact.
pub fn split_participant_names(raw: &str) -> Vec<String> {
    cycle_store::draft::split_person_names(raw)
}

/// Adds one or more people (splitting compound names like `"Aleks i Paulina"`) to a cycle
/// in `cycle.yaml` and in the store. Existing people with the same name are reused.
pub fn add_cycle_participants(
    repos: &[CycleRepoSetting],
    store: &Store,
    cycle_id: &str,
    raw_name: &str,
) -> IpcResult<Vec<ParticipantInfo>> {
    let names = split_participant_names(raw_name);
    if names.is_empty() {
        return Ok(vec![add_cycle_participant(
            repos, store, cycle_id, raw_name,
        )?]);
    }
    let mut added = Vec::with_capacity(names.len());
    for name in names {
        added.push(add_cycle_participant(repos, store, cycle_id, &name)?);
    }
    Ok(added)
}

/// Adds a person to a cycle: into `cycle.yaml` (through `cycle-store`, validated) and into
/// the store. A person with the same name (ignoring case) is reused. Returns the stored row
/// whose `id` is the key voices are assigned to.
pub fn add_cycle_participant(
    repos: &[CycleRepoSetting],
    store: &Store,
    cycle_id: &str,
    name: &str,
) -> IpcResult<ParticipantInfo> {
    let name = name.trim();
    let located = locate_or_err(repos, cycle_id)?;
    let mut cycle = load_valid(&located)?;
    let existing = cycle
        .participants
        .iter()
        .find(|p| same_name(&p.name, name))
        .map(|p| p.id.clone());
    let id = match existing {
        Some(id) => id,
        None => {
            let taken: Vec<String> = cycle.participants.iter().map(|p| p.id.clone()).collect();
            let id = participant_slug(name, &taken);
            cycle.participants.push(Participant {
                id: id.clone(),
                name: name.to_string(),
                github: None,
                discord: None,
            });
            located.repo.save_cycle(&cycle)?;
            id
        }
    };
    store.sync_cycle_participants(cycle_id, &participant_pairs(&cycle))?;
    store
        .participants_for_cycle(cycle_id)?
        .into_iter()
        .find(|p| p.cycle_participant_id.as_deref() == Some(id.as_str()))
        .ok_or_else(|| IpcError::new("internal", "the participant was not stored"))
}

/// Links an existing participant (global or from another project) into `cycle_id`, adding
/// them to `cycle.yaml` when a repo is configured and recording the link in `project_people`.
pub fn add_existing_participant_to_cycle(
    repos: &[CycleRepoSetting],
    store: &Store,
    cycle_id: &str,
    participant_id: &str,
) -> IpcResult<ParticipantInfo> {
    let participant = store
        .get_participant(participant_id)?
        .ok_or_else(|| IpcError::new("not_found", "participant not found"))?;
    let in_cycle = store.participants_for_cycle(cycle_id)?;
    if let Some(existing) = in_cycle.iter().find(|p| p.id == participant_id) {
        return Ok(existing.clone());
    }
    if in_cycle
        .iter()
        .any(|p| same_name(&p.name, &participant.name))
    {
        return Err(IpcError::new(
            "duplicate",
            "a participant with this name already exists",
        ));
    }
    let slug = if let Some(located) = locate(repos, cycle_id)? {
        let mut cycle = load_valid(&located)?;
        if let Some(found) = cycle
            .participants
            .iter()
            .find(|p| same_name(&p.name, &participant.name))
        {
            if in_cycle
                .iter()
                .any(|p| p.cycle_participant_id.as_deref() == Some(found.id.as_str()))
            {
                return Err(IpcError::new(
                    "duplicate",
                    "a participant with this name already exists",
                ));
            }
            found.id.clone()
        } else {
            let mut taken: Vec<String> = cycle.participants.iter().map(|p| p.id.clone()).collect();
            for p in &in_cycle {
                if let Some(s) = &p.cycle_participant_id {
                    if !taken.contains(s) {
                        taken.push(s.clone());
                    }
                }
            }
            let id = participant_slug(&participant.name, &taken);
            cycle.participants.push(Participant {
                id: id.clone(),
                name: participant.name.clone(),
                github: None,
                discord: None,
            });
            located.repo.save_cycle(&cycle)?;
            id
        }
    } else {
        let taken: Vec<String> = in_cycle
            .into_iter()
            .filter_map(|p| p.cycle_participant_id)
            .collect();
        participant_slug(&participant.name, &taken)
    };
    store.add_participant_to_project(participant_id, cycle_id, Some(&slug), queue::now_ms())?;
    store
        .participants_for_cycle(cycle_id)?
        .into_iter()
        .find(|p| p.id == participant_id)
        .ok_or_else(|| IpcError::new("internal", "the participant was not linked"))
}

/// Renames a participant across every project/cycle they belong to (updating every `cycle.yaml`
/// and the store). Validates all projects for duplicate names before writing any file.
/// Returns `duplicate` when another participant in any of those cycles already has the name,
/// or `invalid` when the participant belongs to no cycle.
pub fn rename_cycle_participant(
    repos: &[CycleRepoSetting],
    store: &Store,
    info: &ParticipantInfo,
    name: &str,
) -> IpcResult<()> {
    let name = name.trim();
    let mut cycle_ids = info.projects.clone();
    if let Some(cid) = info.cycle_id.as_deref() {
        if !cycle_ids.iter().any(|c| c == cid) {
            cycle_ids.push(cid.to_string());
        }
    }
    if cycle_ids.is_empty() {
        return Err(IpcError::new(
            "invalid",
            "this participant does not belong to a project",
        ));
    }

    let mut pending_saves: Vec<(Repo, Cycle)> = Vec::new();
    for cid in &cycle_ids {
        let members = store.participants_for_cycle(cid)?;
        if members
            .iter()
            .any(|p| p.id != info.id && same_name(&p.name, name))
        {
            return Err(IpcError::new(
                "duplicate",
                "a participant with this name already exists",
            ));
        }
        let slug = members
            .iter()
            .find(|p| p.id == info.id)
            .and_then(|p| p.cycle_participant_id.clone());
        if let Some(located) = locate(repos, cid)? {
            let mut cycle = load_valid(&located)?;
            let target_idx = slug
                .as_deref()
                .and_then(|s| cycle.participants.iter().position(|p| p.id == s))
                .or_else(|| {
                    cycle
                        .participants
                        .iter()
                        .position(|p| same_name(&p.name, &info.name))
                });
            if cycle
                .participants
                .iter()
                .enumerate()
                .any(|(i, p)| Some(i) != target_idx && same_name(&p.name, name))
            {
                return Err(IpcError::new(
                    "duplicate",
                    "a participant with this name already exists",
                ));
            }
            if let Some(idx) = target_idx {
                if cycle.participants[idx].name != name {
                    cycle.participants[idx].name = name.to_string();
                    pending_saves.push((located.repo, cycle));
                }
            }
        }
    }

    for (repo, cycle) in pending_saves {
        repo.save_cycle(&cycle)?;
    }
    if !store.rename_participant(&info.id, name)? {
        return Err(IpcError::new("not_found", "participant not found"));
    }
    Ok(())
}

/// Validates and prepares `cycle.yaml` updates for all projects owned by `drop_id` when merging
/// `drop_id` into `keep_id`, so `drop_id`'s entries carry `keep_name` and a subsequent
/// `sync_cycle` does not overwrite `keep_id` with a stale name.
#[cfg(test)]
pub fn prepare_merge_cycle_updates(
    repos: &[CycleRepoSetting],
    store: &Store,
    keep_id: &str,
    keep_name: &str,
    drop_info: &ParticipantInfo,
) -> IpcResult<Vec<(Repo, Cycle)>> {
    let mut drop_cycles = drop_info.projects.clone();
    if let Some(cid) = drop_info.cycle_id.as_deref() {
        if !drop_cycles.iter().any(|c| c == cid) {
            drop_cycles.push(cid.to_string());
        }
    }
    let mut updates: Vec<(Repo, Cycle)> = Vec::new();
    for cid in &drop_cycles {
        let members = store.participants_for_cycle(cid)?;
        if members
            .iter()
            .any(|p| p.id != drop_info.id && p.id != keep_id && same_name(&p.name, keep_name))
        {
            return Err(IpcError::new(
                "duplicate",
                "a participant with this name already exists",
            ));
        }
        let slug = members
            .iter()
            .find(|p| p.id == drop_info.id)
            .and_then(|p| p.cycle_participant_id.clone());
        if let Some(located) = locate(repos, cid)? {
            let mut cycle = load_valid(&located)?;
            let target_idx = slug
                .as_deref()
                .and_then(|s| cycle.participants.iter().position(|p| p.id == s))
                .or_else(|| {
                    cycle
                        .participants
                        .iter()
                        .position(|p| same_name(&p.name, &drop_info.name))
                });
            if let Some(idx) = target_idx {
                if cycle
                    .participants
                    .iter()
                    .enumerate()
                    .any(|(i, p)| i != idx && same_name(&p.name, keep_name))
                {
                    return Err(IpcError::new(
                        "duplicate",
                        "a participant with this name already exists",
                    ));
                }
                if cycle.participants[idx].name != keep_name {
                    cycle.participants[idx].name = keep_name.to_string();
                    updates.push((located.repo, cycle));
                }
            }
        }
    }
    Ok(updates)
}

/// Removes a person from `cycle.yaml` and unlinks them from the project in `project_people`,
/// keeping their global voice profile and samples intact. Handles legacy rows whose
/// `cycle_participant_id` is `None`.
pub fn delete_cycle_participant(
    repos: &[CycleRepoSetting],
    store: &Store,
    info: &ParticipantInfo,
) -> IpcResult<()> {
    let cycle_id = info
        .cycle_id
        .as_deref()
        .ok_or_else(|| IpcError::new("invalid", "this participant does not belong to a project"))?;
    if let Some(id) = info.cycle_participant_id.as_deref() {
        if let Some(located) = locate(repos, cycle_id)? {
            let mut cycle = load_valid(&located)?;
            let before = cycle.participants.len();
            cycle.participants.retain(|p| p.id != id);
            if cycle.participants.len() != before {
                located.repo.save_cycle(&cycle)?;
            }
        }
    }
    store.remove_participant_from_project(&info.id, cycle_id)?;
    Ok(())
}

/// Removes the `\\?\` prefix that `fs::canonicalize` adds on Windows, which the Shell API
/// does not accept, but only from a local drive path (`\\?\C:\...`, any letter case, with a
/// separator after the drive). `\\?\UNC\...`, `\\?\Volume{...}\...`, `\\?\C:foo` and
/// everything else is returned unchanged. Works on path components, not on lossy text.
/// Only Windows has such prefixes, so elsewhere only the tests use it.
#[cfg(any(windows, test))]
pub fn strip_verbatim_prefix(path: &Path) -> PathBuf {
    use std::path::{Component, Prefix};
    let mut comps = path.components();
    if let (Some(Component::Prefix(p)), Some(Component::RootDir)) =
        (comps.next(), comps.clone().next())
    {
        if let Prefix::VerbatimDisk(letter) = p.kind() {
            let mut out = PathBuf::from(format!("{}:\\", letter as char));
            for c in comps.skip(1) {
                out.push(c);
            }
            return out;
        }
    }
    path.to_path_buf()
}

/// Whether the path is an ordinary local drive path (`C:\...`, after `strip_verbatim_prefix`).
#[cfg(not(windows))]
pub fn is_local_drive_path(_path: &Path) -> bool {
    // Drive letters and network shares are a Windows notion: any absolute path is local.
    true
}

/// Whether the path is an ordinary local drive path (`C:\...`, after `strip_verbatim_prefix`).
#[cfg(windows)]
pub fn is_local_drive_path(path: &Path) -> bool {
    use std::path::{Component, Prefix};
    let stripped = strip_verbatim_prefix(path);
    let mut comps = stripped.components();
    matches!(
        (comps.next(), comps.next()),
        (Some(Component::Prefix(p)), Some(Component::RootDir)) if matches!(p.kind(), Prefix::Disk(_))
    )
}

/// Moves a local directory to the Windows Recycle Bin. It never deletes for good silently:
/// when the Recycle Bin cannot take the folder (disabled, too big, a network share) Windows
/// asks the user, and a refusal or any failure is returned as an error.
#[cfg(windows)]
pub fn move_to_recycle_bin(path: &Path) -> IpcResult<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::UI::Shell::{
        SHFileOperationW, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT,
        FOF_WANTNUKEWARNING, FO_DELETE, SHFILEOPSTRUCTW,
    };

    if !path.exists() {
        return Ok(());
    }
    if !is_local_drive_path(path) {
        return Err(IpcError::new(
            "io",
            format!(
                "{} is not on a local drive and cannot be moved to the Recycle Bin; remove it by hand",
                path.display()
            ),
        ));
    }
    let path = strip_verbatim_prefix(path);
    let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    wide.push(0);
    wide.push(0);
    let mut op = SHFILEOPSTRUCTW {
        hwnd: Default::default(),
        wFunc: FO_DELETE,
        pFrom: PCWSTR(wide.as_ptr()),
        pTo: PCWSTR::null(),
        // `FOF_WANTNUKEWARNING` keeps the permanent-delete confirmation alive even with
        // `FOF_NOCONFIRMATION`: nothing is destroyed without the user agreeing.
        fFlags: (FOF_ALLOWUNDO
            | FOF_NOCONFIRMATION
            | FOF_SILENT
            | FOF_NOERRORUI
            | FOF_WANTNUKEWARNING)
            .0 as u16,
        fAnyOperationsAborted: false.into(),
        hNameMappings: std::ptr::null_mut(),
        lpszProgressTitle: PCWSTR::null(),
    };
    let rc = unsafe { SHFileOperationW(&mut op) };
    if rc != 0 || op.fAnyOperationsAborted.as_bool() {
        return Err(IpcError::new(
            "io",
            format!(
                "could not move {} to the Recycle Bin (code {rc}); the folder was left in place",
                path.display()
            ),
        ));
    }
    Ok(())
}

#[cfg(not(windows))]
pub fn move_to_recycle_bin(path: &Path) -> IpcResult<()> {
    move_to_trash_with(TRASH_PROGRAM, path)
}

/// GLib's tool for the desktop trash; GTK desktops have it.
#[cfg(not(windows))]
const TRASH_PROGRAM: &str = "gio";

/// Like the Windows one, it never deletes for good: any failure leaves the folder.
#[cfg(not(windows))]
fn move_to_trash_with(program: &str, path: &Path) -> IpcResult<()> {
    if !path.exists() {
        return Ok(());
    }
    let moved = std::process::Command::new(program)
        .args(["trash", "--"])
        .arg(path)
        .stdin(std::process::Stdio::null())
        .output();
    let why = match moved {
        Ok(out) if out.status.success() => return Ok(()),
        Ok(out) => String::from_utf8_lossy(&out.stderr).trim().to_string(),
        Err(e) => format!("{program} could not be started: {e}"),
    };
    Err(IpcError::new(
        "io",
        format!(
            "could not move {} to the trash ({why}); the folder was left in place",
            path.display()
        ),
    ))
}

/// Whether the entry at `path` is a symlink or a Windows junction / reparse point.
fn is_link(path: &Path) -> bool {
    std::fs::symlink_metadata(path)
        .is_ok_and(|meta| meta.file_type().is_symlink() || is_reparse_point(&meta))
}

#[cfg(windows)]
fn is_reparse_point(meta: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

#[cfg(not(windows))]
fn is_reparse_point(_meta: &std::fs::Metadata) -> bool {
    false
}

/// Checks that `target` may be moved to the Recycle Bin: an absolute path to an existing
/// directory strictly inside the application data folder, on a local drive, reached without
/// a link (every folder from the data folder down is checked, a trailing separator is
/// ignored). Folders the user chose (outside the data folder) are never removed by the
/// application. Call it before changing anything.
pub fn managed_delete_target(data_dir: &Path, target: &Path) -> IpcResult<PathBuf> {
    let refuse = |why: &str| {
        IpcError::new(
            "invalid",
            format!(
                "the folder {} will not be removed by the application: {why}. Remove it by hand if you want it gone",
                target.display()
            ),
        )
    };
    if !target.is_absolute() {
        return Err(refuse("the path is not absolute"));
    }
    let data = std::fs::canonicalize(data_dir)
        .map_err(|e| IpcError::new("io", format!("cannot resolve the data folder: {e}")))?;
    // `components()` drops a trailing separator and `.` parts.
    let normal: PathBuf = target.components().collect();
    let real = std::fs::canonicalize(&normal)
        .map_err(|e| IpcError::new("io", format!("cannot resolve {}: {e}", target.display())))?;
    if !real.is_dir() {
        return Err(refuse("it is not a folder"));
    }
    if real == data || !real.starts_with(&data) {
        return Err(refuse("it is outside the application data folder"));
    }
    if !is_local_drive_path(&real) {
        return Err(refuse("it is not on a local drive"));
    }
    // No link on the way: walk up from the target until the data folder.
    let data_lexical: PathBuf = data_dir.components().collect();
    let mut cur: Option<&Path> = Some(&normal);
    let mut reached = false;
    while let Some(dir) = cur {
        // A link is refused first, also one that points back into the data folder; only
        // the data folder as the caller spelled it may itself be a link.
        if dir != data_lexical && is_link(dir) {
            return Err(refuse("it is, or lies behind, a link or junction"));
        }
        if std::fs::canonicalize(dir).is_ok_and(|c| c == data) {
            reached = true;
            break;
        }
        cur = dir.parent();
    }
    if !reached {
        // An alias of the data folder (a substituted drive, say): cannot be proven safe.
        return Err(refuse("its path does not lead through the data folder"));
    }
    Ok(real)
}

/// Returns `true` when `active_meeting_id` belongs to `cycle_id`.
pub(crate) fn is_recording_project(
    store: &Store,
    active_meeting_id: Option<&str>,
    cycle_id: &str,
) -> store::Result<bool> {
    let Some(id) = active_meeting_id else {
        return Ok(false);
    };
    Ok(store
        .get_report_settings(id)?
        .is_some_and(|r| r.cycle_id.as_deref() == Some(cycle_id)))
}

/// Refuses to delete a project while something still works on it: a recording, a queued or
/// running job of one of its meetings, or an outbox operation that is not finished.
pub fn ensure_project_idle(store: &Store, cycle_id: &str, recording: bool) -> IpcResult<()> {
    use store::MeetingState;
    if recording {
        return Err(IpcError::new("busy", "Stop the recording first"));
    }
    for m in store.list_meetings_by_cycle(cycle_id)? {
        if m.state == MeetingState::Recording {
            return Err(IpcError::new("busy", "Stop the recording first"));
        }
        // Read from the store itself, so the answer holds while the caller keeps it locked.
        let job_active = store
            .get_job(&m.id)?
            .is_some_and(|job| matches!(queue::next_step(&job), queue::Next::Run { .. }));
        if job_active {
            return Err(IpcError::new(
                "busy",
                "a meeting of this project is being processed; wait for it to finish",
            ));
        }
        let sending = store
            .list_ops(Some(&m.id))?
            .iter()
            .any(|o| matches!(o.state, store::OpState::Queued | store::OpState::Running));
        if sending {
            return Err(IpcError::new(
                "busy",
                "a meeting of this project is being published; wait for the outbox or cancel it",
            ));
        }
    }
    Ok(())
}

/// Removes a project from the database and `settings.cycle_repos`, optionally deleting its
/// meetings. Never touches any GitHub repo. Returns the folder the caller must move to the
/// Recycle Bin (with [`move_to_recycle_bin`], outside any lock) once this succeeded: the
/// folder is the last thing to go, so a failure earlier loses nothing.
#[cfg(test)]
pub fn delete_project(
    settings: &mut Settings,
    store: &Store,
    recordings_root: Option<&Path>,
    data_dir: &Path,
    cycle_id: &str,
    delete_meetings: bool,
    delete_folder: bool,
) -> IpcResult<Option<PathBuf>> {
    let folder = plan_project_deletion(settings, data_dir, cycle_id, delete_folder)?;
    finish_project_deletion(store, recordings_root, cycle_id, delete_meetings)?;
    Ok(folder)
}

/// First half of the deletion: validates everything that can refuse (the repository can be
/// read, the folder may be removed) and then changes `settings` only. The caller saves the
/// settings before [`finish_project_deletion`], so a failing save happens before anything
/// irreversible. Returns the folder to move to the Recycle Bin at the very end.
pub fn plan_project_deletion(
    settings: &mut Settings,
    data_dir: &Path,
    cycle_id: &str,
    delete_folder: bool,
) -> IpcResult<Option<PathBuf>> {
    if cycle_id.trim().is_empty() {
        return Err(IpcError::new("invalid", "project id cannot be empty"));
    }
    if cycle_store::is_inbox(cycle_id) {
        return Err(IpcError::new(
            "inbox",
            format!(
                "the {} project cannot be deleted; you can rename it",
                cycle_store::INBOX_NAME
            ),
        ));
    }
    let mut folder: Option<PathBuf> = None;
    if let Some(located) = locate(&settings.cycle_repos, cycle_id)? {
        // A root whose cycles cannot be listed is not known to be empty: never remove it.
        let others = located
            .repo
            .list_cycles()
            .map_err(|e| {
                IpcError::new(
                    "io",
                    format!("cannot read the project repository, nothing was deleted: {e}"),
                )
            })?
            .into_iter()
            .filter(|c| c.dir_name != cycle_id)
            .count();
        if others == 0 {
            let root = located.repo.root().to_path_buf();
            if delete_folder && root.exists() {
                folder = Some(managed_delete_target(data_dir, &root)?);
            }
            let repo_id = located.setting.id.clone();
            settings.cycle_repos.retain(|r| r.id != repo_id);
        } else if delete_folder {
            let cycle_dir = located.repo.cycle_dir(cycle_id)?;
            if cycle_dir.exists() {
                folder = Some(managed_delete_target(data_dir, &cycle_dir)?);
            }
        } else {
            // The folder is what lists the project: kept, the project would stay, without
            // its data. Only a folder the application manages can be moved for the user.
            let cycle_dir = located.repo.cycle_dir(cycle_id)?;
            let remedy = if managed_delete_target(data_dir, &cycle_dir).is_ok() {
                "Tick \"Also move the local project folder to the Recycle Bin\"".to_string()
            } else {
                format!(
                    "Remove the folder {} from that repository yourself, then delete the \
                     project again",
                    cycle_dir.display()
                )
            };
            return Err(IpcError::new(
                "shared_repository",
                format!(
                    "nothing was deleted: this project shares its repository with other \
                     projects and stays in the list while its folder is there. {remedy}"
                ),
            ));
        }
    }
    if settings
        .last_report
        .as_ref()
        .is_some_and(|l| l.cycle_id == cycle_id)
    {
        settings.last_report = None;
    }
    Ok(folder)
}

/// Second half: removes the clips and the database records of the project.
pub fn finish_project_deletion(
    store: &Store,
    recordings_root: Option<&Path>,
    cycle_id: &str,
    delete_meetings: bool,
) -> IpcResult<()> {
    if delete_meetings {
        if let Some(root) = recordings_root {
            for m in store.list_meetings_by_cycle(cycle_id)? {
                if let Err(e) = queue::voices::remove_clip_files(store, &m.id, root) {
                    tracing::warn!(error = %e, meeting = %m.id, "could not remove voice clips");
                }
            }
        }
    }
    store.delete_cycle_data(cycle_id, delete_meetings)?;
    // The hidden memory of the project goes with it, only once the deletion succeeded.
    if let Some(root) = recordings_root {
        if let Err(e) = cycle_store::memory::remove(root, cycle_id) {
            tracing::warn!(error = %e, "could not remove the project memory");
        }
    }
    invalidate_cycle_names_cache();
    Ok(())
}

/// Deletes a project together with its knowledge base. `remember` runs first, while the
/// preferences of the project still name its save folder. `check` holds everything that can
/// refuse, so that a refused deletion keeps the knowledge base. Then the scan of the project is
/// stopped and the knowledge base removed; when that fails `commit` does not run and the
/// project stays. The second value reports a knowledge base that a scan or a change of the
/// sources brought back meanwhile and that could not be removed again.
///
/// Waits for the scan to end, which asks for the queue: call without the store locked.
pub fn delete_with_knowledge<T>(
    knowledge: &Knowledge,
    cycle_id: &str,
    remember: impl FnOnce(),
    check: impl FnOnce() -> IpcResult<()>,
    commit: impl FnOnce() -> IpcResult<T>,
) -> IpcResult<(T, IpcResult<()>)> {
    let remove = |outcome: &str| {
        knowledge.delete(cycle_id).map_err(|e| {
            let why = match e {
                SourceError::Io(kind) => kind.to_string(),
                other => other.to_string(),
            };
            IpcError::new(
                "io",
                format!("{outcome}: its knowledge base could not be deleted: {why}"),
            )
        })
    };
    remember();
    check()?;
    let had_one = knowledge
        .project_dir(cycle_id)
        .is_ok_and(|dir| dir.exists());
    remove("the project was not deleted")?;
    let committed = commit().map_err(|e| {
        if !had_one {
            return e;
        }
        IpcError::new(
            e.code,
            format!(
                "the project was not deleted, but its knowledge base already was: {}",
                e.message
            ),
        )
    })?;
    Ok((committed, remove("the project was removed")))
}

// ----- tests -------------------------------------------------------------------------------

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use store::{Meeting, MeetingState};

    /// A temporary data folder with a default repository and a store.
    pub struct Lab {
        pub settings: Settings,
        pub store: Store,
        /// Last, so that it is removed after the store let go of its files.
        pub dir: test_tmp::TestDir,
    }

    impl Lab {
        pub fn new() -> Self {
            let dir = test_tmp::TestDir::new("cycles");
            let mut settings = Settings::default();
            resolve_target_repo(&mut settings, None, dir.path()).unwrap();
            Self {
                dir,
                settings,
                store: Store::open_in_memory().unwrap(),
            }
        }

        pub fn repos(&self) -> &[CycleRepoSetting] {
            &self.settings.cycle_repos
        }

        pub fn make_cycle(&self, id: &str) -> CycleDetails {
            create_cycle(
                self.repos(),
                &self.settings.cycle_repos[0],
                id,
                "Nomad rover",
            )
            .unwrap()
        }

        pub fn meeting(&self, id: &str, cycle: Option<&str>) {
            self.store
                .create_meeting(&Meeting {
                    id: id.into(),
                    title: id.into(),
                    started_unix_ms: 1,
                    duration_ms: None,
                    state: MeetingState::Stopped,
                    dir: id.into(),
                })
                .unwrap();
            if let Some(c) = cycle {
                self.store
                    .set_report_settings(
                        id,
                        &ReportSettings {
                            cycle_id: Some(c.into()),
                            ..ReportSettings::default()
                        },
                    )
                    .unwrap();
            }
        }

        pub fn repo(&self) -> Repo {
            Repo::open(&self.settings.cycle_repos[0].path).unwrap()
        }
    }

    fn person(id: &str, name: &str) -> CycleParticipantDto {
        CycleParticipantDto {
            id: id.into(),
            name: name.into(),
            github: None,
            discord: None,
        }
    }

    fn choice(mode: &str) -> ReportChoice {
        ReportChoice {
            cycle_id: "NOMAD".into(),
            mode: mode.into(),
            ..ReportChoice::default()
        }
    }

    fn code(e: IpcError) -> &'static str {
        e.code
    }

    #[test]
    fn the_default_repository_is_created_lazily_and_once() {
        let dir = test_tmp::TestDir::new("cycles");
        let mut settings = Settings::default();
        assert!(!dir.path().join(DEFAULT_REPO_DIR).exists());
        let first = resolve_target_repo(&mut settings, None, dir.path()).unwrap();
        assert_eq!(first.id, DEFAULT_REPO_ID);
        assert_eq!(first.kind, RepoKind::Local);
        assert!(dir.path().join(DEFAULT_REPO_DIR).join(".git").exists());
        assert!(dir.path().join(DEFAULT_REPO_DIR).join("cycles").is_dir());
        let second = resolve_target_repo(&mut settings, None, dir.path()).unwrap();
        assert_eq!(first, second);
        assert_eq!(settings.cycle_repos.len(), 1);
        let e = resolve_target_repo(&mut settings, Some("nope"), dir.path()).unwrap_err();
        assert_eq!(e.code, "not_found");
    }

    #[test]
    fn creating_a_cycle_writes_the_three_files_and_lists_it() {
        let lab = Lab::new();
        let d = lab.make_cycle("NOMAD");
        assert_eq!(d.cycle.id, "NOMAD");
        assert!(d.valid && d.issues.is_empty());
        assert_eq!(d.repo_id, DEFAULT_REPO_ID);
        assert_eq!(d.templates.len(), 1);
        assert_eq!(d.templates[0].name, "default");
        assert!(d.topics.is_empty());
        let root = lab
            .dir
            .path()
            .join(DEFAULT_REPO_DIR)
            .join("cycles")
            .join("NOMAD");
        assert!(root.join("cycle.yaml").is_file());
        assert!(lab
            .dir
            .path()
            .join(DEFAULT_REPO_DIR)
            .join("meetings")
            .join("NOMAD")
            .join("topics.yaml")
            .is_file());
        assert!(root.join("templates").join("default.md").is_file());

        let list = list_cycles(lab.repos());
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].id, "NOMAD");
        assert_eq!(list[0].name, "Nomad rover");
        assert_eq!(list[0].participants_count, 0);
        assert_eq!(list[0].default_mode, Some(ReportMode::Fixed));
        assert!(list[0].valid);
        // A local repository has no pull state and is never "offline".
        assert_eq!(list[0].state_as_of, None);
        assert!(!list[0].offline);
    }

    #[test]
    fn the_rule_of_a_target_is_set_in_cycle_yaml_and_nothing_else_changes() {
        let lab = Lab::new();
        lab.make_cycle("NOMAD");
        let repo = lab.repo();
        let yaml = |repo: &Repo| {
            std::fs::read_to_string(repo.cycle_dir("NOMAD").unwrap().join("cycle.yaml")).unwrap()
        };
        let before = yaml(&repo);
        assert!(!before.contains("targets"), "a new cycle has no targets");

        // GitHub: the target is created with the default folder, then only the rule changes.
        let t = set_target_rule(lab.repos(), "NOMAD", "github", Some(PublishMode::Auto)).unwrap();
        let github = t.github.unwrap();
        assert_eq!(
            (github.publish, github.path.as_str(), github.issues),
            (Some(PublishMode::Auto), "meetings", true)
        );
        let written = repo.load_cycle("NOMAD").unwrap();
        assert_eq!(
            written.targets.github.unwrap().publish,
            Some(PublishMode::Auto)
        );
        let t = set_target_rule(lab.repos(), "NOMAD", "github", Some(PublishMode::Off)).unwrap();
        assert_eq!(t.github.unwrap().publish, Some(PublishMode::Off));
        // Setting the value it already has writes nothing.
        let text = yaml(&repo);
        set_target_rule(lab.repos(), "NOMAD", "github", Some(PublishMode::Off)).unwrap();
        assert_eq!(yaml(&repo), text);

        // Discord needs a target with a webhook reference.
        let e =
            set_target_rule(lab.repos(), "NOMAD", "discord", Some(PublishMode::Auto)).unwrap_err();
        assert_eq!(e.code, "no_target");
        let mut cycle = repo.load_cycle("NOMAD").unwrap();
        cycle.targets.discord = Some(DiscordTarget {
            webhook: Some("cred:discord/nomad".into()),
            bot: None,
            publish: Some(PublishMode::OnApproval),
            template: Some("short".into()),
        });
        repo.save_cycle(&cycle).unwrap();
        let t = set_target_rule(lab.repos(), "NOMAD", "discord", Some(PublishMode::Auto)).unwrap();
        let discord = t.discord.unwrap();
        assert_eq!(discord.publish, Some(PublishMode::Auto));
        assert_eq!(
            discord.webhook.as_deref(),
            Some("cred:discord/nomad"),
            "the reference is kept"
        );
        assert_eq!(discord.template.as_deref(), Some("short"));

        // Notion needs a target with a token and a database.
        let e =
            set_target_rule(lab.repos(), "NOMAD", "notion", Some(PublishMode::Auto)).unwrap_err();
        assert_eq!(e.code, "no_target");
        let mut cycle = repo.load_cycle("NOMAD").unwrap();
        cycle.targets.notion = Some(NotionTarget {
            token: "cred:notion/nomad".into(),
            database: "0123456789abcdef0123456789abcdef".into(),
            data_source: None,
            publish: Some(PublishMode::OnApproval),
            properties: NotionProperties::default(),
        });
        repo.save_cycle(&cycle).unwrap();
        let t = set_target_rule(lab.repos(), "NOMAD", "notion", Some(PublishMode::Off)).unwrap();
        let notion = t.notion.unwrap();
        assert_eq!(notion.publish, Some(PublishMode::Off));
        assert_eq!(notion.token, "cred:notion/nomad", "the reference is kept");
        assert_eq!(notion.properties, NotionPropertiesDto::default());
        let text = yaml(&repo);
        set_target_rule(lab.repos(), "NOMAD", "notion", Some(PublishMode::Off)).unwrap();
        assert_eq!(yaml(&repo), text, "the same rule writes nothing");

        // The rest of the file is as it was, and the other targets kept their rules.
        let after = repo.load_cycle("NOMAD").unwrap();
        assert_eq!(
            after.targets.github.unwrap().publish,
            Some(PublishMode::Off)
        );
        assert_eq!(
            after.targets.discord.unwrap().publish,
            Some(PublishMode::Auto),
            "a Notion rule leaves Discord alone"
        );
        assert_eq!(after.name, "Nomad rover");

        // Other targets and unknown cycles are refused.
        for bad in ["", "Github", "slack"] {
            let e =
                set_target_rule(lab.repos(), "NOMAD", bad, Some(PublishMode::Auto)).unwrap_err();
            assert_eq!(e.code, "invalid", "{bad:?}");
        }
        let e =
            set_target_rule(lab.repos(), "GHOST", "github", Some(PublishMode::Auto)).unwrap_err();
        assert_eq!(e.code, "not_found");
    }

    #[test]
    fn a_cycle_that_cannot_be_used_is_not_rewritten_by_a_rule_change() {
        let lab = Lab::new();
        lab.make_cycle("NOMAD");
        let path = lab.repo().cycle_dir("NOMAD").unwrap().join("cycle.yaml");
        std::fs::write(
            &path,
            "id: NOMAD
name: Nomad
targets:
  github: { path: \"../x\" }
",
        )
        .unwrap();
        let before = std::fs::read_to_string(&path).unwrap();
        let e =
            set_target_rule(lab.repos(), "NOMAD", "github", Some(PublishMode::Auto)).unwrap_err();
        assert_eq!(e.code, "cycle_invalid");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
    }

    #[test]
    fn inheriting_removes_the_rule_from_cycle_yaml_and_is_the_new_cycles_default() {
        let lab = Lab::new();
        lab.make_cycle("NOMAD");
        let repo = lab.repo();
        let yaml = |repo: &Repo| {
            std::fs::read_to_string(repo.cycle_dir("NOMAD").unwrap().join("cycle.yaml")).unwrap()
        };
        // Inheriting on a cycle without a GitHub target writes nothing.
        let before = yaml(&repo);
        let t = set_target_rule(lab.repos(), "NOMAD", "github", None).unwrap();
        assert!(t.github.is_none(), "no target is invented");
        assert_eq!(yaml(&repo), before);
        // An explicit rule is written, inheriting removes the key again.
        set_target_rule(lab.repos(), "NOMAD", "github", Some(PublishMode::Auto)).unwrap();
        assert!(yaml(&repo).contains("publish: auto"));
        let t = set_target_rule(lab.repos(), "NOMAD", "github", None).unwrap();
        assert_eq!(t.github.unwrap().publish, None);
        assert!(!yaml(&repo).contains("publish"), "{}", yaml(&repo));
        // The UI form round trip keeps the absence: no key in, no key out.
        let json =
            serde_json::to_string(&CycleDto::from(&repo.load_cycle("NOMAD").unwrap())).unwrap();
        assert!(!json.contains("\"publish\""), "{json}");
        let back: CycleDto = serde_json::from_str(&json).unwrap();
        assert_eq!(Cycle::from(back).targets.github.unwrap().publish, None);
    }

    #[test]
    fn creating_refuses_bad_ids_empty_names_and_duplicates() {
        let lab = Lab::new();
        let target = lab.settings.cycle_repos[0].clone();
        for bad in ["", "a b", "../x", "a.b", "-x"] {
            assert_eq!(
                code(create_cycle(lab.repos(), &target, bad, "n").unwrap_err()),
                "invalid",
                "{bad:?}"
            );
        }
        assert_eq!(
            code(create_cycle(lab.repos(), &target, "OK", "  ").unwrap_err()),
            "invalid"
        );
        lab.make_cycle("NOMAD");
        assert_eq!(
            code(create_cycle(lab.repos(), &target, "NOMAD", "again").unwrap_err()),
            "duplicate"
        );
    }

    #[test]
    fn the_dto_round_trips_through_cycle_yaml_in_camel_case() {
        let lab = Lab::new();
        lab.make_cycle("NOMAD");
        let mut dto = get_cycle(lab.repos(), "NOMAD").unwrap().cycle;
        dto.participants = vec![CycleParticipantDto {
            github: Some("alex-example".into()),
            discord: Some(DiscordRefDto {
                user_id: Some("123456789012345678".into()),
                role_id: None,
            }),
            ..person("alex", "Alex Example")
        }];
        dto.glossary = vec![GlossaryDto {
            term: "CAN bus".into(),
            hint: None,
        }];
        dto.report.by_type.insert("budget".into(), "default".into());
        dto.targets.discord = Some(DiscordTargetDto {
            webhook: Some("cred:discord/nomad".into()),
            bot: None,
            publish: Some(PublishMode::OnApproval),
            template: None,
        });
        let r = save_cycle(lab.repos(), &lab.store, dto.clone()).unwrap();
        assert!(r.saved, "{:?}", r.issues);
        assert_eq!(r.details.as_ref().unwrap().cycle, dto);

        let json = serde_json::to_value(&dto).unwrap();
        assert_eq!(json["report"]["defaultMode"], "fixed");
        assert_eq!(json["report"]["byType"]["budget"], "default");
        assert_eq!(
            json["participants"][0]["discord"]["userId"],
            "123456789012345678"
        );
        assert!(json["participants"][0]["discord"].get("roleId").is_none());
        assert_eq!(json["targets"]["discord"]["publish"], "on-approval");
        // The file holds the reference, never a URL.
        let yaml = std::fs::read_to_string(
            lab.dir
                .path()
                .join(DEFAULT_REPO_DIR)
                .join("cycles/NOMAD/cycle.yaml"),
        )
        .unwrap();
        assert!(yaml.contains("cred:discord/nomad"));
    }

    #[test]
    fn the_bot_and_notion_targets_round_trip_through_the_dto() {
        let lab = Lab::new();
        lab.make_cycle("NOMAD");
        let mut dto = get_cycle(lab.repos(), "NOMAD").unwrap().cycle;
        dto.targets.discord = Some(DiscordTargetDto {
            webhook: None,
            bot: Some(DiscordBotDto {
                token: "cred:discord-bot/team".into(),
                guild: "111111111111111111".into(),
                channel: "222222222222222222".into(),
                thread: true,
                edit_on_correction: false,
            }),
            publish: Some(PublishMode::OnApproval),
            template: None,
        });
        dto.targets.notion = Some(NotionTargetDto {
            token: "cred:notion/nomad".into(),
            database: "0123456789abcdef0123456789abcdef".into(),
            data_source: Some("fedcba98-7654-3210-fedc-ba9876543210".into()),
            publish: Some(PublishMode::Auto),
            properties: NotionPropertiesDto {
                assignee: Some("Assignee".into()),
                status: Some("Status".into()),
                status_value: Some("Not started".into()),
                ..NotionPropertiesDto::default()
            },
        });
        let r = save_cycle(lab.repos(), &lab.store, dto.clone()).unwrap();
        assert!(r.saved, "{:?}", r.issues);
        assert_eq!(r.details.as_ref().unwrap().cycle, dto);

        let json = serde_json::to_value(&dto).unwrap();
        assert_eq!(json["targets"]["discord"]["bot"]["editOnCorrection"], false);
        assert_eq!(json["targets"]["discord"]["bot"]["thread"], true);
        assert!(json["targets"]["discord"].get("webhook").is_none());
        assert_eq!(json["targets"]["notion"]["properties"]["title"], "Name");
        assert_eq!(
            json["targets"]["notion"]["properties"]["statusValue"],
            "Not started"
        );
        assert!(json["targets"]["notion"]["properties"].get("due").is_none());
        assert_eq!(
            json["targets"]["notion"]["dataSource"],
            "fedcba98-7654-3210-fedc-ba9876543210"
        );

        // Empty names and ids from the editor mean "not set".
        let mut blank = dto.clone();
        {
            let notion = blank.targets.notion.as_mut().unwrap();
            notion.data_source = Some("  ".into());
            notion.properties.assignee = Some(String::new());
            notion.properties.title = String::new();
            notion.properties.status = None;
            notion.properties.status_value = None;
        }
        let cycle = Cycle::from(blank);
        let notion = cycle.targets.notion.unwrap();
        assert_eq!(notion.data_source, None);
        assert_eq!(notion.properties, NotionProperties::default());

        // Both a webhook and a bot is refused by the schema, nothing is written.
        let mut both = dto;
        both.targets.discord.as_mut().unwrap().webhook = Some("cred:discord/nomad".into());
        let r = save_cycle(lab.repos(), &lab.store, both).unwrap();
        assert!(!r.saved);
        assert!(r.issues.iter().any(|i| i.path == "targets.discord"));
    }

    #[test]
    fn an_invalid_cycle_is_not_written_and_returns_issues() {
        let lab = Lab::new();
        lab.make_cycle("NOMAD");
        let path = lab
            .dir
            .path()
            .join(DEFAULT_REPO_DIR)
            .join("cycles/NOMAD/cycle.yaml");
        let before = std::fs::read_to_string(&path).unwrap();

        let mut dto = get_cycle(lab.repos(), "NOMAD").unwrap().cycle;
        dto.participants = vec![person("alex", "Alex"), person("alex", "Alex B")];
        dto.report.default_mode = ReportMode::Template;
        dto.report.default_template = "missing".into();
        dto.report.by_type.insert("budget".into(), "nope".into());
        let r = save_cycle(lab.repos(), &lab.store, dto).unwrap();
        assert!(!r.saved);
        assert!(r.details.is_none());
        let paths: Vec<&str> = r.issues.iter().map(|i| i.path.as_str()).collect();
        assert!(paths.contains(&"participants[1].id"), "{paths:?}");
        assert!(paths.contains(&"report.default_template"), "{paths:?}");
        assert!(paths.contains(&"report.by_type.budget"), "{paths:?}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
        assert!(lab
            .store
            .participants_for_cycle("NOMAD")
            .unwrap()
            .is_empty());

        // Two people with the same name cannot be told apart in a transcript.
        let mut dto = get_cycle(lab.repos(), "NOMAD").unwrap().cycle;
        dto.participants = vec![person("a", "Alex"), person("b", "alex")];
        let r = save_cycle(lab.repos(), &lab.store, dto).unwrap();
        assert!(!r.saved);
        assert_eq!(r.issues[0].path, "participants[1].name");

        // And a bad id is reported with its path.
        let mut dto = get_cycle(lab.repos(), "NOMAD").unwrap().cycle;
        dto.participants = vec![person("bad id", "Alex")];
        let r = save_cycle(lab.repos(), &lab.store, dto).unwrap();
        assert!(!r.saved && !r.issues.is_empty());
    }

    #[test]
    fn saving_syncs_the_participants_into_the_store() {
        let lab = Lab::new();
        lab.make_cycle("NOMAD");
        let mut dto = get_cycle(lab.repos(), "NOMAD").unwrap().cycle;
        dto.participants = vec![person("alex", "Alex"), person("sam", "Sam")];
        assert!(save_cycle(lab.repos(), &lab.store, dto).unwrap().saved);
        let rows = lab.store.participants_for_cycle("NOMAD").unwrap();
        let names: Vec<&str> = rows.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["Alex", "Sam"]);
        assert_eq!(rows[0].cycle_participant_id.as_deref(), Some("alex"));

        // A rename keeps the row, so the voice profile stays.
        let mut dto = get_cycle(lab.repos(), "NOMAD").unwrap().cycle;
        dto.participants[0].name = "Alexander".into();
        assert!(save_cycle(lab.repos(), &lab.store, dto).unwrap().saved);
        let rows = lab.store.participants_for_cycle("NOMAD").unwrap();
        assert!(rows
            .iter()
            .any(|p| p.name == "Alexander" && p.id == "NOMAD:alex"));

        // Saving an unchanged cycle does not change the file.
        let path = lab
            .dir
            .path()
            .join(DEFAULT_REPO_DIR)
            .join("cycles/NOMAD/cycle.yaml");
        let before = std::fs::read_to_string(&path).unwrap();
        let dto = get_cycle(lab.repos(), "NOMAD").unwrap().cycle;
        assert!(save_cycle(lab.repos(), &lab.store, dto).unwrap().saved);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
    }

    #[test]
    fn saving_an_unknown_cycle_is_not_found() {
        let lab = Lab::new();
        let dto = CycleDto::from(&Cycle::new("GHOST", "Ghost"));
        assert_eq!(
            code(save_cycle(lab.repos(), &lab.store, dto).unwrap_err()),
            "not_found"
        );
    }

    #[test]
    fn a_broken_cycle_is_listed_with_its_issues_but_cannot_be_used() {
        let lab = Lab::new();
        lab.make_cycle("NOMAD");
        let path = lab
            .dir
            .path()
            .join(DEFAULT_REPO_DIR)
            .join("cycles/NOMAD/cycle.yaml");
        std::fs::write(
            &path,
            "id: NOMAD\nname: Nomad\nparticipants:\n  - {id: a, name: A}\n  - {id: a, name: B}\n",
        )
        .unwrap();
        let list = list_cycles(lab.repos());
        assert!(!list[0].valid);
        assert_eq!(list[0].participants_count, 2);
        assert_eq!(list[0].issues[0].path, "participants[1].id");
        // The editor can still open it to fix it.
        let d = get_cycle(lab.repos(), "NOMAD").unwrap();
        assert!(!d.valid);
        // But a recording cannot start on it, and the context cannot be built.
        assert_eq!(
            code(validate_report(lab.repos(), &choice("fixed")).unwrap_err()),
            "report_mode_required"
        );
        assert!(load_cycle_data(lab.repos(), "NOMAD", false).is_err());

        std::fs::write(&path, "id: NOMAD\nname: [unclosed\n").unwrap();
        let list = list_cycles(lab.repos());
        assert!(!list[0].valid);
        assert_eq!(list[0].name, "NOMAD");
        assert_eq!(list[0].default_mode, None);
        assert_eq!(
            code(get_cycle(lab.repos(), "NOMAD").unwrap_err()),
            "cycle_invalid"
        );
    }

    #[test]
    fn templates_are_listed_read_validated_and_saved() {
        let lab = Lab::new();
        lab.make_cycle("NOMAD");
        let t = TemplateDto {
            name: "weekly".into(),
            sections: vec![
                TemplateSectionDto {
                    id: "progress".into(),
                    title: "Progress".into(),
                    description: "What was done".into(),
                },
                TemplateSectionDto {
                    id: "blockers".into(),
                    title: "Blockers".into(),
                    description: String::new(),
                },
            ],
            body: "# {title}\n\n{section:progress}\n\n{section:blockers}\n".into(),
        };
        let check = validate_template(&t);
        assert!(check.valid && !check.saved);
        assert!(check.placeholders.iter().any(|p| p == "summary"));
        assert!(check.placeholders.iter().any(|p| p == "summary_section"));
        let saved = save_template(lab.repos(), "NOMAD", &t).unwrap();
        assert!(saved.valid && saved.saved);
        assert_eq!(get_template(lab.repos(), "NOMAD", "weekly").unwrap(), t);
        let list = list_templates(lab.repos(), "NOMAD").unwrap();
        let names: Vec<&str> = list.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, ["default", "weekly"]);
        assert_eq!(list[1].sections.len(), 2);
        assert_eq!(list[1].sections[0].title, "Progress");

        // An unknown placeholder, a section that is not declared and a bad name are issues.
        let mut bad = t.clone();
        bad.body = "{nonsense} {section:ghost}".into();
        let check = validate_template(&bad);
        assert!(!check.valid);
        assert!(
            check.issues[0].message.contains("nonsense"),
            "{:?}",
            check.issues
        );
        let r = save_template(lab.repos(), "NOMAD", &bad).unwrap();
        assert!(!r.saved && !r.valid);
        let mut undeclared = t.clone();
        undeclared.body = "{section:ghost}".into();
        assert!(!validate_template(&undeclared).valid);
        assert_eq!(get_template(lab.repos(), "NOMAD", "weekly").unwrap(), t);
        let mut bad = t.clone();
        bad.name = "../evil".into();
        assert!(!validate_template(&bad).valid);
        assert!(!save_template(lab.repos(), "NOMAD", &bad).unwrap().saved);
        assert_eq!(
            code(get_template(lab.repos(), "NOMAD", "missing").unwrap_err()),
            "not_found"
        );
    }

    fn weekly_cycle(lab: &Lab) {
        lab.make_cycle("NOMAD");
        save_template(
            lab.repos(),
            "NOMAD",
            &TemplateDto {
                name: "weekly".into(),
                sections: vec![TemplateSectionDto {
                    id: "progress".into(),
                    title: "Progress".into(),
                    description: String::new(),
                }],
                body: "# {title}\n\n{section:progress}\n".into(),
            },
        )
        .unwrap();
        let mut dto = get_cycle(lab.repos(), "NOMAD").unwrap().cycle;
        dto.report.default_template = "weekly".into();
        dto.report.by_type.insert("budget".into(), "weekly".into());
        assert!(save_cycle(lab.repos(), &lab.store, dto).unwrap().saved);
    }

    #[test]
    fn the_gate_refuses_with_the_stable_code_in_every_case() {
        let lab = Lab::new();
        weekly_cycle(&lab);
        let refused = |c: ReportChoice| {
            let e = validate_report(lab.repos(), &c).unwrap_err();
            assert_eq!(e.code, "report_mode_required", "{}", e.message);
        };
        // No cycle, an unknown cycle, a bad id.
        refused(ReportChoice::default());
        refused(ReportChoice {
            cycle_id: "GHOST".into(),
            mode: "fixed".into(),
            ..ReportChoice::default()
        });
        refused(ReportChoice {
            cycle_id: "../x".into(),
            mode: "fixed".into(),
            ..ReportChoice::default()
        });
        // No mode, an unknown mode.
        refused(choice(""));
        refused(choice("freeform"));
        // A bad language.
        refused(ReportChoice {
            output_language: Some("de".into()),
            ..choice("fixed")
        });
        // An unknown detail level.
        refused(ReportChoice {
            detail_level: Some("verbose".into()),
            ..choice("fixed")
        });
        // A template that does not exist, in any mode.
        refused(ReportChoice {
            template: Some("ghost".into()),
            ..choice("template")
        });
        refused(ReportChoice {
            template: Some("ghost".into()),
            ..choice("fixed")
        });
        // By-type without a type, or with one the cycle does not define.
        refused(choice("by-type"));
        refused(ReportChoice {
            meeting_type: Some("casual".into()),
            ..choice("by-type")
        });
        // Missing everywhere: nothing sent and no last choice.
        assert_eq!(
            resolve_choice(None, false, None).unwrap_err().code,
            "report_mode_required"
        );
        let last = LastReport {
            cycle_id: "NOMAD".into(),
            mode: "fixed".into(),
            template: None,
            meeting_type: None,
        };
        assert_eq!(
            resolve_choice(None, false, Some(&last)).unwrap_err().code,
            "report_mode_required"
        );
        assert_eq!(
            resolve_choice(None, true, None).unwrap_err().code,
            "report_mode_required"
        );
    }

    #[test]
    fn the_gate_accepts_valid_choices_and_resolves_them() {
        let lab = Lab::new();
        weekly_cycle(&lab);
        let fixed = validate_report(lab.repos(), &choice("fixed")).unwrap();
        assert_eq!(fixed.cycle_id.as_deref(), Some("NOMAD"));
        assert_eq!(fixed.report_mode.as_deref(), Some("fixed"));
        assert_eq!(fixed.report_template, None);

        // Template mode without a name takes the cycle's default template.
        let t = validate_report(lab.repos(), &choice("template")).unwrap();
        assert_eq!(t.report_template.as_deref(), Some("weekly"));
        let t = validate_report(
            lab.repos(),
            &ReportChoice {
                template: Some("default".into()),
                output_language: Some("pl".into()),
                ..choice("template")
            },
        )
        .unwrap();
        assert_eq!(t.report_template.as_deref(), Some("default"));
        assert_eq!(t.output_language.as_deref(), Some("pl"));

        let auto = validate_report(lab.repos(), &choice("auto")).unwrap();
        assert_eq!(auto.report_mode.as_deref(), Some("auto"));

        // By type: the type is kept, the template comes from the type.
        let b = validate_report(
            lab.repos(),
            &ReportChoice {
                meeting_type: Some("budget".into()),
                template: Some("default".into()),
                ..choice("by-type")
            },
        )
        .unwrap();
        assert_eq!(b.meeting_type.as_deref(), Some("budget"));
        assert_eq!(b.report_template, None);

        // The result is exactly what the store accepts.
        lab.meeting("m1", None);
        assert!(lab.store.set_report_settings("m1", &b).unwrap());
    }

    #[test]
    fn the_last_report_is_remembered_and_can_stand_in_when_allowed() {
        let lab = Lab::new();
        weekly_cycle(&lab);
        let settings = validate_report(
            lab.repos(),
            &ReportChoice {
                meeting_type: Some("budget".into()),
                ..choice("by-type")
            },
        )
        .unwrap();
        let last = last_report_of(&settings).unwrap();
        assert_eq!(
            last,
            LastReport {
                cycle_id: "NOMAD".into(),
                mode: "by-type".into(),
                template: None,
                meeting_type: Some("budget".into()),
            }
        );
        assert_eq!(last_report_of(&ReportSettings::default()), None);

        // The widget sends nothing and asks for the last settings.
        let again = resolve_choice(None, true, Some(&last)).unwrap();
        let validated = validate_report(lab.repos(), &again).unwrap();
        assert_eq!(validated, settings);
        // Still validated: a last choice for a cycle that is gone is refused.
        let gone = LastReport {
            cycle_id: "GHOST".into(),
            ..last.clone()
        };
        let c = resolve_choice(None, true, Some(&gone)).unwrap();
        assert_eq!(
            validate_report(lab.repos(), &c).unwrap_err().code,
            "report_mode_required"
        );
        // A choice that was sent wins over the last one.
        let sent = resolve_choice(Some(choice("auto")), true, Some(&last)).unwrap();
        assert_eq!(sent.mode, "auto");
    }

    #[test]
    fn report_defaults_offer_the_cycles_values_and_the_allowed_choices() {
        let lab = Lab::new();
        weekly_cycle(&lab);
        let last = LastReport {
            cycle_id: "NOMAD".into(),
            mode: "auto".into(),
            template: None,
            meeting_type: None,
        };
        let d = report_defaults(lab.repos(), "NOMAD", Some(&last)).unwrap();
        assert_eq!(d.default_mode, ReportMode::Fixed);
        assert_eq!(d.default_template, "weekly");
        assert_eq!(d.default_meeting_type.as_deref(), Some("budget"));
        assert_eq!(d.output_language, LanguageSetting::Auto);
        assert_eq!(d.templates.len(), 2);
        assert_eq!(d.meeting_types.len(), 1);
        assert_eq!(d.meeting_types[0].template, "weekly");
        assert_eq!(d.last, Some(last.clone()));
        let other = LastReport {
            cycle_id: "OTHER".into(),
            ..last
        };
        assert_eq!(
            report_defaults(lab.repos(), "NOMAD", Some(&other))
                .unwrap()
                .last,
            None
        );
        let json = serde_json::to_value(&d).unwrap();
        assert_eq!(json["defaultMode"], "fixed");
        assert_eq!(json["meetingTypes"][0]["name"], "budget");
        assert_eq!(
            report_defaults(lab.repos(), "GHOST", None)
                .unwrap_err()
                .code,
            "not_found"
        );
    }

    #[test]
    fn creating_a_participant_from_the_labeling_screen_writes_cycle_yaml_and_the_store() {
        let lab = Lab::new();
        lab.make_cycle("NOMAD");
        let a =
            add_cycle_participant(lab.repos(), &lab.store, "NOMAD", "  Zażółć Gęślą  ").unwrap();
        assert_eq!(a.name, "Zażółć Gęślą");
        assert_eq!(a.id, "NOMAD:zazolc-gesla");
        assert_eq!(a.cycle_id.as_deref(), Some("NOMAD"));
        let cycle = get_cycle(lab.repos(), "NOMAD").unwrap().cycle;
        assert_eq!(
            cycle.participants,
            vec![person("zazolc-gesla", "Zażółć Gęślą")]
        );

        // The same name (any case) reuses the person; a different one gets a unique id.
        let again =
            add_cycle_participant(lab.repos(), &lab.store, "NOMAD", "ZAŻÓŁĆ gęślą").unwrap();
        assert_eq!(again.id, a.id);
        let b = add_cycle_participant(lab.repos(), &lab.store, "NOMAD", "Alex").unwrap();
        let c = add_cycle_participant(lab.repos(), &lab.store, "NOMAD", "alex.").unwrap();
        assert_eq!(b.id, "NOMAD:alex");
        assert_eq!(c.id, "NOMAD:alex-2");
        assert_eq!(
            get_cycle(lab.repos(), "NOMAD")
                .unwrap()
                .cycle
                .participants
                .len(),
            3
        );
        assert_eq!(lab.store.participants_for_cycle("NOMAD").unwrap().len(), 3);

        assert_eq!(
            add_cycle_participant(lab.repos(), &lab.store, "GHOST", "X")
                .unwrap_err()
                .code,
            "not_found"
        );
    }

    #[test]
    fn participants_rename_and_delete_within_the_cycle() {
        let lab = Lab::new();
        lab.make_cycle("NOMAD");
        let a = add_cycle_participant(lab.repos(), &lab.store, "NOMAD", "Alex").unwrap();
        let s = add_cycle_participant(lab.repos(), &lab.store, "NOMAD", "Sam").unwrap();

        assert_eq!(
            rename_cycle_participant(lab.repos(), &lab.store, &a, "sam")
                .unwrap_err()
                .code,
            "duplicate"
        );
        rename_cycle_participant(lab.repos(), &lab.store, &a, "Alexander").unwrap();
        let cycle = get_cycle(lab.repos(), "NOMAD").unwrap().cycle;
        assert!(cycle
            .participants
            .iter()
            .any(|p| p.id == "alex" && p.name == "Alexander"));
        let rows = lab.store.participants_for_cycle("NOMAD").unwrap();
        assert!(rows.iter().any(|p| p.id == a.id && p.name == "Alexander"));

        delete_cycle_participant(lab.repos(), &lab.store, &s).unwrap();
        let cycle = get_cycle(lab.repos(), "NOMAD").unwrap().cycle;
        assert_eq!(cycle.participants.len(), 1);
        assert_eq!(lab.store.participants_for_cycle("NOMAD").unwrap().len(), 1);

        // A legacy participant is not a cycle's.
        lab.store.create_participant("p1", "Old", 1).unwrap();
        let old = find_participant(&lab.store, "p1").unwrap().unwrap();
        assert_eq!(
            rename_cycle_participant(lab.repos(), &lab.store, &old, "New")
                .unwrap_err()
                .code,
            "invalid"
        );
    }

    #[test]
    fn naming_a_voice_after_a_new_person_uses_the_meetings_cycle() {
        // The speaker command's flow: the cycle of the meeting, then the voice assignment.
        let lab = Lab::new();
        lab.make_cycle("NOMAD");
        lab.meeting("m1", Some("NOMAD"));
        lab.store
            .put_meeting_voices(
                "m1",
                &[store::VoiceRow {
                    voice_id: "discord:SPEAKER_00".into(),
                    track: "discord".into(),
                    label: "SPEAKER_00".into(),
                    speech_ms: 1000,
                    embedding: vec![0.1, 0.2],
                    decision: store::VoiceDecision::Unknown,
                    score: None,
                    matched_participant: None,
                    assigned_participant: None,
                    confirmed: false,
                    auto_confirmed: false,
                    merged_into: None,
                }],
            )
            .unwrap();
        let cycle = lab
            .store
            .get_report_settings("m1")
            .unwrap()
            .unwrap()
            .cycle_id
            .unwrap();
        let p = add_cycle_participant(lab.repos(), &lab.store, &cycle, "Alex").unwrap();
        assert!(queue::voices::assign_voice(
            &lab.store,
            "m1",
            "discord:SPEAKER_00",
            Some(&p.id),
            5
        )
        .unwrap());
        let voices = lab.store.list_meeting_voices("m1").unwrap();
        assert_eq!(
            voices[0].assigned_participant.as_deref(),
            Some("NOMAD:alex")
        );
        let names = queue::voices::speaker_names(
            &voices,
            &queue::voices::participants_for_meeting(&lab.store, "m1").unwrap(),
        );
        assert_eq!(names["discord:SPEAKER_00"], "Alex");
        assert_eq!(
            get_cycle(lab.repos(), "NOMAD").unwrap().cycle.participants[0].id,
            "alex"
        );
    }

    #[test]
    fn the_cycle_source_loads_the_cycle_templates_topics_issues_and_meeting_folder() {
        let lab = Lab::new();
        lab.make_cycle("NOMAD");
        assert!(load_cycle_data(lab.repos(), "GHOST", false)
            .unwrap()
            .is_none());
        let data = load_cycle_data(lab.repos(), "NOMAD", false)
            .unwrap()
            .unwrap();
        assert_eq!(data.cycle.id, "NOMAD");
        assert_eq!(data.templates.len(), 1);
        assert!(data.topics.is_empty() && data.issues.is_empty());
        // The folder only holds topics.yaml (written at creation): no earlier meeting inside.
        assert!(data.previous_dirs.iter().all(|dir| std::fs::read_dir(dir)
            .unwrap()
            .all(|entry| !entry.unwrap().path().is_dir())));

        // Cached issues come from inside .git; the meetings folder once it exists.
        let repo = lab.repo();
        IssueCache {
            repo: "o/r".into(),
            label: "cycle:NOMAD".into(),
            fetched_unix_ms: Some(1),
            issues: vec![cycle_store::OpenIssue {
                number: 12,
                title: "Wheel size".into(),
                assignee: None,
                url: None,
            }],
            ..IssueCache::default()
        }
        .save(&repo.issue_cache_path("NOMAD").unwrap())
        .unwrap();
        repo.save_topics(
            "NOMAD",
            &[Topic {
                id: "t-1".into(),
                text: "Wheel size".into(),
                status: TopicStatus::Open,
                opened_in: "2026-11-06".into(),
                closed_in: None,
            }],
        )
        .unwrap();
        std::fs::create_dir_all(repo.meetings_dir("NOMAD").unwrap()).unwrap();
        let data = load_cycle_data(lab.repos(), "NOMAD", false)
            .unwrap()
            .unwrap();
        assert_eq!(data.issues.len(), 1);
        assert_eq!(data.topics.len(), 1);
        assert_eq!(
            data.previous_dirs,
            vec![repo.meetings_dir("NOMAD").unwrap()]
        );

        // A cycle that publishes to another folder reads the meetings from there as well as
        // from the default one, where the meetings of before the change are.
        let mut cycle = repo.load_cycle("NOMAD").unwrap();
        cycle.targets.github = Some(GithubTarget {
            path: "docs/notes".into(),
            ..GithubTarget::default()
        });
        repo.save_cycle(&cycle).unwrap();
        let other = repo.meetings_dir_at("docs/notes", "NOMAD").unwrap();
        assert!(other.ends_with("docs/notes/NOMAD"));
        assert_eq!(
            load_cycle_data(lab.repos(), "NOMAD", false)
                .unwrap()
                .unwrap()
                .previous_dirs,
            vec![repo.meetings_dir("NOMAD").unwrap()],
            "a folder that does not exist yet is left out"
        );
        std::fs::create_dir_all(&other).unwrap();
        let expected = vec![other, repo.meetings_dir("NOMAD").unwrap()];
        assert_eq!(
            load_cycle_data(lab.repos(), "NOMAD", false)
                .unwrap()
                .unwrap()
                .previous_dirs,
            expected
        );
        assert_eq!(previous_meeting_dirs(lab.repos(), "NOMAD"), expected);

        // Through the trait, as the runner calls it (a local repository never pulls).
        let repos = lab.settings.cycle_repos.clone();
        let source = RepoCycleSource::new(move || repos.clone());
        assert!(source.load("NOMAD").unwrap().is_some());
        assert!(source.load("GHOST").unwrap().is_none());
    }

    #[test]
    fn closed_issues_and_item_links_of_the_cache_reach_the_context_data() {
        let lab = Lab::new();
        lab.make_cycle("NOMAD");
        let repo = lab.repo();
        // A cache written before closed issues were known loads with nothing closed.
        std::fs::write(
            repo.issue_cache_path("NOMAD").unwrap(),
            r#"{"repo":"o/r","label":"cycle:NOMAD","fetched_unix_ms":1,"issues":[{"number":12,"title":"t"}]}"#,
        )
        .unwrap();
        let data = load_cycle_data(lab.repos(), "NOMAD", false)
            .unwrap()
            .unwrap();
        assert!(data.closed_issue_ids.is_empty() && data.issue_links.is_empty());

        let link = cycle_store::IssueLink {
            number: 41,
            meeting: "20261113-140501".into(),
            item: "i1".into(),
            open: false,
        };
        IssueCache {
            repo: "o/r".into(),
            label: "cycle:NOMAD".into(),
            fetched_unix_ms: Some(2),
            closed: vec![40, 41],
            links: vec![link.clone()],
            ..IssueCache::default()
        }
        .save(&repo.issue_cache_path("NOMAD").unwrap())
        .unwrap();
        let data = load_cycle_data(lab.repos(), "NOMAD", false)
            .unwrap()
            .unwrap();
        assert_eq!(data.closed_issue_ids, ["40", "41"]);
        assert_eq!(data.issue_links, vec![link]);
    }

    #[test]
    fn the_context_of_a_meeting_is_built_from_the_registered_repository() {
        // End to end through the queue's own step, with the application's source.
        let lab = Lab::new();
        weekly_cycle(&lab);
        lab.meeting("m1", None);
        lab.store
            .set_report_settings(
                "m1",
                &validate_report(
                    lab.repos(),
                    &ReportChoice {
                        meeting_type: Some("budget".into()),
                        ..choice("by-type")
                    },
                )
                .unwrap(),
            )
            .unwrap();
        let root = lab.dir.path().join("recordings");
        std::fs::create_dir_all(root.join("m1")).unwrap();
        let repos = lab.settings.cycle_repos.clone();
        let source = RepoCycleSource::new(move || repos.clone());
        let env = queue::context::ContextEnv {
            meeting_root: &root,
            utc_offset_minutes: 0,
        };
        let outcome = queue::context::prepare_context(&lab.store, &source, &env, "m1").unwrap();
        assert!(matches!(
            outcome,
            queue::context::ContextOutcome::Written { .. }
        ));
        let ctx: serde_json::Value =
            serde_json::from_slice(&std::fs::read(root.join("m1/work/context.json")).unwrap())
                .unwrap();
        assert_eq!(ctx["cycle"], "NOMAD");
        assert_eq!(ctx["mode"], "by-type");
        assert_eq!(ctx["template"], "weekly");
    }

    #[test]
    fn remote_addresses_with_passwords_or_option_look_alikes_are_refused() {
        assert!(validate_remote("https://github.com/org/repo.git").is_ok());
        assert!(validate_remote("git@github.com:org/repo.git").is_ok());
        assert!(validate_remote("ssh://git@github.com/org/repo.git").is_ok());
        assert_eq!(validate_remote("").unwrap_err().code, "invalid");
        // A token is usually put in as the user name.
        for bad in [
            "https://user@host/org/repo.git",
            "https://ghp_abc123@github.com/org/repo.git",
            "ext::sh -c touch% /tmp/pwned",
            "fd::17/foo",
        ] {
            let e = validate_remote(bad).unwrap_err();
            assert_eq!(e.code, "invalid", "{bad}");
            assert!(!e.message.contains("ghp_abc123"));
        }
        assert_eq!(
            validate_remote("--upload-pack=x").unwrap_err().code,
            "invalid"
        );
        let e = validate_remote("https://user:hunter2@host/r.git").unwrap_err();
        assert_eq!(e.code, "invalid");
        assert!(!e.message.contains("hunter2"));
    }

    #[test]
    fn repository_ids_come_from_the_url_and_stay_unique() {
        let none: Vec<String> = Vec::new();
        assert_eq!(
            slug("https://github.com/org/Team-Cycles.git", &none, "r"),
            "team-cycles"
        );
        assert_eq!(slug("git@github.com:org/cycles.git", &none, "r"), "cycles");
        assert_eq!(slug("C:\\Users\\me\\My Cycles\\", &none, "r"), "my-cycles");
        assert_eq!(slug("!!!", &none, "repository"), "repository");
        let taken = vec!["cycles".to_string(), "cycles-2".to_string()];
        assert_eq!(slug("x/cycles", &taken, "r"), "cycles-3");
        assert!(is_identifier(&slug("x/Ünï", &none, "r")));
    }

    #[test]
    fn a_local_folder_is_registered_once() {
        let lab = Lab::new();
        let other = lab.dir.path().join("team-cycles");
        std::fs::create_dir_all(&other).unwrap();
        let mut settings = lab.settings.clone();
        let added = add_local_repo(&mut settings, other.to_str().unwrap()).unwrap();
        assert_eq!(added.id, "team-cycles");
        assert_eq!(added.kind, RepoKind::Local);
        assert_eq!(settings.cycle_repos.len(), 2);
        assert_eq!(
            add_local_repo(&mut settings, other.to_str().unwrap())
                .unwrap_err()
                .code,
            "duplicate"
        );
        assert_eq!(
            add_local_repo(&mut settings, "Z:/does/not/exist")
                .unwrap_err()
                .code,
            "invalid"
        );
        assert_eq!(
            add_local_repo(&mut settings, " ").unwrap_err().code,
            "invalid"
        );
        // A network share or a relative path is refused before anything touches it.
        for bad in [r"\\host\share\repo", r"relative\repo"] {
            assert_eq!(
                add_local_repo(&mut settings, bad).unwrap_err().code,
                "invalid"
            );
        }

        // Cycles of both repositories are listed together; ids are global.
        Repo::init_local(&other).unwrap();
        create_cycle(&settings.cycle_repos, &added, "TEAM", "Team").unwrap();
        lab_cycle_in(&settings, "NOMAD");
        let ids: Vec<String> = list_cycles(&settings.cycle_repos)
            .into_iter()
            .map(|c| c.id)
            .collect();
        assert_eq!(ids, ["NOMAD", "TEAM"]);
        assert_eq!(
            create_cycle(&settings.cycle_repos, &added, "NOMAD", "dup")
                .unwrap_err()
                .code,
            "duplicate"
        );
    }

    fn lab_cycle_in(settings: &Settings, id: &str) {
        create_cycle(&settings.cycle_repos, &settings.cycle_repos[0], id, "n").unwrap();
    }

    #[test]
    fn cloning_registers_the_repository_with_its_remote_and_state() {
        // A clone of a local "remote": no network involved.
        let lab = Lab::new();
        lab.make_cycle("NOMAD");
        let origin = lab.settings.cycle_repos[0].path.clone();
        let (id, dest) = plan_clone(&lab.settings, lab.dir.path(), &origin);
        assert!(dest.starts_with(lab.dir.path().join(CLONES_DIR)));
        // `git clone` of a repository without commits yields an empty clone, which is fine:
        // the point is the registration and the state.
        let repo = Repo::clone(&origin, &dest).unwrap();
        let mut settings = lab.settings.clone();
        let s = register_clone(&mut settings, &id, repo.root(), &origin);
        assert_eq!(s.kind, RepoKind::Clone);
        assert_eq!(s.remote.as_deref(), Some(origin.as_str()));
        let dto = list_repos(&settings.cycle_repos);
        assert_eq!(dto.len(), 2);
        assert!(dto[1].available);
        assert!(dto[1].state_as_of.is_some());
        assert!(!dto[1].offline);
        // The id is taken, so another clone of the same URL gets another one.
        let (id2, _) = plan_clone(&settings, lab.dir.path(), &origin);
        assert_ne!(id, id2);
    }

    /// Runs git with a fixed identity, for fixtures that commit.
    fn git(dir: &Path, args: &[&str]) {
        let mut full = vec![
            "-C",
            dir.to_str().unwrap(),
            "-c",
            "user.name=Test User",
            "-c",
            "user.email=test@example.com",
            "-c",
            "commit.gpgsign=false",
        ];
        full.extend_from_slice(args);
        let out = std::process::Command::new("git")
            .args(&full)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    /// An origin repository with a committed cycle NOMAD, a clone of it and the settings
    /// that register the clone.
    fn origin_and_clone(root: &Path) -> (Repo, Vec<CycleRepoSetting>, Repo) {
        let origin = Repo::init_local(root.join("origin")).unwrap();
        origin.create_cycle(&Cycle::new("NOMAD", "Nomad")).unwrap();
        git(origin.root(), &["add", "-A"]);
        git(origin.root(), &["commit", "--quiet", "-m", "start"]);
        let dest = root.join("clone");
        let clone = Repo::clone(origin.root().to_str().unwrap(), &dest).unwrap();
        let settings = vec![CycleRepoSetting {
            id: "team".into(),
            path: dest.to_string_lossy().into_owned(),
            remote: Some(origin.root().to_string_lossy().into_owned()),
            kind: RepoKind::Clone,
            github_repo: None,
            github_api: None,
        }];
        (origin, settings, clone)
    }

    fn upstream_adds(origin: &Repo, id: &str) {
        origin.create_cycle(&Cycle::new(id, id)).unwrap();
        git(origin.root(), &["add", "-A"]);
        git(origin.root(), &["commit", "--quiet", "-m", id]);
    }

    fn has_cycle(clone: &Repo, id: &str) -> bool {
        clone.cycle_dir(id).unwrap().join("cycle.yaml").is_file()
    }

    #[test]
    fn the_ledger_lets_each_attempt_of_each_job_through_once() {
        let ledger = PullLedger::default();
        assert!(ledger.first_time("m1", 0));
        assert!(!ledger.first_time("m1", 0));
        assert!(!ledger.first_time("m1", 0));
        assert!(ledger.first_time("m2", 0), "another job has its own turn");
        assert!(ledger.first_time("m1", 1), "a retried stage pulls again");
        assert!(!ledger.first_time("m1", 1));
    }

    #[test]
    fn the_briefing_pulls_once_per_attempt_not_every_time_the_queue_looks() {
        let tmp = test_tmp::TestDir::new("cycles");
        let (origin, repos, clone) = origin_and_clone(tmp.path());
        let ledger = PullLedger::default();

        upstream_adds(&origin, "ROVER");
        pull_for_briefing(&ledger, &repos, "m1", 0, "NOMAD");
        assert!(has_cycle(&clone, "ROVER"), "the first look pulls");

        // The queue looks again every few seconds while the GPU is busy: no more pulls.
        upstream_adds(&origin, "THIRD");
        for _ in 0..5 {
            pull_for_briefing(&ledger, &repos, "m1", 0, "NOMAD");
        }
        assert!(!has_cycle(&clone, "THIRD"));

        // The stage ran and was retried: a new attempt pulls.
        pull_for_briefing(&ledger, &repos, "m1", 1, "NOMAD");
        assert!(has_cycle(&clone, "THIRD"));
    }

    #[test]
    fn the_briefing_leaves_a_repository_with_uncommitted_cycle_edits_alone() {
        let tmp = test_tmp::TestDir::new("cycles");
        let (origin, repos, clone) = origin_and_clone(tmp.path());
        // The user renamed the cycle in the app (never committed); a teammate renamed it too.
        let mut mine = clone.load_cycle("NOMAD").unwrap();
        mine.name = "My name".into();
        clone.save_cycle(&mine).unwrap();
        let mut theirs = origin.load_cycle("NOMAD").unwrap();
        theirs.name = "Their name".into();
        origin.save_cycle(&theirs).unwrap();
        git(origin.root(), &["add", "-A"]);
        git(origin.root(), &["commit", "--quiet", "-m", "rename"]);

        pull_for_briefing(&PullLedger::default(), &repos, "m1", 0, "NOMAD");

        let text =
            std::fs::read_to_string(clone.cycle_dir("NOMAD").unwrap().join("cycle.yaml")).unwrap();
        assert!(
            !text.contains("<<<<<<<") && !text.contains(">>>>>>>"),
            "{text}"
        );
        assert_eq!(clone.load_cycle("NOMAD").unwrap().name, "My name");
        let stash = std::process::Command::new("git")
            .args(["-C", clone.root().to_str().unwrap(), "stash", "list"])
            .output()
            .unwrap();
        assert!(stash.stdout.is_empty(), "nothing was stashed");
        // The cycle still loads for the briefing.
        assert!(load_cycle_data(&repos, "NOMAD", false).unwrap().is_some());
    }

    #[test]
    fn a_manual_pull_with_uncommitted_edits_says_repo_dirty() {
        let tmp = test_tmp::TestDir::new("cycles");
        let (origin, repos, clone) = origin_and_clone(tmp.path());
        upstream_adds(&origin, "ROVER");

        let mut mine = clone.load_cycle("NOMAD").unwrap();
        mine.name = "Edited in the app".into();
        clone.save_cycle(&mine).unwrap();
        let e = pull_repo(&repos[0]).unwrap_err();
        assert_eq!(e.code, "repo_dirty");
        assert!(e.message.contains("not committed"), "{}", e.message);
        assert!(!has_cycle(&clone, "ROVER"));
        assert_eq!(clone.load_cycle("NOMAD").unwrap().name, "Edited in the app");

        // Committed, it pulls and keeps the edit.
        git(clone.root(), &["add", "-A"]);
        git(clone.root(), &["commit", "--quiet", "-m", "edit"]);
        let r = pull_repo(&repos[0]).unwrap();
        assert_eq!(r.outcome, "updated");
        assert!(r.warnings.is_empty());
        assert!(has_cycle(&clone, "ROVER"));
        assert_eq!(clone.load_cycle("NOMAD").unwrap().name, "Edited in the app");
    }

    #[test]
    fn a_pull_that_breaks_a_cycle_warns_and_the_warning_reaches_the_result() {
        let tmp = test_tmp::TestDir::new("cycles");
        let (origin, repos, clone) = origin_and_clone(tmp.path());
        std::fs::write(
            origin.cycle_dir("NOMAD").unwrap().join("cycle.yaml"),
            "id: [\n",
        )
        .unwrap();
        git(origin.root(), &["add", "-A"]);
        git(origin.root(), &["commit", "--quiet", "-m", "break"]);
        let r = pull_repo(&repos[0]).unwrap();
        assert_eq!(r.outcome, "updated");
        assert_eq!(r.warnings.len(), 1, "{:?}", r.warnings);
        assert!(r.warnings[0].contains("NOMAD"));
        assert!(clone.load_cycle("NOMAD").is_err());
        let json = serde_json::to_value(&r).unwrap();
        assert!(json["warnings"].is_array());
    }

    #[test]
    fn a_participant_whose_id_changed_upstream_does_not_stop_the_cycle_from_saving() {
        let lab = Lab::new();
        lab.make_cycle("NOMAD");
        let mut dto = get_cycle(lab.repos(), "NOMAD").unwrap().cycle;
        dto.participants = vec![person("alex", "Alex"), person("sam", "Sam")];
        assert!(save_cycle(lab.repos(), &lab.store, dto).unwrap().saved);
        let old = store::cycle_participant_key("NOMAD", "alex");
        lab.store
            .put_sample(
                &old,
                &store::SampleRow {
                    source_key: "m:v".into(),
                    embedding: vec![1.0],
                    speech_ms: 9_000,
                },
                1,
            )
            .unwrap();

        // The id changes (an upstream edit); the person and the name stay.
        let mut dto = get_cycle(lab.repos(), "NOMAD").unwrap().cycle;
        dto.participants[0].id = "alexander".into();
        let r = save_cycle(lab.repos(), &lab.store, dto).unwrap();
        assert!(r.saved, "{:?}", r.issues);
        assert_eq!(r.warnings.len(), 1, "{:?}", r.warnings);
        assert!(r.warnings[0].contains("alexander"), "{:?}", r.warnings);
        let rows = lab.store.participants_for_cycle("NOMAD").unwrap();
        let alex = rows.iter().find(|p| p.name == "Alex").unwrap();
        assert_eq!(alex.id, old);
        assert_eq!(alex.cycle_participant_id.as_deref(), Some("alexander"));
        assert_eq!(alex.sample_count, 1, "the voice profile came along");

        // Later syncs (a pull, a recording) work and say nothing more.
        assert!(sync_repo(&lab.settings.cycle_repos[0], &lab.store).is_empty());
        sync_cycle(lab.repos(), &lab.store, "NOMAD").unwrap();
    }

    #[test]
    fn a_missing_repository_folder_is_reported_not_fatal() {
        let settings = vec![CycleRepoSetting {
            id: "gone".into(),
            path: "Z:/does/not/exist".into(),
            remote: None,
            kind: RepoKind::Local,
            github_repo: None,
            github_api: None,
        }];
        assert!(list_cycles(&settings).is_empty());
        let r = list_repos(&settings);
        assert!(!r[0].available);
        assert!(locate(&settings, "NOMAD").unwrap().is_none());
    }

    fn meeting_in(lab: &Lab, id: &str, cycle: &str) {
        let m = Meeting {
            id: id.into(),
            title: "Standup".into(),
            started_unix_ms: 100,
            duration_ms: None,
            state: MeetingState::Stopped,
            dir: id.into(),
        };
        lab.store.create_meeting(&m).unwrap();
        lab.store
            .set_report_settings(
                id,
                &ReportSettings {
                    cycle_id: Some(cycle.into()),
                    report_mode: None,
                    report_template: None,
                    meeting_type: None,
                    output_language: None,
                    detail_level: None,
                },
            )
            .unwrap();
    }

    #[test]
    fn delete_project_removes_settings_and_handles_meetings_and_folder() {
        let mut lab = Lab::new();
        lab.make_cycle("NOMAD");
        meeting_in(&lab, "m-del-1", "NOMAD");
        lab.settings.last_report = Some(LastReport {
            cycle_id: "NOMAD".into(),
            mode: "fixed".into(),
            template: None,
            meeting_type: None,
        });

        let repo_root = PathBuf::from(&lab.settings.cycle_repos[0].path);
        let folder = delete_project(
            &mut lab.settings,
            &lab.store,
            None,
            lab.dir.path(),
            "NOMAD",
            false,
            true,
        )
        .unwrap();

        assert!(lab.settings.cycle_repos.is_empty());
        assert_eq!(lab.settings.last_report, None);
        assert_eq!(
            folder.map(|f| strip_verbatim_prefix(&f)),
            Some(strip_verbatim_prefix(
                &std::fs::canonicalize(&repo_root).unwrap()
            ))
        );
        // The folder is returned for the caller, not removed here.
        assert!(repo_root.exists());
        // Meeting kept as standalone.
        assert!(lab.store.get_meeting("m-del-1").unwrap().is_some());
        assert_eq!(
            lab.store
                .get_report_settings("m-del-1")
                .unwrap()
                .unwrap()
                .cycle_id,
            None
        );
    }

    #[test]
    fn delete_project_with_other_cycles_returns_only_the_cycle_folder_and_can_delete_meetings() {
        let mut lab = Lab::new();
        lab.make_cycle("NOMAD");
        lab.make_cycle("OTHER");
        meeting_in(&lab, "m-del-2", "NOMAD");
        let folder = delete_project(
            &mut lab.settings,
            &lab.store,
            None,
            lab.dir.path(),
            "NOMAD",
            true,
            true,
        )
        .unwrap()
        .unwrap();
        assert!(folder.ends_with("NOMAD"));
        assert_eq!(lab.settings.cycle_repos.len(), 1);
        assert!(lab.store.get_meeting("m-del-2").unwrap().is_none());
    }

    #[test]
    fn delete_project_refuses_a_folder_outside_the_data_dir() {
        let mut lab = Lab::new();
        lab.make_cycle("NOMAD");
        let outside = test_tmp::TestDir::new("cycles-outside");
        // A user folder registered as a local repository.
        lab.settings.cycle_repos[0].path = outside.path().to_string_lossy().into_owned();
        Repo::init_local(outside.path()).unwrap();
        lab.make_cycle("NOMAD2");
        meeting_in(&lab, "m-keep", "NOMAD2");

        let err = delete_project(
            &mut lab.settings,
            &lab.store,
            None,
            lab.dir.path(),
            "NOMAD2",
            false,
            true,
        );
        // Another cycle may remain, so only the cycle folder is a candidate, and it is
        // outside the data folder too.
        let err = err.unwrap_err();
        assert_eq!(err.code, "invalid");
        // Nothing changed.
        assert_eq!(lab.settings.cycle_repos.len(), 1);
        assert_eq!(
            lab.store
                .get_report_settings("m-keep")
                .unwrap()
                .unwrap()
                .cycle_id
                .as_deref(),
            Some("NOMAD2")
        );
        assert!(outside.path().exists());
    }

    #[test]
    fn managed_delete_target_rejects_the_data_dir_itself_and_outside_paths() {
        let data = test_tmp::TestDir::new("cycles-data");
        let other = test_tmp::TestDir::new("cycles-other");
        let inside = data.path().join("projects").join("p");
        std::fs::create_dir_all(&inside).unwrap();
        assert!(managed_delete_target(data.path(), &inside).is_ok());
        assert!(managed_delete_target(data.path(), data.path()).is_err());
        assert!(managed_delete_target(data.path(), other.path()).is_err());
        assert!(managed_delete_target(data.path(), &data.path().join("missing")).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn managed_delete_target_rejects_a_junction() {
        let data = test_tmp::TestDir::new("cycles-junction");
        let other = test_tmp::TestDir::new("cycles-junction-target");
        let link = data.path().join("link");
        let status = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&link)
            .arg(other.path())
            .output();
        if status.map(|o| o.status.success()).unwrap_or(false) {
            assert!(managed_delete_target(data.path(), &link).is_err());
            // Remove the junction itself, never its target.
            let _ = std::fs::remove_dir(&link);
        }
    }

    #[cfg(not(windows))]
    #[test]
    fn a_folder_the_trash_does_not_take_is_left_in_place() {
        let dir = test_tmp::TestDir::new("cycles-trash");
        let folder = dir.path().join("project");
        std::fs::create_dir_all(&folder).unwrap();
        for program in ["false", "no-such-trash-program"] {
            let e = move_to_trash_with(program, &folder).unwrap_err();
            assert!(e.message.contains("left in place"), "{}", e.message);
            assert!(folder.is_dir());
        }
        assert!(move_to_trash_with("false", &dir.path().join("missing")).is_ok());
    }

    #[cfg(windows)]
    #[test]
    fn strip_verbatim_prefix_handles_drive_and_unc_paths() {
        assert_eq!(
            strip_verbatim_prefix(Path::new(r"\\?\C:\data\p")),
            PathBuf::from(r"C:\data\p")
        );
        assert_eq!(
            strip_verbatim_prefix(Path::new(r"\\?\UNC\srv\share")),
            PathBuf::from(r"\\?\UNC\srv\share")
        );
        assert_eq!(
            strip_verbatim_prefix(Path::new("plain")),
            PathBuf::from("plain")
        );
    }

    #[test]
    fn delete_project_fails_when_the_repository_cannot_be_listed() {
        let mut lab = Lab::new();
        lab.make_cycle("NOMAD");
        // Break the repository: its folder disappears.
        std::fs::remove_dir_all(&lab.settings.cycle_repos[0].path).unwrap();
        let before = lab.settings.cycle_repos.clone();
        let res = delete_project(
            &mut lab.settings,
            &lab.store,
            None,
            lab.dir.path(),
            "NOMAD",
            false,
            true,
        );
        // Either the project is not found (nothing to remove) or the call fails; it must
        // never ask to remove a folder.
        match res {
            Ok(folder) => assert!(folder.is_none()),
            Err(_) => assert_eq!(lab.settings.cycle_repos, before),
        }
    }

    /// Knowledge bases of two projects and a folder of originals that one of them reads.
    fn knowledge_lab() -> (test_tmp::TestDir, Knowledge) {
        let dir = test_tmp::TestDir::new("cycles-knowledge");
        let knowledge = Knowledge::new(dir.path());
        for project in ["NOMAD", "OTHER"] {
            let folder = knowledge.root().join(project);
            std::fs::create_dir_all(&folder).unwrap();
            std::fs::write(folder.join("kb.sqlite"), "x").unwrap();
        }
        std::fs::write(dir.path().join("original.txt"), "x").unwrap();
        (dir, knowledge)
    }

    #[test]
    fn deleting_a_project_stops_its_scan_and_removes_only_its_knowledge_base() {
        let (dir, knowledge) = knowledge_lab();
        let base = knowledge.root().join("NOMAD");
        let slot = knowledge.scans().begin("NOMAD").unwrap();
        std::thread::scope(|scope| {
            let scan = scope.spawn(|| {
                let slot = slot;
                let started = std::time::Instant::now();
                while !slot.cancel_flag().load(std::sync::atomic::Ordering::SeqCst) {
                    assert!(started.elapsed().as_secs() < 10, "the scan was not stopped");
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                // Nothing is removed while the scan still runs.
                assert!(base.join("kb.sqlite").is_file());
            });
            let (committed, again) = delete_with_knowledge(
                &knowledge,
                "NOMAD",
                || (),
                || Ok(()),
                || {
                    assert!(!base.exists(), "the knowledge base goes first");
                    // As a scan started meanwhile would.
                    std::fs::create_dir_all(&base).unwrap();
                    Ok(1)
                },
            )
            .unwrap();
            assert_eq!(committed, 1);
            again.unwrap();
            scan.join().unwrap();
        });
        assert!(!base.exists());
        assert!(knowledge.root().join("OTHER").join("kb.sqlite").is_file());
        assert!(dir.path().join("original.txt").is_file());
    }

    #[test]
    fn the_save_folder_of_a_deleted_project_is_remembered() {
        let (dir, knowledge) = knowledge_lab();
        let store = Store::open_in_memory().unwrap();
        let mut prefs = store.get_project_prefs("NOMAD").unwrap();
        prefs.local_save_dir = dir.path().join("notes").to_string_lossy().into_owned();
        store.set_project_prefs(&prefs).unwrap();
        let keep = || crate::state::keep_save_folders(&knowledge, &store, "");

        let ((), removed) = delete_with_knowledge(
            &knowledge,
            "NOMAD",
            || {
                keep().unwrap();
            },
            || Ok(()),
            || finish_project_deletion(&store, None, "NOMAD", false),
        )
        .unwrap();
        removed.unwrap();
        assert!(store.list_local_save_dirs().unwrap().is_empty());
        assert_eq!(keep().unwrap(), [dir.path().join("notes")]);
    }

    #[test]
    fn a_refused_deletion_keeps_the_knowledge_base() {
        let (_dir, knowledge) = knowledge_lab();
        let err = delete_with_knowledge(
            &knowledge,
            "NOMAD",
            || (),
            || Err(IpcError::new("busy", "Stop the recording first")),
            || -> IpcResult<()> { panic!("nothing may be deleted") },
        )
        .unwrap_err();
        assert_eq!(err.code, "busy");
        assert!(knowledge.root().join("NOMAD").join("kb.sqlite").is_file());
    }

    #[test]
    fn a_failed_deletion_says_that_the_knowledge_base_is_gone() {
        let (_dir, knowledge) = knowledge_lab();
        let fail = || -> IpcResult<()> { Err(IpcError::new("busy", "a job is running")) };
        let err = delete_with_knowledge(&knowledge, "NOMAD", || (), || Ok(()), fail).unwrap_err();
        assert_eq!(err.code, "busy");
        assert_eq!(
            err.message,
            "the project was not deleted, but its knowledge base already was: a job is running"
        );
        // Nothing is claimed about a knowledge base there never was.
        let err = delete_with_knowledge(&knowledge, "NONE", || (), || Ok(()), fail).unwrap_err();
        assert_eq!(err.message, "a job is running");
    }

    #[cfg(windows)]
    #[test]
    fn a_knowledge_base_that_cannot_be_removed_keeps_the_project() {
        use std::os::windows::fs::OpenOptionsExt;

        let (_dir, knowledge) = knowledge_lab();
        // Open without sharing, so that the file cannot be removed.
        let held = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(knowledge.root().join("NOMAD").join("kb.sqlite"))
            .unwrap();
        let err = delete_with_knowledge(
            &knowledge,
            "NOMAD",
            || (),
            || Ok(()),
            || -> IpcResult<()> { panic!("the project must stay") },
        )
        .unwrap_err();
        assert_eq!(err.code, "io");
        assert!(
            err.message.starts_with("the project was not deleted"),
            "{}",
            err.message
        );
        drop(held);
    }

    #[test]
    fn ensure_project_idle_blocks_recording_jobs_and_outbox() {
        let lab = Lab::new();
        meeting_in(&lab, "m-idle", "NOMAD");
        assert!(ensure_project_idle(&lab.store, "NOMAD", false).is_ok());
        assert_eq!(
            ensure_project_idle(&lab.store, "NOMAD", true)
                .unwrap_err()
                .code,
            "busy"
        );
        let stages: Vec<&str> = queue::STAGES.iter().map(|s| s.as_str()).collect();
        // A job that still has a stage to run blocks, and it blocks only its own project.
        lab.store.create_job("m-idle", &stages, "{}", 1).unwrap();
        assert!(ensure_project_idle(&lab.store, "NOMAD", false).is_err());
        assert!(ensure_project_idle(&lab.store, "OTHER", false).is_ok());
        // A failed job waits for a retry from the queue and does not block.
        lab.store
            .set_stage_status(
                "m-idle",
                stages[0],
                store::StageStatus::Failed,
                Some("x"),
                2,
            )
            .unwrap();
        assert!(ensure_project_idle(&lab.store, "NOMAD", false).is_ok());
        // A finished job does not block.
        for stage in &stages {
            lab.store
                .set_stage_status("m-idle", stage, store::StageStatus::Done, None, 3)
                .unwrap();
        }
        assert!(ensure_project_idle(&lab.store, "NOMAD", false).is_ok());
        // A queued outbox operation blocks until it is done or cancelled.
        let (op, _) = lab
            .store
            .enqueue_op(
                &store::NewOp {
                    meeting_id: "m-idle".into(),
                    target: store::OutboxTarget::Issues,
                    kind: store::OutboxKind::CreateIssue,
                    op_key: "k".into(),
                    payload: "{}".into(),
                    after_op_key: None,
                },
                4,
            )
            .unwrap();
        assert_eq!(
            ensure_project_idle(&lab.store, "NOMAD", false)
                .unwrap_err()
                .code,
            "busy"
        );
        lab.store.cancel_op(op.id, 5).unwrap();
        assert!(ensure_project_idle(&lab.store, "NOMAD", false).is_ok());
    }

    #[cfg(windows)]
    fn junction(link: &Path, target: &Path) -> bool {
        std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    }

    #[cfg(windows)]
    #[test]
    fn managed_delete_target_rejects_trailing_separator_and_intermediate_junctions() {
        let data = test_tmp::TestDir::new("cycles-junction2");
        // The junction lives INSIDE the data folder and points to a folder inside it too, so
        // the "outside the data folder" rule cannot be what rejects it.
        let real_dir = data.path().join("real");
        std::fs::create_dir_all(real_dir.join("deep")).unwrap();
        let link = data.path().join("link");
        if !junction(&link, &real_dir) {
            eprintln!("skipped: cannot create a junction here");
            return;
        }
        let with_sep = PathBuf::from(format!("{}\\", link.display()));
        assert!(managed_delete_target(data.path(), &with_sep).is_err());
        assert!(managed_delete_target(data.path(), &link).is_err());
        // An intermediate junction below the data folder.
        assert!(managed_delete_target(data.path(), &link.join("deep")).is_err());
        // The real folder itself is fine.
        assert!(managed_delete_target(data.path(), &real_dir.join("deep")).is_ok());
        let _ = std::fs::remove_dir(&link);
    }

    #[cfg(windows)]
    #[test]
    fn managed_delete_target_rejects_a_junction_that_points_back_to_the_data_dir() {
        let data = test_tmp::TestDir::new("cycles-junction3");
        std::fs::create_dir_all(data.path().join("sub")).unwrap();
        let link = data.path().join("link");
        if !junction(&link, data.path()) {
            eprintln!("skipped: cannot create a junction here");
            return;
        }
        assert!(managed_delete_target(data.path(), &link.join("sub")).is_err());
        let _ = std::fs::remove_dir(&link);
    }

    #[test]
    fn managed_delete_target_requires_an_absolute_path() {
        let data = test_tmp::TestDir::new("cycles-rel");
        assert!(managed_delete_target(data.path(), Path::new("projects/p")).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn network_and_volume_paths_are_not_local_drive_paths() {
        for p in [
            r"\\?\unc\srv\share\p",
            r"\\?\UNC\srv\share\p",
            r"\\?\Volume{1234}\p",
            r"\\srv\share\p",
            r"\\?\C:foo",
        ] {
            assert!(!is_local_drive_path(Path::new(p)), "{p}");
            assert_eq!(strip_verbatim_prefix(Path::new(p)), PathBuf::from(p));
        }
        assert!(is_local_drive_path(Path::new(r"\\?\c:\data\p")));
        assert_eq!(
            strip_verbatim_prefix(Path::new(r"\\?\c:\data\p")),
            PathBuf::from(r"c:\data\p")
        );
    }

    #[test]
    fn a_refused_deletion_changes_nothing_and_a_planned_one_changes_only_settings() {
        let mut lab = Lab::new();
        lab.make_cycle("NOMAD");
        meeting_in(&lab, "m-plan", "NOMAD");
        let folder =
            plan_project_deletion(&mut lab.settings, lab.dir.path(), "NOMAD", true).unwrap();
        assert!(folder.is_some());
        assert!(lab.settings.cycle_repos.is_empty());
        // The database is untouched until the second half runs.
        assert_eq!(
            lab.store
                .get_report_settings("m-plan")
                .unwrap()
                .unwrap()
                .cycle_id
                .as_deref(),
            Some("NOMAD")
        );
        finish_project_deletion(&lab.store, None, "NOMAD", false).unwrap();
        assert_eq!(
            lab.store
                .get_report_settings("m-plan")
                .unwrap()
                .unwrap()
                .cycle_id,
            None
        );
    }

    #[test]
    fn ensure_project_idle_blocks_a_meeting_being_recorded() {
        let lab = Lab::new();
        meeting_in(&lab, "m-rec", "NOMAD");
        lab.store
            .set_meeting_state("m-rec", MeetingState::Recording, None)
            .unwrap();
        let err = ensure_project_idle(&lab.store, "NOMAD", false).unwrap_err();
        assert_eq!(err.code, "busy");
        assert_eq!(err.message, "Stop the recording first");
    }

    #[test]
    fn recording_blocks_only_its_owning_project() {
        let lab = Lab::new();
        meeting_in(&lab, "m-rec", "NOMAD");
        meeting_in(&lab, "m-other", "OTHER");
        lab.store
            .set_meeting_state("m-rec", MeetingState::Recording, None)
            .unwrap();

        assert!(is_recording_project(&lab.store, Some("m-rec"), "NOMAD").unwrap());
        assert!(!is_recording_project(&lab.store, Some("m-rec"), "OTHER").unwrap());
        assert!(!is_recording_project(&lab.store, None, "NOMAD").unwrap());

        let err = ensure_project_idle(&lab.store, "NOMAD", true).unwrap_err();
        assert_eq!(err.code, "busy");
        assert_eq!(err.message, "Stop the recording first");
        assert!(ensure_project_idle(&lab.store, "OTHER", false).is_ok());
    }

    #[test]
    fn project_style_learns_from_last_three_meetings_persists_manual_sections_and_resets() {
        let lab = Lab::new();
        let make_draft = |id: &str, date: &str, secs: Vec<(&str, &str)>| {
            let mut d = Draft {
                version: 1,
                meeting_id: id.into(),
                cycle: "NOMAD".into(),
                date: date.into(),
                language: cycle_store::Language::En,
                mode: ReportMode::Auto,
                template: None,
                meeting_type: None,
                sections: secs
                    .into_iter()
                    .map(|(sid, title)| Section {
                        id: sid.into(),
                        title: title.into(),
                        description: String::new(),
                    })
                    .collect(),
                summary: "Summary.".into(),
                short_title: None,
                short_title_edited: false,
                items: vec![],
                status_proposals: vec![],
                warnings: vec![],
                key_screenshots: vec![],
            };
            d.items.push(cycle_store::Item {
                id: "i001".into(),
                item_type: cycle_store::ItemType::Note,
                text: format!("Note from {id}"),
                details: None,
                assignee: None,
                assignees: vec![],
                assign_everyone: false,
                assignee_name: None,
                due: None,
                certainty: cycle_store::Certainty {
                    assignee: cycle_store::CertaintyLevel::Unknown,
                    due: cycle_store::CertaintyLevel::Unknown,
                },
                section: d.sections.first().map(|s| s.id.clone()),
                relates_to: None,
                source: None,
                edited: false,
            });
            d
        };

        // Create the project and seed 3 earlier published meetings in the repo's meetings dir.
        create_cycle(lab.repos(), &lab.repos()[0], "NOMAD", "Nomad").unwrap();
        let repo = Repo::open(&lab.repos()[0].path).unwrap();
        let cycle = get_cycle(lab.repos(), "NOMAD").unwrap().cycle;
        let c: Cycle = cycle.into();
        let mdir = repo.meetings_dir_at(c.meetings_path(), &c.id).unwrap();
        for (folder, id, date, sec) in [
            ("2026-11-01", "m1", "2026-11-01", ("legacy", "Legacy")),
            ("2026-11-08", "m2", "2026-11-08", ("budget", "Budget")),
            ("2026-11-15", "m3", "2026-11-15", ("risks", "Risks")),
        ] {
            let dir = mdir.join(folder);
            std::fs::create_dir_all(&dir).unwrap();
            let d = make_draft(id, date, vec![sec]);
            std::fs::write(
                dir.join("meeting.json"),
                serde_json::to_string_pretty(&d.to_value()).unwrap(),
            )
            .unwrap();
        }

        // Publish m4: learns from m4, m3, m2 (ignores m1, the 4th oldest).
        let m4 = make_draft("m4", "2026-11-22", vec![("progress", "Progress")]);
        assert!(learn_style_from_meeting(
            lab.repos(),
            &locked_meeting_dirs(&lab.store, "NOMAD"),
            lab.dir.path(),
            "NOMAD",
            &m4,
        )
        .unwrap());
        let details = get_cycle(lab.repos(), "NOMAD").unwrap();
        let style = details.cycle.report.style.as_ref().unwrap();
        assert_eq!(style.learned_from, vec!["m4", "m3", "m2"]);
        let ids: Vec<&str> = style.sections.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, vec!["progress", "risks", "budget"]);

        // Manual section added via Edit sections persists across later meetings.
        let before = vec![Section {
            id: "progress".into(),
            title: "Progress".into(),
            description: String::new(),
        }];
        let after = vec![
            Section {
                id: "progress".into(),
                title: "Progress".into(),
                description: String::new(),
            },
            Section {
                id: "custom-qa".into(),
                title: "QA checklist".into(),
                description: String::new(),
            },
        ];
        assert!(record_manual_sections(lab.repos(), "NOMAD", &before, &after).unwrap());
        let m5 = make_draft("m5", "2026-11-29", vec![("progress", "Progress")]);
        assert!(learn_style_from_meeting(
            lab.repos(),
            &locked_meeting_dirs(&lab.store, "NOMAD"),
            lab.dir.path(),
            "NOMAD",
            &m5,
        )
        .unwrap());
        let details = get_cycle(lab.repos(), "NOMAD").unwrap();
        let style = details.cycle.report.style.as_ref().unwrap();
        assert!(
            style
                .sections
                .iter()
                .any(|s| s.id == "custom-qa" && s.manual),
            "{style:?}"
        );

        // Saving a form (with a stale or missing style) keeps the stored style.
        let stored = get_cycle(lab.repos(), "NOMAD").unwrap().cycle;
        assert!(stored.report.style.is_some());
        let mut dto = stored.clone();
        dto.report.style = None;
        assert!(save_cycle(lab.repos(), &lab.store, dto).unwrap().saved);
        assert_eq!(
            get_cycle(lab.repos(), "NOMAD").unwrap().cycle.report.style,
            stored.report.style
        );
        let mut dto = stored.clone();
        dto.report.style = Some(ProjectStyleDto::default());
        assert!(save_cycle(lab.repos(), &lab.store, dto).unwrap().saved);
        assert_eq!(
            get_cycle(lab.repos(), "NOMAD").unwrap().cycle.report.style,
            stored.report.style
        );

        // An explicit reset clears it, even when the form still carries a style.
        let mut dto = stored;
        dto.report.reset_style = true;
        assert!(save_cycle(lab.repos(), &lab.store, dto).unwrap().saved);
        let details = get_cycle(lab.repos(), "NOMAD").unwrap();
        assert!(details.cycle.report.style.is_none());
        assert!(!reset_project_style(lab.repos(), "NOMAD").unwrap());

        // Switching follow_style off persists in cycle.yaml.
        let mut dto = details.cycle;
        dto.report.follow_style = false;
        assert!(save_cycle(lab.repos(), &lab.store, dto).unwrap().saved);
        let reloaded = get_cycle(lab.repos(), "NOMAD").unwrap().cycle;
        assert!(!reloaded.report.follow_style);
    }
    fn files_under(dir: &Path, out: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                files_under(&path, out);
            } else {
                out.push(path);
            }
        }
    }

    #[test]
    fn project_memory_is_local_only_never_published_and_resets() {
        const MARKER: &str = "MEMORY-MARKER-7f3a91";
        let lab = Lab::new();
        lab.make_cycle("NOMAD");
        let recordings = lab.dir.path().join("recordings");
        let meeting = recordings.join("m1");
        std::fs::create_dir_all(meeting.join("work")).unwrap();
        let mut draft = Draft::from_json_str(include_str!(
            "../../../worker/tests/fixtures/meeting.valid.json"
        ))
        .unwrap();
        draft.cycle = "NOMAD".into();
        std::fs::write(
            meeting
                .join("work")
                .join(cycle_store::memory::PROPOSED_FILE),
            format!(
                r#"{{"goal":"{MARKER}","roles":["Alex: {MARKER}"],"basis":{}}}"#,
                serde_json::json!(cycle_store::memory::basis_of(&draft))
            ),
        )
        .unwrap();

        // Learning from the approved meeting stores the memory in the recordings folder.
        assert!(learn_memory_from_meeting(&recordings, &meeting, "Nomad rover", &draft).unwrap());
        let stored = cycle_store::memory::load(&recordings, "NOMAD").unwrap();
        assert_eq!(stored.goal, MARKER);

        // Nothing of it reaches the repository of the project or the published report.
        let located = locate(lab.repos(), "NOMAD").unwrap().unwrap();
        let (report, _) = crate::draft_commands::render(
            Some(&located),
            &Default::default(),
            None,
            &draft,
            cycle_store::Variant::Markdown,
        )
        .unwrap();
        assert!(!report.contains(MARKER));
        let mut files = Vec::new();
        files_under(Path::new(&lab.repos()[0].path), &mut files);
        assert!(!files.is_empty());
        for f in files {
            if let Ok(text) = std::fs::read_to_string(&f) {
                assert!(!text.contains(MARKER), "{} holds the memory", f.display());
            }
        }
        // The cycle sent to the UI carries no memory either.
        let json = serde_json::to_string(&get_cycle(lab.repos(), "NOMAD").unwrap()).unwrap();
        assert!(!json.contains(MARKER));

        // "Reset project memory" forgets it; resetting again is a no-op.
        assert!(reset_project_memory(&recordings, "NOMAD").unwrap());
        assert!(cycle_store::memory::load(&recordings, "NOMAD").is_none());
        assert!(!reset_project_memory(&recordings, "NOMAD").unwrap());
    }

    #[test]
    fn deleting_a_project_removes_its_memory_file() {
        let lab = Lab::new();
        let recordings = lab.dir.path().join("recordings");
        let mut memory = cycle_store::ProjectMemory::seed("Nomad");
        memory.decisions.push("Use CAN bus".into());
        cycle_store::memory::save(&recordings, "NOMAD", &memory).unwrap();
        let path = cycle_store::memory::memory_path(&recordings, "NOMAD").unwrap();
        assert!(path.is_file());
        finish_project_deletion(&lab.store, Some(recordings.as_path()), "NOMAD", false).unwrap();
        assert!(!path.exists());
    }

    #[test]
    fn detail_level_is_saved_and_defaults_to_standard() {
        let lab = Lab::new();
        let details = lab.make_cycle("NOMAD");
        assert_eq!(
            details.cycle.report.detail_level,
            cycle_store::DetailLevel::Standard
        );
        let mut dto = details.cycle;
        dto.report.detail_level = cycle_store::DetailLevel::Detailed;
        assert!(save_cycle(lab.repos(), &lab.store, dto).unwrap().saved);
        let stored = get_cycle(lab.repos(), "NOMAD").unwrap();
        assert_eq!(
            stored.cycle.report.detail_level,
            cycle_store::DetailLevel::Detailed
        );
        // A form of an older UI without the key reads as Standard.
        let old: ReportDto = serde_json::from_str(r#"{"defaultMode":"fixed"}"#).unwrap();
        assert_eq!(old.detail_level, cycle_store::DetailLevel::Standard);
    }

    #[test]
    fn project_order_normalizes_and_sorts_cycles_preserving_default_for_unlisted() {
        assert_eq!(
            normalize_project_order(vec![
                " BETA ".into(),
                "".into(),
                "ALPHA".into(),
                "BETA".into(),
                "   ".into(),
            ]),
            vec!["BETA", "ALPHA"]
        );

        let make_item = |id: &str| CycleListItem {
            id: id.into(),
            name: id.into(),
            repo_id: "r1".into(),
            participants_count: 0,
            default_mode: None,
            valid: true,
            issues: vec![],
            state_as_of: None,
            offline: false,
        };
        let mut items = vec![
            make_item("GAMMA"),
            make_item("ALPHA"),
            make_item("DELTA"),
            make_item("BETA"),
        ];

        // Empty order keeps default alphabetical-by-id order.
        sort_cycles_by_order(&mut items, &[]);
        let ids: Vec<&str> = items.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(ids, vec!["ALPHA", "BETA", "DELTA", "GAMMA"]);

        // Custom order puts listed projects first, ignores unknown IDs, and keeps unlisted sorted.
        let order = vec!["GAMMA".into(), "UNKNOWN".into(), "BETA".into()];
        sort_cycles_by_order(&mut items, &order);
        let ids: Vec<&str> = items.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(ids, vec!["GAMMA", "BETA", "ALPHA", "DELTA"]);
    }
}

#[cfg(test)]
mod inbox_tests {
    use super::tests::Lab;
    use super::*;

    #[test]
    fn the_inbox_is_created_once_on_a_fresh_install() {
        let dir = test_tmp::TestDir::new("inbox-ensure");
        let mut settings = Settings::default();
        assert!(ensure_inbox(&mut settings, dir.path()).unwrap());
        assert!(settings.inbox_name_migrated);
        let listed = list_cycles(&settings.cycle_repos);
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, cycle_store::INBOX_ID);
        assert_eq!(listed[0].name, cycle_store::INBOX_NAME);
        let details = get_cycle(&settings.cycle_repos, cycle_store::INBOX_ID).unwrap();
        assert!(!details.cycle.report.follow_style);
        assert!(details.cycle.targets.github.is_none());
        // Again: no duplicate, no error.
        assert!(!ensure_inbox(&mut settings, dir.path()).unwrap());
        assert_eq!(list_cycles(&settings.cycle_repos).len(), 1);

        // Renaming keeps it the Inbox, and it is still not created a second time.
        let mut renamed = details.cycle.clone();
        renamed.name = "One-offs".into();
        let lab_store = Store::open_in_memory().unwrap();
        let saved = save_cycle(&settings.cycle_repos, &lab_store, renamed).unwrap();
        assert!(saved.saved, "{:?}", saved.issues);
        assert!(!ensure_inbox(&mut settings, dir.path()).unwrap());
        assert_eq!(list_cycles(&settings.cycle_repos)[0].name, "One-offs");
    }

    #[test]
    fn the_inbox_is_added_next_to_existing_projects_once() {
        let lab = Lab::new();
        lab.make_cycle("NOMAD");
        let mut settings = lab.settings.clone();
        assert!(ensure_inbox(&mut settings, lab.dir.path()).unwrap());
        assert!(locate(&settings.cycle_repos, cycle_store::INBOX_ID)
            .unwrap()
            .is_some());
        assert!(locate(&settings.cycle_repos, "NOMAD").unwrap().is_some());
        // The second start creates no duplicate.
        assert!(!ensure_inbox(&mut settings, lab.dir.path()).unwrap());
        assert_eq!(list_cycles(&settings.cycle_repos).len(), 2);
    }

    #[test]
    fn the_inbox_cannot_be_deleted() {
        let lab = Lab::new();
        let mut settings = lab.settings.clone();
        ensure_inbox(&mut settings, lab.dir.path()).unwrap();
        let before = settings.clone();
        let e = plan_project_deletion(&mut settings, lab.dir.path(), "inbox", true).unwrap_err();
        assert_eq!(e.code, "inbox");
        assert_eq!(settings, before);
        assert_eq!(list_cycles(&settings.cycle_repos).len(), 1);
    }

    #[test]
    fn saving_the_inbox_drops_integrations_and_style() {
        let lab = Lab::new();
        let mut settings = lab.settings.clone();
        ensure_inbox(&mut settings, lab.dir.path()).unwrap();
        let mut dto = get_cycle(&settings.cycle_repos, "inbox").unwrap().cycle;
        dto.targets.github = Some(GithubTargetDto {
            path: "meetings".into(),
            publish: None,
            issues: true,
        });
        dto.report.follow_style = true;
        let saved = save_cycle(&settings.cycle_repos, &lab.store, dto).unwrap();
        assert!(saved.saved, "{:?}", saved.issues);
        let cycle = saved.details.unwrap().cycle;
        assert!(cycle.targets.github.is_none());
        assert!(!cycle.report.follow_style);
        // Publishing rules cannot be added behind the form's back either.
        let e = set_target_rule(&settings.cycle_repos, "inbox", "github", None).unwrap_err();
        assert_eq!(e.code, "inbox");
        let e = set_notion_mapping(
            &settings.cycle_repos,
            "inbox",
            None,
            NotionPropertiesDto::default(),
        )
        .unwrap_err();
        assert_eq!(e.code, "inbox");
    }

    #[test]
    fn the_inbox_has_no_history_and_is_listed_first() {
        let lab = Lab::new();
        lab.make_cycle("ALPHA");
        create_cycle(
            lab.repos(),
            &lab.repos()[0],
            cycle_store::INBOX_ID,
            cycle_store::INBOX_NAME,
        )
        .unwrap();
        assert!(previous_meeting_dirs(lab.repos(), "inbox").is_empty());

        let mut items = list_cycles(lab.repos());
        sort_cycles_by_order(&mut items, &["ALPHA".into(), "inbox".into()]);
        let ids: Vec<&str> = items.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(ids, ["inbox", "ALPHA"]);
    }

    #[test]
    fn ensure_inbox_migrates_legacy_inbox_name_once_and_respects_user_renames() {
        let lab = Lab::new();
        let mut settings = lab.settings.clone();
        assert!(!settings.inbox_name_migrated);
        create_cycle(
            &settings.cycle_repos,
            &settings.cycle_repos[0],
            cycle_store::INBOX_ID,
            cycle_store::LEGACY_INBOX_NAME,
        )
        .unwrap();
        assert_eq!(
            list_cycles(&settings.cycle_repos)[0].name,
            cycle_store::LEGACY_INBOX_NAME
        );

        // Existing install with exact name "Inbox" is migrated to INBOX_NAME once.
        assert!(!ensure_inbox(&mut settings, lab.dir.path()).unwrap());
        assert!(settings.inbox_name_migrated);
        assert_eq!(
            list_cycles(&settings.cycle_repos)[0].name,
            cycle_store::INBOX_NAME
        );

        // Second call is a no-op.
        assert!(!ensure_inbox(&mut settings, lab.dir.path()).unwrap());
        assert_eq!(
            list_cycles(&settings.cycle_repos)[0].name,
            cycle_store::INBOX_NAME
        );

        // A user rename (including renaming deliberately back to "Inbox") is preserved.
        for custom in ["My scratchpad", cycle_store::LEGACY_INBOX_NAME] {
            let mut renamed = get_cycle(&settings.cycle_repos, cycle_store::INBOX_ID)
                .unwrap()
                .cycle;
            renamed.name = custom.into();
            let saved = save_cycle(&settings.cycle_repos, &lab.store, renamed).unwrap();
            assert!(saved.saved, "{:?}", saved.issues);

            assert!(!ensure_inbox(&mut settings, lab.dir.path()).unwrap());
            assert_eq!(list_cycles(&settings.cycle_repos)[0].name, custom);
        }
    }

    #[test]
    fn ensure_inbox_leaves_non_exact_legacy_names_untouched() {
        for name in ["inbox", "Inbox ", "My Inbox"] {
            let lab = Lab::new();
            let mut settings = lab.settings.clone();
            let repo = Repo::open(&settings.cycle_repos[0].path).unwrap();
            let mut cycle = Cycle::new(cycle_store::INBOX_ID, name);
            cycle.enforce_inbox_rules();
            repo.create_cycle(&cycle).unwrap();
            assert!(!ensure_inbox(&mut settings, lab.dir.path()).unwrap());
            assert!(settings.inbox_name_migrated);
            assert_eq!(list_cycles(&settings.cycle_repos)[0].name, name);
        }
    }

    #[test]
    fn ensure_inbox_does_not_fail_when_cycle_entry_is_unreadable() {
        let lab = Lab::new();
        let mut settings = lab.settings.clone();
        let inbox_dir = Path::new(&settings.cycle_repos[0].path)
            .join("cycles")
            .join(cycle_store::INBOX_ID);
        std::fs::create_dir_all(&inbox_dir).unwrap();
        std::fs::write(inbox_dir.join("cycle.yaml"), ":::not valid yaml[[[").unwrap();

        assert!(!ensure_inbox(&mut settings, lab.dir.path()).unwrap());
        assert!(!settings.inbox_name_migrated);
    }

    #[test]
    fn cycle_names_cache_ignores_scan_that_raced_with_invalidation() {
        let _guard = cycle_names_test_lock();
        invalidate_cycle_names_cache();
        let generation = cycle_names_generation();
        // A mutation invalidates while the scan (started at `generation`) is reading files.
        invalidate_cycle_names_cache();
        let stale = HashMap::from([("X".to_string(), "Old".to_string())]);
        store_cycle_names(generation, vec!["p".into()], &stale);
        assert!(cycle_names_cache().lock().unwrap().cache.is_none());
        // An unraced scan is stored.
        store_cycle_names(cycle_names_generation(), vec!["p".into()], &stale);
        assert!(cycle_names_cache().lock().unwrap().cache.is_some());
        invalidate_cycle_names_cache();
    }

    #[test]
    fn cycle_names_cache_refreshes_after_ttl_without_invalidation() {
        let _guard = cycle_names_test_lock();
        let lab = Lab::new();
        lab.make_cycle("NOMAD");
        invalidate_cycle_names_cache();
        let repos = lab.repos();
        let first = cycle_names_cached(repos);
        let id = "NOMAD".to_string();
        assert!(first.contains_key(&id));
        // Fake a stale entry for the same repo set: it is served while fresh ...
        {
            let mut g = cycle_names_cache().lock().unwrap();
            let entry = g.cache.as_mut().unwrap();
            entry.names.insert(id.clone(), "Stale".into());
        }
        assert_eq!(cycle_names_cached(repos)[&id], "Stale");
        // ... and rescanned from cycle.yaml once the TTL has passed.
        {
            let mut g = cycle_names_cache().lock().unwrap();
            let entry = g.cache.as_mut().unwrap();
            entry.loaded_at = std::time::Instant::now()
                .checked_sub(CYCLE_NAMES_TTL + std::time::Duration::from_secs(1))
                .unwrap();
        }
        assert_eq!(cycle_names_cached(repos)[&id], first[&id]);
        invalidate_cycle_names_cache();
    }

    #[test]
    fn a_project_whose_folder_would_stay_listed_is_not_deleted() {
        let mut lab = Lab::new();
        lab.make_cycle("NOMAD");
        lab.make_cycle("OTHER");
        lab.meeting("m1", Some("NOMAD"));
        let e = delete_project(
            &mut lab.settings,
            &lab.store,
            None,
            lab.dir.path(),
            "NOMAD",
            true,
            false,
        )
        .unwrap_err();
        assert_eq!(e.code, "shared_repository");
        assert!(e.message.contains("Recycle Bin"), "{}", e.message);
        assert!(lab.store.get_meeting("m1").unwrap().is_some());
        assert_eq!(list_cycles(lab.repos()).len(), 2);
    }
}
