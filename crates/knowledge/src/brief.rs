//! The summary of a project and the owner's corrections to it.
//!
//! The worker writes the summary (`brief.md`); the corrections are a file of their own that no
//! scan touches and that survives a rebuild of the index:
//! `{ "version": 1, "corrections": "<plain text>" }`.

use std::fs;
use std::io;
use std::path::Path;

use serde::{Deserialize, Serialize};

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
