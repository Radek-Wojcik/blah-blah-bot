//! Where the knowledge base lives.

use std::path::{Path, PathBuf};

/// Folder of all knowledge bases, under the local (never roamed or synchronised) data folder.
pub const ROOT_DIR: &str = "knowledge";

/// Request files of worker processes. The dot keeps the name apart from every project id,
/// which starts with a letter or a digit.
pub fn requests_dir(root: &Path) -> PathBuf {
    root.join(".requests")
}

/// Exports of meetings for the indexer.
pub fn exports_dir(root: &Path) -> PathBuf {
    root.join(".exports")
}
