//! The list of folders and files of a project (`sources.json`,
//! `schemas/knowledge-sources.schema.json`), and the rules for what may be a source.
//!
//! No error here holds a path or the content of a file.

use std::fs;
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::paths::SOURCES_FILE;

const VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceKind {
    Folder,
    File,
}

impl SourceKind {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "folder" => Some(Self::Folder),
            "file" => Some(Self::File),
            _ => None,
        }
    }
}

/// One source, as stored and as handed to the worker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Source {
    pub id: String,
    pub path: String,
    pub kind: SourceKind,
    /// Searched, but left out of the project summary.
    pub index_only: bool,
    /// Files and folders left out: paths relative to the source, with `/` between the parts.
    pub exclude: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SourceError {
    /// The path or the exclusion is not acceptable; the text says why.
    Invalid(&'static str),
    /// A stored source that a worker must not be given any more.
    Unusable {
        id: String,
        why: &'static str,
    },
    Duplicate,
    NotFound,
    /// `sources.json` was written by a newer application.
    Newer,
    Corrupt,
    Io(io::ErrorKind),
}

impl From<io::Error> for SourceError {
    fn from(e: io::Error) -> Self {
        Self::Io(e.kind())
    }
}

impl std::fmt::Display for SourceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Invalid(why) => f.write_str(why),
            Self::Unusable { id, why } => write!(f, "source {id} cannot be used any more: {why}"),
            Self::Duplicate => f.write_str("this source is already added"),
            Self::NotFound => f.write_str("no such source"),
            Self::Newer => f.write_str("the source list was written by a newer version"),
            Self::Corrupt => f.write_str("the source list of this project cannot be read"),
            Self::Io(kind) => write!(f, "the source list could not be accessed: {kind}"),
        }
    }
}

impl std::error::Error for SourceError {}

/// Folders that sources are kept apart from.
#[derive(Debug, Clone, Default)]
pub struct Protected {
    /// The Windows folder and application data: a source may be neither inside one nor
    /// around one.
    pub refused: Vec<PathBuf>,
    /// The recordings folder: a source may not be inside it, and a source around it (often
    /// the whole documents folder) leaves it out.
    pub left_out: Vec<PathBuf>,
}

/// The parts of a path, for comparing: without the verbatim prefix and, on Windows, without
/// regard to case.
fn parts(path: &Path) -> Vec<String> {
    plain(path)
        .components()
        .map(|c| {
            let part = c.as_os_str().to_string_lossy();
            if cfg!(windows) {
                part.to_lowercase()
            } else {
                part.into_owned()
            }
        })
        .collect()
}

fn inside(path: &Path, folder: &Path) -> bool {
    parts(path).starts_with(&parts(folder))
}

/// `\\?\C:\x` as `C:\x`.
fn plain(path: &Path) -> PathBuf {
    match path.to_str().and_then(|s| s.strip_prefix(r"\\?\")) {
        Some(rest) if rest.as_bytes().get(1) == Some(&b':') => PathBuf::from(rest),
        _ => path.to_path_buf(),
    }
}

fn resolved(path: &Path) -> PathBuf {
    fs::canonicalize(path).map_or_else(|_| path.to_path_buf(), |p| plain(&p))
}

fn on_local_disk(path: &Path) -> bool {
    #[cfg(windows)]
    {
        use std::path::Prefix;
        matches!(
            path.components().next(),
            Some(Component::Prefix(p))
                if matches!(p.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
        ) && path.has_root()
    }
    #[cfg(not(windows))]
    {
        path.is_absolute()
    }
}

/// Checks a path the owner chose and returns it with every link above it resolved.
pub fn check_path(
    path: &Path,
    kind: SourceKind,
    protected: &Protected,
) -> Result<PathBuf, SourceError> {
    let invalid = |why| Err(SourceError::Invalid(why));
    if !on_local_disk(path) || path.components().any(|c| c == Component::ParentDir) {
        return invalid("choose a full path on a disk of this computer");
    }
    let Ok(meta) = fs::symlink_metadata(path) else {
        return invalid("this folder or file cannot be opened");
    };
    // True for junctions as well.
    if meta.file_type().is_symlink() {
        return invalid("links and junctions are not followed; choose the real folder or file");
    }
    match kind {
        SourceKind::Folder if !meta.is_dir() => return invalid("this is not a folder"),
        SourceKind::File if !meta.is_file() => return invalid("this is not a file"),
        _ => {}
    }
    // A mapped network drive resolves to a network path.
    let real = plain(&fs::canonicalize(path).map_err(SourceError::from)?);
    if !on_local_disk(&real) {
        return invalid("network locations cannot be used");
    }
    if real.parent().is_none() {
        return invalid("a whole drive cannot be a source; choose a folder");
    }
    for folder in &protected.refused {
        let folder = resolved(folder);
        if inside(&real, &folder) || inside(&folder, &real) {
            return invalid("Windows and application data folders cannot be used");
        }
    }
    if protected
        .left_out
        .iter()
        .any(|folder| inside(&real, &resolved(folder)))
    {
        return invalid("the recordings folder cannot be a source");
    }
    Ok(real)
}

/// Brings the exclusions to their stored form.
fn exclusions(entries: &[String]) -> Result<Vec<String>, SourceError> {
    let mut out: Vec<String> = Vec::new();
    for entry in entries {
        let entry = entry.trim().replace('\\', "/");
        let entry = entry.trim_end_matches('/');
        if entry.is_empty() {
            continue;
        }
        if entry
            .split('/')
            .any(|part| matches!(part, "" | "." | "..") || part.contains(':'))
        {
            return Err(SourceError::Invalid(
                "an exclusion is a file or folder inside the source",
            ));
        }
        if !out.iter().any(|e| e == entry) {
            out.push(entry.to_string());
        }
    }
    Ok(out)
}

/// Excludes `folder` from a source that is around it.
fn leave_out(source: &mut Source, folder: &Path) {
    let path = Path::new(&source.path);
    if !inside(folder, path) {
        return;
    }
    let relative: Vec<String> = plain(folder)
        .components()
        .skip(parts(path).len())
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    let relative = relative.join("/");
    if !relative.is_empty() && !source.exclude.contains(&relative) {
        source.exclude.push(relative);
    }
}

/// Whether a folder holds meetings the application wrote: `<folder>/<date>/report.md`.
fn holds_meetings(folder: &Path) -> bool {
    fs::read_dir(folder).is_ok_and(|entries| {
        entries.flatten().any(|e| {
            ["report.md", "transcript.md"]
                .iter()
                .any(|name| e.path().join(name).is_file())
        })
    })
}

/// Leaves out of the sources around an export folder the meetings written there. They are
/// copies of drafts, which nobody approved and which outlive a deleted meeting. Only the
/// folders that hold meetings are left out: the owner's own documents there stay.
pub fn leave_out_exports(sources: &mut [Source], exports: &[PathBuf]) {
    for export in exports {
        let Ok(entries) = fs::read_dir(resolved(export)) else {
            continue;
        };
        for folder in entries.flatten().map(|e| e.path()) {
            if holds_meetings(&folder) {
                for source in sources.iter_mut() {
                    leave_out(source, &folder);
                }
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Sources {
    version: u32,
    pub sources: Vec<Source>,
}

impl Default for Sources {
    fn default() -> Self {
        Self {
            version: VERSION,
            sources: Vec::new(),
        }
    }
}

/// A new id; never reused, because the index knows passages by it.
fn new_id() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    format!("s{millis:x}-{}", NEXT.fetch_add(1, Ordering::Relaxed))
}

impl Sources {
    /// The list of the project in `dir`; empty while there is none. A list that cannot be
    /// read is an error, so that it is never overwritten.
    pub fn load(dir: &Path) -> Result<Self, SourceError> {
        let text = match fs::read(dir.join(SOURCES_FILE)) {
            Ok(text) => text,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(e.into()),
        };
        let doc: serde_json::Value =
            serde_json::from_slice(&text).map_err(|_| SourceError::Corrupt)?;
        match doc.get("version").and_then(serde_json::Value::as_u64) {
            Some(v) if v == u64::from(VERSION) => {}
            Some(v) if v > u64::from(VERSION) => return Err(SourceError::Newer),
            _ => return Err(SourceError::Corrupt),
        }
        serde_json::from_value(doc).map_err(|_| SourceError::Corrupt)
    }

    /// Replaces the list atomically.
    pub fn save(&self, dir: &Path) -> Result<(), SourceError> {
        fs::create_dir_all(dir)?;
        let text = serde_json::to_vec_pretty(self).map_err(|_| SourceError::Corrupt)?;
        let temporary = dir.join(format!("{SOURCES_FILE}.tmp"));
        let written = fs::File::create(&temporary)
            .and_then(|mut f| f.write_all(&text).and_then(|()| f.sync_all()))
            .and_then(|()| fs::rename(&temporary, dir.join(SOURCES_FILE)));
        if written.is_err() {
            let _ = fs::remove_file(&temporary);
        }
        Ok(written?)
    }

    pub fn add(
        &mut self,
        path: &Path,
        kind: SourceKind,
        protected: &Protected,
    ) -> Result<(), SourceError> {
        let real = check_path(path, kind, protected)?;
        if self
            .sources
            .iter()
            .any(|s| parts(Path::new(&s.path)) == parts(&real))
        {
            return Err(SourceError::Duplicate);
        }
        let path = real
            .to_str()
            .ok_or(SourceError::Invalid("the name of this path cannot be read"))?;
        self.sources.push(Source {
            id: new_id(),
            path: path.to_string(),
            kind,
            index_only: false,
            exclude: Vec::new(),
        });
        Ok(())
    }

    /// Whether something that `before` let into the summary is not let in any more.
    pub fn narrowed_from(&self, before: &Self) -> bool {
        before.sources.iter().any(|old| {
            self.sources
                .iter()
                .find(|s| s.id == old.id)
                .is_none_or(|new| {
                    (new.index_only && !old.index_only)
                        || new.exclude.iter().any(|e| !old.exclude.contains(e))
                })
        })
    }

    pub fn remove(&mut self, id: &str) {
        self.sources.retain(|s| s.id != id);
    }

    pub fn update(
        &mut self,
        id: &str,
        index_only: bool,
        exclude: &[String],
    ) -> Result<(), SourceError> {
        let exclude = exclusions(exclude)?;
        let source = self
            .sources
            .iter_mut()
            .find(|s| s.id == id)
            .ok_or(SourceError::NotFound)?;
        source.index_only = index_only;
        source.exclude = exclude;
        Ok(())
    }

    /// The sources for a worker request, checked again: a folder may have become a link, or
    /// the recordings folder may have moved. A source that cannot be reached stays in the
    /// list, so that its part of the index is kept.
    pub fn for_request(&self, protected: &Protected) -> Result<Vec<Source>, SourceError> {
        let mut out = Vec::with_capacity(self.sources.len());
        for source in &self.sources {
            let mut source = source.clone();
            let path = PathBuf::from(&source.path);
            // A disconnected drive fails in more ways than "not found".
            if fs::symlink_metadata(&path).is_ok() {
                let unusable = |why| SourceError::Unusable {
                    id: source.id.clone(),
                    why,
                };
                let real = check_path(&path, source.kind, protected).map_err(|e| match e {
                    SourceError::Invalid(why) => unusable(why),
                    other => other,
                })?;
                if parts(&real) != parts(&path) {
                    return Err(unusable(
                        "it now leads elsewhere; remove it and add it again",
                    ));
                }
            }
            for folder in &protected.left_out {
                leave_out(&mut source, &resolved(folder));
            }
            out.push(source);
        }
        Ok(out)
    }
}

/// A directory link that needs no special rights, for the tests of this crate.
#[cfg(test)]
pub(crate) fn link_dir(target: &Path, link: &Path) {
    #[cfg(windows)]
    {
        let done = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .output()
            .unwrap();
        assert!(done.status.success());
    }
    #[cfg(not(windows))]
    std::os::unix::fs::symlink(target, link).unwrap();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(dir: &Path, name: &str) -> PathBuf {
        let path = dir.join(name);
        fs::create_dir_all(&path).unwrap();
        resolved(&path)
    }

    fn refused_reason(path: &Path, kind: SourceKind, protected: &Protected) -> bool {
        matches!(
            check_path(path, kind, protected),
            Err(SourceError::Invalid(_))
        )
    }

    #[test]
    fn a_list_is_saved_loaded_and_changed() {
        let dir = tempfile::tempdir().unwrap();
        let docs = folder(dir.path(), "docs");
        let project = dir.path().join("kb");
        let none = Protected::default();

        let mut list = Sources::load(&project).unwrap();
        assert!(list.sources.is_empty());
        list.add(&docs, SourceKind::Folder, &none).unwrap();
        assert_eq!(
            list.add(&docs, SourceKind::Folder, &none),
            Err(SourceError::Duplicate)
        );
        let id = list.sources[0].id.clone();
        list.update(
            &id,
            true,
            &[" old\\drafts/ ".into(), "old/drafts".into(), "".into()],
        )
        .unwrap();
        list.save(&project).unwrap();
        list.save(&project).unwrap();

        let mut loaded = Sources::load(&project).unwrap();
        assert_eq!(loaded, list);
        assert!(loaded.sources[0].index_only);
        assert_eq!(loaded.sources[0].exclude, ["old/drafts"]);
        assert!(!project.join("sources.json.tmp").exists());
        for bad in ["../x", "C:/x", "/x", "a//b"] {
            assert!(loaded.update(&id, false, &[bad.into()]).is_err(), "{bad}");
        }
        assert_eq!(
            loaded.update("other", false, &[]),
            Err(SourceError::NotFound)
        );
        loaded.remove(&id);
        assert!(loaded.sources.is_empty());
    }

    #[test]
    fn an_unreadable_or_newer_list_is_an_error_and_not_an_empty_one() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(SOURCES_FILE);
        fs::write(&file, r#"{"version":2,"sources":[],"more":1}"#).unwrap();
        assert_eq!(Sources::load(dir.path()), Err(SourceError::Newer));
        fs::write(&file, "{").unwrap();
        assert_eq!(Sources::load(dir.path()), Err(SourceError::Corrupt));
    }

    #[test]
    fn drives_relative_paths_and_protected_folders_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let system = folder(dir.path(), "home/appdata");
        let recordings = folder(dir.path(), "docs/bot/recordings");
        let inner = folder(dir.path(), "home/appdata/inner");
        let meeting = folder(dir.path(), "docs/bot/recordings/one");
        let file = dir.path().join("note.txt");
        fs::write(&file, "x").unwrap();
        let protected = Protected {
            refused: vec![system.clone()],
            left_out: vec![recordings.clone()],
        };
        let drive: PathBuf = system.components().take(2).collect();

        for path in [
            drive.as_path(),
            Path::new("relative"),
            &system,
            &inner,
            system.parent().unwrap(),
            &recordings,
            &meeting,
            &file,
            &dir.path().join("missing"),
        ] {
            assert!(
                refused_reason(path, SourceKind::Folder, &protected),
                "{}",
                path.display()
            );
        }
        #[cfg(windows)]
        assert!(refused_reason(
            Path::new(r"\\server\share\docs"),
            SourceKind::Folder,
            &protected
        ));
        check_path(&file, SourceKind::File, &protected).unwrap();
    }

    #[test]
    fn a_folder_around_the_recordings_leaves_them_out() {
        let dir = tempfile::tempdir().unwrap();
        let docs = folder(dir.path(), "docs");
        let protected = Protected {
            refused: Vec::new(),
            left_out: vec![folder(dir.path(), "docs/Bot/recordings")],
        };
        let mut list = Sources::default();
        list.add(&docs, SourceKind::Folder, &protected).unwrap();
        let request = list.for_request(&protected).unwrap();
        assert_eq!(request[0].exclude, ["Bot/recordings"]);
        assert!(list.sources[0].exclude.is_empty());
    }

    #[test]
    fn a_link_is_refused_also_when_a_source_turns_into_one() {
        let dir = tempfile::tempdir().unwrap();
        let docs = folder(dir.path(), "docs");
        let other = folder(dir.path(), "other");
        let none = Protected::default();
        let link = dir.path().join("link");
        link_dir(&other, &link);
        assert!(refused_reason(&link, SourceKind::Folder, &none));

        let mut list = Sources::default();
        list.add(&docs, SourceKind::Folder, &none).unwrap();
        fs::remove_dir(&docs).unwrap();
        // Not reachable: it stays in the request, so its index is kept.
        assert_eq!(list.for_request(&none).unwrap().len(), 1);
        link_dir(&other, &docs);
        let id = list.sources[0].id.clone();
        assert!(matches!(
            list.for_request(&none),
            Err(SourceError::Unusable { id: failed, .. }) if failed == id
        ));
    }

    #[test]
    fn exported_meetings_are_left_out_of_a_source_around_them() {
        let dir = tempfile::tempdir().unwrap();
        let root = plain(&fs::canonicalize(dir.path()).unwrap());
        let notes = root.join("Documents").join("notes");
        for file in ["NOMAD/2026-12-01/report.md", "own/plan.md"] {
            let file = notes.join(file);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, "x").unwrap();
        }
        let source = |path: &Path| Source {
            id: "s1".into(),
            path: path.to_str().unwrap().into(),
            kind: SourceKind::Folder,
            index_only: false,
            exclude: Vec::new(),
        };
        let mut sources = [
            source(&root.join("Documents")),
            source(&notes),
            source(&notes.join("own")),
        ];
        leave_out_exports(&mut sources, &[notes.clone(), root.join("missing")]);
        assert_eq!(sources[0].exclude, ["notes/NOMAD"]);
        assert_eq!(sources[1].exclude, ["NOMAD"]);
        assert!(sources[2].exclude.is_empty());
    }
}
