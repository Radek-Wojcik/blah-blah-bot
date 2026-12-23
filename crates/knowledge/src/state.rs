//! The knowledge base service held by the application.

use std::io;
use std::path::{Path, PathBuf};

use crate::paths;

#[derive(Debug)]
pub struct Knowledge {
    root: PathBuf,
}

impl Knowledge {
    /// Nothing is created on disk until a project gets a knowledge base.
    pub fn new(local_data_dir: &Path) -> Self {
        Self {
            root: local_data_dir.join(paths::ROOT_DIR),
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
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
}
