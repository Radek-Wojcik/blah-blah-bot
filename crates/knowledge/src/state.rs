//! The knowledge base service held by the application.

use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, RwLock, RwLockReadGuard};

use crate::runner::{key, Card, Scans};
use crate::sources::{SourceError, Sources};
use crate::{brief, paths};

/// What the processes that open one index share with its removal.
#[derive(Debug, Default)]
pub struct Project {
    files: RwLock<()>,
    removing: AtomicBool,
    removals: AtomicU64,
}

impl Project {
    /// Held by a process while it works with the index.
    pub fn read(&self) -> RwLockReadGuard<'_, ()> {
        self.files.read().unwrap_or_else(PoisonError::into_inner)
    }

    /// For work that writes into the folder: take it before the first wait, then lock with
    /// [`Project::read_unless_removed`].
    pub fn ticket(&self) -> u64 {
        self.removals.load(Ordering::SeqCst)
    }

    /// [`Project::read`], or `None` when the knowledge base was deleted since `ticket`: what
    /// writes now would bring it back.
    pub fn read_unless_removed(&self, ticket: u64) -> Option<RwLockReadGuard<'_, ()>> {
        let read = self.read();
        (self.ticket() == ticket).then_some(read)
    }

    /// Set while the removal waits: a process holding [`Project::read`] has to stop.
    pub fn removing(&self) -> bool {
        self.removing.load(Ordering::SeqCst)
    }
}

#[derive(Debug)]
pub struct Knowledge {
    root: PathBuf,
    scans: Scans,
    previews: Scans,
    card: Card,
    /// One change of a source list at a time.
    edits: Mutex<()>,
    projects: Mutex<HashMap<String, Arc<Project>>>,
}

impl Knowledge {
    /// Nothing is created on disk until a project gets a knowledge base.
    pub fn new(local_data_dir: &Path) -> Self {
        Self {
            root: local_data_dir.join(paths::ROOT_DIR),
            scans: Scans::default(),
            previews: Scans::default(),
            card: Card::default(),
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

    pub fn previews(&self) -> &Scans {
        &self.previews
    }

    pub fn card(&self) -> &Card {
        &self.card
    }

    /// Replaces the owner's corrections to the summary of a project.
    pub fn save_corrections(&self, cycle_id: &str, text: &str) -> Result<(), SourceError> {
        let dir = self.project_dir(cycle_id)?;
        let project = self.project(cycle_id);
        let ticket = project.ticket();
        let Some(_read) = project.read_unless_removed(ticket) else {
            return Err(SourceError::NotFound);
        };
        let _edit = self.edits.lock().unwrap_or_else(PoisonError::into_inner);
        brief::save(&dir, text)
    }

    /// Two projects (of two repositories) whose ids differ only in case must not share a
    /// folder, which Windows would do: the one that comes second gets a folder of its own.
    pub fn project_dir(&self, cycle_id: &str) -> Result<PathBuf, SourceError> {
        let dir = paths::project_dir(&self.root, cycle_id)
            .ok_or(SourceError::Invalid("this is not a project"))?;
        let apart = paths::case_variant_dir(&self.root, cycle_id);
        if fs::symlink_metadata(&apart).is_ok() {
            return Ok(apart);
        }
        let taken = match fs::read_dir(&self.root) {
            Ok(entries) => entries.flatten().any(|e| {
                e.file_name()
                    .to_str()
                    .is_some_and(|n| n != cycle_id && n.eq_ignore_ascii_case(cycle_id))
            }),
            Err(e) if e.kind() == io::ErrorKind::NotFound => false,
            Err(e) => return Err(e.into()),
        };
        Ok(if taken { apart } else { dir })
    }

    pub fn project(&self, cycle_id: &str) -> Arc<Project> {
        self.projects
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(key(cycle_id))
            .or_default()
            .clone()
    }

    /// Adds `current` to the recordings folders used so far and returns all of them, so that
    /// old recordings stay out of every knowledge base after the folder has been changed.
    pub fn remember_recordings(&self, current: &[PathBuf]) -> Result<Vec<PathBuf>, SourceError> {
        self.remember(paths::RECORDINGS_FILE, current)
    }

    /// Like [`Knowledge::remember_recordings`], for the folders the meetings are saved to.
    pub fn remember_saves(&self, current: &[PathBuf]) -> Result<Vec<PathBuf>, SourceError> {
        self.remember(paths::SAVES_FILE, current)
    }

    fn remember(&self, name: &str, current: &[PathBuf]) -> Result<Vec<PathBuf>, SourceError> {
        let _edit = self.edits.lock().unwrap_or_else(PoisonError::into_inner);
        let file = self.root.join(name);
        let mut known: Vec<PathBuf> = match fs::read(&file) {
            Ok(text) => serde_json::from_slice(&text).map_err(|_| SourceError::Corrupt)?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err(e.into()),
        };
        let before = known.len();
        for folder in current {
            if !known.contains(folder) {
                known.push(folder.clone());
            }
        }
        if known.len() != before {
            fs::create_dir_all(&self.root)?;
            let text = serde_json::to_vec(&known).map_err(|_| SourceError::Corrupt)?;
            let temporary = file.with_extension("tmp");
            fs::write(&temporary, text)?;
            fs::rename(&temporary, &file)?;
        }
        Ok(known)
    }

    pub fn sources(&self, cycle_id: &str) -> Result<Sources, SourceError> {
        Sources::load(&self.project_dir(cycle_id)?)
    }

    /// Changes the source list; nothing is written when `change` fails or changes nothing.
    /// Refused while a scan of the project runs, and after a deletion that came in between.
    pub fn edit_sources(
        &self,
        cycle_id: &str,
        change: impl FnOnce(&mut Sources) -> Result<(), SourceError>,
    ) -> Result<Sources, SourceError> {
        let dir = self.project_dir(cycle_id)?;
        let project = self.project(cycle_id);
        let ticket = project.ticket();
        // Held to the end, so that no scan starts from a list that is being changed.
        let _slot = self.scans.begin(cycle_id).ok_or(SourceError::Busy)?;
        let Some(_read) = project.read_unless_removed(ticket) else {
            return Err(SourceError::NotFound);
        };
        let _edit = self.edits.lock().unwrap_or_else(PoisonError::into_inner);
        let before = Sources::load(&dir)?;
        let mut sources = before.clone();
        change(&mut sources)?;
        if sources != before {
            sources.save(&dir)?;
        }
        if sources.narrowed_from(&before) {
            brief::forget(&dir)?;
        }
        Ok(sources)
    }

    /// Removes the summary when a source or a file has been taken out of it since `before`:
    /// a scan that started earlier has just written it from the old list.
    pub fn forget_brief_if_narrowed(
        &self,
        cycle_id: &str,
        before: &Sources,
    ) -> Result<(), SourceError> {
        let dir = self.project_dir(cycle_id)?;
        let _edit = self.edits.lock().unwrap_or_else(PoisonError::into_inner);
        if Sources::load(&dir)?.narrowed_from(before) {
            brief::forget(&dir)?;
        }
        Ok(())
    }

    /// Stops the scan of the project and removes its knowledge base: the index, the summary
    /// and the source list. Only what is inside its folder under `knowledge/` is removed; a
    /// link is removed itself and never followed.
    pub fn delete(&self, cycle_id: &str) -> Result<(), SourceError> {
        let dir = self.project_dir(cycle_id)?;
        let _slot = self.scans.stop_and_claim(cycle_id);
        let project = self.project(cycle_id);
        project.removing.store(true, Ordering::SeqCst);
        let _write = project
            .files
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        // Those that waited for the lock find nothing left to open.
        project.removing.store(false, Ordering::SeqCst);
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
        // Under the write lock: whoever waited for it sees that the base is gone.
        project.removals.fetch_add(1, Ordering::SeqCst);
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
    fn ids_that_differ_only_in_case_keep_their_own_folders() {
        let dir = tempfile::tempdir().unwrap();
        let kb = Knowledge::new(dir.path());
        kb.save_corrections("Nomad", "first").unwrap();
        // Nothing of the second is there yet, so deleting it removes nothing.
        kb.delete("nomad").unwrap();
        let first = kb.project_dir("Nomad").unwrap();
        assert_eq!(brief::corrections(&first).unwrap(), "first");

        kb.save_corrections("nomad", "second").unwrap();
        kb.save_corrections("NOMAD", "third").unwrap();
        let read = |id| brief::corrections(&kb.project_dir(id).unwrap()).unwrap();
        assert_eq!(
            ["Nomad", "nomad", "NOMAD"].map(read),
            ["first", "second", "third"]
        );
        kb.delete("Nomad").unwrap();
        assert_eq!(
            ["Nomad", "nomad", "NOMAD"].map(read),
            ["", "second", "third"]
        );
        kb.delete("nomad").unwrap();
        assert_eq!(read("NOMAD"), "third");
    }

    #[test]
    fn deleting_tells_a_reader_to_stop_instead_of_waiting_for_it() {
        let dir = tempfile::tempdir().unwrap();
        let kb = Knowledge::new(dir.path());
        let project = kb.project("Nomad");
        assert!(Arc::ptr_eq(&project, &kb.project("nomad")));
        let reading = project.read();
        std::thread::scope(|scope| {
            let delete = scope.spawn(|| kb.delete("nomad"));
            let started = std::time::Instant::now();
            while !project.removing() {
                assert!(started.elapsed() < std::time::Duration::from_secs(10));
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            drop(reading);
            delete.join().unwrap().unwrap();
        });
        assert!(!project.removing());
    }

    #[test]
    fn work_that_waited_for_a_deletion_does_not_bring_the_base_back() {
        let dir = tempfile::tempdir().unwrap();
        let kb = Knowledge::new(dir.path());
        kb.save_corrections("a", "text").unwrap();
        let project = kb.project("a");
        let ticket = project.ticket();
        kb.delete("a").unwrap();
        assert!(project.read_unless_removed(ticket).is_none());
        assert!(project.read_unless_removed(project.ticket()).is_some());
    }

    #[test]
    fn taking_something_out_of_the_sources_removes_the_summary() {
        let dir = tempfile::tempdir().unwrap();
        let kb = Knowledge::new(dir.path());
        let files = dir.path().join("files");
        fs::create_dir_all(&files).unwrap();
        let protected = crate::sources::Protected::default();
        let listed = kb
            .edit_sources("a", |s| {
                s.add(&files, crate::sources::SourceKind::Folder, &protected)
            })
            .unwrap();
        let id = listed.sources[0].id.clone();
        let summary = kb.project_dir("a").unwrap().join(paths::BRIEF_FILE);
        let write = || fs::write(&summary, "Goal").unwrap();

        let exclude = ["old".to_string()];
        for (index_only, exclude) in [(true, &[][..]), (false, &exclude[..])] {
            kb.edit_sources("a", |s| s.update(&id, false, &[])).unwrap();
            write();
            kb.forget_brief_if_narrowed("a", &listed).unwrap();
            assert!(summary.is_file());
            kb.edit_sources("a", |s| s.update(&id, index_only, exclude))
                .unwrap();
            assert!(!summary.exists());
            write();
            kb.forget_brief_if_narrowed("a", &listed).unwrap();
            assert!(!summary.exists());
        }
        write();
        kb.edit_sources("a", |s| {
            s.remove(&id);
            Ok(())
        })
        .unwrap();
        assert!(!summary.exists());
    }

    #[test]
    fn earlier_recordings_folders_are_remembered() {
        let dir = tempfile::tempdir().unwrap();
        let kb = Knowledge::new(dir.path());
        let (old, new) = (PathBuf::from("old"), PathBuf::from("new"));
        kb.remember_recordings(std::slice::from_ref(&old)).unwrap();
        let again = Knowledge::new(dir.path());
        assert_eq!(
            again
                .remember_recordings(std::slice::from_ref(&new))
                .unwrap(),
            [old, new]
        );
        fs::write(kb.root().join(paths::RECORDINGS_FILE), "{").unwrap();
        assert_eq!(kb.remember_recordings(&[]), Err(SourceError::Corrupt));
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

    #[test]
    fn the_sources_cannot_change_while_a_scan_runs() {
        let dir = tempfile::tempdir().unwrap();
        let kb = Knowledge::new(dir.path());
        let scan = kb.scans().begin("a").unwrap();
        let add = |s: &mut Sources| {
            s.add(
                dir.path(),
                crate::sources::SourceKind::Folder,
                &crate::sources::Protected::default(),
            )
        };
        assert_eq!(kb.edit_sources("a", add), Err(SourceError::Busy));
        assert!(!kb.root().exists());
        drop(scan);
        kb.edit_sources("a", add).unwrap();
        // The claim of the change itself is released.
        assert!(kb.scans().begin("a").is_some());
    }
}
