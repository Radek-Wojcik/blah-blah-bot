//! Project report style: learned from recent approved/published meetings and manual edits in
//! "Edit sections", stored in `cycle.yaml` under `report.style`.
//!
//! Everything here works directly on typed [`Draft`] / [`Section`] / [`Item`] structures —
//! rendered Markdown is never parsed.

use std::collections::{BTreeMap, HashMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::draft::{Draft, ItemType, Section};
use crate::error::ValidationIssue;
use crate::render::BuiltinSection;

/// Maximum number of recent approved/published meetings used to learn a project's style.
pub const MAX_STYLE_MEETINGS: usize = 3;

/// Maximum number of non-manual sections retained when merging style across meetings.
const MAX_LEARNED_SECTIONS: usize = 12;

/// An explicit `null` (for example `sections:` with no value) reads as the default.
fn null_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// One section in a project's learned report style.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StyleSection {
    pub id: String,
    pub title: String,
    #[serde(
        default,
        deserialize_with = "null_default",
        skip_serializing_if = "String::is_empty"
    )]
    pub description: String,
    /// True when the user added this section manually in "Edit sections". Manual sections
    /// persist into later meetings of the project even when a meeting has no items for them.
    #[serde(
        default,
        deserialize_with = "null_default",
        skip_serializing_if = "is_false"
    )]
    pub manual: bool,
    /// When true, the renderer outputs this section even if it has no items. When false
    /// (default), the section stays in the meeting structure and is rendered only when non-empty.
    #[serde(
        default,
        deserialize_with = "null_default",
        skip_serializing_if = "is_false"
    )]
    pub render_empty: bool,
}

/// Learned report structure of a project, persisted in `cycle.yaml` under `report.style`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectStyle {
    /// Ordered sections that form the project's report structure.
    #[serde(default, deserialize_with = "null_default")]
    pub sections: Vec<StyleSection>,
    /// Short summary of how items are written in this project (derived from structured drafts).
    #[serde(
        default,
        deserialize_with = "null_default",
        skip_serializing_if = "String::is_empty"
    )]
    pub item_style: String,
    /// Meeting ids (newest first, up to [`MAX_STYLE_MEETINGS`]) this style was learned from.
    #[serde(
        default,
        deserialize_with = "null_default",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub learned_from: Vec<String>,
}

impl ProjectStyle {
    pub fn is_empty(&self) -> bool {
        self.sections.is_empty() && self.item_style.trim().is_empty()
    }
}

/// Whether `s` is a valid section id (`^[a-z][a-z0-9_-]*$`).
pub fn is_style_section_id(s: &str) -> bool {
    let mut chars = s.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_lowercase())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
}

/// Semantic checks on `report.style`: valid section ids, non-empty titles, no duplicate ids.
pub fn style_semantic_issues(style: &ProjectStyle) -> Vec<ValidationIssue> {
    let mut issues = Vec::new();
    let mut seen: BTreeMap<&str, usize> = BTreeMap::new();
    for (i, s) in style.sections.iter().enumerate() {
        let path = format!("report.style.sections[{i}]");
        if !is_style_section_id(&s.id) {
            issues.push(ValidationIssue::new(
                format!("{path}.id"),
                format!(
                    "section id \"{}\" must start with a lowercase letter and contain only lowercase letters, digits, '_' and '-'",
                    s.id
                ),
            ));
        }
        if s.title.trim().is_empty() {
            issues.push(ValidationIssue::new(
                format!("{path}.title"),
                "the section title must not be empty",
            ));
        }
        if let Some(first) = seen.insert(s.id.as_str(), i) {
            issues.push(ValidationIssue::new(
                format!("{path}.id"),
                format!(
                    "duplicate section id \"{}\" (first used at report.style.sections[{first}])",
                    s.id
                ),
            ));
        }
    }
    issues
}

fn builtin_section_id(section: BuiltinSection) -> Option<&'static str> {
    match section {
        BuiltinSection::Summary => None,
        BuiltinSection::Decisions => Some("decisions"),
        BuiltinSection::Tasks => Some("tasks"),
        BuiltinSection::OpenTopics => Some("topics"),
        BuiltinSection::Notes => Some("notes"),
        BuiltinSection::Ideas => Some("ideas"),
        BuiltinSection::Budgets => Some("budgets"),
    }
}

/// Extracts the structured sections of one draft: explicit `draft.sections` when present,
/// otherwise the non-empty built-in sections derived from `draft.items`.
fn draft_sections(draft: &Draft) -> Vec<Section> {
    if !draft.sections.is_empty() {
        return draft.sections.clone();
    }
    let mut out = Vec::new();
    for b in BuiltinSection::ORDER {
        let Some(id) = builtin_section_id(b) else {
            continue;
        };
        let has_items = draft
            .items
            .iter()
            .any(|it| BuiltinSection::of(it.item_type) == b);
        if has_items {
            out.push(Section {
                id: id.to_string(),
                title: b.heading(draft.language).to_string(),
                description: String::new(),
            });
        }
    }
    out
}

/// Derives a concise, deterministic description of how items are written across `drafts`.
fn summarize_item_style(drafts: &[&Draft]) -> String {
    let mut total_items = 0usize;
    let mut total_words = 0usize;
    let mut total_tasks = 0usize;
    let mut tasks_with_assignee = 0usize;
    let mut tasks_with_due = 0usize;

    for draft in drafts {
        for item in &draft.items {
            total_items += 1;
            total_words += item.text.split_whitespace().count();
            if item.item_type == ItemType::Task {
                total_tasks += 1;
                let has_assignee = item.assign_everyone
                    || !item.effective_assignees().is_empty()
                    || item
                        .assignee_name
                        .as_deref()
                        .is_some_and(|n| !n.trim().is_empty());
                if has_assignee {
                    tasks_with_assignee += 1;
                }
                if item.due.as_deref().is_some_and(|d| !d.trim().is_empty()) {
                    tasks_with_due += 1;
                }
            }
        }
    }

    if total_items == 0 {
        return String::new();
    }
    let avg_words = (total_words + total_items / 2) / total_items;
    let brevity = if avg_words <= 10 {
        "Concise"
    } else if avg_words <= 20 {
        "Standard"
    } else {
        "Detailed"
    };
    let mut parts = vec![format!("{brevity} bullet items (~{avg_words} words)")];
    if total_tasks > 0 {
        let mostly_assigned = tasks_with_assignee * 2 >= total_tasks;
        let mostly_dated = tasks_with_due * 2 >= total_tasks;
        match (mostly_assigned, mostly_dated) {
            (true, true) => parts.push("tasks include assignees and due dates".into()),
            (true, false) => parts.push("tasks include assignees".into()),
            (false, true) => parts.push("tasks include due dates".into()),
            (false, false) => {}
        }
    }
    format!("{}.", parts.join("; "))
}

/// Learns a project's report style from up to [`MAX_STYLE_MEETINGS`] (3) most recent
/// approved/published drafts (newest first), preserving any manual sections from `existing`.
pub fn learn_project_style(
    recent_drafts: &[Draft],
    existing: Option<&ProjectStyle>,
) -> Option<ProjectStyle> {
    let mut used: Vec<&Draft> = Vec::new();
    let mut seen_meetings = HashSet::new();
    for d in recent_drafts {
        if used.len() >= MAX_STYLE_MEETINGS {
            break;
        }
        if seen_meetings.insert(d.meeting_id.as_str()) {
            used.push(d);
        }
    }

    let existing_map: HashMap<&str, &StyleSection> = existing
        .map(|st| st.sections.iter().map(|s| (s.id.as_str(), s)).collect())
        .unwrap_or_default();

    let mut sections: Vec<StyleSection> = Vec::new();
    let mut index_by_id: HashMap<String, usize> = HashMap::new();

    // Walk newest to oldest so the newest meeting's order and section titles take precedence.
    for draft in &used {
        for sec in draft_sections(draft) {
            if !is_style_section_id(&sec.id) || sec.title.trim().is_empty() {
                continue;
            }
            if let Some(&idx) = index_by_id.get(&sec.id) {
                if sections[idx].description.is_empty() && !sec.description.trim().is_empty() {
                    sections[idx].description = sec.description.trim().to_string();
                }
            } else {
                let prev = existing_map.get(sec.id.as_str()).copied();
                let manual = prev.is_some_and(|p| p.manual);
                let render_empty = prev.is_some_and(|p| p.render_empty);
                let desc = if !sec.description.trim().is_empty() {
                    sec.description.trim().to_string()
                } else {
                    prev.map(|p| p.description.clone()).unwrap_or_default()
                };
                index_by_id.insert(sec.id.clone(), sections.len());
                sections.push(StyleSection {
                    id: sec.id,
                    title: sec.title.trim().to_string(),
                    description: desc,
                    manual,
                    render_empty,
                });
            }
        }
    }

    // Preserve any manual sections from the existing style even if absent from recent drafts.
    if let Some(prev_style) = existing {
        for prev in &prev_style.sections {
            if prev.manual && !index_by_id.contains_key(&prev.id) {
                index_by_id.insert(prev.id.clone(), sections.len());
                sections.push(prev.clone());
            }
        }
    }

    // Cap non-manual sections while keeping all manual sections intact.
    let mut non_manual_kept = 0usize;
    sections.retain(|s| {
        if s.manual {
            true
        } else if non_manual_kept < MAX_LEARNED_SECTIONS {
            non_manual_kept += 1;
            true
        } else {
            false
        }
    });

    let item_style = summarize_item_style(&used);
    let learned_from: Vec<String> = used.iter().map(|d| d.meeting_id.clone()).collect();

    let style = ProjectStyle {
        sections,
        item_style,
        learned_from,
    };
    if style.is_empty() {
        None
    } else {
        Some(style)
    }
}

/// Merges a user's manual "Edit sections" change (`before` -> `after`) into the project style.
///
/// * Any section newly added in `after` (not present in `before`) is marked `manual: true`.
/// * Existing manual sections remain `manual: true` unless the user explicitly removed them
///   (present in `before`, absent in `after`).
/// * The order and titles of sections in `after` become the leading order of the project style.
pub fn merge_manual_sections(
    existing: Option<&ProjectStyle>,
    before: &[Section],
    after: &[Section],
) -> Option<ProjectStyle> {
    let before_ids: HashSet<&str> = before.iter().map(|s| s.id.as_str()).collect();
    let after_ids: HashSet<&str> = after.iter().map(|s| s.id.as_str()).collect();
    let removed_ids: HashSet<&str> = before_ids
        .iter()
        .copied()
        .filter(|id| !after_ids.contains(id))
        .collect();

    let existing_map: HashMap<&str, &StyleSection> = existing
        .map(|st| st.sections.iter().map(|s| (s.id.as_str(), s)).collect())
        .unwrap_or_default();

    let mut sections: Vec<StyleSection> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    for sec in after {
        if !is_style_section_id(&sec.id) || sec.title.trim().is_empty() {
            continue;
        }
        if !seen.insert(sec.id.clone()) {
            continue;
        }
        let prev = existing_map.get(sec.id.as_str()).copied();
        let newly_added = !before_ids.contains(sec.id.as_str());
        let manual = newly_added || prev.is_some_and(|p| p.manual);
        if !manual && sections.iter().filter(|s| !s.manual).count() >= MAX_LEARNED_SECTIONS {
            seen.remove(&sec.id);
            continue;
        }
        let render_empty = prev.is_some_and(|p| p.render_empty);
        // An empty description keeps the learned one unless the user cleared a description
        // that this draft section carried before the edit.
        let before_desc = before
            .iter()
            .find(|b| b.id == sec.id)
            .map(|b| b.description.trim());
        let after_desc = sec.description.trim();
        let desc = if !after_desc.is_empty() {
            after_desc.to_string()
        } else if before_desc.is_some_and(|b| !b.is_empty()) {
            String::new()
        } else {
            prev.map(|p| p.description.clone()).unwrap_or_default()
        };
        sections.push(StyleSection {
            id: sec.id.clone(),
            title: sec.title.trim().to_string(),
            description: desc,
            manual,
            render_empty,
        });
    }

    // Keep the other sections of the existing style that were not part of this draft (manual
    // ones and those learned from other meetings), unless the user removed them here.
    if let Some(prev_style) = existing {
        let mut learned_kept = sections.iter().filter(|s| !s.manual).count();
        for prev in &prev_style.sections {
            if seen.contains(&prev.id)
                || removed_ids.contains(prev.id.as_str())
                || !is_style_section_id(&prev.id)
                || prev.title.trim().is_empty()
            {
                continue;
            }
            if !prev.manual {
                if learned_kept >= MAX_LEARNED_SECTIONS {
                    continue;
                }
                learned_kept += 1;
            }
            seen.insert(prev.id.clone());
            sections.push(prev.clone());
        }
    }

    let style = ProjectStyle {
        sections,
        item_style: existing.map(|s| s.item_style.clone()).unwrap_or_default(),
        learned_from: existing.map(|s| s.learned_from.clone()).unwrap_or_default(),
    };
    if style.is_empty() {
        None
    } else {
        Some(style)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::draft::fixtures::{draft, item};
    use crate::draft::{Certainty, CertaintyLevel, Language, ReportMode};

    fn section(id: &str, title: &str) -> Section {
        Section {
            id: id.into(),
            title: title.into(),
            description: String::new(),
        }
    }

    fn auto_draft(
        id: &str,
        date: &str,
        secs: Vec<Section>,
        items: Vec<crate::draft::Item>,
    ) -> Draft {
        let mut d = draft(items);
        d.meeting_id = id.into();
        d.date = date.into();
        d.mode = ReportMode::Auto;
        d.sections = secs;
        d
    }

    #[test]
    fn learns_from_at_most_last_three_meetings_newest_first() {
        let mut t = item("i1", ItemType::Task, "Prepare PCB layout");
        t.assignee = Some("alex".into());
        t.due = Some("2026-11-20".into());
        t.certainty = Certainty {
            assignee: CertaintyLevel::Stated,
            due: CertaintyLevel::Stated,
        };

        let m4 = auto_draft(
            "m4",
            "2026-11-24",
            vec![
                section("progress", "Progress"),
                section("next", "Next steps"),
            ],
            vec![t.clone()],
        );
        let m3 = auto_draft(
            "m3",
            "2026-11-17",
            vec![
                section("progress", "Old Progress"),
                section("risks", "Risks"),
            ],
            vec![item("i2", ItemType::Note, "Wheel weight is 2 kg")],
        );
        let m2 = auto_draft(
            "m2",
            "2026-11-10",
            vec![section("budget", "Budget")],
            vec![item("i3", ItemType::Budget, "500 PLN for batteries")],
        );
        // Fourth oldest meeting should be ignored (window is 3 meetings).
        let m1 = auto_draft(
            "m1",
            "2026-11-03",
            vec![section("legacy", "Legacy Section")],
            vec![item("i4", ItemType::Note, "Very old note")],
        );

        let style = learn_project_style(&[m4, m3, m2, m1], None).unwrap();
        assert_eq!(style.learned_from, vec!["m4", "m3", "m2"]);
        let ids: Vec<&str> = style.sections.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, vec!["progress", "next", "risks", "budget"]);
        // Newest title wins for "progress".
        assert_eq!(style.sections[0].title, "Progress");
        // Item style is populated from structured items.
        assert!(style.item_style.contains("Concise bullet items"));
        assert!(style.item_style.contains("assignees and due dates"));
    }

    #[test]
    fn manual_sections_persist_across_later_learning() {
        let before = vec![section("progress", "Progress")];
        let after = vec![
            section("progress", "Progress"),
            section("security-notes", "Security notes"),
        ];
        let style = merge_manual_sections(None, &before, &after).unwrap();
        assert_eq!(style.sections.len(), 2);
        assert!(!style.sections[0].manual);
        assert!(style.sections[1].manual);
        assert_eq!(style.sections[1].id, "security-notes");

        // Later meeting without "security-notes" still preserves the manual section.
        let later = auto_draft(
            "m5",
            "2026-12-01",
            vec![
                section("progress", "Progress"),
                section("actions", "Actions"),
            ],
            vec![item("i1", ItemType::Note, "Deployed build")],
        );
        let updated = learn_project_style(&[later], Some(&style)).unwrap();
        let ids: Vec<&str> = updated.sections.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, vec!["progress", "actions", "security-notes"]);
        assert!(updated.sections[2].manual);
    }

    fn style_sec(id: &str, title: &str, description: &str, manual: bool) -> StyleSection {
        StyleSection {
            id: id.into(),
            title: title.into(),
            description: description.into(),
            manual,
            render_empty: false,
        }
    }

    #[test]
    fn manual_edit_keeps_sections_learned_from_other_meetings() {
        let learned = ProjectStyle {
            sections: vec![
                style_sec("progress", "Progress", "", false),
                style_sec("budget", "Budget", "", false),
            ],
            item_style: "x".into(),
            learned_from: vec!["m1".into(), "m2".into()],
        };
        let before = vec![section("progress", "Progress")];
        let after = vec![section("progress", "Progress"), section("risks", "Risks")];
        let style = merge_manual_sections(Some(&learned), &before, &after).unwrap();
        let ids: Vec<&str> = style.sections.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, vec!["progress", "risks", "budget"]);
        assert!(style.sections[1].manual);
        assert!(!style.sections[2].manual);
        assert_eq!(style.learned_from, vec!["m1", "m2"]);
    }

    #[test]
    fn manual_edit_removes_deleted_section_and_can_clear_description() {
        let existing = ProjectStyle {
            sections: vec![
                style_sec("progress", "Progress", "Done", false),
                style_sec("risks", "Risks", "", true),
            ],
            item_style: String::new(),
            learned_from: vec![],
        };
        let mut progress = section("progress", "Progress");
        progress.description = "Done".into();
        let before = vec![progress, section("risks", "Risks")];
        // Risks removed, the description of Progress cleared.
        let after = vec![section("progress", "Progress")];
        let style = merge_manual_sections(Some(&existing), &before, &after).unwrap();
        assert_eq!(style.sections.len(), 1);
        assert_eq!(style.sections[0].description, "");
    }

    #[test]
    fn null_values_read_as_defaults() {
        let st: ProjectStyle =
            serde_json::from_str(r#"{"sections":null,"item_style":null,"learned_from":null}"#)
                .unwrap();
        assert!(st.is_empty());
        let st: ProjectStyle =
            serde_json::from_str(r#"{"sections":[{"id":"a","title":"A","description":null}]}"#)
                .unwrap();
        assert_eq!(st.sections[0].description, "");
        let st: ProjectStyle = serde_json::from_str(
            r#"{"sections":[{"id":"a","title":"A","manual":null,"render_empty":null}]}"#,
        )
        .unwrap();
        assert!(!st.sections[0].manual && !st.sections[0].render_empty);
    }

    #[test]
    fn manual_edit_caps_learned_sections_and_drops_invalid_carried_ones() {
        let after: Vec<Section> = (0..15)
            .map(|i| section(&format!("s{i}"), &format!("S{i}")))
            .collect();
        let before = after.clone();
        let existing = ProjectStyle {
            sections: vec![
                style_sec("Bad Id", "Bad", "", true),
                style_sec("ok", " ", "", true),
            ],
            item_style: String::new(),
            learned_from: vec![],
        };
        let style = merge_manual_sections(Some(&existing), &before, &after).unwrap();
        assert_eq!(style.sections.len(), MAX_LEARNED_SECTIONS);
        assert!(style.sections.iter().all(|s| s.id.starts_with('s')));
    }

    #[test]
    fn semantic_issues_flag_duplicate_ids() {
        let st = ProjectStyle {
            sections: vec![
                style_sec("a", "A", "", false),
                style_sec("a", "B", "", false),
            ],
            item_style: String::new(),
            learned_from: vec![],
        };
        assert!(!style_semantic_issues(&st).is_empty());
    }

    #[test]
    fn fixed_mode_draft_learns_builtin_sections_for_present_types() {
        let mut d = draft(vec![
            item("i1", ItemType::Decision, "Use CAN bus"),
            item("i2", ItemType::Task, "Order sensors"),
        ]);
        d.language = Language::Pl;
        d.mode = ReportMode::Fixed;
        let style = learn_project_style(&[d], None).unwrap();
        let ids: Vec<&str> = style.sections.iter().map(|s| s.id.as_str()).collect();
        let titles: Vec<&str> = style.sections.iter().map(|s| s.title.as_str()).collect();
        assert_eq!(ids, vec!["decisions", "tasks"]);
        assert_eq!(titles, vec!["Decyzje", "Zadania"]);
    }
}
