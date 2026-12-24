//! The summary of a project and the owner's corrections to it.
//!
//! The worker writes the summary (`brief.md`); the corrections are a file of their own that no
//! scan touches and that survives a rebuild of the index:
//! `{ "version": 1, "corrections": "<plain text>" }`.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::meetings::{Export, Meeting};
use crate::paths;
use crate::sources::SourceError;

/// Version of the corrections file.
pub const VERSION: u32 = 1;

/// The most the owner can write, in characters.
pub const MAX_CORRECTIONS: usize = 20_000;

#[derive(Serialize, Deserialize)]
struct Corrections {
    version: u32,
    corrections: String,
}

/// The summary; `None` until one has been written.
pub fn generated(dir: &Path) -> Result<Option<String>, SourceError> {
    match fs::read_to_string(dir.join(paths::BRIEF_FILE)) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// Removes the summary; the notes it was made from are pruned by the next scan.
pub fn forget(dir: &Path) -> Result<(), SourceError> {
    match fs::remove_file(dir.join(paths::BRIEF_FILE)) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e.into()),
        _ => Ok(()),
    }
}

/// A mark of every text of each meeting, by meeting id.
pub type MeetingMarks = BTreeMap<String, BTreeSet<u64>>;

// FNV-1a: the marks are kept on disk, so they must not change with the compiler.
fn mark(text: &str) -> u64 {
    text.bytes().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

fn texts(meeting: &Meeting) -> impl Iterator<Item = &str> {
    let items = meeting
        .items
        .iter()
        .flat_map(|i| std::iter::once(&i.text).chain(&i.details));
    std::iter::once(&meeting.summary)
        .chain(items)
        .chain(meeting.corrections.iter().map(|c| &c.text))
        .chain(meeting.transcript.iter().map(|s| &s.text))
        .map(String::as_str)
}

/// The marks of the meetings `ids` as `export` has them; one it lacks is left out.
pub fn marks(ids: &[String], export: &Export) -> MeetingMarks {
    export
        .meetings
        .iter()
        .filter(|m| ids.contains(&m.id))
        .map(|m| (m.id.clone(), texts(m).map(mark).collect()))
        .collect()
}

/// Records what the summary just written holds of the meetings; nothing without a summary.
pub fn save_marks(dir: &Path, marks: &MeetingMarks) -> Result<(), SourceError> {
    if !dir.join(paths::BRIEF_FILE).is_file() {
        return Ok(());
    }
    let json = serde_json::to_vec(marks).map_err(|_| SourceError::Corrupt)?;
    let target = dir.join(paths::BRIEF_MEETINGS_FILE);
    let temporary = target.with_extension("tmp");
    fs::write(&temporary, json)?;
    fs::rename(&temporary, &target)?;
    Ok(())
}

/// What the summary was made from; `None` without a record.
pub fn recorded(dir: &Path) -> Result<Option<MeetingMarks>, SourceError> {
    let text = match fs::read(dir.join(paths::BRIEF_MEETINGS_FILE)) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    serde_json::from_slice(&text)
        .map(Some)
        .map_err(|_| SourceError::Corrupt)
}

/// Whether a meeting, or a text of one, that the summary was made from is gone. What has been
/// added to a meeting does not count.
pub fn stale(before: &MeetingMarks, now: &MeetingMarks) -> bool {
    before
        .iter()
        .any(|(id, held)| !now.get(id).is_some_and(|marks| held.is_subset(marks)))
}

/// Whether the summary may hold text that is gone. `now` gives the marks of the meetings asked
/// for as they are now. A summary without a readable record has nothing to vouch for it.
pub fn outdated<E>(
    dir: &Path,
    now: impl FnOnce(&[String]) -> Result<MeetingMarks, E>,
) -> Result<bool, E> {
    Ok(match recorded(dir) {
        Ok(Some(before)) if !before.is_empty() => {
            let ids: Vec<String> = before.keys().cloned().collect();
            stale(&before, &now(&ids)?)
        }
        Ok(Some(_)) => false,
        Ok(None) | Err(_) => true,
    })
}

/// The corrections; empty without a file.
pub fn corrections(dir: &Path) -> Result<String, SourceError> {
    let text = match fs::read(dir.join(paths::CORRECTIONS_FILE)) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(String::new()),
        Err(e) => return Err(e.into()),
    };
    let file: Corrections = serde_json::from_slice(&text).map_err(|_| SourceError::Corrupt)?;
    if file.version > VERSION {
        return Err(SourceError::Newer);
    }
    Ok(file.corrections)
}

/// Replaces the corrections, all or nothing. A file of a newer version is kept as it is.
pub(crate) fn save(dir: &Path, text: &str) -> Result<(), SourceError> {
    if text.chars().count() > MAX_CORRECTIONS {
        return Err(SourceError::Invalid("the corrections are too long"));
    }
    if corrections(dir) == Err(SourceError::Newer) {
        return Err(SourceError::Newer);
    }
    let file = Corrections {
        version: VERSION,
        corrections: text.to_string(),
    };
    let json = serde_json::to_vec(&file).map_err(|_| SourceError::Corrupt)?;
    fs::create_dir_all(dir)?;
    let target = dir.join(paths::CORRECTIONS_FILE);
    let temporary = target.with_extension("tmp");
    fs::write(&temporary, json)?;
    fs::rename(&temporary, &target)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::Knowledge;

    #[test]
    fn a_summary_is_stale_once_text_of_a_meeting_is_gone() {
        use crate::meetings::Segment;

        let segment = |text: &str| Segment {
            speaker: "Ann".into(),
            start_ms: 0,
            text: text.into(),
        };
        let meeting = |id: &str, texts: &[&str]| Meeting {
            id: id.into(),
            title: "t".into(),
            date: "2026-12-01".into(),
            summary: "s".into(),
            items: Vec::new(),
            corrections: Vec::new(),
            transcript: texts.iter().map(|t| segment(t)).collect(),
        };
        let dir = tempfile::tempdir().unwrap();
        let ids = ["a".to_string(), "b".to_string()];
        let both = Export::new(vec![meeting("a", &["one", "two"]), meeting("b", &["x"])]);
        let check = |export: &Export| {
            let before = recorded(dir.path()).unwrap().unwrap_or_default();
            stale(&before, &marks(&ids, export))
        };

        save_marks(dir.path(), &marks(&ids, &both)).unwrap();
        assert!(!check(&both), "nothing is recorded without a summary");
        fs::write(dir.path().join(paths::BRIEF_FILE), "Goal").unwrap();
        save_marks(dir.path(), &marks(&ids, &both)).unwrap();
        assert!(!check(&both));

        let added = Export::new(vec![
            meeting("a", &["one", "two", "three"]),
            meeting("b", &["x"]),
            meeting("c", &["y"]),
        ]);
        assert!(!check(&added));
        let excluded = Export::new(vec![meeting("a", &["one"]), meeting("b", &["x"])]);
        assert!(check(&excluded));
        let deleted = Export::new(vec![meeting("a", &["one", "two"])]);
        assert!(check(&deleted));
    }

    #[test]
    fn a_summary_without_a_record_is_not_vouched_for() {
        let dir = tempfile::tempdir().unwrap();
        let none = |_: &[String]| Ok::<_, ()>(MeetingMarks::new());
        fs::write(dir.path().join(paths::BRIEF_FILE), "Goal").unwrap();
        assert_eq!(outdated(dir.path(), none), Ok(true));
        // A project without meetings records that the summary holds none.
        save_marks(dir.path(), &MeetingMarks::new()).unwrap();
        assert_eq!(outdated(dir.path(), none), Ok(false));
        fs::write(dir.path().join(paths::BRIEF_MEETINGS_FILE), "{").unwrap();
        assert_eq!(outdated(dir.path(), none), Ok(true));
    }

    #[test]
    fn corrections_are_kept_in_their_own_versioned_file() {
        let dir = tempfile::tempdir().unwrap();
        let kb = Knowledge::new(dir.path());
        let project = kb.project_dir("a").unwrap();
        assert_eq!(corrections(&project).unwrap(), "");
        assert_eq!(generated(&project).unwrap(), None);
        assert!(!kb.root().exists());

        kb.save_corrections("a", "The motor costs 1450.").unwrap();
        fs::write(project.join(paths::BRIEF_FILE), "Goal").unwrap();
        assert_eq!(corrections(&project).unwrap(), "The motor costs 1450.");
        assert_eq!(generated(&project).unwrap().as_deref(), Some("Goal"));
        assert!(!project.join("corrections.tmp").exists());

        let long = "x".repeat(MAX_CORRECTIONS + 1);
        assert!(kb.save_corrections("a", &long).is_err());
        assert!(kb.save_corrections("..", "x").is_err());
        assert_eq!(corrections(&project).unwrap(), "The motor costs 1450.");

        let newer = r#"{"version":2,"corrections":"later"}"#;
        fs::write(project.join(paths::CORRECTIONS_FILE), newer).unwrap();
        assert_eq!(corrections(&project), Err(SourceError::Newer));
        assert_eq!(kb.save_corrections("a", "x"), Err(SourceError::Newer));
        let kept = fs::read_to_string(project.join(paths::CORRECTIONS_FILE)).unwrap();
        assert_eq!(kept, newer);
    }
}
