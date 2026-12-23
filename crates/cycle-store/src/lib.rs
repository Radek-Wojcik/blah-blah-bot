//! The cycle repository: files that describe a cycle, the Git clone they live in, the
//! cached open issues, the context handed to the extraction stages and the deterministic
//! report layout. See `docs/CYCLES.md` for the format.
//!
//! * [`cycle`], [`topics`], [`template`]: parsing, validation and writing of the YAML and
//!   Markdown files.
//! * [`repo`]: the working tree, driven through the `git` command line.
//! * [`issues`]: open issues with an offline cache.
//! * [`briefing`]: open tasks by person and open topics, from issues and meeting files.
//! * [`publish`]: the commit of a meeting folder, built off the index and pushed.
//! * [`corrections`]: notes written after a meeting was published.
//! * [`context`](mod@context): `work/context.json`.
//! * [`draft`], [`mod@render`]: the meeting draft types and the template engine.

pub mod briefing;
pub mod context;
pub mod corrections;
pub mod cycle;
pub mod draft;
pub mod error;
mod fsutil;
mod git;
pub mod issues;
pub mod memory;
pub mod publish;
pub mod render;
pub mod repo;
pub mod schema;
pub mod style;
pub mod template;
pub mod time;
pub mod topics;

pub use briefing::{
    covered_topic_ids, draft_key, draft_tasks, draft_topics, group_tasks, issue_number,
    meeting_ids_in, meeting_tasks, merge_tasks, merge_tasks_with_closed, open_topics,
    same_task_key, topic_key, GroupKind, MergedTasks, TaskEntry, TaskGroup, TaskItem, TaskOrigin,
};
pub use context::{
    build_context, Context, ContextRequest, TaskCompletionRecord, DEFAULT_MAX_PREVIOUS_ITEMS,
    REPORT_EDITED_FILE, REPORT_GENERATED_FILE,
};
pub use corrections::{Correction, CorrectionMarker, CorrectionsFile};
pub use cycle::normalize_notion_id;
pub use cycle::repo_path_problem;
pub use cycle::{is_inbox, INBOX_ID, INBOX_NAME, LEGACY_INBOX_NAME};
pub use cycle::{
    Cycle, DetailLevel, DiscordBot, DiscordMode, DiscordRef, DiscordTarget, GithubTarget,
    GlossaryEntry, Languages, NotionProperties, NotionTarget, Participant, PublishMode, Report,
    Targets, DEFAULT_DISCORD_PUBLISH, DEFAULT_GITHUB_PUBLISH, DEFAULT_MEETINGS_PATH,
    DEFAULT_NOTION_KEY, DEFAULT_NOTION_PUBLISH, DEFAULT_NOTION_TITLE, DEFAULT_TEMPLATE_NAME,
};
pub use draft::{
    fold_person_name, split_person_names, Certainty, CertaintyLevel, Decision, Draft, Item,
    ItemType, Language, LanguageSetting, ProposedStatus, ReportMode, Section, Source,
    SpeakerRefreshContext, StatusProposal, Warning, WarningCode,
};
pub use error::{CycleError, Result, ValidationIssue};
pub use git::git_available;
pub use issues::{
    apply_fetch, belongs_to_cycle, fetch_open_issues, fetch_open_issues_of_cycle,
    parse_issue_record, IssueCache, IssueLink, IssueList, IssueRecord, ItemMarker, OpenIssue,
    StatusMarker,
};
pub use memory::ProjectMemory;
pub use publish::{
    add_file, landed, preview_topics, publish_meeting, update_meeting, AddFileRequest, FileAdded,
    LocalSync, MeetingJson, MeetingJsonUpdate, MeetingUpdated, NewFile, PublishError,
    PublishErrorKind, PublishFile, PublishRequest, Published, PushedTopic, Pushing, TopicEdit,
    TopicEdited, TopicOutcome, TopicsPreview, UpdateMeetingRequest,
};
pub use render::{
    dedupe_participant_names, defuse_discord_mentions, is_discord_id, item_line, item_line_with,
    neutralise_mentions, render, BuiltinSection, RenderOptions, Variant,
};
pub use repo::{
    check_remote_url, CycleEntry, PullOutcome, PullReport, Repo, RepoState, RepoStatus,
};
pub use schema::Schema;
pub use style::{
    learn_project_style, merge_manual_sections, ProjectStyle, StyleSection, MAX_STYLE_MEETINGS,
};
pub use template::{
    create_default_template, list_templates, parse_template, read_template, validate_body,
    validate_template, write_template, Template, TemplateSection, DEFAULT_TEMPLATE_TEXT,
    PLACEHOLDERS, SHORT_TEMPLATE_TEXT,
};
pub use topics::{parse_topics, topics_to_yaml, Topic, TopicStatus};
