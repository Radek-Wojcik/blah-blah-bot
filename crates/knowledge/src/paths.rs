//! Where the knowledge base lives.

use std::path::{Path, PathBuf};

/// Folder of all knowledge bases, under the local (never roamed or synchronised) data folder.
pub const ROOT_DIR: &str = "knowledge";

/// The list of sources of one project.
pub const SOURCES_FILE: &str = "sources.json";

/// Every recordings folder the application has been seen to use. The dot keeps the name apart
/// from every project id.
pub const RECORDINGS_FILE: &str = ".recordings.json";
/// Every save folder of the meetings used so far.
pub const SAVES_FILE: &str = ".saves.json";

/// The index of one project, written by the worker alone.
pub const INDEX_FILE: &str = "kb.sqlite";

/// The summary of a project, written by the worker alone.
pub const BRIEF_FILE: &str = "brief.md";

/// What the summary held of each meeting, written by the application alone.
pub const BRIEF_MEETINGS_FILE: &str = "brief-meetings.json";

/// The owner's corrections to the summary, written by the application alone.
pub const CORRECTIONS_FILE: &str = "corrections.json";

/// Request files of worker processes. The dot keeps the name apart from every project id,
/// which starts with a letter or a digit.
pub fn requests_dir(root: &Path) -> PathBuf {
    root.join(".requests")
}

/// Exports of meetings for the indexer.
pub fn exports_dir(root: &Path) -> PathBuf {
    root.join(".exports")
}

/// The folder of one project; `None` for anything that is not a project id
/// (`schemas/cycle.schema.json`), so that no id can lead out of `root`.
pub fn project_dir(root: &Path, cycle_id: &str) -> Option<PathBuf> {
    let mut chars = cycle_id.chars();
    let first = chars.next()?.is_ascii_alphanumeric();
    let rest = chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    (first && rest).then(|| root.join(cycle_id))
}

/// The folder of a project whose id differs only in case from that of an earlier one. `~` is
/// part of no project id, and the hex digits say which letters are upper case. Only for an id
/// that [`project_dir`] accepts.
pub(crate) fn case_variant_dir(root: &Path, cycle_id: &str) -> PathBuf {
    let cases: String = cycle_id
        .as_bytes()
        .chunks(4)
        .map(|four| {
            let bits = four.iter().enumerate().fold(0, |bits, (i, c)| {
                bits | u32::from(c.is_ascii_uppercase()) << i
            });
            char::from_digit(bits, 16).unwrap_or('0')
        })
        .collect();
    root.join(format!("{}~{cases}", cycle_id.to_ascii_lowercase()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_project_id_names_a_folder() {
        let root = Path::new("knowledge");
        assert_eq!(project_dir(root, "NOMAD-2_a"), Some(root.join("NOMAD-2_a")));
        for id in ["", ".", "..", ".requests", "a/b", "a\\b", "C:", "-a", "a b"] {
            assert_eq!(project_dir(root, id), None, "{id}");
        }
    }
}
