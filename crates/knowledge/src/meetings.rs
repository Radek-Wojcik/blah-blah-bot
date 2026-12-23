//! Export of approved meetings and tasks as a source of the knowledge base.
//!
//! The application collects the meetings from its database and writes them to one file that
//! the worker indexes (`kb/meetings.py`). The file holds what was said, so it is removed as soon
//! as its [`ExportFile`] is dropped; what a crash leaves is removed at the next start
//! (`Knowledge::sweep_temporary`). Excluded passages are never part of it.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::Serialize;

use crate::paths;

/// Version of the export format.
pub const VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Export {
    pub version: u32,
    pub meetings: Vec<Meeting>,
}

impl Export {
    pub fn new(meetings: Vec<Meeting>) -> Self {
        Self {
            version: VERSION,
            meetings,
        }
    }

    /// The meetings an answer may use.
    pub fn ids(&self) -> Vec<String> {
        self.meetings.iter().map(|m| m.id.clone()).collect()
    }
}

/// One approved meeting.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Meeting {
    pub id: String,
    pub title: String,
    /// `YYYY-MM-DD`.
    pub date: String,
    pub summary: String,
    /// Decisions, topics, notes and the other items of the report, tasks included.
    pub items: Vec<Item>,
    pub corrections: Vec<Correction>,
    /// The transcript without the excluded passages.
    pub transcript: Vec<Segment>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Item {
    /// The item type of the report: `task`, `decision`, `topic`, `note`, `idea`, `budget`.
    #[serde(rename = "type")]
    pub kind: String,
    pub text: String,
    pub details: Option<String>,
    pub assignees: Vec<String>,
    pub due: Option<String>,
    /// Only meaningful for a task.
    pub done: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Correction {
    pub date: String,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Segment {
    pub speaker: String,
    pub start_ms: u64,
    pub text: String,
}

/// A written export, removed from disk when dropped.
#[derive(Debug)]
pub struct ExportFile(PathBuf);

impl ExportFile {
    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for ExportFile {
    fn drop(&mut self) {
        // A file that stays is removed at the next start.
        let _ = fs::remove_file(&self.0);
    }
}

/// Writes `export` to a new file in the exports folder of the knowledge root.
pub fn write(root: &Path, export: &Export) -> io::Result<ExportFile> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let dir = paths::exports_dir(root);
    fs::create_dir_all(&dir)?;
    let name = format!(
        "meetings-{}-{}.json",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    );
    let text = serde_json::to_vec(export)?;
    let file = ExportFile(dir.join(name));
    fs::File::create(file.path())?.write_all(&text)?;
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_export_is_removed_when_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let export = Export::new(Vec::new());
        let first = write(dir.path(), &export).unwrap();
        let second = write(dir.path(), &export).unwrap();
        assert_ne!(first.path(), second.path());
        assert!(first.path().starts_with(paths::exports_dir(dir.path())));
        let written: serde_json::Value =
            serde_json::from_slice(&fs::read(first.path()).unwrap()).unwrap();
        assert_eq!(written, serde_json::json!({ "version": 1, "meetings": [] }));
        let path = first.path().to_path_buf();
        drop(first);
        assert!(!path.exists());
        assert!(second.path().is_file());
    }
}
