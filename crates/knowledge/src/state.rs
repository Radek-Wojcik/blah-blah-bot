//! The knowledge base service held by the application.

use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError, RwLock};

use crate::paths;
use crate::runner::Scans;
use crate::sources::{SourceError, Sources};

#[derive(Debug)]
pub struct Knowledge {
    root: PathBuf,
    scans: Scans,
    /// One change of a source list at a time.
    edits: Mutex<()>,
    /// Read by every process that opens an index, written by its removal.
    projects: Mutex<HashMap<String, Arc<RwLock<()>>>>,
}

impl Knowledge {
    /// Nothing is created on disk until a project gets a knowledge base.
    pub fn new(local_data_dir: &Path) -> Self {
        Self {
            root: local_data_dir.join(paths::ROOT_DIR),
            scans: Scans::default(),
            edits: Mutex::default(),
            projects: Mutex::default(),
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn scans(&self) -> &Scans {
        &self.scans
    }

    pub fn project_dir(&self, cycle_id: &str) -> Result<PathBuf, SourceError> {
        paths::project_dir(&self.root, cycle_id)
            .ok_or(SourceError::Invalid("this is not a project"))
    }

    /// Held for reading while a process works with the index of the project.
    pub fn project_lock(&self, cycle_id: &str) -> Arc<RwLock<()>> {
        self.projects
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(cycle_id.to_string())
            .or_default()
            .clone()
    }

    pub fn sources(&self, cycle_id: &str) -> Result<Sources, SourceError> {
        Sources::load(&self.project_dir(cycle_id)?)
    }

    /// Changes the source list; nothing is written when `change` fails or changes nothing.
    pub fn edit_sources(
        &self,
        cycle_id: &str,
        change: impl FnOnce(&mut Sources) -> Result<(), SourceError>,
    ) -> Result<Sources, SourceError> {
        let dir = self.project_dir(cycle_id)?;
        let _edit = self.edits.lock().unwrap_or_else(PoisonError::into_inner);
        let before = Sources::load(&dir)?;
        let mut sources = before.clone();
        change(&mut sources)?;
        if sources != before {
            sources.save(&dir)?;
        }
        Ok(sources)
    }

    /// Stops the scan of the project and removes its knowledge base: the index, the summary
    /// and the source list. Only what is inside its folder under `knowledge/` is removed; a
    /// link is removed itself and never followed.
    pub fn delete(&self, cycle_id: &str) -> Result<(), SourceError> {
        let dir = self.project_dir(cycle_id)?;
        let _slot = self.scans.stop_and_claim(cycle_id);
        let lock = self.project_lock(cycle_id);
        let _write = lock.write().unwrap_or_else(PoisonError::into_inner);
        let _edit = self.edits.lock().unwrap_or_else(PoisonError::into_inner);
        if fs::symlink_metadata(&self.root).is_ok_and(|m| m.file_type().is_symlink()) {
            return Err(SourceError::Invalid(
                "the knowledge folder is a link; nothing was removed",
            ));
        }
        let removed = match fs::symlink_metadata(&dir) {
            // A junction is removed as an empty folder, a symbolic link as a file.
            Ok(m) if m.file_type().is_symlink() => {
                fs::remove_dir(&dir).or_else(|_| fs::remove_file(&dir))
            }
            // Does not follow the links it meets.
            Ok(_) => fs::remove_dir_all(&dir),
            Err(e) => Err(e),
        };
        match removed {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        }
    }

    /// Removes request files and meeting exports that a crash left behind. Run at start,
    /// before any worker process exists.
    pub fn sweep_temporary(&self) -> io::Result<()> {
        let mut result = Ok(());
        for dir in [
            paths::requests_dir(&self.root),
            paths::exports_dir(&self.root),
        ] {
            match std::fs::remove_dir_all(dir) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => result = Err(e),
                _ => {}
            }
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sources::link_dir;

    #[test]
    fn the_start_sweep_removes_leftovers_and_keeps_the_projects() {
        let dir = tempfile::tempdir().unwrap();
        let kb = Knowledge::new(dir.path());
        kb.sweep_temporary().unwrap();
        assert!(!kb.root().exists());

        for folder in [".requests", ".exports", "NOMAD"] {
            let folder = kb.root().join(folder);
            std::fs::create_dir_all(&folder).unwrap();
            std::fs::write(folder.join("file.json"), "{}").unwrap();
        }
        kb.sweep_temporary().unwrap();
        assert!(!paths::requests_dir(kb.root()).exists());
        assert!(!paths::exports_dir(kb.root()).exists());
        assert!(kb.root().join("NOMAD").join("file.json").is_file());
    }

    #[test]
    fn deleting_stays_inside_the_project_folder_and_follows_no_link() {
        let dir = tempfile::tempdir().unwrap();
        let kb = Knowledge::new(dir.path());
        let originals = dir.path().join("originals");
        fs::create_dir_all(&originals).unwrap();
        fs::write(originals.join("report.txt"), "x").unwrap();
        for project in ["a", "b"] {
            fs::create_dir_all(kb.root().join(project)).unwrap();
            fs::write(kb.root().join(project).join(paths::INDEX_FILE), "x").unwrap();
        }
        link_dir(&originals, &kb.root().join("a").join("inner"));
        link_dir(&originals, &kb.root().join("linked"));

        kb.delete("a").unwrap();
        kb.delete("linked").unwrap();
        kb.delete("missing").unwrap();
        assert!(kb.delete("..").is_err());

        assert!(!kb.root().join("a").exists());
        assert!(fs::symlink_metadata(kb.root().join("linked")).is_err());
        assert!(kb.root().join("b").join(paths::INDEX_FILE).is_file());
        assert!(originals.join("report.txt").is_file());
    }

    #[test]
    fn a_failed_change_writes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let kb = Knowledge::new(dir.path());
        assert!(kb
            .edit_sources("a", |s| s.update("none", true, &[]))
            .is_err());
        kb.edit_sources("a", |s| {
            s.remove("none");
            Ok(())
        })
        .unwrap();
        assert!(!kb.root().exists());
    }
}
