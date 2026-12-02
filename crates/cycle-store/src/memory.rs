//! Hidden project memory: what the application learns about a project over time (goal and
//! assumptions, roles of people, glossary of terms, ongoing topics, key decisions).
//!
//! The memory is local only. It lives in `<recordings root>/.project-memory/<cycle id>.json`,
//! never in the project's Git repository, and it is only ever read to give the model
//! background for the extraction and the report. It is not shown in any view, note, log or
//! published report.
//!
//! Everything here is defensive: a missing or corrupt file reads as "no memory", and the size
//! is capped, the oldest entries going first.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::draft::{Draft, ItemType};
use crate::error::{CycleError, Result};
use crate::fsutil::write_atomic;
use crate::schema::is_identifier;

/// Folder of the memory files, under the recordings root.
pub const MEMORY_DIR: &str = ".project-memory";
/// File of the memory update the worker proposes for one meeting (in its `work/` folder). It
/// is merged into the project memory only when the meeting is approved.
pub const PROPOSED_FILE: &str = "memory.proposed.json";
/// Hard cap on the characters of all entries of one memory.
pub const MAX_MEMORY_CHARS: usize = 4000;
/// Cap on one entry (a role, term, topic or decision).
pub const MAX_ENTRY_CHARS: usize = 200;
/// Cap on the goal and assumptions.
pub const MAX_GOAL_CHARS: usize = 600;
/// Cap on the entries of one list.
pub const MAX_ENTRIES_PER_LIST: usize = 30;
/// Cap on the markers of meetings already learned from.
const MAX_MERGED_MARKERS: usize = 100;

/// The memory of one project. Every list keeps the oldest entry first.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ProjectMemory {
    /// Goal and assumptions of the project.
    pub goal: String,
    /// `Name: role` entries.
    pub roles: Vec<String>,
    /// `term: meaning` entries (abbreviations too).
    pub glossary: Vec<String>,
    /// Ongoing topics.
    pub topics: Vec<String>,
    /// Key decisions.
    pub decisions: Vec<String>,
    /// Markers (`meeting id:fingerprint`) of the meetings already learned from.
    pub merged: Vec<String>,
}

fn clip(text: &str, limit: usize) -> String {
    let one_line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if one_line.chars().count() <= limit {
        return one_line;
    }
    let mut out: String = one_line.chars().take(limit.saturating_sub(1)).collect();
    out = out.trim_end().to_string();
    out.push('…');
    out
}

fn key_of(entry: &str, keyed: bool) -> String {
    let base = if keyed {
        entry.split(':').next().unwrap_or(entry)
    } else {
        entry
    };
    base.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// Appends `incoming` to `list`: an entry with the same key (the text before the first `:`
/// for roles and terms, the whole text otherwise) replaces the old one, which makes it the
/// newest.
fn merge_list(list: &mut Vec<String>, incoming: &[String], keyed: bool) {
    for raw in incoming {
        let entry = clip(raw, MAX_ENTRY_CHARS);
        if entry.is_empty() {
            continue;
        }
        let key = key_of(&entry, keyed);
        list.retain(|old| key_of(old, keyed) != key);
        list.push(entry);
    }
}

impl ProjectMemory {
    /// The memory a project starts from: its name.
    pub fn seed(name: &str) -> Self {
        let name = clip(name, 120);
        Self {
            goal: if name.is_empty() {
                String::new()
            } else {
                format!("Project: {name}.")
            },
            ..Self::default()
        }
    }

    pub fn is_empty(&self) -> bool {
        self.goal.trim().is_empty()
            && self.roles.is_empty()
            && self.glossary.is_empty()
            && self.topics.is_empty()
            && self.decisions.is_empty()
    }

    /// Characters of all entries (the size the cap applies to).
    pub fn char_len(&self) -> usize {
        let lists = [&self.roles, &self.glossary, &self.topics, &self.decisions];
        self.goal.chars().count()
            + lists
                .iter()
                .flat_map(|l| l.iter())
                .map(|e| e.chars().count())
                .sum::<usize>()
    }

    /// Trims every entry, drops empty ones and applies the size caps: too long entries are
    /// clipped, a list keeps its newest [`MAX_ENTRIES_PER_LIST`], and while the whole memory
    /// is over [`MAX_MEMORY_CHARS`] the oldest entries go, decisions first, then topics, then
    /// terms, then roles. The goal is never dropped, only clipped.
    pub fn compact(&mut self) {
        self.goal = clip(&self.goal, MAX_GOAL_CHARS);
        for list in [
            &mut self.roles,
            &mut self.glossary,
            &mut self.topics,
            &mut self.decisions,
        ] {
            let cleaned: Vec<String> = list
                .iter()
                .map(|e| clip(e, MAX_ENTRY_CHARS))
                .filter(|e| !e.is_empty())
                .collect();
            *list = cleaned;
            if list.len() > MAX_ENTRIES_PER_LIST {
                let extra = list.len() - MAX_ENTRIES_PER_LIST;
                list.drain(..extra);
            }
        }
        while self.char_len() > MAX_MEMORY_CHARS {
            let victim = [
                &mut self.decisions,
                &mut self.topics,
                &mut self.glossary,
                &mut self.roles,
            ]
            .into_iter()
            .find(|l| !l.is_empty());
            match victim {
                Some(list) => {
                    list.remove(0);
                }
                None => break,
            }
        }
    }

    /// Merges an update into the memory: a non-empty goal replaces the old one, the entries
    /// are added as the newest (an entry of the same person or term replaces the old one,
    /// the same topic or decision is not repeated), then the caps apply.
    pub fn merge(&mut self, update: &ProjectMemory) {
        if !update.goal.trim().is_empty() {
            self.goal = update.goal.clone();
        }
        merge_list(&mut self.roles, &update.roles, true);
        merge_list(&mut self.glossary, &update.glossary, true);
        merge_list(&mut self.topics, &update.topics, false);
        merge_list(&mut self.decisions, &update.decisions, false);
        self.compact();
    }

    /// The update a draft gives without a model: its decisions and open topics.
    pub fn from_draft(draft: &Draft) -> Self {
        let texts = |kind: ItemType| -> Vec<String> {
            draft
                .items
                .iter()
                .filter(|i| i.item_type == kind)
                .map(|i| i.text.clone())
                .collect()
        };
        Self {
            topics: texts(ItemType::Topic),
            decisions: texts(ItemType::Decision),
            ..Self::default()
        }
    }

    /// The memory as the `project_memory` object of the context: only the non-empty parts.
    pub fn to_context_value(&self) -> Value {
        let mut out = json!({});
        if !self.goal.trim().is_empty() {
            out["goal"] = json!(self.goal);
        }
        for (key, list) in [
            ("roles", &self.roles),
            ("glossary", &self.glossary),
            ("topics", &self.topics),
            ("decisions", &self.decisions),
        ] {
            if !list.is_empty() {
                out[key] = json!(list);
            }
        }
        out
    }
}

/// `<root>/.project-memory/<cycle id>.json`; `None` for an id that is not a safe file name.
pub fn memory_path(root: &Path, cycle_id: &str) -> Option<PathBuf> {
    is_identifier(cycle_id).then(|| root.join(MEMORY_DIR).join(format!("{cycle_id}.json")))
}

/// Serialises every change of a memory file (learning, reset, removal) in this process.
static LOCK: Mutex<()> = Mutex::new(());

fn lock() -> MutexGuard<'static, ()> {
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// The file as it is, markers included. A missing or corrupt file is `None`.
fn read_file(root: &Path, cycle_id: &str) -> Option<ProjectMemory> {
    let path = memory_path(root, cycle_id)?;
    let text = fs::read_to_string(path).ok()?;
    let mut memory: ProjectMemory = serde_json::from_str(&text).ok()?;
    memory.compact();
    Some(memory)
}

fn write_file(root: &Path, cycle_id: &str, memory: &ProjectMemory) -> Result<()> {
    let path = memory_path(root, cycle_id)
        .ok_or_else(|| CycleError::Other("invalid project id".into()))?;
    let mut memory = memory.clone();
    if memory.merged.len() > MAX_MERGED_MARKERS {
        let extra = memory.merged.len() - MAX_MERGED_MARKERS;
        memory.merged.drain(..extra);
    }
    let bytes = serde_json::to_vec_pretty(&memory)
        .map_err(|e| CycleError::Other(format!("cannot serialise the project memory: {e}")))?;
    write_atomic(&path, &bytes)
}

/// Reads the memory of a project. A missing, unreadable or corrupt file, or one that holds
/// nothing but markers (after a reset), is "no memory".
pub fn load(root: &Path, cycle_id: &str) -> Option<ProjectMemory> {
    read_file(root, cycle_id).filter(|m| !m.is_empty())
}

/// The memory the model gets for a project: the stored one, or the seed when there is none.
pub fn load_or_seed(root: &Path, cycle_id: &str, project_name: &str) -> ProjectMemory {
    let mut memory = read_file(root, cycle_id).unwrap_or_default();
    if memory.goal.trim().is_empty() {
        memory.goal = ProjectMemory::seed(project_name).goal;
    }
    memory
}

/// Writes the memory (atomically). Fails only on I/O errors.
pub fn save(root: &Path, cycle_id: &str, memory: &ProjectMemory) -> Result<()> {
    let _guard = lock();
    write_file(root, cycle_id, memory)
}

/// "Reset project memory": forgets everything learned about a project. Only the markers of
/// the meetings already learned from stay, so that republishing such a meeting (for example
/// after a correction) does not bring the old knowledge back. Returns whether there was
/// anything to forget.
pub fn reset(root: &Path, cycle_id: &str) -> Result<bool> {
    let _guard = lock();
    let Some(old) = read_file(root, cycle_id) else {
        return Ok(false);
    };
    let had = !old.is_empty();
    let kept = ProjectMemory {
        merged: old.merged,
        ..ProjectMemory::default()
    };
    if kept.merged.is_empty() {
        remove_file(root, cycle_id)?;
    } else {
        write_file(root, cycle_id, &kept)?;
    }
    Ok(had)
}

/// Deletes the memory file of a project (used when the project itself is deleted).
pub fn remove(root: &Path, cycle_id: &str) -> Result<()> {
    let _guard = lock();
    remove_file(root, cycle_id)
}

fn remove_file(root: &Path, cycle_id: &str) -> Result<()> {
    let Some(path) = memory_path(root, cycle_id) else {
        return Ok(());
    };
    match fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(CycleError::io(&path, e)),
    }
}

/// FNV-1a over the whitespace-normalised text, as 16 hex digits. The worker computes the
/// same value (`project_memory.fingerprint`).
pub fn fingerprint(text: &str) -> String {
    let normalised = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in normalised.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{hash:016x}")
}

/// What a draft is made of: the sorted `id:fingerprint(text)` of its items. A proposal is only
/// used for a draft with the same basis, so edits and removals never reach the memory through
/// a proposal made for the draft as the model wrote it.
pub fn basis_of(draft: &Draft) -> Vec<String> {
    let mut basis: Vec<String> = draft
        .items
        .iter()
        .map(|i| format!("{}:{}", i.id, fingerprint(&i.text)))
        .collect();
    basis.sort();
    basis
}

/// The worker's proposal: a memory update and the basis of the draft it was made from.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Proposal {
    goal: String,
    roles: Vec<String>,
    glossary: Vec<String>,
    topics: Vec<String>,
    decisions: Vec<String>,
    basis: Vec<String>,
}

fn read_proposal(meeting_work: &Path) -> Option<Proposal> {
    let text = fs::read_to_string(meeting_work.join(PROPOSED_FILE)).ok()?;
    serde_json::from_str(&text).ok()
}

/// Merges what an approved meeting taught into the project memory and stores it. The update is
/// the worker's proposal in `meeting_work/memory.proposed.json` when it was made for exactly
/// the approved draft (same basis; an empty proposal means the meeting added nothing),
/// otherwise the decisions and open topics of the approved draft. A meeting already learned
/// from, with the same content, is skipped. Returns whether the stored memory changed. Errors
/// are texts for a log line and never contain the memory.
pub fn learn_from_meeting(
    root: &Path,
    cycle_id: &str,
    project_name: &str,
    meeting_work: &Path,
    draft: &Draft,
) -> std::result::Result<bool, String> {
    let _guard = lock();
    let basis = basis_of(draft);
    let marker = format!("{}:{}", draft.meeting_id, fingerprint(&basis.join("|")));
    let stored = read_file(root, cycle_id).unwrap_or_default();
    if stored.merged.contains(&marker) {
        return Ok(false);
    }
    let update = match read_proposal(meeting_work).filter(|p| p.basis == basis) {
        Some(p) => ProjectMemory {
            goal: p.goal,
            roles: p.roles,
            glossary: p.glossary,
            topics: p.topics,
            decisions: p.decisions,
            merged: Vec::new(),
        },
        None => ProjectMemory::from_draft(draft),
    };
    let mut after = stored;
    if after.goal.trim().is_empty() {
        after.goal = ProjectMemory::seed(project_name).goal;
    }
    after.merge(&update);
    after.merged.push(marker);
    write_file(root, cycle_id, &after)
        .map_err(|e| format!("cannot write the project memory: {e}"))?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::draft::fixtures::{draft, item};

    fn mem(goal: &str) -> ProjectMemory {
        ProjectMemory {
            goal: goal.into(),
            ..ProjectMemory::default()
        }
    }

    #[test]
    fn a_project_starts_from_its_name() {
        let m = ProjectMemory::seed("Nomad rover");
        assert_eq!(m.goal, "Project: Nomad rover.");
        assert!(ProjectMemory::seed("  ").is_empty());
    }

    #[test]
    fn merge_replaces_by_key_and_does_not_repeat() {
        let mut m = ProjectMemory {
            roles: vec!["Alex: lead".into()],
            glossary: vec!["GNSS: positioning".into()],
            decisions: vec!["Use CAN bus".into()],
            ..ProjectMemory::default()
        };
        m.merge(&ProjectMemory {
            goal: "Build a rover".into(),
            roles: vec!["alex: lead and tester".into(), "Sam: mechanics".into()],
            glossary: vec!["GNSS: satellite positioning".into()],
            decisions: vec!["use can bus".into(), "Order batteries".into()],
            ..ProjectMemory::default()
        });
        assert_eq!(m.goal, "Build a rover");
        assert_eq!(m.roles, ["alex: lead and tester", "Sam: mechanics"]);
        assert_eq!(m.glossary, ["GNSS: satellite positioning"]);
        assert_eq!(m.decisions, ["use can bus", "Order batteries"]);
        // An empty goal keeps the old one.
        m.merge(&ProjectMemory::default());
        assert_eq!(m.goal, "Build a rover");
    }

    #[test]
    fn the_size_cap_drops_the_oldest_entries_first() {
        let mut m = mem("Goal");
        m.roles = vec!["Alex: lead".into()];
        m.decisions = (0..30)
            .map(|i| format!("decision {i} {}", "x".repeat(190)))
            .collect();
        m.topics = (0..30)
            .map(|i| format!("topic {i} {}", "y".repeat(190)))
            .collect();
        m.compact();
        assert!(m.char_len() <= MAX_MEMORY_CHARS, "{}", m.char_len());
        // Roles and goal survive; of the decisions the newest are kept.
        assert_eq!(m.roles, ["Alex: lead"]);
        assert_eq!(m.goal, "Goal");
        assert!(m.decisions.is_empty() || m.decisions.last().unwrap().starts_with("decision 29"));
        assert!(m.topics.last().unwrap().starts_with("topic 29"));

        let mut many = ProjectMemory {
            decisions: (0..100).map(|i| format!("d{i}")).collect(),
            ..ProjectMemory::default()
        };
        many.compact();
        assert_eq!(many.decisions.len(), MAX_ENTRIES_PER_LIST);
        assert_eq!(many.decisions[0], "d70");
        let mut long = mem(&"g".repeat(5000));
        long.compact();
        assert!(long.goal.chars().count() <= MAX_GOAL_CHARS);
    }

    #[test]
    fn a_missing_or_corrupt_file_reads_as_no_memory() {
        let dir = test_tmp::TestDir::new("memory");
        assert!(load(dir.path(), "NOMAD").is_none());
        let path = memory_path(dir.path(), "NOMAD").unwrap();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "{ not json").unwrap();
        assert!(load(dir.path(), "NOMAD").is_none());
        let seeded = load_or_seed(dir.path(), "NOMAD", "Nomad");
        assert_eq!(seeded.goal, "Project: Nomad.");
        // An unsafe id never reaches the disk.
        assert!(memory_path(dir.path(), "../x").is_none());
        assert!(save(dir.path(), "../x", &mem("a")).is_err());
    }

    #[test]
    fn save_load_and_reset_round_trip() {
        let dir = test_tmp::TestDir::new("memory");
        let m = ProjectMemory {
            goal: "Goal".into(),
            topics: vec!["Wheels".into()],
            ..ProjectMemory::default()
        };
        save(dir.path(), "NOMAD", &m).unwrap();
        assert_eq!(load(dir.path(), "NOMAD").unwrap(), m);
        assert!(reset(dir.path(), "NOMAD").unwrap());
        assert!(load(dir.path(), "NOMAD").is_none());
        assert!(!reset(dir.path(), "NOMAD").unwrap());
        // A file with extra or missing keys still loads.
        let path = memory_path(dir.path(), "NOMAD").unwrap();
        fs::write(&path, r#"{"goal":"G","future":1}"#).unwrap();
        assert_eq!(load(dir.path(), "NOMAD").unwrap().goal, "G");
        // Removing the project deletes the file.
        remove(dir.path(), "NOMAD").unwrap();
        assert!(!path.exists());
        remove(dir.path(), "NOMAD").unwrap();
    }

    fn meeting_draft() -> Draft {
        draft(vec![
            item("i1", ItemType::Decision, "Use CAN bus"),
            item("i2", ItemType::Topic, "Wheel size"),
            item("i3", ItemType::Task, "Order sensors"),
        ])
    }

    /// Writes a proposal made for `d` (its basis) with the given memory parts.
    fn write_proposal(work: &Path, d: &Draft, parts: Value) {
        let mut doc = parts;
        doc["basis"] = json!(basis_of(d));
        fs::write(work.join(PROPOSED_FILE), doc.to_string()).unwrap();
    }

    #[test]
    fn memory_grows_after_meetings_from_the_proposal_or_the_draft() {
        let dir = test_tmp::TestDir::new("memory");
        let root = dir.path().join("root");
        let work = dir.path().join("work");
        fs::create_dir_all(&work).unwrap();
        let d = meeting_draft();

        // No proposal: the draft's decisions and open topics.
        assert!(learn_from_meeting(&root, "NOMAD", "Nomad", &work, &d).unwrap());
        let m = load(&root, "NOMAD").unwrap();
        assert_eq!(m.decisions, ["Use CAN bus"]);
        assert_eq!(m.topics, ["Wheel size"]);
        assert_eq!(m.goal, "Project: Nomad.");
        // The same meeting again changes nothing.
        assert!(!learn_from_meeting(&root, "NOMAD", "Nomad", &work, &d).unwrap());

        // A proposal made for the approved draft wins and adds roles and terms.
        let mut second = meeting_draft();
        second.meeting_id = "m2".into();
        write_proposal(
            &work,
            &second,
            json!({"goal": "Build a rover", "roles": ["Alex: lead"], "glossary": ["GNSS: positioning"]}),
        );
        assert!(learn_from_meeting(&root, "NOMAD", "Nomad", &work, &second).unwrap());
        let m = load(&root, "NOMAD").unwrap();
        assert_eq!(m.goal, "Build a rover");
        assert_eq!(m.roles, ["Alex: lead"]);
        assert_eq!(m.decisions, ["Use CAN bus"]);
    }

    #[test]
    fn edited_or_removed_items_do_not_reach_the_memory_through_a_proposal() {
        let dir = test_tmp::TestDir::new("memory");
        let root = dir.path().join("root");
        let work = dir.path().join("work");
        fs::create_dir_all(&work).unwrap();
        let original = meeting_draft();
        write_proposal(
            &work,
            &original,
            json!({"decisions": ["Secret decision from the model"], "roles": ["Eve: spy"]}),
        );

        // The user edited an item and removed another: the proposal no longer fits.
        let mut approved = draft(vec![item("i1", ItemType::Decision, "Use CAN FD")]);
        approved.meeting_id = original.meeting_id.clone();
        assert!(learn_from_meeting(&root, "NOMAD", "Nomad", &work, &approved).unwrap());
        let m = load(&root, "NOMAD").unwrap();
        assert_eq!(m.decisions, ["Use CAN FD"]);
        assert!(m.roles.is_empty());
        assert!(!format!("{m:?}").contains("Secret"));

        // Only removing an item is enough, too.
        let dir2 = test_tmp::TestDir::new("memory");
        let root2 = dir2.path().join("root");
        let mut fewer = meeting_draft();
        fewer.items.truncate(1);
        assert!(learn_from_meeting(&root2, "NOMAD", "Nomad", &work, &fewer).unwrap());
        assert!(!format!("{:?}", load(&root2, "NOMAD").unwrap()).contains("Secret"));
    }

    #[test]
    fn a_proposal_of_a_discarded_new_draft_is_not_merged_for_the_kept_draft() {
        let dir = test_tmp::TestDir::new("memory");
        let root = dir.path().join("root");
        let work = dir.path().join("work");
        fs::create_dir_all(&work).unwrap();
        // The worker re-ran and wrote draft.new.json; the proposal belongs to that draft.
        let mut discarded = meeting_draft();
        discarded.items[0].text = "Use LIN bus".into();
        write_proposal(&work, &discarded, json!({"decisions": ["Switch to LIN"]}));
        let kept = meeting_draft();
        assert!(learn_from_meeting(&root, "NOMAD", "Nomad", &work, &kept).unwrap());
        let m = load(&root, "NOMAD").unwrap();
        assert_eq!(m.decisions, ["Use CAN bus"]);
    }

    #[test]
    fn learning_is_idempotent_and_a_reset_is_not_undone_by_a_republish() {
        let dir = test_tmp::TestDir::new("memory");
        let root = dir.path().join("root");
        let work = dir.path().join("work");
        fs::create_dir_all(&work).unwrap();
        let d = meeting_draft();
        write_proposal(&work, &d, json!({"roles": ["Alex: lead"]}));
        assert!(learn_from_meeting(&root, "NOMAD", "Nomad", &work, &d).unwrap());
        assert_eq!(load(&root, "NOMAD").unwrap().roles, ["Alex: lead"]);

        assert!(reset(&root, "NOMAD").unwrap());
        assert!(load(&root, "NOMAD").is_none());
        // The same meeting published again (a correction) learns nothing old back.
        assert!(!learn_from_meeting(&root, "NOMAD", "Nomad", &work, &d).unwrap());
        assert!(load(&root, "NOMAD").is_none());
        // A genuinely new meeting still learns, and the seed is back as the goal.
        let mut next = meeting_draft();
        next.meeting_id = "m2".into();
        let other_work = dir.path().join("work2");
        fs::create_dir_all(&other_work).unwrap();
        assert!(learn_from_meeting(&root, "NOMAD", "Nomad", &other_work, &next).unwrap());
        let m = load(&root, "NOMAD").unwrap();
        assert_eq!(m.goal, "Project: Nomad.");
        assert!(m.roles.is_empty());
    }

    #[test]
    fn the_fingerprint_is_stable_and_whitespace_insensitive() {
        // Pinned: the worker computes the same value.
        assert_eq!(fingerprint("Use CAN bus"), "77581b36b299593c");
        assert_eq!(fingerprint("  Use   CAN bus "), fingerprint("Use CAN bus"));
    }

    #[test]
    fn the_context_value_has_only_the_filled_parts() {
        let m = ProjectMemory {
            goal: "G".into(),
            decisions: vec!["D".into()],
            ..ProjectMemory::default()
        };
        assert_eq!(
            m.to_context_value(),
            json!({"goal": "G", "decisions": ["D"]})
        );
    }
}
