//! Local Markdown export of meeting reports, transcripts and key screenshots.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Component, Path, PathBuf};

use queue::draft::DraftFiles;
use queue::transcript::TranscriptFiles;
use store::Store;

use crate::draft_commands;
use crate::ipc::{IpcError, IpcResult};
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
    default_local_save_dir_with(std::env::var_os("USERPROFILE").as_deref(), data_dir)
}

pub fn default_local_save_dir_with(
    user_profile: Option<&std::ffi::OsStr>,
    data_dir: &Path,
) -> PathBuf {
    if let Some(home) = user_profile.filter(|s| !s.is_empty()) {
        return PathBuf::from(home)
            .join("Documents")
            .join("Blah Blah Bot")
            .join("notes");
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

/// Copy `key_screenshots` (or all meeting screenshots when `key_screenshots` is empty)
/// into `<target_dir>/img/`.
fn copy_screenshots_to_export(
    store: &Store,
    meeting_id: &str,
    meeting_dir: &Path,
    target_dir: &Path,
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
        if !seen.insert(file_name.to_string()) {
            continue;
        }
        if fs::create_dir_all(&img_out_dir).is_ok()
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

/// Export `<base_dir>/<cycle>/<date>/report.md`, `transcript.md`, and `img/*`.
/// Returns the path to `report.md`.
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
    let target_dir = base_dir.join(&cycle).join(&date);
    fs::create_dir_all(&target_dir)?;

    let copied_imgs = copy_screenshots_to_export(store, meeting_id, meeting_dir, &target_dir);
    if !copied_imgs.is_empty() && !report_md.contains("](img/") {
        report_md.push_str("\n## Key Screenshots\n\n");
        for img in &copied_imgs {
            report_md.push_str(&format!("![{img}](img/{img})\n"));
        }
    }

    let report_path = target_dir.join("report.md");
    fs::write(&report_path, &report_md)?;

    let transcript_md = render_transcript_markdown(
        store,
        meeting_id,
        meeting_dir,
        &details.meeting.title,
        &date,
    );
    let transcript_path = target_dir.join("transcript.md");
    fs::write(&transcript_path, transcript_md)?;

    Ok(report_path)
}

/// Export a meeting's Markdown to `dest_path` (either a specific `.md` file path or a base
/// directory; when `None`, uses the effective local save directory).
pub fn export_meeting_markdown_with(
    repos: &[CycleRepoSetting],
    store: &Store,
    settings: &Settings,
    data_dir: &Path,
    meeting_id: &str,
    meeting_dir: &Path,
    dest_path: Option<&str>,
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
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)?;
            }
            let (_, _, report_md) = render_report_markdown(repos, store, meeting_id, meeting_dir)?;
            fs::write(&path, report_md)?;
            // Also trigger automatic folder export if local save is enabled.
            let auto_enabled =
                prefs.as_ref().is_some_and(|p| p.local_save_enabled) || settings.local_save_enabled;
            if auto_enabled {
                let _ = export_to_local_folder(
                    repos,
                    store,
                    meeting_id,
                    meeting_dir,
                    &effective_base_dir(),
                );
            }
            return Ok(path.to_string_lossy().into_owned());
        }
        let report_path = export_to_local_folder(repos, store, meeting_id, meeting_dir, &path)?;
        return Ok(report_path.to_string_lossy().into_owned());
    }

    let base_dir = effective_base_dir();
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
    })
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
    SPEAKER_CONTEXT_SUFFIXES
        .iter()
        .any(|sfx| match_prefix_word_ci(after, sfx).is_some())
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

fn strip_leading_attribution_prefix(line: &str, lang: cycle_store::Language) -> String {
    let trimmed = line.trim();
    let prefixes: &[&str] = match lang {
        cycle_store::Language::Pl => &[
            "zespół: ",
            "zespół powiedział, że ",
            "zespół powiedział że ",
            "zespół powiedziała, że ",
            "zespół powiedziała że ",
            "zespół wspomniał, że ",
            "zespół wspomniał że ",
            "zespół wspomniała, że ",
            "zespół wspomniała że ",
            "zespół zauważył, że ",
            "zespół zauważył że ",
            "zespół zauważyła, że ",
            "zespół zauważyła że ",
            "zespół zaproponował, żeby ",
            "zespół zaproponował, aby ",
            "zespół zaproponował ",
            "zespół zaproponowała, żeby ",
            "zespół zaproponowała, aby ",
            "zespół zaproponowała ",
            "zespół zasugerował, że ",
            "zespół zasugerował ",
            "zespół zasugerowała, że ",
            "zespół zasugerowała ",
            "zespół zdecydował, że ",
            "zespół zdecydował ",
            "zespół zdecydowała, że ",
            "zespół zdecydowała ",
            "zespół stwierdził, że ",
            "zespół stwierdził że ",
            "zespół stwierdziła, że ",
            "zespół stwierdziła że ",
            "zespół dodał, że ",
            "zespół dodał że ",
            "zespół dodała, że ",
            "zespół dodała że ",
            "zespół potwierdził, że ",
            "zespół potwierdził że ",
            "zespół potwierdziła, że ",
            "zespół potwierdziła że ",
            "zespół zapytał, czy ",
            "zespół zapytał czy ",
            "zespół zapytała, czy ",
            "zespół zapytała czy ",
            "zespół zapytał, ",
            "zespół zapytała, ",
            "zespół zapytał ",
            "zespół zapytała ",
            "zespół zgodził się, że ",
            "zespół zgodził się że ",
            "zespół zgodził się ",
            "zespół zgodziła się, że ",
            "zespół zgodziła się że ",
            "zespół zgodziła się ",
        ],
        cycle_store::Language::En => &[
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
        ],
    };
    for prefix in prefixes {
        if let Some(len) = match_prefix_word_ci(trimmed, prefix) {
            return capitalize_first(&trimmed[len..]);
        }
    }
    trimmed.to_string()
}

/// Remove speaker/person attributions from text so the exported summary stays neutral.
fn neutralize_attribution(
    text: &str,
    person_names: &[String],
    lang: cycle_store::Language,
) -> String {
    let team_label = neutral_team_label(lang);
    let mut out = strip_raw_voice_ids(text.trim(), team_label);
    for name in person_names {
        let speaker_context_only = is_ambiguous_common_name(name);
        out = replace_whole_token_case_insensitive(&out, name, team_label, speaker_context_only);
    }
    // Clean up leading attribution prefixes per line and collapse internal whitespace.
    out.lines()
        .map(|line| {
            let collapsed = line.split_whitespace().collect::<Vec<_>>().join(" ");
            strip_leading_attribution_prefix(&collapsed, lang)
        })
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_string()
}

/// Collects participant and voice display names belonging to this meeting only (never unrelated
/// global participants), ordered deterministically longest-first.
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

    let mut person_names: Vec<String> = name_set.into_iter().collect();
    person_names.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
    person_names
}

/// Render a neutral meeting summary `.md` from a pre-fetched [`ExportSnapshot`] (no `Store` lock).
pub fn render_neutral_summary_markdown_from_snapshot(
    snap: &ExportSnapshot,
    meeting_dir: &Path,
) -> IpcResult<String> {
    let files = DraftFiles::new(meeting_dir);
    let draft = files.load().map_err(draft_commands::draft_error)?;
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
        if snap.skip_tasks {
            queue::draft::filter_tasks_from_draft(&mut draft);
        }
        let located = crate::cycles::locate(repos, &draft.cycle)?;
        let mut render_people = located
            .as_ref()
            .and_then(|l| l.entry.cycle.as_ref().map(|c| c.participants.clone()))
            .unwrap_or_default();
        for p in &snap.participants {
            if !render_people
                .iter()
                .any(|existing| existing.id == p.id || existing.name == p.name)
            {
                render_people.push(cycle_store::Participant {
                    id: p.id.clone(),
                    name: p.name.clone(),
                    github: None,
                    discord: None,
                });
            }
        }
        let body = cycle_store::Template::builtin_default().body;
        let opts = cycle_store::RenderOptions::default();
        queue::draft::render_report_with(&draft, &render_people, &body, draft.language, &opts)
            .map_err(draft_commands::draft_error)?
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

    let report_path = export_to_local_folder(repos, store, meeting_id, meeting_dir, &base_dir)?;
    Ok(Some(report_path))
}

/// Tauri state wrapper for [`auto_export_if_enabled_with`].
pub fn auto_export_if_enabled(state: &AppState, meeting_id: &str) -> IpcResult<Option<PathBuf>> {
    let dir = meeting_dir(state, meeting_id)?;
    let repos = state.cycle_repos();
    let settings = state.settings()?;
    let data_dir = state.data_dir().to_path_buf();
    state.with_store_ipc(|s| {
        auto_export_if_enabled_with(&repos, s, &settings, &data_dir, meeting_id, &dir)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use store::{Meeting, MeetingState, ReportSettings};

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
        assert!(md.contains("zespół"), "{md}");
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

    #[test]
    fn polish_attribution_prefixes_with_and_without_comma_are_stripped() {
        use cycle_store::Language::Pl;
        for (line, expected) in [
            (
                "Zespół zapytała czy termin jest realny",
                "Termin jest realny",
            ),
            (
                "Zespół zapytał, czy termin jest realny",
                "Termin jest realny",
            ),
            (
                "Zespół zgodził się, że wdrażamy w piątek",
                "Wdrażamy w piątek",
            ),
            ("Zespół zgodziła się wdrożyć w piątek", "Wdrożyć w piątek"),
            ("Zespół stwierdził że to działa", "To działa"),
            ("Zespół dodała że jest gotowe", "Jest gotowe"),
            ("Zespół potwierdził że to prawda", "To prawda"),
        ] {
            assert_eq!(
                strip_leading_attribution_prefix(line, Pl),
                expected,
                "{line}"
            );
        }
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
}
