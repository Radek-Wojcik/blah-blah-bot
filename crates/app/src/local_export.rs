//! Local Markdown export of meeting reports, transcripts and key screenshots.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Write as _;
use std::path::{Component, Path, PathBuf, Prefix};

use knowledge::sources::{Protected, SourceKind};
use queue::draft::DraftFiles;
use queue::transcript::{excluded_at, TranscriptError, TranscriptFiles};
use store::Store;

use crate::draft_commands;
use crate::ipc::{IpcError, IpcResult};
use crate::platform;
use crate::processing_commands::meeting_dir;
use crate::settings::{CycleRepoSetting, Settings};
use crate::state::AppState;

/// Default local save directory under `Documents\Blah Blah Bot\notes` (falling back to the
/// data directory when no user profile folder is available).
///
/// With `BBB_DATA_DIR` set (end-to-end runs and tests) the notes stay next to the data, never
/// in the real Documents folder of the user.
pub fn default_local_save_dir(data_dir: &Path) -> PathBuf {
    if std::env::var_os("BBB_DATA_DIR").is_some_and(|v| !v.is_empty()) {
        return data_dir.join("notes");
    }
    let home = platform::home_dir();
    #[cfg(not(windows))]
    if let Some(home) = &home {
        return notes_in(&platform::documents_dir(home));
    }
    default_local_save_dir_with(home.as_deref().map(Path::as_os_str), data_dir)
}

fn notes_in(documents: &Path) -> PathBuf {
    documents.join("Blah Blah Bot").join("notes")
}

pub fn default_local_save_dir_with(
    user_profile: Option<&std::ffi::OsStr>,
    data_dir: &Path,
) -> PathBuf {
    if let Some(home) = user_profile.filter(|s| !s.is_empty()) {
        return notes_in(&Path::new(home).join("Documents"));
    }
    if let Some(parent) = data_dir.parent() {
        parent.join("notes")
    } else {
        data_dir.join("notes")
    }
}

/// Format a Unix timestamp in milliseconds as `YYYY-MM-DD` (UTC).
pub fn format_iso_date(unix_ms: i64) -> String {
    let secs = (unix_ms.max(0) / 1000) as u64;
    let id = crate::recording::meeting_id(secs * 1000);
    format!("{}-{}-{}", &id[0..4], &id[4..6], &id[6..8])
}

fn format_timestamp(ms: u64) -> String {
    let total_secs = ms / 1000;
    let mins = total_secs / 60;
    let secs = total_secs % 60;
    format!("{mins:02}:{secs:02}")
}

/// Render a meeting's transcript as standalone Markdown.
pub fn render_transcript_markdown(
    store: &Store,
    meeting_id: &str,
    meeting_dir: &Path,
    title: &str,
    date: &str,
) -> String {
    let mut out = format!("# Transcript — {title} ({date})\n\n");
    let files = TranscriptFiles::new(meeting_dir);
    let Ok(mut view) = files.view() else {
        out.push_str("_Transcript is not available for this meeting yet._\n");
        return out;
    };
    if let (Ok(voices), Ok(participants)) = (
        store.list_meeting_voices(meeting_id),
        store.list_participants(),
    ) {
        let names = queue::voices::speaker_names(&voices, &participants);
        queue::voices::apply_names(&mut view, &voices, &names);
    }
    let speaker_labels: std::collections::HashMap<String, String> = view
        .speakers
        .iter()
        .map(|s| (s.id.clone(), s.label.clone()))
        .collect();

    let active_segments: Vec<_> = view.segments.iter().filter(|s| !s.excluded).collect();
    if active_segments.is_empty() {
        out.push_str("_No transcript segments._\n");
        return out;
    }
    for seg in active_segments {
        let speaker = speaker_labels
            .get(&seg.speaker)
            .map(String::as_str)
            .unwrap_or(&seg.speaker);
        let ts = format_timestamp(seg.start_ms);
        out.push_str(&format!("- **[{ts}] {speaker}:** {}\n", seg.text.trim()));
    }
    out
}

/// Read `key_screenshots` from `<meeting_dir>/work/draft.json` if present.
fn read_key_screenshots(meeting_dir: &Path) -> Vec<String> {
    let Ok(bytes) = fs::read(meeting_dir.join("work").join("draft.json")) else {
        return Vec::new();
    };
    let Ok(val) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return Vec::new();
    };
    val.get("key_screenshots")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|item| item.as_str().map(str::trim))
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn is_allowed_image_ext(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| {
        matches!(
            e.to_ascii_lowercase().as_str(),
            "png" | "jpg" | "jpeg" | "webp"
        )
    })
}

fn safe_rel_image_path(rel: &str) -> Option<&str> {
    let trimmed = rel.trim();
    if trimmed.is_empty()
        || trimmed.contains('\0')
        || trimmed.contains(':')
        || trimmed.starts_with('/')
        || trimmed.starts_with('\\')
        || trimmed.split(['/', '\\']).any(|seg| seg == "..")
    {
        return None;
    }
    let path = Path::new(trimmed);
    if path.is_absolute() || !is_allowed_image_ext(path) {
        return None;
    }
    let mut has_normal = false;
    for comp in path.components() {
        match comp {
            Component::Normal(_) => has_normal = true,
            Component::Prefix(_) | Component::RootDir | Component::ParentDir => return None,
            Component::CurDir => {}
        }
    }
    has_normal.then_some(trimmed)
}

fn validate_safe_path_segment(label: &str, value: &str) -> IpcResult<String> {
    let trimmed = value.trim();
    if trimmed.is_empty()
        || trimmed.starts_with('.')
        || trimmed.ends_with('.')
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains(':')
        || trimmed.contains("..")
        || trimmed
            .chars()
            .any(|c| c.is_control() || matches!(c, '\0' | '<' | '>' | '"' | '|' | '?' | '*'))
    {
        return Err(IpcError::new(
            "invalid",
            format!("unsafe {label} path segment"),
        ));
    }
    let stem = trimmed.split('.').next().unwrap_or(trimmed);
    let is_reserved = matches!(
        stem.to_ascii_uppercase().as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    );
    if is_reserved {
        return Err(IpcError::new(
            "invalid",
            format!("reserved {label} path segment"),
        ));
    }
    let mut comps = Path::new(trimmed).components();
    match (comps.next(), comps.next()) {
        (Some(Component::Normal(_)), None) => Ok(trimmed.to_string()),
        _ => Err(IpcError::new(
            "invalid",
            format!("unsafe {label} path segment"),
        )),
    }
}

/// Copies the files of an approved snapshot into `<folder>/approved/<meeting id>/`, where
/// `folder` is the local folder the user chose for the project. Nothing that exists is ever
/// written over: when a file there differs (edited by hand, or an earlier approval) the copy
/// goes to `<meeting id>-2`, `-3`, and so on. Returns the folder of the copy.
pub(crate) fn copy_approved(
    snapshot: &Path,
    folder: &str,
    meeting_id: &str,
    protected: &Protected,
) -> IpcResult<PathBuf> {
    let base = approved_copy_base(Path::new(folder.trim()), protected)?;
    let id = validate_safe_path_segment("meeting", meeting_id)?;
    let files = publishers::flow::list_files(snapshot)?;
    let approved = base.join("approved");
    real_folder(&approved)?;
    let mut n = 1u32;
    let target = loop {
        let name = if n == 1 {
            id.clone()
        } else {
            format!("{id}-{n}")
        };
        let target = approved.join(name);
        if free_for(snapshot, &target, &files)? {
            break target;
        }
        n += 1;
    };
    real_folder(&target)?;
    for rel in &files {
        let dest = target.join(rel);
        if dest.exists() {
            continue;
        }
        if let Some(parent) = dest.parent() {
            real_folder(parent)?;
        }
        let bytes = fs::read(snapshot.join(rel))?;
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&dest)?
            .write_all(&bytes)?;
    }
    Ok(target)
}

/// The chosen folder, resolved and created when it is not there yet. Refused: anything that is
/// not a full path on a local disk (also behind a link), `..`, a link, application and Windows
/// folders (also through a parent that is a link) and the recordings folder. Nothing on the
/// path is opened or created before it is known to stay on this computer.
fn approved_copy_base(folder: &Path, protected: &Protected) -> IpcResult<PathBuf> {
    let refused = |why: String| IpcError::new("invalid", why);
    local_and_unprotected(folder, protected)?;
    fs::create_dir_all(folder)?;
    knowledge::sources::check_path(folder, SourceKind::Folder, protected)
        .map_err(|e| refused(e.to_string()))
}

/// Refuses a `folder` that is not on a disk of this computer all the way, or that is in an
/// application, Windows or recordings folder. Nothing is opened or created.
fn local_and_unprotected(folder: &Path, protected: &Protected) -> IpcResult<()> {
    let refused = |why: String| IpcError::new("invalid", why);
    let unlinked = local_target(folder, 0).ok_or_else(|| {
        refused("choose a full path on a disk of this computer (not a network location)".into())
    })?;
    // Checked before anything is created: where the folder would really be.
    let mut existing = unlinked.as_path();
    while !existing.exists() {
        existing = existing
            .parent()
            .ok_or_else(|| refused("this disk cannot be opened".into()))?;
    }
    let would_be = fs::canonicalize(existing)?.join(
        unlinked
            .strip_prefix(existing)
            .map_err(|_| refused("this folder cannot be used".into()))?,
    );
    let lower = |p: &Path| {
        let p = p.to_string_lossy().to_lowercase();
        PathBuf::from(p.strip_prefix(r"\\?\").unwrap_or(&p))
    };
    let real = lower(&would_be);
    let around = protected
        .refused
        .iter()
        .chain(&protected.left_out)
        .map(|p| lower(&fs::canonicalize(p).unwrap_or_else(|_| p.clone())));
    for folder in around {
        if real.starts_with(&folder) {
            return Err(refused(format!(
                "application, {} and recordings folders cannot be used",
                platform::SYSTEM_LABEL
            )));
        }
    }
    Ok(())
}

/// Refuses a save folder that exports may not be written to: a network or relative path, a
/// link, or a folder inside application, Windows or recordings folders. A drive or a folder
/// around those is fine, as exports only add their own folders. The default folder is the
/// application's own choice and is taken as it is (with `BBB_DATA_DIR` it lies in the data
/// folder). Nothing is created.
fn check_export_base(base: &Path, data_dir: &Path, protected: &Protected) -> IpcResult<()> {
    if base == default_local_save_dir(data_dir) {
        return Ok(());
    }
    local_and_unprotected(base, protected)
        .and_then(|()| refuse_link(base))
        .map_err(|e| unusable_save_folder(&e))
}

/// Why the configured `folder` cannot take exports; `None` when it can, or none is set.
fn folder_problem(folder: &str, data_dir: &Path, protected: &Protected) -> Option<String> {
    let folder = folder.trim();
    if folder.is_empty() {
        return None;
    }
    check_export_base(Path::new(folder), data_dir, protected)
        .err()
        .map(|e| e.message)
}

/// Refuses to save a new export folder that exports would refuse. An unchanged one is left, so
/// that it does not block saving anything else.
pub(crate) fn refuse_new_save_folder(
    before: &str,
    after: &str,
    data_dir: &Path,
    protected: &Protected,
) -> IpcResult<()> {
    if before.trim() == after.trim() {
        return Ok(());
    }
    match folder_problem(after, data_dir, protected) {
        Some(why) => Err(IpcError::new("invalid", why)),
        None => Ok(()),
    }
}

/// [`folder_problem`] with the folders of this installation.
pub(crate) fn save_folder_problem(state: &AppState, folder: &str) -> IpcResult<Option<String>> {
    Ok(folder_problem(
        folder,
        state.data_dir(),
        &export_protected(state)?,
    ))
}

fn unusable_save_folder(e: &IpcError) -> IpcError {
    IpcError::new(
        e.code,
        format!("the meeting cannot be exported there: {}", e.message),
    )
}

/// An export never writes through a link put in place of one of its files.
fn refuse_link(file: &Path) -> IpcResult<()> {
    if fs::symlink_metadata(file).is_ok_and(|m| m.file_type().is_symlink()) {
        return Err(IpcError::new(
            "invalid",
            "links and junctions are not followed in the local folder",
        ));
    }
    Ok(())
}

/// The file in an export folder that names the meeting the folder belongs to.
const OWNER_FILE: &str = ".meeting-id";

/// The folder of `project_dir` that already holds the export of this meeting for `date`.
fn owned_export_dir(
    project_dir: &Path,
    date: &str,
    meeting_id: &str,
) -> IpcResult<Option<PathBuf>> {
    let entries = match fs::read_dir(project_dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let numbered = format!("{date}-");
    let mut own = Vec::new();
    for entry in entries {
        let entry = entry?;
        let named = entry.file_name().to_str().is_some_and(|n| {
            n == date
                || n.strip_prefix(&numbered).is_some_and(|rest| {
                    !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit())
                })
        });
        if !named || !entry.file_type()?.is_dir() {
            continue;
        }
        // A marker that cannot be read may be this meeting's: another folder would then be
        // made beside it on every export.
        match fs::read_to_string(entry.path().join(OWNER_FILE)) {
            Ok(id) if id.trim() == meeting_id => own.push(entry.path()),
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(own.into_iter().min())
}

/// Marks `dir` as the folder of the meeting; a marker that could not be written is removed.
fn mark_export_dir(dir: &Path, meeting_id: &str) -> IpcResult<()> {
    let marker = dir.join(OWNER_FILE);
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&marker)?;
    if let Err(e) = file.write_all(meeting_id.as_bytes()) {
        drop(file);
        let _ = fs::remove_file(&marker);
        return Err(e.into());
    }
    Ok(())
}

/// Whether `<project_dir>/<date>`, an export made before folders were marked, is provably this
/// meeting's: no other meeting has this project and date, and the header of its transcript
/// names the meeting.
fn is_unmarked_export_of(
    store: &Store,
    meeting: &store::Meeting,
    meeting_dir: &Path,
    project_dir: &Path,
    cycle: &str,
    date: &str,
) -> IpcResult<bool> {
    let dir = project_dir.join(date);
    if !fs::symlink_metadata(&dir).is_ok_and(|m| m.is_dir())
        || fs::symlink_metadata(dir.join(OWNER_FILE)).is_ok()
    {
        return Ok(false);
    }
    let header = format!("# Transcript \u{2014} {} ({date})", meeting.title);
    let named = fs::read_to_string(dir.join("transcript.md"))
        .is_ok_and(|text| text.lines().next() == Some(header.as_str()));
    if !named {
        return Ok(false);
    }
    let Some(root) = draft_commands::store_meeting_root(store, &meeting.id, meeting_dir) else {
        return Ok(false);
    };
    for other in store.list_summaries()? {
        let other = other.meeting;
        if other.id == meeting.id {
            continue;
        }
        let (other_cycle, other_date) = export_folder(store, &other, &root.join(&other.dir))?;
        if other_cycle == cycle && other_date == date {
            return Ok(false);
        }
    }
    Ok(true)
}

/// The folder the export of a meeting goes to, created and marked as the meeting's: the one it
/// has already (`legacy`: the unmarked `<date>` is its own), else `<date>`, `<date>-2`, and so
/// on. A folder with the export of another meeting, or of an unknown one, is never written over.
fn claim_export_dir(
    project_dir: &Path,
    date: &str,
    meeting_id: &str,
    legacy: bool,
) -> IpcResult<PathBuf> {
    if let Some(own) = owned_export_dir(project_dir, date, meeting_id)? {
        return Ok(own);
    }
    if legacy {
        let dir = project_dir.join(date);
        mark_export_dir(&dir, meeting_id)?;
        return Ok(dir);
    }
    let mut n = 1u32;
    loop {
        let dir = if n == 1 {
            project_dir.join(date)
        } else {
            project_dir.join(format!("{date}-{n}"))
        };
        real_folder_or_taken(&dir)?;
        let taken = !fs::symlink_metadata(&dir)?.is_dir()
            || [OWNER_FILE, "report.md", "transcript.md", "img"]
                .iter()
                .any(|name| fs::symlink_metadata(dir.join(name)).is_ok());
        if !taken {
            mark_export_dir(&dir, meeting_id)?;
            return Ok(dir);
        }
        n += 1;
    }
}

/// Creates `dir` when nothing is in its place.
fn real_folder_or_taken(dir: &Path) -> IpcResult<()> {
    match fs::create_dir(dir) {
        Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => Err(e.into()),
        _ => Ok(()),
    }
}

/// `path` with every link on it replaced by its target, when it is a full path that stays on
/// disks of this computer all the way: no UNC or device path, no mapped network drive, no
/// `..`, and no link that leads to one of those. Links are read, never followed.
fn local_target(path: &Path, links: u8) -> Option<PathBuf> {
    let mut parts = path.components();
    let Some(Component::Prefix(prefix)) = parts.next() else {
        // Only Windows has drive prefixes. Elsewhere no path names another computer, and the
        // links are resolved by the caller; `..` is refused here as below.
        let plain = path.is_absolute() && !path.components().any(|c| c == Component::ParentDir);
        return (!cfg!(windows) && plain).then(|| path.to_path_buf());
    };
    let letter = match prefix.kind() {
        Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => letter,
        _ => return None,
    };
    if !path.has_root() || !crate::setup::is_local_drive(letter) || links > 16 {
        return None;
    }
    let mut out = PathBuf::from(format!("{}:\\", char::from(letter)));
    let mut rest = parts.filter(|c| *c != Component::RootDir);
    while let Some(part) = rest.next() {
        if !matches!(part, Component::Normal(_)) {
            return None;
        }
        out.push(part);
        if fs::symlink_metadata(&out).is_ok_and(|m| m.file_type().is_symlink()) {
            let mut target = fs::read_link(&out).ok()?;
            target.extend(rest);
            return local_target(&target, links + 1);
        }
    }
    Some(out)
}

/// Creates `dir` when it is missing; a link or a file in its place is refused.
fn real_folder(dir: &Path) -> IpcResult<()> {
    match fs::create_dir(dir) {
        Ok(()) => return Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e.into()),
    }
    if fs::symlink_metadata(dir)?.is_dir() {
        Ok(())
    } else {
        Err(IpcError::new(
            "invalid",
            "links and junctions are not followed in the local folder",
        ))
    }
}

/// Whether `target` can take the files without changing any that are there.
fn free_for(snapshot: &Path, target: &Path, files: &[String]) -> IpcResult<bool> {
    match fs::symlink_metadata(target) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(true),
        Err(e) => return Err(e.into()),
        Ok(meta) if !meta.is_dir() => return Ok(false),
        Ok(_) => {}
    }
    for rel in files {
        let dest = target.join(rel);
        // A link inside the folder is not followed: it could lead anywhere.
        let linked = dest
            .ancestors()
            .take_while(|p| *p != target)
            .any(|p| fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_symlink()));
        if linked {
            return Ok(false);
        }
        if dest.exists() && fs::read(&dest).ok() != Some(fs::read(snapshot.join(rel))?) {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Which screenshots of a meeting may leave it. One taken during a passage the user excluded
/// does not, as when publishing.
enum Shown {
    /// Nothing is excluded.
    All,
    /// Only these file names (lower case); `excluded` were taken during an excluded passage.
    Only {
        allowed: HashSet<String>,
        excluded: HashSet<String>,
    },
}

impl Shown {
    fn read(store: &Store, meeting_id: &str, meeting_dir: &Path) -> IpcResult<Self> {
        let nothing = || Self::Only {
            allowed: HashSet::new(),
            excluded: HashSet::new(),
        };
        let view = match TranscriptFiles::new(meeting_dir).view() {
            Ok(view) => view,
            Err(TranscriptError::NotReady) => return Ok(Self::All),
            // It is not known what was excluded.
            Err(_) => return Ok(nothing()),
        };
        if !view.segments.iter().any(|s| s.excluded) {
            return Ok(Self::All);
        }
        let (mut allowed, mut excluded) = (HashSet::new(), HashSet::new());
        let screenshots = store
            .get_meeting(meeting_id)?
            .map(|d| d.screenshots)
            .unwrap_or_default();
        for shot in screenshots {
            let Some(name) = Path::new(&shot.file).file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if excluded_at(&view, shot.offset_ms.max(0.0) as u64) {
                excluded.insert(name.to_string());
            } else {
                allowed.insert(name.to_lowercase());
            }
        }
        Ok(Self::Only { allowed, excluded })
    }

    /// A file whose time is not known is not shown while something is excluded.
    fn allows(&self, name: &str) -> bool {
        match self {
            Self::All => true,
            Self::Only { allowed, .. } => allowed.contains(&name.to_lowercase()),
        }
    }

    /// Removes the copies an earlier export of this meeting made of screenshots that are
    /// excluded now; `target_dir` is the meeting's own folder, and no other file is touched.
    fn withdraw_copies(&self, target_dir: &Path) -> IpcResult<()> {
        let Self::Only { excluded, .. } = self else {
            return Ok(());
        };
        let img = target_dir.join("img");
        if !fs::symlink_metadata(&img).is_ok_and(|m| m.is_dir()) {
            return Ok(());
        }
        for name in excluded {
            match fs::remove_file(img.join(name)) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
                _ => {}
            }
        }
        Ok(())
    }

    /// `markdown` without the lines that show an excluded screenshot.
    fn strip(&self, markdown: String) -> String {
        let Self::Only { excluded, .. } = self else {
            return markdown;
        };
        markdown
            .split_inclusive('\n')
            .filter(|line| {
                let line = line.to_lowercase();
                !excluded
                    .iter()
                    .any(|name| line.contains(&format!("](img/{})", name.to_lowercase())))
            })
            .collect()
    }
}

/// Copy `key_screenshots` (or all meeting screenshots when `key_screenshots` is empty)
/// into `<target_dir>/img/`.
fn copy_screenshots_to_export(
    store: &Store,
    meeting_id: &str,
    meeting_dir: &Path,
    target_dir: &Path,
    shown: &Shown,
) -> Vec<String> {
    let Ok(canon_meeting_dir) = fs::canonicalize(meeting_dir) else {
        return Vec::new();
    };
    let mut candidates = read_key_screenshots(meeting_dir);
    if candidates.is_empty() {
        if let Ok(Some(details)) = store.get_meeting(meeting_id) {
            candidates = details.screenshots.into_iter().map(|s| s.file).collect();
        }
    }
    if candidates.is_empty() {
        if let Ok(entries) = fs::read_dir(meeting_dir.join("img")) {
            for entry in entries.flatten() {
                let path = entry.path();
                if is_allowed_image_ext(&path) {
                    if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                        candidates.push(format!("img/{name}"));
                    }
                }
            }
        }
    }

    let mut copied = Vec::new();
    let mut seen = HashSet::new();
    let img_out_dir = target_dir.join("img");
    for rel in candidates {
        let Some(safe_rel) = safe_rel_image_path(&rel) else {
            continue;
        };
        let rel_path = Path::new(safe_rel);
        let candidate = if meeting_dir.join(rel_path).is_file() {
            meeting_dir.join(rel_path)
        } else if meeting_dir.join("img").join(rel_path).is_file() {
            meeting_dir.join("img").join(rel_path)
        } else {
            continue;
        };
        let Ok(canon_src) = fs::canonicalize(&candidate) else {
            continue;
        };
        if !canon_src.is_file()
            || !canon_src.starts_with(&canon_meeting_dir)
            || !is_allowed_image_ext(&canon_src)
        {
            continue;
        }
        let Some(file_name) = canon_src.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !shown.allows(file_name) || !seen.insert(file_name.to_string()) {
            continue;
        }
        if real_folder(&img_out_dir).is_ok()
            && refuse_link(&img_out_dir.join(file_name)).is_ok()
            && fs::copy(&canon_src, img_out_dir.join(file_name)).is_ok()
        {
            copied.push(file_name.to_string());
        }
    }
    copied
}

/// Render the report Markdown for a meeting (from `work/draft.json` when available, or a
/// fallback summary header when `reduce` has not run yet).
pub fn render_report_markdown(
    repos: &[CycleRepoSetting],
    store: &Store,
    meeting_id: &str,
    meeting_dir: &Path,
) -> IpcResult<(String, String, String)> {
    let details = store
        .get_meeting(meeting_id)?
        .ok_or_else(|| IpcError::new("not_found", "meeting not found"))?;
    let report_settings = store.get_report_settings(meeting_id)?.unwrap_or_default();
    let fallback_cycle = report_settings
        .cycle_id
        .unwrap_or_else(|| "general".to_string());
    let fallback_date = format_iso_date(details.meeting.started_unix_ms);

    let files = DraftFiles::new(meeting_dir);
    if files.exists() {
        if let Ok(view) = draft_commands::load_view_with_store(repos, store, meeting_dir) {
            let cycle = if view.draft.cycle.trim().is_empty() {
                fallback_cycle
            } else {
                view.draft.cycle
            };
            let date = if view.draft.date.trim().is_empty() {
                fallback_date
            } else {
                view.draft.date
            };
            return Ok((cycle, date, view.report_markdown));
        }
        if let Ok(bytes) = fs::read(meeting_dir.join("work").join("draft.json")) {
            if let Ok(val) = serde_json::from_slice::<serde_json::Value>(&bytes) {
                let cycle = val
                    .get("cycle")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or(&fallback_cycle)
                    .to_string();
                let date = val
                    .get("date")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or(&fallback_date)
                    .to_string();
                let title = val
                    .get("short_title")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or(&details.meeting.title);
                let summary = val
                    .get("summary")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default();
                let mut md = format!("# {title}\n\n- **Date:** {date}\n- **Project:** {cycle}\n\n");
                if !summary.trim().is_empty() {
                    md.push_str(&format!("## Summary\n\n{}\n", summary.trim()));
                }
                return Ok((cycle, date, md));
            }
        }
    }

    let md = format!(
        "# {}\n\n- **Meeting ID:** {}\n- **Date:** {}\n- **Project:** {}\n",
        details.meeting.title, details.meeting.id, fallback_date, fallback_cycle
    );
    Ok((fallback_cycle, fallback_date, md))
}

/// Export `<base_dir>/<cycle>/<date>/report.md`, `transcript.md`, and `img/*`; `<date>-2`,
/// `-3`, ... when `<date>` holds another meeting. Returns the path to `report.md`. The caller
/// has checked `base_dir` with [`check_export_base`].
pub fn export_to_local_folder(
    repos: &[CycleRepoSetting],
    store: &Store,
    meeting_id: &str,
    meeting_dir: &Path,
    base_dir: &Path,
) -> IpcResult<PathBuf> {
    let details = store
        .get_meeting(meeting_id)?
        .ok_or_else(|| IpcError::new("not_found", "meeting not found"))?;
    let (cycle, date, mut report_md) =
        render_report_markdown(repos, store, meeting_id, meeting_dir)?;
    let cycle = validate_safe_path_segment("cycle", &cycle)?;
    let date = validate_safe_path_segment("date", &date)?;
    fs::create_dir_all(base_dir)?;
    let project_dir = base_dir.join(&cycle);
    real_folder(&project_dir)?;
    let legacy = is_unmarked_export_of(
        store,
        &details.meeting,
        meeting_dir,
        &project_dir,
        &cycle,
        &date,
    )?;
    let target_dir = claim_export_dir(&project_dir, &date, meeting_id, legacy)?;

    let shown = Shown::read(store, meeting_id, meeting_dir)?;
    shown.withdraw_copies(&target_dir)?;
    report_md = shown.strip(report_md);
    let copied_imgs =
        copy_screenshots_to_export(store, meeting_id, meeting_dir, &target_dir, &shown);
    if !copied_imgs.is_empty() && !report_md.contains("](img/") {
        report_md.push_str("\n## Key Screenshots\n\n");
        for img in &copied_imgs {
            report_md.push_str(&format!("![{img}](img/{img})\n"));
        }
    }

    let report_path = target_dir.join("report.md");
    refuse_link(&report_path)?;
    fs::write(&report_path, &report_md)?;

    let transcript_md = render_transcript_markdown(
        store,
        meeting_id,
        meeting_dir,
        &details.meeting.title,
        &date,
    );
    let transcript_path = target_dir.join("transcript.md");
    refuse_link(&transcript_path)?;
    fs::write(&transcript_path, transcript_md)?;

    Ok(report_path)
}

/// Export a meeting's Markdown to `dest_path` (either a specific `.md` file path or a base
/// directory; when `None`, uses the effective local save directory).
#[allow(clippy::too_many_arguments)]
pub fn export_meeting_markdown_with(
    repos: &[CycleRepoSetting],
    store: &Store,
    settings: &Settings,
    data_dir: &Path,
    meeting_id: &str,
    meeting_dir: &Path,
    dest_path: Option<&str>,
    protected: &Protected,
) -> IpcResult<String> {
    let cycle_id = store
        .get_report_settings(meeting_id)?
        .and_then(|r| r.cycle_id);
    let prefs = cycle_id
        .as_deref()
        .and_then(|cid| store.get_project_prefs(cid).ok());

    let effective_base_dir = || -> PathBuf {
        if let Some(p) = &prefs {
            if !p.local_save_dir.trim().is_empty() {
                return PathBuf::from(p.local_save_dir.trim());
            }
        }
        if !settings.local_save_dir.trim().is_empty() {
            return PathBuf::from(settings.local_save_dir.trim());
        }
        default_local_save_dir(data_dir)
    };

    if let Some(dest) = dest_path.map(str::trim).filter(|s| !s.is_empty()) {
        let path = PathBuf::from(dest);
        let is_md_file = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("md"));
        if is_md_file {
            let parent = path.parent().unwrap_or(Path::new(""));
            local_and_unprotected(parent, protected).map_err(|e| unusable_save_folder(&e))?;
            refuse_link(&path)?;
            fs::create_dir_all(parent)?;
            let (_, _, report_md) = render_report_markdown(repos, store, meeting_id, meeting_dir)?;
            fs::write(&path, report_md)?;
            // Also trigger automatic folder export if local save is enabled.
            let auto_enabled =
                prefs.as_ref().is_some_and(|p| p.local_save_enabled) || settings.local_save_enabled;
            if auto_enabled {
                let base_dir = effective_base_dir();
                let exported = check_export_base(&base_dir, data_dir, protected).and_then(|()| {
                    export_to_local_folder(repos, store, meeting_id, meeting_dir, &base_dir)
                });
                if let Err(e) = exported {
                    tracing::warn!(error = %e.message, "could not export to the local folder");
                }
            }
            return Ok(path.to_string_lossy().into_owned());
        }
        check_export_base(&path, data_dir, protected)?;
        let report_path = export_to_local_folder(repos, store, meeting_id, meeting_dir, &path)?;
        return Ok(report_path.to_string_lossy().into_owned());
    }

    let base_dir = effective_base_dir();
    check_export_base(&base_dir, data_dir, protected)?;
    let report_path = export_to_local_folder(repos, store, meeting_id, meeting_dir, &base_dir)?;
    Ok(report_path.to_string_lossy().into_owned())
}

/// Validate the target of "Save as" for a given extension: an absolute path to a file in an
/// existing folder.
fn validate_save_target(dest: &str, ext: &str, label: &str) -> IpcResult<PathBuf> {
    let path = PathBuf::from(dest.trim());
    let has_ext = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case(ext));
    if !path.is_absolute() || path.file_stem().is_none() || !has_ext {
        return Err(IpcError::new(
            "invalid",
            format!("choose a full path to a {label} file that ends in .{ext}"),
        ));
    }
    if !path.parent().is_some_and(Path::is_dir) {
        return Err(IpcError::new("invalid", "the folder does not exist"));
    }
    if path.is_dir() {
        return Err(IpcError::new("invalid", "the path is a folder, not a file"));
    }
    Ok(path)
}

fn write_atomic(path: &Path, content: &str) -> std::io::Result<()> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);

    let parent = path.parent().ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, "target has no parent")
    })?;
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("export.md");
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp = parent.join(format!(".{file_name}.{}.{seq}.tmp", std::process::id()));
    if let Err(e) = fs::write(&tmp, content) {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    if let Err(e) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(())
}

fn transcript_error(e: queue::transcript::TranscriptError) -> IpcError {
    match e {
        queue::transcript::TranscriptError::NotReady => IpcError::new(
            "not_ready",
            "transcript is not available for this meeting yet",
        ),
        queue::transcript::TranscriptError::NoSegment(n) => {
            IpcError::new("not_found", format!("no such segment: {n}"))
        }
        queue::transcript::TranscriptError::Json(err) => {
            IpcError::new("invalid", format!("invalid transcript file: {err}"))
        }
        queue::transcript::TranscriptError::Io(err) => IpcError::new("io", err.to_string()),
    }
}

/// Database snapshot needed to render and write standalone exports without holding the `Store`
/// lock during disk I/O.
pub struct ExportSnapshot {
    pub title: String,
    pub started_unix_ms: i64,
    pub voices: Vec<store::VoiceRow>,
    pub participants: Vec<store::ParticipantInfo>,
    pub skip_tasks: bool,
    pub fallback_cycle: String,
    /// Current speaker names for the draft of the report note; see [`collect_note_snapshot`].
    speaker_sync: Option<crate::speaker_commands::MeetingSyncBundle>,
}

/// Collects all database state needed for exporting a meeting so callers can release the `Store`
/// mutex before reading/writing files on disk.
pub fn collect_export_snapshot(store: &Store, meeting_id: &str) -> IpcResult<ExportSnapshot> {
    let details = store
        .get_meeting(meeting_id)?
        .ok_or_else(|| IpcError::new("not_found", "meeting not found"))?;
    let voices = store.list_meeting_voices(meeting_id)?;
    let participants = store.list_participants()?;
    let skip_tasks = store.meeting_skip_tasks(meeting_id)?;
    let report_settings = store.get_report_settings(meeting_id)?.unwrap_or_default();
    let fallback_cycle = report_settings
        .cycle_id
        .unwrap_or_else(|| "general".to_string());
    Ok(ExportSnapshot {
        title: details.meeting.title,
        started_unix_ms: details.meeting.started_unix_ms,
        voices,
        participants,
        skip_tasks,
        fallback_cycle,
        speaker_sync: None,
    })
}

/// [`collect_export_snapshot`] for the report note, which also needs the speaker names that the
/// draft editor applies to the draft.
pub fn collect_note_snapshot(
    store: &Store,
    meeting_id: &str,
    meeting_dir: &Path,
) -> IpcResult<ExportSnapshot> {
    let mut snap = collect_export_snapshot(store, meeting_id)?;
    snap.speaker_sync = draft_commands::store_meeting_root(store, meeting_id, meeting_dir)
        .and_then(|root| {
            crate::speaker_commands::collect_meeting_sync_bundle(store, meeting_id, &root)
        });
    Ok(snap)
}

fn flatten_inline(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Render a meeting's transcript from a pre-fetched [`ExportSnapshot`] (no `Store` lock held).
pub fn render_transcript_download_markdown_from_snapshot(
    snap: &ExportSnapshot,
    meeting_dir: &Path,
) -> IpcResult<String> {
    let files = TranscriptFiles::new(meeting_dir);
    let mut view = files.view().map_err(transcript_error)?;
    let names = queue::voices::speaker_names(&snap.voices, &snap.participants);
    queue::voices::apply_names(&mut view, &snap.voices, &names);
    let speaker_labels: std::collections::HashMap<String, String> = view
        .speakers
        .iter()
        .map(|s| (s.id.clone(), s.label.clone()))
        .collect();

    let title = {
        let t = flatten_inline(&snap.title);
        if t.is_empty() {
            "Meeting".to_string()
        } else {
            t
        }
    };
    let date = format_iso_date(snap.started_unix_ms);
    let mut out = format!("# {title}\n\n- **Date:** {date}\n\n");
    let active_segments: Vec<_> = view.segments.iter().filter(|s| !s.excluded).collect();
    if active_segments.is_empty() {
        out.push_str("_No transcript segments._\n");
        return Ok(out);
    }
    for seg in active_segments {
        let speaker = speaker_labels
            .get(&seg.speaker)
            .map(String::as_str)
            .unwrap_or(&seg.speaker);
        let ts = format_timestamp(seg.start_ms);
        let line_text = flatten_inline(&seg.text);
        out.push_str(&format!("[{ts}] {speaker}: {line_text}\n"));
    }
    Ok(out)
}

/// Render a meeting's transcript for standalone `.md` download: header with title and date,
/// followed by `[mm:ss] Speaker name: text` lines using current speaker names.
#[cfg(test)]
pub fn render_transcript_download_markdown(
    store: &Store,
    meeting_id: &str,
    meeting_dir: &Path,
) -> IpcResult<String> {
    let snap = collect_export_snapshot(store, meeting_id)?;
    render_transcript_download_markdown_from_snapshot(&snap, meeting_dir)
}

/// Write a meeting's transcript to a `.md` file from a pre-fetched [`ExportSnapshot`].
pub fn save_transcript_as_from_snapshot(
    snap: &ExportSnapshot,
    meeting_dir: &Path,
    dest: &str,
) -> IpcResult<String> {
    let path = validate_save_target(dest, "md", "Markdown")?;
    let md = render_transcript_download_markdown_from_snapshot(snap, meeting_dir)?;
    write_atomic(&path, &md)?;
    Ok(path.to_string_lossy().into_owned())
}

/// Write a meeting's transcript to a `.md` file chosen in the "Save as" dialog.
#[cfg(test)]
pub fn save_transcript_as(
    store: &Store,
    meeting_id: &str,
    meeting_dir: &Path,
    dest: &str,
) -> IpcResult<String> {
    let snap = collect_export_snapshot(store, meeting_id)?;
    save_transcript_as_from_snapshot(&snap, meeting_dir, dest)
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn neutral_team_label(lang: cycle_store::Language) -> &'static str {
    match lang {
        cycle_store::Language::Pl => "zespół",
        cycle_store::Language::En => "the team",
    }
}

fn strip_raw_voice_ids(text: &str, team_label: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let mut i = 0;
    while i < chars.len() {
        let (byte_idx, _) = chars[i];
        let rest = &text[byte_idx..];
        let boundary_before = i == 0 || !is_word_char(chars[i - 1].1);
        if boundary_before {
            // Match `<track>:SPEAKER_<digits>` or generic `Speaker[_ -]<digits>` / `Mówca[_ -]<digits>`.
            if let Some(len) = match_generic_speaker_token(rest) {
                let after_byte = byte_idx + len;
                let boundary_after = text[after_byte..]
                    .chars()
                    .next()
                    .is_none_or(|c| !is_word_char(c));
                if boundary_after {
                    out.push_str(team_label);
                    while i < chars.len() && chars[i].0 < after_byte {
                        i += 1;
                    }
                    continue;
                }
            }
        }
        out.push(chars[i].1);
        i += 1;
    }
    out
}

fn match_generic_speaker_token(s: &str) -> Option<usize> {
    // 1. `<track>:SPEAKER_<digits>` (e.g. `mic-2:SPEAKER_00`)
    if let Some(colon) = s.find(':') {
        let prefix = &s[..colon];
        if !prefix.is_empty()
            && prefix.len() <= 32
            && prefix
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            if let Some(after_len) = match_speaker_word_and_digits(&s[colon + 1..]) {
                return Some(colon + 1 + after_len);
            }
        }
    }
    // 2. `Speaker 1`, `Speaker_01`, `SPEAKER_00`, `Mówca 1`, `Mowca_02`
    match_speaker_word_and_digits(s)
}

fn match_prefix_word_ci(s: &str, expected: &str) -> Option<usize> {
    let mut s_chars = s.chars();
    let mut byte_len = 0usize;
    for exp in expected.chars() {
        let ch = s_chars.next()?;
        if !ch.to_lowercase().eq(exp.to_lowercase()) {
            return None;
        }
        byte_len += ch.len_utf8();
    }
    Some(byte_len)
}

fn match_speaker_word_and_digits(s: &str) -> Option<usize> {
    let prefix_len = match_prefix_word_ci(s, "speaker")
        .or_else(|| match_prefix_word_ci(s, "mówca"))
        .or_else(|| match_prefix_word_ci(s, "mowca"))?;
    let rest = &s[prefix_len..];
    let sep = rest.chars().next()?;
    if !matches!(sep, ' ' | '_' | '-') {
        return None;
    }
    let after_sep = &rest[sep.len_utf8()..];
    let digits: usize = after_sep.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digits == 0 {
        return None;
    }
    Some(prefix_len + sep.len_utf8() + digits)
}

/// Common English/Polish short words that also appear as given names; avoid replacing them in
/// arbitrary prose unless capitalized in an explicit speaker-label context (e.g. "May:" or
/// "Will said ...").
const AMBIGUOUS_COMMON_FIRST_NAMES: &[&str] = &[
    "art", "bill", "bob", "cat", "dan", "don", "dot", "eve", "fay", "gil", "guy", "hal", "ian",
    "jan", "jay", "jin", "joe", "joy", "jun", "kai", "kay", "ken", "kim", "kit", "lee", "leo",
    "lin", "lou", "mae", "mark", "mat", "max", "may", "meg", "mel", "mia", "moe", "nat", "ned",
    "pam", "pat", "ray", "rob", "rod", "ron", "roy", "sam", "sue", "ted", "tim", "tom", "val",
    "van", "vic", "wes", "will", "zak",
];

fn is_ambiguous_common_name(name: &str) -> bool {
    let trimmed = name.trim();
    if trimmed.contains(char::is_whitespace) {
        return false;
    }
    let lower = trimmed.to_lowercase();
    AMBIGUOUS_COMMON_FIRST_NAMES.contains(&lower.as_str())
}

const SPEAKER_CONTEXT_SUFFIXES: &[&str] = &[
    ":",
    " said ",
    " mentioned ",
    " noted ",
    " proposed ",
    " suggested ",
    " decided ",
    " asked ",
    " added ",
    " confirmed ",
    " agreed ",
    " powiedział ",
    " powiedziała ",
    " wspomniał ",
    " wspomniała ",
    " zauważył ",
    " zauważyła ",
    " zaproponował ",
    " zaproponowała ",
    " zasugerował ",
    " zasugerowała ",
    " zdecydował ",
    " zdecydowała ",
    " zapytał ",
    " zapytała ",
    " dodał ",
    " dodała ",
    " potwierdził ",
    " potwierdziła ",
    " zgodził ",
    " zgodziła ",
    " stwierdził ",
    " stwierdziła ",
];

fn has_speaker_label_context(text: &str, orig_start: usize, orig_end: usize) -> bool {
    let matched = &text[orig_start..orig_end];
    let starts_upper = matched.chars().next().is_some_and(char::is_uppercase);
    if !starts_upper {
        return false;
    }
    let after = &text[orig_end..];
    if SPEAKER_CONTEXT_SUFFIXES
        .iter()
        .any(|sfx| match_prefix_word_ci(after, sfx).is_some())
    {
        return true;
    }
    after.strip_prefix(' ').is_some_and(follows_with_pl_verb)
}

/// Whether plain space-separated words ("się", adverbs) lead to a known verb. Punctuation,
/// digits and line breaks end the search.
fn follows_with_pl_verb(after: &str) -> bool {
    for chunk in after.split(' ') {
        let word: String = chunk.chars().take_while(|c| c.is_alphabetic()).collect();
        let lower = word.to_lowercase();
        if match_pl_verb(&lower).is_some() {
            return true;
        }
        if word != chunk || !(lower == "się" || PL_ADVERBS.contains(&lower.as_str())) {
            return false;
        }
    }
    false
}

/// UTF-8 safe case-insensitive whole-token replacement. Maps every lowercased char back to its
/// original byte range in `text`, so Unicode case-folding length changes (e.g. `İ`, `K`, `ß`)
/// never panic or slice mid-character.
fn replace_whole_token_case_insensitive(
    text: &str,
    needle: &str,
    replacement: &str,
    speaker_context_only: bool,
) -> String {
    if needle.is_empty() {
        return text.to_string();
    }
    let needle_chars: Vec<char> = needle.chars().flat_map(char::to_lowercase).collect();
    if needle_chars.is_empty() {
        return text.to_string();
    }

    // Build folded stream with original (start_byte, end_byte) of each source char.
    let mut folded: Vec<(char, usize, usize)> = Vec::with_capacity(text.len());
    for (byte_idx, ch) in text.char_indices() {
        let end_byte = byte_idx + ch.len_utf8();
        for lc in ch.to_lowercase() {
            folded.push((lc, byte_idx, end_byte));
        }
    }

    let nlen = needle_chars.len();
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0usize;
    let mut i = 0usize;
    while i + nlen <= folded.len() {
        let orig_start = folded[i].1;
        let orig_end = folded[i + nlen - 1].2;
        let at_char_start = i == 0 || folded[i].1 != folded[i - 1].1;
        let at_char_end = i + nlen == folded.len() || folded[i + nlen].1 != folded[i + nlen - 1].1;
        if at_char_start && at_char_end && orig_start >= cursor {
            let matches = (0..nlen).all(|k| folded[i + k].0 == needle_chars[k]);
            if matches {
                let before_ok = text[..orig_start]
                    .chars()
                    .next_back()
                    .is_none_or(|c| !is_word_char(c));
                let after_ok = text[orig_end..]
                    .chars()
                    .next()
                    .is_none_or(|c| !is_word_char(c));
                let context_ok =
                    !speaker_context_only || has_speaker_label_context(text, orig_start, orig_end);
                if before_ok && after_ok && context_ok {
                    out.push_str(&text[cursor..orig_start]);
                    out.push_str(replacement);
                    cursor = orig_end;
                    i += nlen;
                    continue;
                }
            }
        }
        i += 1;
    }
    out.push_str(&text[cursor..]);
    out
}

fn capitalize_first(s: &str) -> String {
    let trimmed = s.trim();
    let mut chars = trimmed.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

/// Grammatical case of a removed person mention, in the order of the replacement tables.
const NOM: usize = 0;
const GEN: usize = 1;
const DAT: usize = 2;
const ACC: usize = 3;
const INST: usize = 4;
const LOC: usize = 5;

const PL_TEAM: [&str; 6] = [
    "zespół",
    "zespołu",
    "zespołowi",
    "zespół",
    "zespołem",
    "zespole",
];
const PL_SOMEONE: [&str; 6] = ["ktoś", "kogoś", "komuś", "kogoś", "kimś", "kimś"];

/// A removed mention is one private-use character per case until the labels are written.
fn mention_char(case: usize) -> char {
    char::from_u32(0xE001 + case as u32).unwrap_or('\u{E001}')
}

fn mention_case(c: char) -> Option<usize> {
    (0xE001..=0xE006)
        .contains(&(c as u32))
        .then(|| c as usize - 0xE001)
}

/// Masculine past tense and the impersonal form. The other genders and the plural are derived,
/// so a verb that is not listed here is never rewritten.
const PL_VERBS: &[(&str, &str)] = &[
    ("dodał", "dodano"),
    ("doprecyzował", "doprecyzowano"),
    ("dostarczył", "dostarczono"),
    ("dyskutował", "dyskutowano"),
    ("kupił", "kupiono"),
    ("naprawił", "naprawiono"),
    ("obiecał", "obiecano"),
    ("ocenił", "oceniono"),
    ("odrzucił", "odrzucono"),
    ("omawiał", "omawiano"),
    ("omówił", "omówiono"),
    ("opisał", "opisano"),
    ("opracował", "opracowano"),
    ("podkreślił", "podkreślono"),
    ("pokazał", "pokazano"),
    ("poinformował", "poinformowano"),
    ("poprosił", "poproszono"),
    ("postanowił", "postanowiono"),
    ("potwierdził", "potwierdzono"),
    ("powiedział", "powiedziano"),
    ("przedstawił", "przedstawiono"),
    ("przekazał", "przekazano"),
    ("przełożył", "przełożono"),
    ("przeprowadził", "przeprowadzono"),
    ("przetestował", "przetestowano"),
    ("przygotował", "przygotowano"),
    ("przyjął", "przyjęto"),
    ("raportował", "raportowano"),
    ("rozpoczął", "rozpoczęto"),
    ("rozważył", "rozważono"),
    ("skończył", "skończono"),
    ("sprawdził", "sprawdzono"),
    ("stwierdził", "stwierdzono"),
    ("ukończył", "ukończono"),
    ("uruchomił", "uruchomiono"),
    ("ustalił", "ustalono"),
    ("uzgodnił", "uzgodniono"),
    ("uznał", "uznano"),
    ("wdrożył", "wdrożono"),
    ("wskazał", "wskazano"),
    ("wspomniał", "wspomniano"),
    ("wybrał", "wybrano"),
    ("wyjaśnił", "wyjaśniono"),
    ("wykonał", "wykonano"),
    ("wyraził", "wyrażono"),
    ("wysłał", "wysłano"),
    ("zaakceptował", "zaakceptowano"),
    ("zadeklarował", "zadeklarowano"),
    ("zakończył", "zakończono"),
    ("zalecił", "zalecono"),
    ("zamontował", "zamontowano"),
    ("zamówił", "zamówiono"),
    ("zaoferował", "zaoferowano"),
    ("zapowiedział", "zapowiedziano"),
    ("zaprezentował", "zaprezentowano"),
    ("zaprojektował", "zaprojektowano"),
    ("zaproponował", "zaproponowano"),
    ("zaplanował", "zaplanowano"),
    ("zapytał", "zapytano"),
    ("zaraportował", "zaraportowano"),
    ("zasugerował", "zasugerowano"),
    ("zatwierdził", "zatwierdzono"),
    ("zauważył", "zauważono"),
    ("zaznaczył", "zaznaczono"),
    ("zbudował", "zbudowano"),
    ("zdecydował", "zdecydowano"),
    ("zgłosił", "zgłoszono"),
    ("zgodził", "zgodzono"),
    ("zintegrował", "zintegrowano"),
    ("zobowiązał", "zobowiązano"),
    ("zwrócił", "zwrócono"),
];

/// The impersonal form of a past-tense verb and its gender/number (0 masculine, 1 feminine,
/// 2 masculine plural, 3 other plural).
fn match_pl_verb(word: &str) -> Option<(&'static str, usize)> {
    PL_VERBS.iter().find_map(|&(masc, impersonal)| {
        let forms = if let Some(base) = masc.strip_suffix("ął") {
            [
                masc.to_string(),
                format!("{base}ęła"),
                format!("{base}ęli"),
                format!("{base}ęły"),
            ]
        } else {
            let plural = match masc.strip_suffix("ał") {
                Some(base) if masc.ends_with("iedział") || masc.ends_with("mniał") => {
                    format!("{base}eli")
                }
                _ => format!("{}li", masc.strip_suffix('ł').unwrap_or(masc)),
            };
            [
                masc.to_string(),
                format!("{masc}a"),
                plural,
                format!("{masc}y"),
            ]
        };
        forms
            .iter()
            .position(|f| f == word)
            .map(|form| (impersonal, form))
    })
}

const PL_ADVERBS: &[&str] = &[
    "również",
    "także",
    "też",
    "następnie",
    "potem",
    "później",
    "dodatkowo",
    "ponadto",
    "jednak",
    "już",
    "wstępnie",
    "wspólnie",
    "wcześniej",
    "dziś",
    "dzisiaj",
    "wczoraj",
    "jeszcze",
    "ostatecznie",
    "krótko",
    "szczegółowo",
    "wyraźnie",
    "natomiast",
    "więc",
    "ostatnio",
    "głównie",
    "nie",
];

/// Inflected forms (genitive, dative, accusative, instrumental, locative) of one Polish name or
/// surname; `None` when the ending is not one this handles.
fn inflect_pl_word(word: &str) -> Option<[String; 5]> {
    let lower = word.to_lowercase();
    if word.chars().count() < 3 || !word.chars().all(char::is_alphabetic) {
        return None;
    }
    let cut = |n: usize| -> String {
        let keep = word.chars().count() - n;
        word.chars().take(keep).collect()
    };
    let ends = |list: &[&str]| list.iter().any(|e| lower.ends_with(e));
    let forms = |stem: &str, endings: [&str; 5]| endings.map(|e| format!("{stem}{e}"));
    if ends(&["ska", "cka", "dzka"]) {
        return Some(forms(&cut(1), ["iej", "iej", "ą", "ą", "iej"]));
    }
    if ends(&["ski", "cki", "dzki"]) {
        return Some(forms(word, ["ego", "emu", "ego", "m", "m"]));
    }
    if lower.ends_with('a') {
        let stem = cut(1);
        let s = stem.to_lowercase();
        let soft = ["si", "zi", "ci", "ni"].iter().any(|e| s.ends_with(e));
        let (gen, dat) = if soft {
            (stem.clone(), stem.clone())
        } else if ["aj", "ej", "oj", "uj"].iter().any(|e| s.ends_with(e)) {
            // "Maja" gives "Mai", while "Alicja" keeps the "j" ("Alicji").
            let base = cut(2);
            (format!("{base}i"), format!("{base}i"))
        } else if s.ends_with(['i', 'l', 'j']) {
            (format!("{stem}i"), format!("{stem}i"))
        } else if s.ends_with('k') {
            (format!("{stem}i"), format!("{}ce", cut(2)))
        } else if s.ends_with('g') {
            (format!("{stem}i"), format!("{}dze", cut(2)))
        } else if s.ends_with('t') {
            (format!("{stem}y"), format!("{}cie", cut(2)))
        } else if s.ends_with('d') {
            (format!("{stem}y"), format!("{stem}zie"))
        } else if s.ends_with('r') {
            (format!("{stem}y"), format!("{stem}ze"))
        } else {
            (format!("{stem}y"), format!("{stem}ie"))
        };
        return Some([
            gen,
            dat.clone(),
            format!("{stem}ę"),
            format!("{stem}ą"),
            dat,
        ]);
    }
    if lower.ends_with("ek") {
        let stem = format!("{}k", cut(2));
        return Some(forms(&stem, ["a", "owi", "a", "iem", "u"]));
    }
    if lower.ends_with("eł") {
        let stem = format!("{}ł", cut(2));
        let loc = format!("{}le", cut(2));
        let [gen, dat, acc, inst, _] = forms(&stem, ["a", "owi", "a", "em", ""]);
        return Some([gen, dat, acc, inst, loc]);
    }
    if lower.ends_with(['e', 'i', 'o', 'u', 'y', 'ę', 'ą', 'ó']) {
        return None;
    }
    if lower.ends_with(['k', 'g']) {
        return Some(forms(word, ["a", "owi", "a", "iem", "u"]));
    }
    let loc = if lower.ends_with('r') {
        "ze"
    } else if lower.ends_with(['l', 'j']) || lower.ends_with("sz") || lower.ends_with("cz") {
        "u"
    } else {
        "ie"
    };
    Some(forms(word, ["a", "owi", "a", "em", loc]))
}

/// Replace the inflected forms of the names with case-tagged mentions. Forms must be written
/// exactly (capitalised); ambiguous short names are never inflected.
fn replace_inflected_names(text: &str, person_names: &[String]) -> String {
    let mut forms: Vec<(String, usize)> = Vec::new();
    for name in person_names {
        if is_ambiguous_common_name(name) {
            continue;
        }
        let Some(words) = name
            .split_whitespace()
            .map(inflect_pl_word)
            .collect::<Option<Vec<_>>>()
        else {
            continue;
        };
        for (i, case) in [GEN, DAT, ACC, INST, LOC].into_iter().enumerate() {
            let form = words
                .iter()
                .map(|w| w[i].as_str())
                .collect::<Vec<_>>()
                .join(" ");
            let taken =
                person_names.iter().any(|n| n == &form) || forms.iter().any(|(f, _)| f == &form);
            if !form.is_empty() && !taken {
                forms.push((form, case));
            }
        }
    }
    forms.sort_by_key(|(f, _)| std::cmp::Reverse(f.len()));

    let mut out = text.to_string();
    for (form, case) in forms {
        let mut next = String::with_capacity(out.len());
        let mut cursor = 0;
        for (start, found) in out.match_indices(&form) {
            let end = start + found.len();
            let before = out[..start].chars().next_back();
            let after = out[end..].chars().next();
            if before.is_some_and(is_word_char) || after.is_some_and(is_word_char) {
                continue;
            }
            next.push_str(&out[cursor..start]);
            next.push(mention_char(case));
            cursor = end;
        }
        next.push_str(&out[cursor..]);
        out = next;
    }
    out
}

#[derive(Clone, PartialEq)]
enum Piece {
    Word(String),
    Mention(usize),
    Punct(char),
}

#[derive(Clone)]
struct Token {
    space: bool,
    piece: Piece,
}

impl Token {
    fn lower(&self) -> String {
        match &self.piece {
            Piece::Word(w) => w.to_lowercase(),
            _ => String::new(),
        }
    }

    fn is_punct(&self, c: char) -> bool {
        self.piece == Piece::Punct(c)
    }
}

fn tokenize_line(line: &str) -> Vec<Token> {
    let mut out: Vec<Token> = Vec::new();
    let mut space = false;
    let mut in_word = false;
    for c in line.chars() {
        if c.is_whitespace() {
            space = true;
            in_word = false;
            continue;
        }
        if is_word_char(c) {
            match out.last_mut() {
                Some(Token {
                    piece: Piece::Word(w),
                    ..
                }) if in_word => w.push(c),
                _ => out.push(Token {
                    space,
                    piece: Piece::Word(c.to_string()),
                }),
            }
            in_word = true;
        } else {
            let piece = mention_case(c).map_or(Piece::Punct(c), Piece::Mention);
            out.push(Token { space, piece });
            in_word = false;
        }
        space = false;
    }
    out
}

fn split_sentences(tokens: Vec<Token>) -> Vec<Vec<Token>> {
    const ABBREVIATIONS: &[&str] = &[
        "np", "tzw", "ok", "tj", "tzn", "dr", "ul", "godz", "m", "in",
    ];
    let mut sentences = Vec::new();
    let mut current: Vec<Token> = Vec::new();
    let mut iter = tokens.into_iter().peekable();
    while let Some(token) = iter.next() {
        let ends = matches!(token.piece, Piece::Punct('.' | '!' | '?' | '…'))
            && iter.peek().is_none_or(|t| t.space)
            && !(token.is_punct('.')
                && current
                    .last()
                    .is_some_and(|t| ABBREVIATIONS.contains(&t.lower().as_str())));
        current.push(token);
        if ends {
            sentences.push(std::mem::take(&mut current));
        }
    }
    if !current.is_empty() {
        sentences.push(current);
    }
    sentences
}

fn is_literal_team(token: &Token) -> bool {
    token.lower() == "zespół"
}

/// A literal "zespół" that can be the subject: not part of "nasz zespół" and the like.
fn at_clause_start(tokens: &[Token], i: usize) -> bool {
    const BEFORE: &[&str] = &[
        "a",
        "i",
        "oraz",
        "natomiast",
        "że",
        "ale",
        "więc",
        "zaś",
        "bo",
        "ponieważ",
        "następnie",
        "potem",
        "również",
        "także",
    ];
    match i.checked_sub(1).map(|p| &tokens[p]) {
        None => true,
        Some(prev) => match prev.piece {
            Piece::Punct(c) => matches!(c, ',' | ';' | ':' | '-' | '–' | '—' | '('),
            _ => BEFORE.contains(&prev.lower().as_str()),
        },
    }
}

/// The case of the mention at `i`, corrected by the preposition or verb before it.
fn effective_case(tokens: &[Token], i: usize, case: usize) -> usize {
    let prev = i
        .checked_sub(1)
        .map(|p| tokens[p].lower())
        .unwrap_or_default();
    match prev.as_str() {
        "z" | "ze" if case == NOM || case == INST => INST,
        "od" | "do" | "dla" | "u" | "bez" => GEN,
        // Neither takes the genitive, which looks like the accusative for men.
        "na" | "o" if case == GEN => ACC,
        "przez" => ACC,
        "o" | "przy" | "po" if matches!(case, NOM | DAT | LOC) => LOC,
        p if case == GEN
            && (match_pl_verb(p).is_some() || PL_VERBS.iter().any(|(_, f)| *f == p)) =>
        {
            ACC
        }
        _ => case,
    }
}

/// End (exclusive) of a coordinated group of people starting at `i` ("X, Y i Z").
fn group_end(tokens: &[Token], i: usize, is_head: &dyn Fn(usize) -> bool) -> usize {
    let mut end = i + 1;
    let mut listed = false;
    loop {
        let word = |k: usize| tokens.get(k).map(Token::lower).unwrap_or_default();
        let comma = tokens.get(end).is_some_and(|t| t.is_punct(','));
        let joins = |k: usize| {
            matches!(word(k).as_str(), "i" | "oraz" | "and")
                || tokens.get(k).is_some_and(|t| t.is_punct('&'))
        };
        let also = |k: usize| word(k) == "a" && word(k + 1) == "także";
        let skip = if joins(end) {
            1
        } else if also(end) {
            2
        } else if comma && also(end + 1) {
            3
        } else if comma && listed && joins(end + 1) {
            // The last comma of "X, Y, and Z"; "X, and Y" may start a new clause.
            2
        } else if comma {
            1
        } else {
            return end;
        };
        if end + skip < tokens.len() && is_head(end + skip) {
            listed |= comma && skip == 1;
            end += skip + 1;
        } else {
            return end;
        }
    }
}

/// Words after which a later verb may belong to somebody else.
const PL_SUBORDINATORS: &[&str] = &[
    "że",
    "który",
    "która",
    "które",
    "którzy",
    "którego",
    "żeby",
    "aby",
    "by",
    "bo",
    "ponieważ",
    "gdy",
    "kiedy",
    "jak",
    "jeśli",
    "czy",
    "co",
    "gdzie",
    "choć",
    "chociaż",
    "zanim",
    "dopóki",
];

/// Rewrite the verb at `v` (and its "się") as impersonal.
fn set_impersonal(tokens: &mut Vec<Token>, v: usize, impersonal: &str) {
    tokens[v].piece = Piece::Word(impersonal.to_string());
    let next = tokens.get(v + 1).map(Token::lower).unwrap_or_default();
    if next == "czy" || next == "że" {
        tokens.insert(
            v + 1,
            Token {
                space: false,
                piece: Piece::Punct(','),
            },
        );
    }
}

/// "i zaproponował" after an impersonalised verb shares its removed subject.
fn impersonalise_coordinated(tokens: &mut Vec<Token>, from: usize, form: usize) {
    let is_connector =
        |t: &Token| t.is_punct(',') || ["i", "oraz", "a", "ale"].contains(&t.lower().as_str());
    let mut k = from;
    while k < tokens.len() {
        let word = tokens[k].lower();
        if PL_SUBORDINATORS.contains(&word.as_str())
            || matches!(tokens[k].piece, Piece::Mention(NOM))
            || is_literal_team(&tokens[k])
        {
            return;
        }
        if is_connector(&tokens[k]) || word == "natomiast" {
            let mut v = k + 1;
            while v < tokens.len() {
                let w = tokens[v].lower();
                if is_connector(&tokens[v]) || w == "się" || PL_ADVERBS.contains(&w.as_str()) {
                    v += 1;
                } else {
                    break;
                }
            }
            if let Some((impersonal, found)) = tokens.get(v).and_then(|t| match_pl_verb(&t.lower()))
            {
                if found == form {
                    set_impersonal(tokens, v, impersonal);
                    k = v + 1;
                    continue;
                }
            }
        }
        // Another past tense means another subject may have appeared.
        if word.chars().count() > 3
            && ["ł", "ła", "li", "ły"].iter().any(|e| word.ends_with(e))
            && match_pl_verb(&word).is_none()
        {
            return;
        }
        k += 1;
    }
}

/// Whether the mention at `k` belongs to the group of the mention of `first` tag and `case`. A
/// name in another case, or an uninflected one that goes on as its own clause, does not.
fn same_group(tokens: &[Token], k: usize, first: usize, case: usize) -> bool {
    let Piece::Mention(tag) = tokens[k].piece else {
        return false;
    };
    if first != NOM {
        return tag != NOM && effective_case(tokens, k, tag) == case;
    }
    tag == NOM
        && (case == NOM
            || tokens
                .get(k + 1)
                .is_none_or(|t| matches!(t.piece, Piece::Punct(_))))
}

/// Whether the group at `i` is only a part of a subject, as in "Klient i Anna".
fn has_cosubject(tokens: &[Token], i: usize) -> bool {
    const NOT_A_SUBJECT: &[&str] = &[
        "po", "w", "we", "na", "przed", "od", "do", "dla", "z", "ze", "o", "przy", "podczas",
        "dzięki", "według",
    ];
    let Some(joint) = i.checked_sub(1) else {
        return false;
    };
    if !(tokens[joint].is_punct(',') || ["i", "oraz"].contains(&tokens[joint].lower().as_str())) {
        return false;
    }
    let start = tokens[..joint]
        .iter()
        .rposition(|t| {
            matches!(t.piece, Piece::Punct(_))
                || ["a", "ale", "natomiast", "że"].contains(&t.lower().as_str())
        })
        .map_or(0, |p| p + 1);
    let Some(first) = tokens[start..joint].first().map(Token::lower) else {
        return false;
    };
    let has_verb = tokens[start..joint].iter().any(|t| {
        let w = t.lower();
        match_pl_verb(&w).is_some()
            || PL_VERBS.iter().any(|(_, f)| *f == w)
            || w == "się"
            || ["ał", "ił", "ył", "ął", "ła", "li", "ły"]
                .iter()
                .any(|e| w.ends_with(e))
    });
    !has_verb && !NOT_A_SUBJECT.contains(&first.as_str()) && !PL_ADVERBS.contains(&first.as_str())
}

/// Turn "Name(s) [adverb] verb" into the impersonal form.
fn impersonalise_subjects(tokens: &mut Vec<Token>) {
    let mut i = 0;
    while i < tokens.len() {
        let is_head = |k: usize| match tokens[k].piece {
            Piece::Mention(case) => effective_case(tokens, k, case) == NOM,
            _ => is_literal_team(&tokens[k]),
        };
        let prev = i
            .checked_sub(1)
            .map(|p| tokens[p].lower())
            .unwrap_or_default();
        let starts = is_head(i)
            && !["na", "w"].contains(&prev.as_str())
            && (!is_literal_team(&tokens[i]) || at_clause_start(tokens, i));
        if !starts {
            i += 1;
            continue;
        }
        let end = group_end(tokens, i, &is_head);
        let mut v = end;
        while v < tokens.len() {
            let w = tokens[v].lower();
            if w == "się" || PL_ADVERBS.contains(&w.as_str()) {
                v += 1;
            } else {
                break;
            }
        }
        let Some((impersonal, form)) = tokens.get(v).and_then(|t| match_pl_verb(&t.lower())) else {
            i = end;
            continue;
        };
        // A plural verb after one person means somebody else is a subject too.
        if (end == i + 1 && form >= 2) || has_cosubject(tokens, i) {
            i = end;
            continue;
        }
        set_impersonal(tokens, v, impersonal);
        // "Adam się zgodził" reads "zgodzono się".
        let mut middle: Vec<Token> = tokens[end..v].to_vec();
        let reflexive = middle
            .iter()
            .position(|t| t.lower() == "się")
            .map(|p| middle.remove(p));
        let space = tokens[i].space;
        let mut verb_at = i + middle.len();
        tokens.splice(i..v, middle);
        tokens[i].space = space;
        if let Some(mut reflexive) = reflexive {
            reflexive.space = true;
            tokens.insert(verb_at + 1, reflexive);
            verb_at += 1;
        }
        impersonalise_coordinated(tokens, verb_at + 1, form);
        i = verb_at + 1;
    }
}

/// Drop "z <name>" after an action that does not need to say with whom it was done.
fn drop_companions(tokens: &mut Vec<Token>) {
    const ACTIONS: &[&str] = &[
        "zaplanowano",
        "przygotowano",
        "przeprowadzono",
        "opracowano",
        "wykonano",
        "omówiono",
        "sprawdzono",
        "przetestowano",
        "zamontowano",
        "zbudowano",
    ];
    // With these the companion carries the meaning.
    const NEEDS_COMPANION: &[&str] = &[
        "spotka",
        "rozmow",
        "kontakt",
        "konsult",
        "współprac",
        "umow",
        "wywiad",
        "porozumie",
        "negocj",
        "porówn",
        "umów",
        "rozmów",
    ];
    const FOLLOWERS: &[&str] = &["około", "w", "we", "na", "do", "przed", "po", "o"];
    let mut i = 1;
    while i < tokens.len() {
        let Piece::Mention(case) = tokens[i].piece else {
            i += 1;
            continue;
        };
        let prep = tokens[i - 1].lower();
        if !(prep == "z" || prep == "ze") || !matches!(case, NOM | INST) {
            i += 1;
            continue;
        }
        let end = group_end(tokens, i, &|k| same_group(tokens, k, case, INST));
        // The action has to stand in the same clause as the companion.
        let action = tokens[..i - 1]
            .iter()
            .rev()
            .take_while(|t| {
                !matches!(t.piece, Piece::Punct(_))
                    && !["a", "ale", "natomiast", "że", "i", "oraz"].contains(&t.lower().as_str())
            })
            .any(|t| ACTIONS.contains(&t.lower().as_str()));
        let needed = tokens[..i].iter().any(|t| {
            let w = t.lower();
            NEEDS_COMPANION.iter().any(|n| w.starts_with(n))
        });
        let followed = match tokens.get(end).map(|t| &t.piece) {
            None | Some(Piece::Punct('.' | ',' | ';' | '!' | '?' | '…')) => true,
            Some(Piece::Word(w)) => {
                w.starts_with(|c: char| c.is_ascii_digit())
                    || FOLLOWERS.contains(&w.to_lowercase().as_str())
            }
            Some(Piece::Punct(_) | Piece::Mention(_)) => false,
        };
        if !(action && !needed && followed) {
            i = end;
            continue;
        }
        let mut start = i - 1;
        if start > 0 && ["razem", "wraz", "wspólnie"].contains(&tokens[start - 1].lower().as_str())
        {
            start -= 1;
        }
        tokens.drain(start..end);
        i = start.max(1);
    }
}

/// Write the remaining mentions: the team label once per sentence, "someone" after that, and one
/// label for a coordinated group (never "zespół i zespół").
fn label_mentions(tokens: &mut Vec<Token>, lang: cycle_store::Language) {
    let pl = lang == cycle_store::Language::Pl;
    let mut has_team = if pl {
        tokens.iter().any(|t| {
            let w = t.lower();
            w.starts_with("zespoł") || w == "zespół" || w == "zespole"
        })
    } else {
        tokens
            .windows(2)
            .any(|w| w[0].lower() == "the" && w[1].lower() == "team")
    };
    let mut i = 0;
    while i < tokens.len() {
        let literal = pl && is_literal_team(&tokens[i]) && at_clause_start(tokens, i);
        let case = match tokens[i].piece {
            Piece::Mention(case) => Some(effective_case(tokens, i, case)),
            _ => None,
        };
        if case.is_none() && !literal {
            i += 1;
            continue;
        }
        let case = case.unwrap_or(NOM);
        let first = match tokens[i].piece {
            Piece::Mention(tag) => tag,
            _ => NOM,
        };
        let end = group_end(tokens, i, &|k| match tokens[k].piece {
            Piece::Mention(_) => !pl || same_group(tokens, k, first, case),
            _ => pl && case == NOM && is_literal_team(&tokens[k]),
        });
        // A literal "zespół" on its own stays as written.
        if literal && end == i + 1 {
            i += 1;
            continue;
        }
        let label = if literal || !has_team {
            if pl {
                PL_TEAM[case]
            } else {
                neutral_team_label(lang)
            }
        } else if pl {
            PL_SOMEONE[case]
        } else {
            "someone"
        };
        has_team = true;
        tokens[i].piece = Piece::Word(label.to_string());
        tokens.drain(i + 1..end);
        i += 1;
    }
}

fn render_tokens(tokens: &[Token]) -> String {
    let mut out = String::new();
    for t in tokens {
        if t.space && !out.is_empty() {
            out.push(' ');
        }
        match &t.piece {
            Piece::Word(w) => out.push_str(w),
            Piece::Punct(c) => out.push(*c),
            Piece::Mention(case) => out.push(mention_char(*case)),
        }
    }
    out
}

fn neutralize_line(line: &str, lang: cycle_store::Language) -> String {
    let mut tokens = tokenize_line(line);
    // A "Name:" or "zespół:" label at the start of the line says only who spoke.
    let mut labelled = false;
    while tokens.len() > 1
        && tokens[1].is_punct(':')
        && (matches!(tokens[0].piece, Piece::Mention(_)) || is_literal_team(&tokens[0]))
    {
        tokens.drain(..2);
        labelled = true;
    }
    let mut out = String::new();
    for (n, mut sentence) in split_sentences(tokens).into_iter().enumerate() {
        let original = render_tokens(&sentence[..1]);
        if lang == cycle_store::Language::Pl {
            impersonalise_subjects(&mut sentence);
            drop_companions(&mut sentence);
        }
        label_mentions(&mut sentence, lang);
        let mut text = render_tokens(&sentence);
        if (n == 0 && labelled)
            || render_tokens(&sentence[..sentence.len().min(1)]) != original
            || (lang == cycle_store::Language::Pl && text.starts_with("zespół "))
        {
            text = capitalize_first(&text);
        }
        if !out.is_empty() && !text.is_empty() {
            out.push(' ');
        }
        out.push_str(&text);
    }
    match lang {
        cycle_store::Language::Pl => out,
        cycle_store::Language::En => strip_english_attribution_prefix(&out),
    }
}

fn strip_english_attribution_prefix(line: &str) -> String {
    const PREFIXES: &[&str] = &[
        "the team: ",
        "the team said that ",
        "the team said ",
        "the team mentioned that ",
        "the team noted that ",
        "the team proposed to ",
        "the team proposed that ",
        "the team suggested that ",
        "the team suggested ",
        "the team decided to ",
        "the team decided that ",
    ];
    let trimmed = line.trim();
    for prefix in PREFIXES {
        if let Some(len) = match_prefix_word_ci(trimmed, prefix) {
            return capitalize_first(&trimmed[len..]);
        }
    }
    trimmed.to_string()
}

/// Remove speaker/person attributions from text so the exported summary stays neutral. Only
/// deterministic rules: Polish "Name verb" becomes impersonal for the listed verbs.
fn neutralize_attribution(
    text: &str,
    person_names: &[String],
    lang: cycle_store::Language,
) -> String {
    let mention = mention_char(NOM).to_string();
    let mut out = strip_raw_voice_ids(text.trim(), &mention);
    for name in person_names {
        let speaker_context_only = is_ambiguous_common_name(name);
        out = replace_whole_token_case_insensitive(&out, name, &mention, speaker_context_only);
    }
    if lang == cycle_store::Language::Pl {
        out = replace_inflected_names(&out, person_names);
    }
    out.lines()
        .map(|line| {
            let collapsed = line.split_whitespace().collect::<Vec<_>>().join(" ");
            neutralize_line(&collapsed, lang)
        })
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_string()
}

/// Collects the display names of this meeting's voices and assignees and of its project's people
/// (never unrelated global participants), ordered deterministically longest-first.
fn meeting_person_names(
    snap: &ExportSnapshot,
    draft: &cycle_store::Draft,
    meeting_dir: &Path,
) -> Vec<String> {
    let mut name_set: HashSet<String> = HashSet::new();
    let by_id: HashMap<&str, &store::ParticipantInfo> = snap
        .participants
        .iter()
        .map(|p| (p.id.as_str(), p))
        .collect();
    let by_slug: HashMap<String, &store::ParticipantInfo> = snap
        .participants
        .iter()
        .filter_map(|p| {
            let slug = p.name.trim().to_lowercase();
            (!slug.is_empty()).then_some((slug, p))
        })
        .collect();

    let mut insert_person_name = |raw: &str| {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return;
        }
        name_set.insert(trimmed.to_string());
        if let Some(first) = trimmed.split_whitespace().next() {
            if first.chars().count() >= 3 && first != trimmed {
                name_set.insert(first.to_string());
            }
        }
    };

    // 1. Voices belonging to this meeting (including merged_into resolution).
    for display in
        queue::voices::voice_display_names(&snap.voices, &snap.participants, Some(meeting_dir))
            .into_values()
    {
        insert_person_name(&display);
    }
    for v in &snap.voices {
        if let Some(pid) = v.assigned_participant.as_deref() {
            if let Some(p) = by_id.get(pid) {
                insert_person_name(&p.name);
            }
        }
    }

    // 2. Participants referenced in this meeting's draft items.
    for item in &draft.items {
        for assignee_id in item.effective_assignees() {
            if let Some(p) = by_id
                .get(assignee_id)
                .or_else(|| by_slug.get(&assignee_id.to_lowercase()))
            {
                insert_person_name(&p.name);
            }
        }
        if let Some(name) = item.assignee_name.as_deref() {
            for part in cycle_store::draft::split_person_names(name) {
                insert_person_name(&part);
            }
        }
    }

    // 3. Everybody else known in this meeting's project: a note also names absent people.
    let in_project =
        |c: &String| !draft.cycle.is_empty() && c.eq_ignore_ascii_case(draft.cycle.as_str());
    for p in &snap.participants {
        if p.cycle_id.as_ref().is_some_and(in_project) || p.projects.iter().any(in_project) {
            insert_person_name(&p.name);
        }
    }

    let mut person_names: Vec<String> = name_set.into_iter().collect();
    person_names.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
    person_names
}

/// Render a neutral meeting summary `.md` from a pre-fetched [`ExportSnapshot`] (no `Store` lock).
/// A summary edited by hand is returned as written.
pub fn render_neutral_summary_markdown_from_snapshot(
    snap: &ExportSnapshot,
    meeting_dir: &Path,
) -> IpcResult<String> {
    let files = DraftFiles::new(meeting_dir);
    let draft = files.load().map_err(draft_commands::draft_error)?;
    if let Some(custom) = draft_commands::load_neutral_override(meeting_dir)? {
        return Ok(custom);
    }
    let lang = draft.language;
    let person_names = meeting_person_names(snap, &draft, meeting_dir);

    let (fallback_title, date_label, summary_heading, decisions_heading, topics_heading) =
        match lang {
            cycle_store::Language::Pl => (
                "Podsumowanie spotkania",
                "Data",
                "Podsumowanie",
                "Decyzje",
                "Tematy",
            ),
            cycle_store::Language::En => {
                ("Meeting Summary", "Date", "Summary", "Decisions", "Topics")
            }
        };

    let raw_title = draft
        .short_title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&snap.title);
    let title = {
        let neutralized = flatten_inline(&neutralize_attribution(raw_title, &person_names, lang));
        if neutralized.is_empty() {
            fallback_title.to_string()
        } else {
            neutralized
        }
    };
    let date = if draft.date.trim().is_empty() {
        format_iso_date(snap.started_unix_ms)
    } else {
        draft.date.clone()
    };

    let mut out = format!("# {title}\n\n- **{date_label}:** {date}\n");

    let summary = neutralize_attribution(&draft.summary, &person_names, lang);
    if !summary.is_empty() {
        out.push_str(&format!("\n## {summary_heading}\n\n{summary}\n"));
    }

    let decisions: Vec<String> = draft
        .items
        .iter()
        .filter(|item| item.item_type == cycle_store::ItemType::Decision)
        .map(|item| flatten_inline(&neutralize_attribution(&item.text, &person_names, lang)))
        .filter(|s| !s.is_empty())
        .collect();
    if !decisions.is_empty() {
        out.push_str(&format!("\n## {decisions_heading}\n\n"));
        for d in decisions {
            out.push_str(&format!("- {d}\n"));
        }
    }

    let mut topics: Vec<String> = draft
        .items
        .iter()
        .filter(|item| item.item_type == cycle_store::ItemType::Topic)
        .map(|item| flatten_inline(&neutralize_attribution(&item.text, &person_names, lang)))
        .filter(|s| !s.is_empty())
        .collect();
    if topics.is_empty() {
        topics = draft
            .sections
            .iter()
            .map(|sec| {
                let title =
                    flatten_inline(&neutralize_attribution(&sec.title, &person_names, lang));
                let desc = flatten_inline(&neutralize_attribution(
                    &sec.description,
                    &person_names,
                    lang,
                ));
                if desc.is_empty() {
                    title
                } else if title.is_empty() {
                    desc
                } else {
                    format!("{title}: {desc}")
                }
            })
            .filter(|s| !s.is_empty())
            .collect();
    }
    if !topics.is_empty() {
        out.push_str(&format!("\n## {topics_heading}\n\n"));
        for t in topics {
            out.push_str(&format!("- {t}\n"));
        }
    }

    Ok(out)
}

/// Render a neutral meeting summary `.md` (what the meeting was about, decisions, topics)
/// without attributing statements to people or `Speaker_NN` labels.
#[cfg(test)]
pub fn render_neutral_summary_markdown(
    store: &Store,
    meeting_id: &str,
    meeting_dir: &Path,
) -> IpcResult<String> {
    let snap = collect_export_snapshot(store, meeting_id)?;
    render_neutral_summary_markdown_from_snapshot(&snap, meeting_dir)
}

/// Write a neutral meeting summary `.md` from a pre-fetched [`ExportSnapshot`].
pub fn save_neutral_summary_as_from_snapshot(
    snap: &ExportSnapshot,
    meeting_dir: &Path,
    dest: &str,
) -> IpcResult<String> {
    let path = validate_save_target(dest, "md", "Markdown")?;
    let md = render_neutral_summary_markdown_from_snapshot(snap, meeting_dir)?;
    write_atomic(&path, &md)?;
    Ok(path.to_string_lossy().into_owned())
}

/// Write a neutral meeting summary `.md` to the file chosen in the "Save as" dialog.
#[cfg(test)]
pub fn save_neutral_summary_as(
    store: &Store,
    meeting_id: &str,
    meeting_dir: &Path,
    dest: &str,
) -> IpcResult<String> {
    let snap = collect_export_snapshot(store, meeting_id)?;
    save_neutral_summary_as_from_snapshot(&snap, meeting_dir, dest)
}

/// Write the report note of a meeting to the file chosen in the "Save as" dialog. The operating
/// system dialog has already asked about replacing an existing file; the folder is never created.
#[cfg(test)]
pub fn save_meeting_note_as(
    repos: &[CycleRepoSetting],
    store: &Store,
    meeting_id: &str,
    meeting_dir: &Path,
    dest: &str,
) -> IpcResult<String> {
    let path = validate_save_target(dest, "md", "Markdown")?;
    let (_, _, report_md) = render_report_markdown(repos, store, meeting_id, meeting_dir)?;
    write_atomic(&path, &report_md)?;
    Ok(path.to_string_lossy().into_owned())
}

/// Write the report note of a meeting without holding the `Store` lock during file I/O.
pub fn save_meeting_note_as_from_snapshot(
    repos: &[CycleRepoSetting],
    snap: &ExportSnapshot,
    meeting_dir: &Path,
    dest: &str,
) -> IpcResult<String> {
    let path = validate_save_target(dest, "md", "Markdown")?;
    let files = DraftFiles::new(meeting_dir);
    let report_md = if let Some(custom) = draft_commands::load_report_override(meeting_dir)? {
        custom
    } else if files.exists() {
        let mut draft = files.load().map_err(draft_commands::draft_error)?;
        if let Some(bundle) = snap.speaker_sync.as_ref() {
            crate::speaker_commands::refresh_draft_from_bundle(bundle, &mut draft);
        }
        if snap.skip_tasks {
            queue::draft::filter_tasks_from_draft(&mut draft);
        }
        let located = crate::cycles::locate(repos, &draft.cycle)?;
        let people = draft_commands::ReportPeople {
            profiles: snap.participants.clone(),
            voices: snap.voices.clone(),
        };
        let transcript = queue::transcript::TranscriptFiles::new(meeting_dir)
            .view()
            .ok();
        draft_commands::render(
            located.as_ref(),
            &people,
            transcript.as_ref(),
            &draft,
            cycle_store::Variant::Markdown,
        )?
        .0
    } else {
        let date = format_iso_date(snap.started_unix_ms);
        let title = if snap.title.trim().is_empty() {
            "Meeting"
        } else {
            snap.title.trim()
        };
        format!(
            "# {title}\n\n- **Date:** {date}\n- **Project:** {}\n",
            snap.fallback_cycle
        )
    };
    write_atomic(&path, &report_md)?;
    Ok(path.to_string_lossy().into_owned())
}

/// Write an exported Excel (`.xlsx`) workbook to the file chosen in the "Save as" dialog.
pub fn save_export_file(dest: &str, bytes: &[u8]) -> IpcResult<String> {
    let path = validate_save_target(dest, "xlsx", "Excel")?;
    fs::write(&path, bytes)?;
    Ok(path.to_string_lossy().into_owned())
}

/// Automatically export `<dir>/<cycle>/<date>/report.md`, `transcript.md` and `img/*` when
/// project `local_save_enabled` OR global `settings.local_save_enabled` is true.
pub fn auto_export_if_enabled_with(
    repos: &[CycleRepoSetting],
    store: &Store,
    settings: &Settings,
    data_dir: &Path,
    meeting_id: &str,
    meeting_dir: &Path,
    protected: &Protected,
) -> IpcResult<Option<PathBuf>> {
    let Some(base_dir) = auto_export_base_dir(store, settings, data_dir, meeting_id)? else {
        return Ok(None);
    };
    check_export_base(&base_dir, data_dir, protected)?;
    let report_path = export_to_local_folder(repos, store, meeting_id, meeting_dir, &base_dir)?;
    Ok(Some(report_path))
}

/// Where the automatic export of the meeting goes; `None` when it is switched off.
fn auto_export_base_dir(
    store: &Store,
    settings: &Settings,
    data_dir: &Path,
    meeting_id: &str,
) -> IpcResult<Option<PathBuf>> {
    let cycle_id = store
        .get_report_settings(meeting_id)?
        .and_then(|r| r.cycle_id);
    let prefs = cycle_id
        .as_deref()
        .and_then(|cid| store.get_project_prefs(cid).ok());

    let project_enabled = prefs.as_ref().is_some_and(|p| p.local_save_enabled);
    let global_enabled = settings.local_save_enabled;
    if !project_enabled && !global_enabled {
        return Ok(None);
    }

    let base_dir = if project_enabled
        && prefs
            .as_ref()
            .is_some_and(|p| !p.local_save_dir.trim().is_empty())
    {
        PathBuf::from(prefs.unwrap().local_save_dir.trim())
    } else if !settings.local_save_dir.trim().is_empty() {
        PathBuf::from(settings.local_save_dir.trim())
    } else if let Some(p) = prefs.filter(|p| !p.local_save_dir.trim().is_empty()) {
        PathBuf::from(p.local_save_dir.trim())
    } else {
        default_local_save_dir(data_dir)
    };

    Ok(Some(base_dir))
}

/// The `<project>/<date>` folder of a meeting's export, as [`render_report_markdown`] names it.
fn export_folder(
    store: &Store,
    meeting: &store::Meeting,
    meeting_dir: &Path,
) -> IpcResult<(String, String)> {
    let draft: Option<serde_json::Value> = fs::read(meeting_dir.join("work").join("draft.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok());
    let field = |key: &str| {
        draft
            .as_ref()
            .and_then(|d| d.get(key))
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
            .map(str::to_string)
    };
    let cycle = match field("cycle") {
        Some(cycle) => cycle,
        None => store
            .get_report_settings(&meeting.id)?
            .and_then(|s| s.cycle_id)
            .unwrap_or_else(|| "general".to_string()),
    };
    let date = field("date").unwrap_or_else(|| format_iso_date(meeting.started_unix_ms));
    Ok((cycle, date))
}

/// The automatic export of a meeting whose names changed. A refresh never takes anything away:
/// a meeting without a report is not exported (that would write a stub), nor is one whose
/// export folder a newer meeting with a report or a transcript shares.
pub fn refresh_export_with(
    repos: &[CycleRepoSetting],
    store: &Store,
    settings: &Settings,
    data_dir: &Path,
    meeting_id: &str,
    meeting_dir: &Path,
    protected: &Protected,
) -> IpcResult<Option<PathBuf>> {
    if !DraftFiles::new(meeting_dir).exists() {
        return Ok(None);
    }
    let Some(base_dir) = auto_export_base_dir(store, settings, data_dir, meeting_id)? else {
        return Ok(None);
    };
    let meeting = store
        .get_meeting(meeting_id)?
        .ok_or_else(|| IpcError::new("not_found", "meeting not found"))?
        .meeting;
    let Some(root) = draft_commands::store_meeting_root(store, meeting_id, meeting_dir) else {
        return Ok(None);
    };
    let folder = export_folder(store, &meeting, meeting_dir)?;
    // A meeting with a folder of its own takes nothing from another by being refreshed.
    let has_own = owned_export_dir(&base_dir.join(&folder.0), &folder.1, meeting_id)?.is_some();
    let others = if has_own {
        Vec::new()
    } else {
        store.list_summaries()?
    };
    for other in others {
        let other = other.meeting;
        if other.started_unix_ms <= meeting.started_unix_ms {
            continue;
        }
        let dir = root.join(&other.dir);
        let exports =
            DraftFiles::new(&dir).exists() || dir.join("work").join("transcript.json").is_file();
        if exports
            && export_folder(store, &other, &dir)? == folder
            && auto_export_base_dir(store, settings, data_dir, &other.id)?.as_ref()
                == Some(&base_dir)
        {
            return Ok(None);
        }
    }
    check_export_base(&base_dir, data_dir, protected)?;
    export_to_local_folder(repos, store, meeting_id, meeting_dir, &base_dir).map(Some)
}

/// Tauri state wrapper for [`refresh_export_with`].
pub fn refresh_export(state: &AppState, meeting_id: &str) -> IpcResult<Option<PathBuf>> {
    let dir = meeting_dir(state, meeting_id)?;
    let repos = state.cycle_repos();
    let settings = state.settings()?;
    let data_dir = state.data_dir().to_path_buf();
    let protected = export_protected(state)?;
    state.with_store_ipc(|s| {
        refresh_export_with(
            &repos, s, &settings, &data_dir, meeting_id, &dir, &protected,
        )
    })
}

/// The folders no export may go to: application and Windows folders, and the folder the
/// recordings go to now.
pub(crate) fn export_protected(state: &AppState) -> IpcResult<Protected> {
    Ok(Protected {
        refused: crate::knowledge_commands::refused_folders(state),
        left_out: vec![state.recordings_root()?],
    })
}

/// Tauri state wrapper for [`auto_export_if_enabled_with`].
pub fn auto_export_if_enabled(state: &AppState, meeting_id: &str) -> IpcResult<Option<PathBuf>> {
    let dir = meeting_dir(state, meeting_id)?;
    let repos = state.cycle_repos();
    let settings = state.settings()?;
    let data_dir = state.data_dir().to_path_buf();
    let protected = export_protected(state)?;
    state.with_store_ipc(|s| {
        auto_export_if_enabled_with(
            &repos, s, &settings, &data_dir, meeting_id, &dir, &protected,
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use store::{Meeting, MeetingState, ReportSettings};

    #[cfg(windows)]
    #[test]
    fn a_folder_for_approved_copies_stays_on_this_computer() {
        for path in [
            "//server/share/notes",
            r"\\server\share\notes",
            r"\\?\UNC\server\share",
            r"\\.\pipe\x",
            "notes",
            r"C:notes",
            r"C:\kept\..\elsewhere",
        ] {
            assert_eq!(local_target(Path::new(path), 0), None, "{path}");
            let e = approved_copy_base(Path::new(path), &Protected::default()).unwrap_err();
            assert!(
                e.message.contains("not a network location"),
                "{path}: {e:?}"
            );
        }

        // A junction is resolved before anything is created behind it.
        let dir = test_tmp::TestDir::new("export-approved-junction");
        let refused = dir.path().join("appdata");
        fs::create_dir_all(&refused).unwrap();
        let link = dir.path().join("link");
        let made = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .args([&link, &refused])
            .output()
            .unwrap();
        assert!(made.status.success());
        let protected = Protected {
            refused: vec![refused.clone()],
            left_out: Vec::new(),
        };
        assert!(approved_copy_base(&link.join("notes"), &protected).is_err());
        assert!(!refused.join("notes").exists());
        fs::remove_dir(&link).unwrap();
    }

    fn seed_meeting(store: &Store, id: &str, cycle_id: Option<&str>) {
        store
            .create_meeting(&Meeting {
                id: id.into(),
                title: "Test Meeting".into(),
                started_unix_ms: 1_795_500_000_000,
                duration_ms: Some(10_000),
                state: MeetingState::Stopped,
                dir: id.into(),
            })
            .unwrap();
        if let Some(cid) = cycle_id {
            store
                .set_report_settings(
                    id,
                    &ReportSettings {
                        cycle_id: Some(cid.into()),
                        ..Default::default()
                    },
                )
                .unwrap();
        }
    }

    #[test]
    fn copy_screenshots_rejects_traversal_absolute_and_non_image_paths() {
        let dir = test_tmp::TestDir::new("export-traversal");
        let store = Store::open_in_memory().unwrap();
        seed_meeting(&store, "m1", Some("ALPHA"));

        fs::write(dir.path().join("secret.txt"), b"top-secret").unwrap();
        fs::write(dir.path().join("outside.png"), b"outside-png").unwrap();

        let meeting_dir = dir.path().join("rec").join("m1");
        fs::create_dir_all(meeting_dir.join("work")).unwrap();
        fs::create_dir_all(meeting_dir.join("img")).unwrap();
        fs::write(meeting_dir.join("img").join("valid.png"), b"ok-png").unwrap();
        fs::write(meeting_dir.join("img").join("notes.txt"), b"not-an-image").unwrap();
        fs::write(
            meeting_dir.join("work").join("draft.json"),
            serde_json::json!({
                "cycle": "ALPHA",
                "date": "2026-11-24",
                "summary": "Summary",
                "key_screenshots": [
                    "../secret.txt",
                    "../../secret.txt",
                    "../../outside.png",
                    "C:\\Windows\\win.ini",
                    "/etc/passwd",
                    "",
                    "img/notes.txt",
                    "img/valid.png"
                ]
            })
            .to_string(),
        )
        .unwrap();

        let base_dir = dir.path().join("exports");
        let report_path =
            export_to_local_folder(&[], &store, "m1", &meeting_dir, &base_dir).unwrap();
        assert!(report_path.is_file());

        let img_dir = base_dir.join("ALPHA").join("2026-11-24").join("img");
        assert!(img_dir.join("valid.png").is_file());
        assert!(!img_dir.join("secret.txt").exists());
        assert!(!img_dir.join("outside.png").exists());
        assert!(!img_dir.join("win.ini").exists());
        assert!(!img_dir.join("passwd").exists());
        assert!(!img_dir.join("notes.txt").exists());
    }

    #[test]
    fn export_to_local_folder_rejects_unsafe_cycle_and_date_segments() {
        let dir = test_tmp::TestDir::new("export-segments");
        let store = Store::open_in_memory().unwrap();
        seed_meeting(&store, "m1", Some("ALPHA"));
        let meeting_dir = dir.path().join("rec").join("m1");
        fs::create_dir_all(meeting_dir.join("work")).unwrap();
        let base_dir = dir.path().join("exports");

        let bad_cases = [
            ("../evil", "2026-11-24"),
            ("a/b", "2026-11-24"),
            ("a\\b", "2026-11-24"),
            ("C:foo", "2026-11-24"),
            (".hidden", "2026-11-24"),
            ("CON", "2026-11-24"),
            ("nul.txt", "2026-11-24"),
            ("ALPHA", "../escape"),
            ("ALPHA", "2026/11/24"),
            ("ALPHA", "2026\\11\\24"),
            ("ALPHA", ".."),
            ("ALPHA", ".dot"),
            ("ALPHA", "LPT1"),
        ];

        for (cycle, date) in bad_cases {
            fs::write(
                meeting_dir.join("work").join("draft.json"),
                serde_json::json!({
                    "cycle": cycle,
                    "date": date,
                    "summary": "Summary"
                })
                .to_string(),
            )
            .unwrap();
            let err =
                export_to_local_folder(&[], &store, "m1", &meeting_dir, &base_dir).unwrap_err();
            assert_eq!(err.code, "invalid", "expected invalid for {cycle}/{date}");
        }
    }

    #[test]
    fn save_meeting_note_as_writes_only_absolute_md_files_in_existing_folders() {
        let dir = test_tmp::TestDir::new("save-note-as");
        let store = Store::open_in_memory().unwrap();
        seed_meeting(&store, "m1", Some("ALPHA"));
        let meeting_dir = dir.path().join("rec").join("m1");
        fs::create_dir_all(meeting_dir.join("work")).unwrap();

        let target = dir.path().join("note.md");
        let written =
            save_meeting_note_as(&[], &store, "m1", &meeting_dir, &target.to_string_lossy())
                .unwrap();
        assert_eq!(PathBuf::from(&written), target);
        assert!(fs::read_to_string(&target)
            .unwrap()
            .contains("Test Meeting"));

        let bad = [
            dir.path().join("note.txt").to_string_lossy().into_owned(),
            dir.path().join("note").to_string_lossy().into_owned(),
            dir.path().join(".md").to_string_lossy().into_owned(),
            dir.path()
                .join("missing")
                .join("n.md")
                .to_string_lossy()
                .into_owned(),
            "relative.md".to_string(),
            String::new(),
        ];
        for dest in bad {
            let err = save_meeting_note_as(&[], &store, "m1", &meeting_dir, &dest).unwrap_err();
            assert_eq!(err.code, "invalid", "expected invalid for {dest:?}");
        }
        assert!(!dir.path().join("note.txt").exists());
    }

    #[test]
    fn default_local_save_dir_uses_documents_and_preserves_configured_dir() {
        let data_dir = Path::new("C:/Users/Alice/AppData/Roaming/BlahBlahBot");
        let default_dir =
            default_local_save_dir_with(Some(std::ffi::OsStr::new("C:/Users/Alice")), data_dir);
        assert_eq!(
            default_dir,
            PathBuf::from("C:/Users/Alice")
                .join("Documents")
                .join("Blah Blah Bot")
                .join("notes")
        );

        let fallback = default_local_save_dir_with(None, data_dir);
        assert_eq!(
            fallback,
            PathBuf::from("C:/Users/Alice/AppData/Roaming/notes")
        );

        // An already-configured folder in ProjectPrefs or Settings stays untouched.
        let store = Store::open_in_memory().unwrap();
        store
            .set_project_prefs(&store::ProjectPrefs {
                cycle_id: "NOMAD".into(),
                local_save_enabled: true,
                local_save_dir: "D:/CustomNotes".into(),
                ..Default::default()
            })
            .unwrap();
        let prefs = store.get_project_prefs("NOMAD").unwrap();
        assert_eq!(prefs.local_save_dir, "D:/CustomNotes");
    }

    #[test]
    fn a_refresh_writes_no_stub_and_keeps_the_newer_export_of_the_same_day() {
        let dir = test_tmp::TestDir::new("refresh-export");
        let store = Store::open_in_memory().unwrap();
        let out = dir.path().join("out");
        let settings = Settings {
            local_save_enabled: true,
            local_save_dir: out.to_string_lossy().into_owned(),
            ..Settings::default()
        };
        for (id, started, draft) in [
            ("m-old", 1_700_000_000_000_i64, Some("Older")),
            ("m-new", 1_700_000_100_000, Some("Newer")),
            ("m-bare", 1_700_000_200_000, None),
        ] {
            store
                .create_meeting(&Meeting {
                    id: id.into(),
                    title: id.into(),
                    started_unix_ms: started,
                    duration_ms: None,
                    state: MeetingState::Stopped,
                    dir: id.into(),
                })
                .unwrap();
            let work = dir.path().join(id).join("work");
            fs::create_dir_all(&work).unwrap();
            if let Some(summary) = draft {
                fs::write(
                    work.join("draft.json"),
                    serde_json::json!({
                        "version": 1,
                        "meeting_id": id,
                        "meeting_type": null,
                        "template": null,
                        "cycle": "general",
                        "date": "2026-11-16",
                        "language": "en",
                        "mode": "fixed",
                        "summary": summary,
                        "sections": [],
                        "items": [],
                        "status_proposals": [],
                        "warnings": []
                    })
                    .to_string(),
                )
                .unwrap();
            }
        }
        let refresh = |id: &str| {
            refresh_export_with(
                &[],
                &store,
                &settings,
                dir.path(),
                id,
                &dir.path().join(id),
                &Protected::default(),
            )
            .unwrap()
        };

        assert_eq!(refresh("m-old"), None);
        // No report: a stub would be written over whatever the folder holds.
        assert_eq!(refresh("m-bare"), None);
        let report = refresh("m-new").unwrap();
        assert_eq!(refresh("m-old"), None);
        let text = fs::read_to_string(report).unwrap();
        assert!(text.contains("Newer"), "{text}");
    }

    #[test]
    fn render_report_markdown_resolves_store_only_participant_names() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open_in_memory().unwrap();
        let meeting_dir = dir.path().join("m-store-p");
        fs::create_dir_all(meeting_dir.join("work")).unwrap();

        store
            .create_meeting(&store::Meeting {
                id: "m-store-p".into(),
                title: "Ad-hoc sync".into(),
                started_unix_ms: 1_700_000_000_000,
                duration_ms: None,
                state: store::MeetingState::Stopped,
                dir: "m-store-p".into(),
            })
            .unwrap();
        store
            .create_participant("pmarek", "Marek Nowak", 1_700_000_000_000)
            .unwrap();
        let draft = serde_json::json!({
            "version": 1,
            "meeting_id": "m-store-p",
            "meeting_type": null,
            "template": null,
            "cycle": "general",
            "date": "2026-11-16",
            "language": "en",
            "mode": "fixed",
            "short_title": "Ad-hoc sync",
            "summary": "Quick sync.",
            "sections": [],
            "items": [{
                "id": "i001",
                "type": "task",
                "text": "Send follow-up notes",
                "assignee": "pmarek",
                "assignees": ["pmarek"],
                "due": null,
                "certainty": { "assignee": "stated", "due": "unknown" },
                "section": null,
                "relates_to": null,
                "source": null,
                "edited": false
            }],
            "status_proposals": [],
            "warnings": []
        });
        fs::write(
            meeting_dir.join("work").join("draft.json"),
            serde_json::to_string_pretty(&draft).unwrap(),
        )
        .unwrap();

        let (_, _, md) = render_report_markdown(&[], &store, "m-store-p", &meeting_dir).unwrap();
        assert!(
            md.contains("Marek Nowak"),
            "exported markdown should resolve store-only participant: {md}"
        );
        assert!(
            !md.contains("pmarek"),
            "exported markdown must not leak raw store participant id: {md}"
        );
    }

    #[test]
    fn save_transcript_as_writes_md_with_current_speaker_names() {
        let dir = test_tmp::TestDir::new("save-transcript-as");
        let store = Store::open_in_memory().unwrap();
        seed_meeting(&store, "m1", None);
        store
            .create_participant("p-alice", "Alice", 1_700_000_000_000)
            .unwrap();
        store
            .put_meeting_voices(
                "m1",
                &[store::VoiceRow {
                    voice_id: "mic:SPEAKER_00".into(),
                    track: "mic".into(),
                    label: "SPEAKER_00".into(),
                    speech_ms: 5_000,
                    decision: store::VoiceDecision::Auto,
                    score: None,
                    matched_participant: None,
                    assigned_participant: Some("p-alice".into()),
                    confirmed: true,
                    auto_confirmed: false,
                    merged_into: None,
                    embedding: Vec::new(),
                }],
            )
            .unwrap();

        let meeting_dir = dir.path().join("m1");
        fs::create_dir_all(meeting_dir.join("work")).unwrap();
        fs::write(
            meeting_dir.join("work").join("transcript.json"),
            serde_json::json!({
                "version": 1,
                "meeting_id": "m1",
                "language": "en",
                "speakers": [
                    { "id": "mic:SPEAKER_00", "label": "Speaker 1", "kind": "voice", "track": "mic" },
                    { "id": "sys:SPEAKER_01", "label": "Speaker 2", "kind": "voice", "track": "sys" }
                ],
                "segments": [
                    { "id": 1, "track": "mic", "start_ms": 0, "end_ms": 3000, "speaker": "mic:SPEAKER_00", "text": "Hello team.", "words": [] },
                    { "id": 2, "track": "sys", "start_ms": 65000, "end_ms": 70000, "speaker": "sys:SPEAKER_01", "text": "Ready to start.", "words": [] }
                ]
            })
            .to_string(),
        )
        .unwrap();

        let target = dir.path().join("transcript.md");
        let saved =
            save_transcript_as(&store, "m1", &meeting_dir, &target.to_string_lossy()).unwrap();
        assert_eq!(PathBuf::from(&saved), target);
        let content = fs::read_to_string(&target).unwrap();
        assert!(content.contains("# Test Meeting"));
        assert!(content.contains("- **Date:** "));
        assert!(content.contains("[00:00] Alice: Hello team."));
        assert!(content.contains("[01:05] Speaker 2: Ready to start."));

        // Rejects non-.md targets.
        let bad = dir.path().join("transcript.txt");
        let err =
            save_transcript_as(&store, "m1", &meeting_dir, &bad.to_string_lossy()).unwrap_err();
        assert_eq!(err.code, "invalid");
    }

    #[test]
    fn save_neutral_summary_as_strips_people_and_speaker_labels_and_requires_draft() {
        let dir = test_tmp::TestDir::new("save-neutral-summary");
        let store = Store::open_in_memory().unwrap();
        seed_meeting(&store, "m1", Some("ALPHA"));
        store
            .create_participant("p-alice", "Alice Example", 1_700_000_000_000)
            .unwrap();
        let meeting_dir = dir.path().join("m1");
        fs::create_dir_all(meeting_dir.join("work")).unwrap();

        // Missing draft returns no_draft.
        let target = dir.path().join("summary.md");
        let err = save_neutral_summary_as(&store, "m1", &meeting_dir, &target.to_string_lossy())
            .unwrap_err();
        assert_eq!(err.code, "no_draft");

        let draft = serde_json::json!({
            "version": 1,
            "meeting_id": "m1",
            "meeting_type": null,
            "template": null,
            "cycle": "ALPHA",
            "date": "2026-11-16",
            "language": "en",
            "mode": "fixed",
            "short_title": "Release readiness",
            "summary": "Alice Example said that release 2.0 is ready and Speaker_01 agreed.",
            "sections": [{ "id": "sec1", "title": "Release plan", "description": "" }],
            "items": [
                {
                    "id": "i001",
                    "type": "decision",
                    "text": "Alice proposed to ship on Friday.",
                    "assignee": null,
                    "due": null,
                    "certainty": { "assignee": "unknown", "due": "unknown" },
                    "section": "sec1",
                    "relates_to": null,
                    "source": null,
                    "edited": false
                },
                {
                    "id": "i002",
                    "type": "topic",
                    "text": "mic-2:SPEAKER_00: Deployment checklist",
                    "assignee": null,
                    "due": null,
                    "certainty": { "assignee": "unknown", "due": "unknown" },
                    "section": "sec1",
                    "relates_to": null,
                    "source": null,
                    "edited": false
                },
                {
                    "id": "i003",
                    "type": "task",
                    "text": "Alice will tag the release",
                    "assignee": "p-alice",
                    "due": null,
                    "certainty": { "assignee": "stated", "due": "unknown" },
                    "section": "sec1",
                    "relates_to": null,
                    "source": null,
                    "edited": false
                }
            ],
            "status_proposals": [],
            "warnings": []
        });
        fs::write(
            meeting_dir.join("work").join("draft.json"),
            serde_json::to_string_pretty(&draft).unwrap(),
        )
        .unwrap();

        let saved =
            save_neutral_summary_as(&store, "m1", &meeting_dir, &target.to_string_lossy()).unwrap();
        assert_eq!(PathBuf::from(&saved), target);
        let content = fs::read_to_string(&target).unwrap();
        assert!(content.contains("# Release readiness"));
        assert!(content.contains("## Summary"));
        assert!(content.contains("## Decisions"));
        assert!(content.contains("## Topics"));
        assert!(content.contains("Ship on Friday."));
        assert!(content.contains("Deployment checklist"));
        assert!(
            !content.contains("Alice"),
            "must not attribute to Alice: {content}"
        );
        assert!(
            !content.contains("Speaker_01") && !content.contains("SPEAKER_00"),
            "must not contain speaker labels: {content}"
        );
        assert!(
            !content.contains("tag the release"),
            "neutral summary should focus on summary/decisions/topics, not individual tasks: {content}"
        );
    }

    #[test]
    fn neutral_summary_handles_unicode_common_words_sections_fallback_and_validation() {
        let dir = test_tmp::TestDir::new("neutral-edge-cases");
        let meeting_dir = dir.join("m-edge");
        fs::create_dir_all(meeting_dir.join("work")).unwrap();
        let store = Store::open_in_memory().unwrap();
        store
            .create_meeting(&store::Meeting {
                id: "m-edge".into(),
                title: "   ".into(),
                started_unix_ms: 1_763_251_200_000,
                duration_ms: Some(120_000),
                state: store::MeetingState::Stopped,
                dir: "m-edge".into(),
            })
            .unwrap();
        // Global participant NOT in this meeting (should not corrupt prose).
        store
            .create_participant("p-may", "May Unrelated", 1_763_251_200_000)
            .unwrap();
        // Meeting participants including ambiguous short first names and Unicode Turkish İ.
        store
            .create_participant("p-will", "Will Smith", 1_763_251_200_000)
            .unwrap();
        store
            .create_participant("p-ismail", "İsmail Kaya", 1_763_251_200_000)
            .unwrap();
        store
            .put_meeting_voices(
                "m-edge",
                &[
                    store::VoiceRow {
                        voice_id: "mic:SPEAKER_00".into(),
                        track: "mic".into(),
                        label: "SPEAKER_00".into(),
                        speech_ms: 5_000,
                        decision: store::VoiceDecision::Auto,
                        score: None,
                        matched_participant: None,
                        assigned_participant: Some("p-will".into()),
                        confirmed: true,
                        auto_confirmed: false,
                        merged_into: None,
                        embedding: Vec::new(),
                    },
                    store::VoiceRow {
                        voice_id: "sys:SPEAKER_01".into(),
                        track: "sys".into(),
                        label: "SPEAKER_01".into(),
                        speech_ms: 5_000,
                        decision: store::VoiceDecision::Auto,
                        score: None,
                        matched_participant: None,
                        assigned_participant: Some("p-ismail".into()),
                        confirmed: true,
                        auto_confirmed: false,
                        merged_into: None,
                        embedding: Vec::new(),
                    },
                ],
            )
            .unwrap();

        let draft = serde_json::json!({
            "version": 1,
            "meeting_id": "m-edge",
            "cycle": "NOMAD",
            "date": "2026-11-16",
            "language": "en",
            "mode": "by-type",
            "template": null,
            "meeting_type": null,
            "short_title": "",
            "summary": "Release in May will ship in Jan 2026. Will Smith and İsmail Kaya reviewed MÓWCA_02.\nWill said that we are ready.",
            "sections": [
                { "id": "sec1", "title": "Scope", "description": "Line one\nLine two" }
            ],
            "items": [
                {
                    "id": "i001",
                    "type": "decision",
                    "text": "Keep\nmultiline decision intact",
                    "assignee": null,
                    "due": null,
                    "certainty": { "assignee": "unknown", "due": "unknown" },
                    "section": "sec1",
                    "relates_to": null,
                    "source": null,
                    "edited": false
                }
            ],
            "status_proposals": [],
            "warnings": []
        });
        fs::write(
            meeting_dir.join("work").join("draft.json"),
            serde_json::to_string_pretty(&draft).unwrap(),
        )
        .unwrap();

        // Extension validation rejects non-.md targets.
        let bad_target = dir.join("summary.txt");
        let err = save_neutral_summary_as(
            &store,
            "m-edge",
            &meeting_dir,
            &bad_target.to_string_lossy(),
        )
        .unwrap_err();
        assert_eq!(err.code, "invalid");

        let md = render_neutral_summary_markdown(&store, "m-edge", &meeting_dir).unwrap();
        // Fallback title when both short_title and meeting.title are blank.
        assert!(md.starts_with("# Meeting Summary\n"));
        // Common words "May", "will", "Jan" are NOT corrupted into "the team".
        assert!(md.contains("Release in May will ship in Jan 2026."), "{md}");
        // Full names & Unicode İ and MÓWCA_02 ARE redacted.
        assert!(!md.contains("Will Smith"), "{md}");
        assert!(!md.contains("İsmail"), "{md}");
        assert!(!md.contains("MÓWCA_02"), "{md}");
        // Speaker-label context "Will said that we are ready." is cleaned up.
        assert!(md.contains("We are ready."), "{md}");
        // Multiline decision and sections fallback are flattened into single-line bullets.
        assert!(md.contains("- Keep multiline decision intact\n"), "{md}");
        assert!(md.contains("- Scope: Line one Line two\n"), "{md}");
    }

    #[test]
    fn transcript_download_handles_excluded_segments_empty_list_and_errors() {
        let dir = test_tmp::TestDir::new("transcript-edge-cases");
        let meeting_dir = dir.join("m-tr");
        fs::create_dir_all(meeting_dir.join("work")).unwrap();
        let store = Store::open_in_memory().unwrap();

        // Missing meeting -> not_found.
        let err = render_transcript_download_markdown(&store, "missing", &meeting_dir).unwrap_err();
        assert_eq!(err.code, "not_found");

        store
            .create_meeting(&store::Meeting {
                id: "m-tr".into(),
                title: "  ".into(),
                started_unix_ms: 1_763_251_200_000,
                duration_ms: Some(10_000),
                state: store::MeetingState::Stopped,
                dir: "m-tr".into(),
            })
            .unwrap();

        // Missing transcript file -> not_ready.
        let err = render_transcript_download_markdown(&store, "m-tr", &meeting_dir).unwrap_err();
        assert_eq!(err.code, "not_ready");

        // Corrupt JSON -> invalid (NOT not_ready).
        fs::write(meeting_dir.join("work").join("transcript.json"), "{bad").unwrap();
        let err = render_transcript_download_markdown(&store, "m-tr", &meeting_dir).unwrap_err();
        assert_eq!(err.code, "invalid");

        // All segments excluded -> _No transcript segments._ + fallback title "# Meeting".
        let raw = serde_json::json!({
            "version": 1,
            "meeting_id": "m-tr",
            "duration_ms": 10000,
            "language": "en",
            "speakers": [{ "id": "mic:SPEAKER_00", "label": "Speaker 1", "kind": "voice", "track": "mic" }],
            "segments": [{
                "id": 1,
                "track": "mic",
                "speaker": "mic:SPEAKER_00",
                "start_ms": 0,
                "end_ms": 1000,
                "text": "hello\nworld",
                "words": []
            }]
        });
        fs::write(
            meeting_dir.join("work").join("transcript.json"),
            serde_json::to_string_pretty(&raw).unwrap(),
        )
        .unwrap();
        let md_active = render_transcript_download_markdown(&store, "m-tr", &meeting_dir).unwrap();
        assert!(md_active.starts_with("# Meeting\n"), "{md_active}");
        assert!(
            md_active.contains("[00:00] Speaker 1: hello world\n"),
            "{md_active}"
        );

        TranscriptFiles::new(&meeting_dir)
            .set_edit(
                1,
                queue::transcript::SegmentEdit {
                    text: None,
                    excluded: true,
                },
            )
            .unwrap();
        let md_empty = render_transcript_download_markdown(&store, "m-tr", &meeting_dir).unwrap();
        assert!(md_empty.contains("_No transcript segments._"), "{md_empty}");
    }

    #[test]
    fn save_export_file_writes_xlsx_and_rejects_bad_paths() {
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("items.xlsx");
        let payload = b"PK\x03\x04mock-xlsx";

        let written = save_export_file(target.to_str().unwrap(), payload).unwrap();
        assert_eq!(PathBuf::from(&written), target);
        assert_eq!(fs::read(&target).unwrap(), payload);

        let wrong_ext = tmp.path().join("items.txt");
        assert!(save_export_file(wrong_ext.to_str().unwrap(), payload).is_err());

        let missing_dir = tmp.path().join("no-such-dir").join("items.xlsx");
        assert!(save_export_file(missing_dir.to_str().unwrap(), payload).is_err());
    }

    #[test]
    fn neutral_summary_localizes_polish_headings_and_attributions_without_english_leftovers() {
        let dir = test_tmp::TestDir::new("neutral-summary-pl");
        let store = Store::open_in_memory().unwrap();
        seed_meeting(&store, "m-pl", Some("ALPHA"));
        store
            .create_participant("p-anna", "Anna Kowalska", 1_700_000_000_000)
            .unwrap();
        let meeting_dir = dir.path().join("m-pl");
        fs::create_dir_all(meeting_dir.join("work")).unwrap();

        let draft = serde_json::json!({
            "version": 1,
            "meeting_id": "m-pl",
            "meeting_type": null,
            "template": null,
            "cycle": "ALPHA",
            "date": "2026-11-16",
            "language": "pl",
            "mode": "fixed",
            "short_title": "Plan wdrożenia",
            "summary": "Anna Kowalska powiedziała, że wdrożenie jest gotowe, a Speaker_01 potwierdził termin.",
            "sections": [{ "id": "sec1", "title": "Harmonogram", "description": "" }],
            "items": [
                {
                    "id": "i001",
                    "type": "decision",
                    "text": "Anna zaproponowała wdrożenie w piątek.",
                    "assignee": null,
                    "due": null,
                    "certainty": { "assignee": "unknown", "due": "unknown" },
                    "section": "sec1",
                    "relates_to": null,
                    "source": null,
                    "edited": false
                },
                {
                    "id": "i002",
                    "type": "topic",
                    "text": "mic-1:SPEAKER_00: Lista kontrolna wdrożenia",
                    "assignee": null,
                    "due": null,
                    "certainty": { "assignee": "unknown", "due": "unknown" },
                    "section": "sec1",
                    "relates_to": null,
                    "source": null,
                    "edited": false
                },
                {
                    "id": "i003",
                    "type": "task",
                    "text": "Anna przygotuje notatkę",
                    "assignee": "p-anna",
                    "due": null,
                    "certainty": { "assignee": "stated", "due": "unknown" },
                    "section": "sec1",
                    "relates_to": null,
                    "source": null,
                    "edited": false
                }
            ],
            "status_proposals": [],
            "warnings": []
        });
        fs::write(
            meeting_dir.join("work").join("draft.json"),
            serde_json::to_string_pretty(&draft).unwrap(),
        )
        .unwrap();

        let md = render_neutral_summary_markdown(&store, "m-pl", &meeting_dir).unwrap();
        assert!(md.contains("# Plan wdrożenia"), "{md}");
        assert!(md.contains("- **Data:** 2026-11-16"), "{md}");
        assert!(md.contains("## Podsumowanie"), "{md}");
        assert!(md.contains("## Decyzje"), "{md}");
        assert!(md.contains("## Tematy"), "{md}");
        assert!(
            md.contains("Powiedziano, że wdrożenie jest gotowe, a potwierdzono termin."),
            "{md}"
        );
        assert!(md.contains("- Zaproponowano wdrożenie w piątek."), "{md}");
        assert!(md.contains("Lista kontrolna wdrożenia"), "{md}");
        assert!(!md.contains("**Date:**"), "English leftover: {md}");
        assert!(!md.contains("## Summary"), "English leftover: {md}");
        assert!(!md.contains("## Decisions"), "English leftover: {md}");
        assert!(!md.contains("## Topics"), "English leftover: {md}");
        assert!(!md.contains("the team"), "English leftover: {md}");
        assert!(!md.contains("Anna"), "Person name leaked: {md}");
        assert!(!md.contains("SPEAKER_00"), "Speaker id leaked: {md}");
        assert!(!md.contains("Speaker_01"), "Speaker id leaked: {md}");
    }

    fn neutral_pl(text: &str) -> String {
        let names = [
            "Adam", "Anna", "Tomek", "Kasia", "Piotr", "Ola", "Marek", "Paweł",
        ]
        .map(String::from);
        neutralize_attribution(text, &names, cycle_store::Language::Pl)
    }

    #[test]
    fn polish_attributions_become_impersonal_and_keep_their_meaning() {
        for (line, expected) in [
            (
                "Zespół zapytała czy termin jest realny",
                "Zapytano, czy termin jest realny",
            ),
            (
                "Zespół zapytał, czy termin jest realny?",
                "Zapytano, czy termin jest realny?",
            ),
            (
                "Zespół zgodził się, że wdrażamy w piątek",
                "Zgodzono się, że wdrażamy w piątek",
            ),
            (
                "Zespół stwierdził że to działa",
                "Stwierdzono, że to działa",
            ),
            ("Anna się zgodziła", "Zgodzono się"),
            (
                "Anna nie potwierdziła terminu.",
                "Nie potwierdzono terminu.",
            ),
            (
                "Tomek również zaproponował integrację.",
                "Również zaproponowano integrację.",
            ),
            ("Anna i Tomek przyjęli plan.", "Przyjęto plan."),
            (
                "Anna, Kasia oraz Ola przedstawiły wyniki.",
                "Przedstawiono wyniki.",
            ),
            (
                "Anna przedstawiła plan i zaproponowała test.",
                "Przedstawiono plan i zaproponowano test.",
            ),
            (
                "Anna powiedziała, że klient przyszedł i zaakceptował ofertę.",
                "Powiedziano, że klient przyszedł i zaakceptował ofertę.",
            ),
            ("Adam zmontował stojak.", "Zespół zmontował stojak."),
            (
                "Adam i Anna zmontowali stojak.",
                "Zespół zmontowali stojak.",
            ),
            (
                "Nasz zespół przedstawił ofertę.",
                "Nasz zespół przedstawił ofertę.",
            ),
            (
                "Zadanie dla Adama czeka na Annę.",
                "Zadanie dla zespołu czeka na kogoś.",
            ),
            (
                "Ustalono spotkanie z Markiem i telefon od Pawła.",
                "Ustalono spotkanie z zespołem i telefon od kogoś.",
            ),
            (
                "Anna zaplanowała spotkanie z Tomkiem.",
                "Zaplanowano spotkanie z zespołem.",
            ),
            (
                "Anna przygotowała stację razem z Tomkiem.",
                "Przygotowano stację.",
            ),
        ] {
            assert_eq!(neutral_pl(line), expected, "{line}");
        }
    }

    #[test]
    fn polish_neutral_note_does_not_repeat_the_team() {
        let text = "Anna zaprezentowała wizualizację modułu, natomiast Tomek zaproponował integrację z czujnikiem. Kasia przedstawiła harmonogram, a Piotr zaplanował montaż stacji z Adam około 28 stycznia. Ola poinformowała, że zamówienie wysłano. Anna i Tomek ustalili termin.";
        assert_eq!(
            neutral_pl(text),
            "Zaprezentowano wizualizację modułu, natomiast zaproponowano integrację z czujnikiem. Przedstawiono harmonogram, a zaplanowano montaż stacji około 28 stycznia. Poinformowano, że zamówienie wysłano. Ustalono termin."
        );
        assert_eq!(
            neutral_pl("Ola poinformowała, że zespół i zespół ustalili termin."),
            "Poinformowano, że ustalono termin."
        );
    }

    #[test]
    fn polish_doubtful_sentences_are_not_corrupted() {
        for (line, expected) in [
            (
                "Klient i Anna ustalili termin.",
                "Klient i zespół ustalili termin.",
            ),
            (
                "Nasz zespół i Adam ustalili termin.",
                "Nasz zespół i ktoś ustalili termin.",
            ),
            (
                "Dyrektor, Anna i Tomek omówili harmonogram.",
                "Dyrektor, zespół omówili harmonogram.",
            ),
            (
                "Po spotkaniu, Anna przedstawiła plan.",
                "Po spotkaniu, przedstawiono plan.",
            ),
            (
                "Spotkanie z Markiem i Tomek ma raport.",
                "Spotkanie z zespołem i ktoś ma raport.",
            ),
            (
                "Zadanie czeka na Annę i Tomek zmontował stojak.",
                "Zadanie czeka na zespół i ktoś zmontował stojak.",
            ),
            (
                "Kasia przygotowała stację z Adamem i Tomek w piątek zmontował stojak.",
                "Przygotowano stację z zespołem i ktoś w piątek zmontował stojak.",
            ),
            (
                "Zaplanowano serię rozmów z Markiem na wtorek.",
                "Zaplanowano serię rozmów z zespołem na wtorek.",
            ),
            (
                "Omówiono budżet i umówiono się z Markiem na piątek.",
                "Omówiono budżet i umówiono się z zespołem na piątek.",
            ),
            (
                "Przygotowano ofertę, a sprawa z Adamem do wyjaśnienia.",
                "Przygotowano ofertę, a sprawa z zespołem do wyjaśnienia.",
            ),
            (
                "Anna zaplanowała montaż (z Adamem) w piątek.",
                "Zaplanowano montaż (z zespołem) w piątek.",
            ),
            ("Zadanie czeka na Adama.", "Zadanie czeka na zespół."),
            ("Chodzi o Adama.", "Chodzi o zespół."),
            ("zespół zmontował stojak.", "Zespół zmontował stojak."),
            ("Anna, a także Tomek ustalili termin.", "Ustalono termin."),
            ("Zadanie dla Alicji i Mai.", "Zadanie dla zespołu."),
        ] {
            let names =
                ["Adam", "Anna", "Tomek", "Kasia", "Marek", "Alicja", "Maja"].map(String::from);
            let out = neutralize_attribution(line, &names, cycle_store::Language::Pl);
            assert_eq!(out, expected, "{line}");
        }
    }

    #[test]
    fn ambiguous_name_needs_a_verb_right_after_it() {
        let names = ["Jan".to_string()];
        let pl = cycle_store::Language::Pl;
        for line in [
            "W Jan (przedstawił ofertę)",
            "W Jan - przedstawił ofertę",
            "W Jan też. Przedstawił plan.",
            "Jan 2026 przedstawił plan.",
            "Spotkanie dla Jana.",
        ] {
            assert_eq!(neutralize_attribution(line, &names, pl), line, "{line}");
        }
        assert_eq!(
            neutralize_attribution("Jan również przedstawił plan.", &names, pl),
            "Również przedstawiono plan."
        );
    }

    #[test]
    fn english_uses_the_team_at_most_once_per_sentence() {
        let names = ["Anna", "Tomek"].map(String::from);
        let en = cycle_store::Language::En;
        assert_eq!(
            neutralize_attribution("We asked Anna and Tomek.", &names, en),
            "We asked the team."
        );
        let three = ["Anna", "Piotr", "Tomek"].map(String::from);
        assert_eq!(
            neutralize_attribution("We asked Anna, Piotr, and Tomek.", &three, en),
            "We asked the team."
        );
        assert_eq!(
            neutralize_attribution("Later Anna called Tomek.", &names, en),
            "Later the team called someone."
        );
    }

    #[test]
    fn neutral_summary_removes_project_people_who_were_not_in_the_meeting() {
        let dir = test_tmp::TestDir::new("neutral-project-people");
        let store = Store::open_in_memory().unwrap();
        seed_meeting(&store, "m-pp", Some("ALPHA"));
        store
            .create_participant_in(Some("ALPHA"), "ALPHA:adam", "Adam", 1_700_000_000_000)
            .unwrap();
        store
            .create_participant_in(Some("BETA"), "BETA:ola", "Ola", 1_700_000_000_000)
            .unwrap();
        // Linked to the project only through `projects`.
        store
            .create_participant("p-marek", "Marek", 1_700_000_000_000)
            .unwrap();
        for cycle in ["ALPHA", "BETA"] {
            store
                .add_participant_to_project("p-marek", cycle, None, 1_700_000_000_000)
                .unwrap();
        }
        let meeting_dir = dir.path().join("m-pp");
        fs::create_dir_all(meeting_dir.join("work")).unwrap();
        let draft = serde_json::json!({
            "version": 1,
            "meeting_id": "m-pp",
            "meeting_type": null,
            "template": null,
            "cycle": "ALPHA",
            "date": "2026-11-16",
            "language": "pl",
            "mode": "fixed",
            "short_title": "Montaż",
            "summary": "Plan dla Adama i Ola ma gotowa. Raport od Marka.",
            "sections": [],
            "items": [],
            "status_proposals": [],
            "warnings": []
        });
        fs::write(
            meeting_dir.join("work").join("draft.json"),
            serde_json::to_string_pretty(&draft).unwrap(),
        )
        .unwrap();

        let md = render_neutral_summary_markdown(&store, "m-pp", &meeting_dir).unwrap();
        assert!(
            md.contains("Plan dla zespołu i Ola ma gotowa. Raport od zespołu."),
            "{md}"
        );
    }

    #[test]
    fn save_meeting_note_as_from_snapshot_prefers_edited_report_override() {
        let dir = test_tmp::TestDir::new("save-note-override");
        let store = Store::open_in_memory().unwrap();
        seed_meeting(&store, "m-ov", Some("ALPHA"));
        let meeting_dir = dir.path().join("m-ov");
        fs::create_dir_all(meeting_dir.join("work")).unwrap();

        draft_commands::save_report_override(
            &meeting_dir,
            "# Custom Edited Report\n\nSaved by user.\n",
        )
        .unwrap();

        let target = dir.path().join("note.md");
        let snap = collect_export_snapshot(&store, "m-ov").unwrap();
        save_meeting_note_as_from_snapshot(&[], &snap, &meeting_dir, &target.to_string_lossy())
            .unwrap();
        let written = fs::read_to_string(&target).unwrap();
        assert_eq!(written, "# Custom Edited Report\n\nSaved by user.\n");
    }

    #[test]
    fn save_meeting_note_as_leaves_out_unrelated_voice_profiles() {
        let dir = test_tmp::TestDir::new("save-note-participants");
        let store = Store::open_in_memory().unwrap();
        seed_meeting(&store, "m-np", None);
        store
            .create_participant("p-test", "ddddd", 1_700_000_000_000)
            .unwrap();
        store
            .create_participant("p-guest", "Elena Guest", 1_700_000_000_000)
            .unwrap();
        let meeting_dir = dir.path().join("m-np");
        fs::create_dir_all(meeting_dir.join("work")).unwrap();
        let draft = serde_json::json!({
            "version": 1,
            "meeting_id": "m-np",
            "meeting_type": null,
            "template": null,
            "cycle": "general",
            "date": "2026-11-16",
            "language": "en",
            "mode": "fixed",
            "short_title": "Sync",
            "summary": "Quick sync.",
            "sections": [],
            "items": [{
                "id": "i001",
                "type": "task",
                "text": "Send follow-up notes",
                "assignee": "p-guest",
                "assignees": ["p-guest"],
                "due": null,
                "certainty": { "assignee": "stated", "due": "unknown" },
                "section": null,
                "relates_to": null,
                "source": null,
                "edited": false
            }],
            "status_proposals": [],
            "warnings": []
        });
        fs::write(
            meeting_dir.join("work").join("draft.json"),
            serde_json::to_string_pretty(&draft).unwrap(),
        )
        .unwrap();

        let target = dir.path().join("note.md");
        let snap = collect_export_snapshot(&store, "m-np").unwrap();
        save_meeting_note_as_from_snapshot(&[], &snap, &meeting_dir, &target.to_string_lossy())
            .unwrap();
        let written = fs::read_to_string(&target).unwrap();
        assert!(written.contains("Elena Guest"), "{written}");
        assert!(!written.contains("p-guest"), "{written}");
        assert!(!written.contains("ddddd"), "{written}");
    }

    #[test]
    fn save_meeting_note_as_lists_the_detected_people_under_the_meeting_title() {
        let dir = test_tmp::TestDir::new("save-note-detected");
        let store = Store::open_in_memory().unwrap();
        seed_meeting(&store, "m-dp", None);
        store
            .create_participant("p-test", "ddddd", 1_700_000_000_000)
            .unwrap();
        store
            .create_participant("p-ola", "Ola", 1_700_000_000_000)
            .unwrap();
        store
            .put_meeting_voices(
                "m-dp",
                &[store::VoiceRow {
                    voice_id: "sys:SPEAKER_00".into(),
                    track: "sys".into(),
                    label: "SPEAKER_00".into(),
                    embedding: Vec::new(),
                    speech_ms: 5_000,
                    decision: store::VoiceDecision::Unknown,
                    score: None,
                    matched_participant: None,
                    assigned_participant: Some("p-ola".into()),
                    confirmed: true,
                    auto_confirmed: false,
                    merged_into: None,
                }],
            )
            .unwrap();
        let meeting_dir = dir.path().join("m-dp");
        fs::create_dir_all(meeting_dir.join("work")).unwrap();
        fs::write(
            meeting_dir.join("work").join("transcript.json"),
            serde_json::json!({
                "version": 1,
                "meeting_id": "m-dp",
                "language": "en",
                "speakers": [
                    { "id": "sys:SPEAKER_00", "label": "Speaker 1", "kind": "voice", "track": "sys" }
                ],
                "segments": [
                    { "id": 0, "track": "sys", "speaker": "sys:SPEAKER_00", "start_ms": 0, "end_ms": 900, "text": "Hi", "words": [] }
                ]
            })
            .to_string(),
        )
        .unwrap();
        fs::write(
            meeting_dir.join("work").join("draft.json"),
            serde_json::json!({
                "version": 1,
                "meeting_id": "m-dp",
                "meeting_type": null,
                "template": null,
                "cycle": "general",
                "date": "2026-11-16",
                "language": "en",
                "mode": "fixed",
                "short_title": "Sync",
                "summary": "Quick sync.",
                "sections": [],
                "items": [],
                "status_proposals": [],
                "warnings": []
            })
            .to_string(),
        )
        .unwrap();

        let target = dir.path().join("note.md");
        let snap = collect_note_snapshot(&store, "m-dp", &meeting_dir).unwrap();
        save_meeting_note_as_from_snapshot(&[], &snap, &meeting_dir, &target.to_string_lossy())
            .unwrap();
        let written = fs::read_to_string(&target).unwrap();
        assert!(
            written.starts_with("# Meeting general 2026-11-16\n"),
            "{written}"
        );
        assert!(written.contains("2026-11-16 \u{b7} Ola\n"), "{written}");
        assert!(!written.contains("ddddd"), "{written}");
    }

    fn meeting_with_draft(store: &Store, root: &Path, id: &str) -> PathBuf {
        seed_meeting(store, id, Some("ALPHA"));
        let meeting_dir = root.join("rec").join(id);
        fs::create_dir_all(meeting_dir.join("work")).unwrap();
        fs::write(
            meeting_dir.join("work").join("draft.json"),
            serde_json::json!({ "cycle": "ALPHA", "date": "2026-11-24", "summary": id })
                .to_string(),
        )
        .unwrap();
        meeting_dir
    }

    #[test]
    fn meetings_of_one_day_are_exported_side_by_side() {
        let dir = test_tmp::TestDir::new("export-same-day");
        let store = Store::open_in_memory().unwrap();
        let out = dir.path().join("out");
        let first = meeting_with_draft(&store, dir.path(), "m1");
        let second = meeting_with_draft(&store, dir.path(), "m2");
        let export = |id: &str, meeting_dir: &Path| {
            export_to_local_folder(&[], &store, id, meeting_dir, &out).unwrap()
        };
        let day = out.join("ALPHA");

        // A report that names no meeting is somebody's file.
        fs::create_dir_all(day.join("2026-11-24")).unwrap();
        fs::write(day.join("2026-11-24").join("report.md"), "my notes").unwrap();

        let one = export("m1", &first);
        assert_eq!(one, day.join("2026-11-24-2").join("report.md"));
        let two = export("m2", &second);
        assert_eq!(two, day.join("2026-11-24-3").join("report.md"));
        assert!(fs::read_to_string(&one).unwrap().contains("m1"));
        assert_eq!(export("m1", &first), one);
        assert_eq!(export("m2", &second), two);
        assert_eq!(
            fs::read_to_string(day.join("2026-11-24").join("report.md")).unwrap(),
            "my notes"
        );
    }

    #[test]
    fn a_screenshot_of_an_excluded_passage_is_not_exported() {
        let dir = test_tmp::TestDir::new("export-excluded-shot");
        let store = Store::open_in_memory().unwrap();
        let meeting_dir = meeting_with_draft(&store, dir.path(), "m1");
        fs::create_dir_all(meeting_dir.join("img")).unwrap();
        for (name, offset_ms) in [("secret.png", 500.0), ("shown.png", 5000.0)] {
            fs::write(meeting_dir.join("img").join(name), name).unwrap();
            store
                .add_screenshot(
                    "m1",
                    &store::Screenshot {
                        file: format!("img/{name}"),
                        offset_ms,
                    },
                )
                .unwrap();
        }
        // Its time is not known.
        fs::write(meeting_dir.join("img").join("stray.png"), "stray").unwrap();
        fs::write(
            meeting_dir.join("work").join("draft.json"),
            serde_json::json!({
                "cycle": "ALPHA",
                "date": "2026-11-24",
                "summary": "![s](img/secret.png)",
                "key_screenshots": ["img/secret.png", "img/shown.png", "img/stray.png"]
            })
            .to_string(),
        )
        .unwrap();
        fs::write(
            meeting_dir.join("work").join("transcript.json"),
            include_str!("../../../worker/tests/fixtures/transcript.json"),
        )
        .unwrap();
        let out = dir.path().join("out");
        let export = || export_to_local_folder(&[], &store, "m1", &meeting_dir, &out).unwrap();
        // Exported before the passage was excluded; the user adds a file of their own.
        let folder = export().parent().unwrap().to_path_buf();
        assert!(folder.join("img").join("secret.png").is_file());
        fs::write(folder.join("img").join("mine.png"), "mine").unwrap();
        // Its time is not known, so its copy is not withdrawn; it must not be copied anew.
        fs::remove_file(folder.join("img").join("stray.png")).unwrap();
        let files = TranscriptFiles::new(&meeting_dir);
        let first = files.load_raw().unwrap().segments[0].clone();
        assert!(first.start_ms <= 500 && 500 < first.end_ms && first.end_ms <= 5000);
        files
            .set_edit(
                first.id,
                queue::transcript::SegmentEdit {
                    text: None,
                    excluded: true,
                },
            )
            .unwrap();

        let report = export();
        assert_eq!(report.parent().unwrap(), folder);
        assert!(folder.join("img").join("mine.png").is_file());
        assert!(folder.join("img").join("shown.png").is_file());
        assert!(!folder.join("img").join("secret.png").exists());
        assert!(!folder.join("img").join("stray.png").exists());
        assert!(!fs::read_to_string(report).unwrap().contains("secret.png"));
    }

    #[test]
    fn nothing_is_exported_to_a_network_or_protected_folder() {
        let dir = test_tmp::TestDir::new("export-unsafe-base");
        let store = Store::open_in_memory().unwrap();
        let meeting_dir = meeting_with_draft(&store, dir.path(), "m1");
        let recordings = dir.path().join("rec");
        let protected = Protected {
            refused: Vec::new(),
            left_out: vec![recordings.clone()],
        };
        let data_dir = dir.path().join("data");
        for folder in [
            recordings.join("notes").to_string_lossy().into_owned(),
            "relative".to_string(),
            r"\\server\share\notes".to_string(),
        ] {
            let settings = Settings {
                local_save_enabled: true,
                local_save_dir: folder.clone(),
                ..Settings::default()
            };
            let auto = auto_export_if_enabled_with(
                &[],
                &store,
                &settings,
                &data_dir,
                "m1",
                &meeting_dir,
                &protected,
            );
            assert_eq!(auto.unwrap_err().code, "invalid", "{folder}");
            for dest in [
                None,
                Some(format!("{folder}/note.md")),
                Some(folder.clone()),
            ] {
                let manual = export_meeting_markdown_with(
                    &[],
                    &store,
                    &settings,
                    &data_dir,
                    "m1",
                    &meeting_dir,
                    dest.as_deref(),
                    &protected,
                );
                assert_eq!(manual.unwrap_err().code, "invalid", "{folder} {dest:?}");
            }
        }
        assert!(!recordings.join("notes").exists());
        assert!(!Path::new("relative").exists());
    }

    #[test]
    fn an_unmarked_export_is_taken_over_only_when_it_is_provably_the_meetings() {
        let dir = test_tmp::TestDir::new("export-legacy");
        let store = Store::open_in_memory().unwrap();
        let out = dir.path().join("out");
        let meeting_dir = meeting_with_draft(&store, dir.path(), "m1");
        let day = out.join("ALPHA");
        let old = day.join("2026-11-24");
        fs::create_dir_all(&old).unwrap();
        let export = || export_to_local_folder(&[], &store, "m1", &meeting_dir, &out).unwrap();

        // Another meeting's title.
        fs::write(
            old.join("transcript.md"),
            "# Transcript \u{2014} Other (2026-11-24)\n",
        )
        .unwrap();
        assert_eq!(export(), day.join("2026-11-24-2").join("report.md"));
        fs::remove_dir_all(day.join("2026-11-24-2")).unwrap();

        fs::write(
            old.join("transcript.md"),
            "# Transcript \u{2014} Test Meeting (2026-11-24)\n",
        )
        .unwrap();
        // A second meeting of that day: it is not known whose the folder is.
        let other = meeting_with_draft(&store, &dir.path().join("x"), "m2");
        fs::create_dir_all(dir.path().join("rec").join("m2").join("work")).unwrap();
        fs::copy(
            other.join("work").join("draft.json"),
            dir.path()
                .join("rec")
                .join("m2")
                .join("work")
                .join("draft.json"),
        )
        .unwrap();
        // The meetings lie beside each other under the recordings root.
        assert_eq!(export(), day.join("2026-11-24-2").join("report.md"));
        fs::remove_dir_all(day.join("2026-11-24-2")).unwrap();
        store.delete_meeting("m2").unwrap();

        assert_eq!(export(), old.join("report.md"));
        assert_eq!(fs::read_to_string(old.join(OWNER_FILE)).unwrap(), "m1");
    }

    #[test]
    fn a_marker_that_cannot_be_read_stops_the_export() {
        let dir = test_tmp::TestDir::new("export-marker");
        let store = Store::open_in_memory().unwrap();
        let meeting_dir = meeting_with_draft(&store, dir.path(), "m1");
        let out = dir.path().join("out");
        fs::create_dir_all(out.join("ALPHA").join("2026-11-24").join(OWNER_FILE)).unwrap();
        assert!(export_to_local_folder(&[], &store, "m1", &meeting_dir, &out).is_err());
        assert!(!out.join("ALPHA").join("2026-11-24-2").exists());
    }

    #[test]
    fn a_folder_around_protected_ones_takes_exports_and_a_bad_new_one_is_not_saved() {
        let dir = test_tmp::TestDir::new("export-around");
        let data_dir = dir.path().join("data");
        let protected = Protected {
            refused: vec![dir.path().join("home").join("AppData")],
            left_out: vec![dir.path().join("rec")],
        };
        let home = dir.path().join("home");
        fs::create_dir_all(home.join("AppData")).unwrap();
        check_export_base(&home, &data_dir, &protected).unwrap();
        #[cfg(windows)]
        {
            let drive: PathBuf = dir.path().components().take(2).collect();
            check_export_base(&drive, &data_dir, &protected).unwrap();
        }
        let save = |before: &str, after: &str| {
            refuse_new_save_folder(before, after, &data_dir, &protected)
        };
        for bad in [r"\\server\share", "relative"] {
            assert_eq!(save("", bad).unwrap_err().code, "invalid", "{bad}");
            // Already stored: it does not block saving other things.
            save(bad, bad).unwrap();
        }
        let inside = dir.path().join("rec").join("notes");
        assert!(save("", &inside.to_string_lossy()).is_err());
        save("relative", &home.to_string_lossy()).unwrap();
        save("relative", "").unwrap();
    }
}
