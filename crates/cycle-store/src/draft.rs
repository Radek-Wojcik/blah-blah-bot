//! Typed mirror of `schemas/meeting.schema.json`: the draft report of one meeting
//! (`work/draft.json`, later `meeting.json` in the cycle repository).

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::ValidationIssue;
use crate::schema::{self, Schema};

/// Language setting of a cycle or a meeting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LanguageSetting {
    #[default]
    Auto,
    Pl,
    En,
}

/// A resolved output language.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Language {
    Pl,
    En,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ReportMode {
    #[default]
    Fixed,
    Template,
    Auto,
    ByType,
}

impl ReportMode {
    /// Modes in which the sections come from a template file.
    pub fn uses_template_sections(self) -> bool {
        matches!(self, ReportMode::Template | ReportMode::ByType)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ItemType {
    Task,
    Decision,
    Topic,
    Note,
    Idea,
    Budget,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CertaintyLevel {
    Stated,
    Inferred,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Certainty {
    pub assignee: CertaintyLevel,
    pub due: CertaintyLevel,
}

/// A section items can be assigned to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Section {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub description: String,
}

/// Where an item came from. Times are milliseconds on the session clock.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Source {
    pub track: String,
    pub speaker: String,
    pub t_start_ms: u64,
    pub t_end_ms: u64,
    pub quote: String,
    pub verified: bool,
    #[serde(rename = "match")]
    pub match_score: f64,
}

fn is_false(b: &bool) -> bool {
    !*b
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Item {
    pub id: String,
    #[serde(rename = "type")]
    pub item_type: ItemType,
    pub text: String,
    /// Primary participant id (kept for backward compatibility with single-assignee readers).
    pub assignee: Option<String>,
    /// Full list of participant ids when multiple people are assigned (omitted when single/none).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub assignees: Vec<String>,
    /// When true, the item is assigned to everyone in the project.
    #[serde(default, skip_serializing_if = "is_false")]
    pub assign_everyone: bool,
    /// Spoken name of a named person not in `cycle.yaml`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assignee_name: Option<String>,
    /// `YYYY-MM-DD`.
    pub due: Option<String>,
    pub certainty: Certainty,
    /// Section id; `None` means the built-in section of the type (fixed mode) or the last
    /// section.
    pub section: Option<String>,
    pub relates_to: Option<String>,
    /// `None` for items added by hand.
    pub source: Option<Source>,
    pub edited: bool,
}

impl Item {
    /// All assigned participant ids in order, deduplicated. Falls back to `assignee` when
    /// `assignees` is empty.
    pub fn effective_assignees(&self) -> Vec<&str> {
        let mut out: Vec<&str> = Vec::new();
        for id in &self.assignees {
            let trimmed = id.trim();
            if !trimmed.is_empty() && !out.contains(&trimmed) {
                out.push(trimmed);
            }
        }
        if let Some(primary) = self
            .assignee
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if !out.contains(&primary) {
                out.insert(0, primary);
            }
        }
        out
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WarningCode {
    WindowSkipped,
    QuoteUnverified,
    AssigneeUnknown,
    SummaryFailed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Warning {
    pub code: WarningCode,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub t_start_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub t_end_ms: Option<i64>,
}

/// The status an open issue or topic is proposed to get.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProposedStatus {
    Done,
    Open,
}

/// What the user decided about a status proposal. Nothing is written back to GitHub or the
/// topics file before it is `Approved`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Decision {
    #[default]
    Proposed,
    Approved,
    Rejected,
}

/// A proposed status change of an open issue or topic, with the evidence for it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StatusProposal {
    /// `s1`, `s2`, ...
    pub id: String,
    /// An open issue (`#12`) or a topic id.
    pub target: String,
    pub status: ProposedStatus,
    /// Why the model thinks the status changed.
    pub reason: String,
    /// Text posted with the change; `None` until the user writes one.
    pub comment: Option<String>,
    /// `None` for proposals added by hand.
    pub source: Option<Source>,
    #[serde(default)]
    pub decision: Decision,
    pub edited: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Draft {
    pub version: u32,
    pub meeting_id: String,
    pub cycle: String,
    /// `YYYY-MM-DD`.
    pub date: String,
    pub language: Language,
    pub mode: ReportMode,
    pub template: Option<String>,
    pub meeting_type: Option<String>,
    pub sections: Vec<Section>,
    pub summary: String,
    /// Concise 3 to 8 word title derived from the summary or top decision/topic.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub short_title: Option<String>,
    /// True when the user edited `short_title` by hand; false means it was auto-generated
    /// and may be updated when speakers are named or renamed.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub short_title_edited: bool,
    pub items: Vec<Item>,
    /// Left out of the file while empty, so a draft without proposals keeps the exact bytes
    /// it had before proposals existed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub status_proposals: Vec<StatusProposal>,
    pub warnings: Vec<Warning>,
    /// Screenshots picked as the key ones (`img/<name>` or `<name>`). Left out of the file
    /// while empty; an empty list means every screenshot may be published.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub key_screenshots: Vec<String>,
}

impl Draft {
    /// Validates a JSON document against `schemas/meeting.schema.json` and converts it.
    pub fn from_value(value: &Value) -> Result<Draft, Vec<ValidationIssue>> {
        let issues = schema::validate(Schema::Meeting, value);
        if !issues.is_empty() {
            return Err(issues);
        }
        serde_json::from_value(value.clone()).map_err(|e| {
            vec![ValidationIssue::new(
                "",
                format!("cannot read meeting data: {e}"),
            )]
        })
    }

    pub fn from_json_str(text: &str) -> Result<Draft, Vec<ValidationIssue>> {
        let value: Value = serde_json::from_str(text)
            .map_err(|e| vec![ValidationIssue::new("", format!("invalid JSON: {e}"))])?;
        Self::from_value(&value)
    }

    /// The document as JSON, ready to be written as `meeting.json`.
    pub fn to_value(&self) -> Value {
        serde_json::to_value(self).expect("a draft always serializes")
    }
}

#[cfg(test)]
pub(crate) mod fixtures {
    use super::*;

    pub fn item(id: &str, t: ItemType, text: &str) -> Item {
        Item {
            id: id.into(),
            item_type: t,
            text: text.into(),
            assignee: None,
            assignees: Vec::new(),
            assign_everyone: false,
            assignee_name: None,
            due: None,
            certainty: Certainty {
                assignee: CertaintyLevel::Unknown,
                due: CertaintyLevel::Unknown,
            },
            section: None,
            relates_to: None,
            source: None,
            edited: false,
        }
    }

    pub fn source(verified: bool) -> Source {
        Source {
            track: "app:discord".into(),
            speaker: "alex".into(),
            t_start_ms: 1000,
            t_end_ms: 4000,
            quote: "quote".into(),
            verified,
            match_score: if verified { 0.97 } else { 0.4 },
        }
    }

    pub fn draft(items: Vec<Item>) -> Draft {
        Draft {
            version: 1,
            meeting_id: "m-1".into(),
            cycle: "NOMAD".into(),
            date: "2026-11-13".into(),
            language: Language::En,
            mode: ReportMode::Fixed,
            template: None,
            meeting_type: None,
            sections: vec![],
            summary: "We agreed on the mount.".into(),
            short_title: None,
            short_title_edited: false,
            items,
            status_proposals: vec![],
            warnings: vec![],
            key_screenshots: vec![],
        }
    }

    pub fn proposal(id: &str, target: &str, status: ProposedStatus) -> StatusProposal {
        StatusProposal {
            id: id.into(),
            target: target.into(),
            status,
            reason: "It was reported finished.".into(),
            comment: None,
            source: Some(source(true)),
            decision: Decision::Proposed,
            edited: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fixtures::*;
    use super::*;

    #[test]
    fn draft_round_trips_and_validates() {
        let mut t = item("i1", ItemType::Task, "Design the mount");
        t.assignee = Some("alex".into());
        t.due = Some("2026-11-20".into());
        t.source = Some(source(true));
        let d = draft(vec![t]);
        let value = d.to_value();
        assert!(schema::validate(Schema::Meeting, &value).is_empty());
        assert_eq!(Draft::from_value(&value).unwrap(), d);
    }

    #[test]
    fn assignee_name_round_trips_and_an_old_draft_without_it_loads() {
        let mut t = item("i1", ItemType::Task, "Send the invoice");
        t.assignee_name = Some("Marta Outside".into());
        let d = draft(vec![t]);
        let value = d.to_value();
        assert_eq!(value["items"][0]["assignee_name"], "Marta Outside");
        assert!(schema::validate(Schema::Meeting, &value).is_empty());
        assert_eq!(Draft::from_value(&value).unwrap(), d);

        let old = draft(vec![item("i1", ItemType::Task, "Old task")]);
        let mut value = old.to_value();
        assert!(value["items"][0].get("assignee_name").is_none());
        value["items"][0]
            .as_object_mut()
            .unwrap()
            .remove("assignee_name");
        let loaded = Draft::from_value(&value).unwrap();
        assert_eq!(loaded.items[0].assignee_name, None);
    }

    #[test]
    fn a_draft_without_proposals_has_no_proposals_key() {
        let d = draft(vec![item("i1", ItemType::Note, "x")]);
        assert!(d.to_value().get("status_proposals").is_none());
        // And a document that lacks the key loads with none.
        let loaded = Draft::from_value(&d.to_value()).unwrap();
        assert!(loaded.status_proposals.is_empty());
    }

    #[test]
    fn proposals_round_trip_and_validate() {
        let mut d = draft(vec![item("i1", ItemType::Note, "x")]);
        let mut p = proposal("s1", "#12", ProposedStatus::Done);
        p.decision = Decision::Approved;
        p.comment = Some("Merged today.".into());
        let mut by_hand = proposal("s2", "topic-3", ProposedStatus::Open);
        by_hand.source = None;
        by_hand.edited = true;
        d.status_proposals = vec![p, by_hand];
        let value = d.to_value();
        assert!(
            schema::validate(Schema::Meeting, &value).is_empty(),
            "{value}"
        );
        assert_eq!(value["status_proposals"][0]["decision"], "approved");
        assert_eq!(value["status_proposals"][1]["source"], Value::Null);
        assert_eq!(Draft::from_value(&value).unwrap(), d);
    }

    #[test]
    fn broken_proposals_are_rejected_with_a_path() {
        let mut d = draft(vec![]);
        d.status_proposals = vec![proposal("s1", "#12", ProposedStatus::Done)];
        for (key, bad) in [
            ("id", serde_json::json!("p1")),
            ("status", serde_json::json!("closed")),
            ("decision", serde_json::json!("maybe")),
            ("target", serde_json::json!("")),
        ] {
            let mut value = d.to_value();
            value["status_proposals"][0][key] = bad;
            let issues = Draft::from_value(&value).unwrap_err();
            assert!(
                issues
                    .iter()
                    .any(|i| i.path.starts_with("status_proposals[0]")),
                "{key}: {issues:?}"
            );
        }
        let mut value = d.to_value();
        value["status_proposals"][0]["extra"] = serde_json::json!(true);
        assert!(Draft::from_value(&value).is_err());
    }

    #[test]
    fn invalid_draft_is_rejected_with_a_path() {
        let mut value = draft(vec![item("i1", ItemType::Note, "x")]).to_value();
        value["items"][0]["type"] = serde_json::json!("meme");
        let issues = Draft::from_value(&value).unwrap_err();
        assert!(
            issues.iter().any(|i| i.path == "items[0].type"),
            "{issues:?}"
        );
    }

    #[test]
    fn legacy_draft_without_multi_assignee_or_short_title_deserializes() {
        let legacy = serde_json::json!({
            "version": 1,
            "meeting_id": "m-legacy",
            "cycle": "NOMAD",
            "date": "2026-11-13",
            "language": "en",
            "mode": "fixed",
            "template": null,
            "meeting_type": null,
            "sections": [],
            "summary": "Legacy summary.",
            "items": [{
                "id": "i1",
                "type": "task",
                "text": "Ship widget",
                "assignee": "alex",
                "due": null,
                "certainty": {"assignee": "stated", "due": "unknown"},
                "section": null,
                "relates_to": null,
                "source": null,
                "edited": false
            }],
            "warnings": []
        });
        let parsed = Draft::from_value(&legacy).unwrap();
        assert_eq!(parsed.short_title, None);
        assert!(!parsed.short_title_edited);
        assert_eq!(parsed.items[0].assignee.as_deref(), Some("alex"));
        assert!(parsed.items[0].assignees.is_empty());
        assert!(!parsed.items[0].assign_everyone);
        assert_eq!(parsed.items[0].effective_assignees(), vec!["alex"]);
    }

    #[test]
    fn draft_with_short_title_and_short_title_edited_validates_against_schema() {
        let mut d = draft(vec![]);
        d.short_title = Some("Sprint Review".into());
        d.short_title_edited = true;
        let value = d.to_value();
        let round_trip = Draft::from_value(&value).unwrap();
        assert_eq!(round_trip.short_title.as_deref(), Some("Sprint Review"));
        assert!(round_trip.short_title_edited);
    }
}
