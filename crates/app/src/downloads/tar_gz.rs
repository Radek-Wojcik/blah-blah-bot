//! Extraction of the gzipped tar archives of the Linux llama-server build, with the guarantees
//! of the ZIP extraction: nothing leaves the target folder, the unpacked size is limited and
//! the work can be cancelled.
//!
//! The archives hold symbolic links between library versions, so relative links that stay in
//! the target folder are accepted. Links are created after all files, no path is ever written
//! through a link, and every link must resolve to something inside the target. Each release
//! archive keeps its files in a folder of its own; that folder is dropped, so the libraries of
//! the CUDA runtime land next to the program that looks for them there (`$ORIGIN`).

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{symlink, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use flate2::read::GzDecoder;
use tar::{Archive, Entry, EntryType};

use super::{DownloadError, CHUNK_SIZE};

/// The release archives hold under a hundred entries.
const MAX_ENTRIES: usize = 10_000;
const EXECUTABLE_MODE: u32 = 0o755;
const PLAIN_MODE: u32 = 0o644;
const TOO_LARGE: &str = "archive is larger than allowed once unpacked";

type Reader = GzDecoder<File>;

enum Kind {
    Folder,
    File { executable: bool },
    Link(PathBuf),
}

struct Item {
    path: PathBuf,
    kind: Kind,
}

fn fail(message: impl Into<String>) -> DownloadError {
    DownloadError::Failed(message.into())
}

fn unreadable(e: io::Error) -> DownloadError {
    fail(format!("could not read archive: {e}"))
}

fn unwritable(e: io::Error) -> DownloadError {
    fail(format!("could not extract file from archive: {e}"))
}

fn unsafe_path(path: &Path) -> DownloadError {
    fail(format!(
        "archive contains an unsafe path: {}",
        path.display()
    ))
}

fn check_cancel(cancel: &AtomicBool) -> Result<(), DownloadError> {
    if cancel.load(Ordering::SeqCst) {
        return Err(DownloadError::Cancelled);
    }
    Ok(())
}

fn open(archive: &Path) -> Result<Archive<Reader>, DownloadError> {
    let file = File::open(archive)
        .map_err(|e| fail(format!("could not open archive {}: {e}", archive.display())))?;
    Ok(Archive::new(GzDecoder::new(file)))
}

/// Extracts `archive` into `target` and returns the number of bytes written. Every entry is
/// validated before anything is written.
pub(super) fn extract(
    archive: &Path,
    target: &Path,
    max_unpacked: u64,
    cancel: &AtomicBool,
) -> Result<u64, DownloadError> {
    let mut items = list(archive, max_unpacked, cancel)?;
    drop_top_folder(&mut items);
    check_items(&items)?;
    fs::create_dir_all(target)
        .map_err(|e| fail(format!("could not create extraction folder: {e}")))?;
    let written = write_entries(archive, &items, target, max_unpacked, cancel)?;
    write_links(&items, target, cancel)?;
    Ok(written)
}

/// The first pass: the entries in archive order, with their kinds and plain relative paths.
fn list(
    archive: &Path,
    max_unpacked: u64,
    cancel: &AtomicBool,
) -> Result<Vec<Item>, DownloadError> {
    let mut items = Vec::new();
    let mut declared: u64 = 0;
    for entry in open(archive)?.entries().map_err(unreadable)? {
        check_cancel(cancel)?;
        let entry = entry.map_err(unreadable)?;
        declared = declared.saturating_add(entry.size());
        if declared > max_unpacked {
            return Err(fail(TOO_LARGE));
        }
        if items.len() >= MAX_ENTRIES {
            return Err(fail("archive has too many entries"));
        }
        items.push(item(&entry)?);
    }
    Ok(items)
}

fn item(entry: &Entry<'_, Reader>) -> Result<Item, DownloadError> {
    let raw = entry.path().map_err(unreadable)?.into_owned();
    let mut path = PathBuf::new();
    for component in raw.components() {
        match component {
            Component::Normal(name) => path.push(name),
            Component::CurDir => {}
            _ => return Err(unsafe_path(&raw)),
        }
    }
    let kind = match entry.header().entry_type() {
        EntryType::Directory => Kind::Folder,
        EntryType::Regular | EntryType::Continuous => Kind::File {
            executable: entry.header().mode().map_err(unreadable)? & 0o111 != 0,
        },
        EntryType::Symlink => Kind::Link(
            entry
                .link_name()
                .map_err(unreadable)?
                .ok_or_else(|| unsafe_path(&raw))?
                .into_owned(),
        ),
        _ => {
            return Err(fail(format!(
                "archive contains a hard link or a special file: {}",
                raw.display()
            )))
        }
    };
    Ok(Item { path, kind })
}

/// Drops the one folder that holds everything, when there is such a folder.
fn drop_top_folder(items: &mut [Item]) {
    let Some(top) = items
        .iter()
        .find_map(|i| i.path.components().next())
        .map(|c| PathBuf::from(c.as_os_str()))
    else {
        return;
    };
    let holds_everything = items.iter().all(|i| {
        i.path.as_os_str().is_empty()
            || (i.path.starts_with(&top) && (i.path != top || matches!(i.kind, Kind::Folder)))
    });
    if !holds_everything {
        return;
    }
    for item in items {
        item.path = item
            .path
            .strip_prefix(&top)
            .map(Path::to_path_buf)
            .unwrap_or_default();
    }
}

fn check_items(items: &[Item]) -> Result<(), DownloadError> {
    for item in items {
        match &item.kind {
            Kind::Folder => {}
            _ if item.path.as_os_str().is_empty() => return Err(unsafe_path(&item.path)),
            Kind::File { .. } => {}
            Kind::Link(to) if stays_inside(&item.path, to) => {}
            Kind::Link(to) => {
                return Err(fail(format!(
                    "archive contains a link that leaves its folder: {} -> {}",
                    item.path.display(),
                    to.display()
                )))
            }
        }
    }
    Ok(())
}

/// Whether the relative link target `to`, read from the folder of `link`, never climbs above
/// the target folder. [`write_links`] also checks where the link really leads.
fn stays_inside(link: &Path, to: &Path) -> bool {
    let mut depth = link.components().count().saturating_sub(1);
    !to.as_os_str().is_empty()
        && to.components().all(|component| match component {
            Component::Normal(_) => {
                depth += 1;
                true
            }
            Component::CurDir => true,
            Component::ParentDir => {
                let above = depth.checked_sub(1);
                depth = above.unwrap_or(0);
                above.is_some()
            }
            _ => false,
        })
}

/// Creates the folders of `rel` under `base`. A link or a file in the place of one is refused,
/// so nothing is ever written through a link.
fn real_folders(base: &Path, rel: &Path) -> Result<(), DownloadError> {
    let mut dir = base.to_path_buf();
    for component in rel.components() {
        dir.push(component);
        match fs::symlink_metadata(&dir) {
            Ok(meta) if meta.is_dir() => {}
            Ok(_) => return Err(unsafe_path(rel)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => fs::create_dir(&dir)
                .map_err(|e| fail(format!("could not create folder during extraction: {e}")))?,
            Err(e) => return Err(unwritable(e)),
        }
    }
    Ok(())
}

/// The second pass: folders and files.
fn write_entries(
    archive: &Path,
    items: &[Item],
    target: &Path,
    max_unpacked: u64,
    cancel: &AtomicBool,
) -> Result<u64, DownloadError> {
    let mut written = 0;
    let mut archive = open(archive)?;
    let entries = archive.entries().map_err(unreadable)?;
    for (entry, item) in entries.zip(items) {
        check_cancel(cancel)?;
        let mut entry = entry.map_err(unreadable)?;
        match item.kind {
            Kind::Folder => real_folders(target, &item.path)?,
            Kind::File { executable } => {
                real_folders(target, item.path.parent().unwrap_or(Path::new("")))?;
                let mode = if executable {
                    EXECUTABLE_MODE
                } else {
                    PLAIN_MODE
                };
                // `create_new` never follows a link and refuses a file that is already there.
                let mut out = OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(mode)
                    .open(target.join(&item.path))
                    .map_err(unwritable)?;
                written += copy(&mut entry, &mut out, max_unpacked - written, cancel)?;
                out.sync_all()
                    .map_err(|e| fail(format!("could not flush extracted file: {e}")))?;
            }
            Kind::Link(_) => {}
        }
    }
    Ok(written)
}

fn copy(
    from: &mut impl Read,
    to: &mut File,
    limit: u64,
    cancel: &AtomicBool,
) -> Result<u64, DownloadError> {
    let mut buf = vec![0u8; CHUNK_SIZE];
    let mut total = 0u64;
    loop {
        check_cancel(cancel)?;
        let n = match from.read(&mut buf) {
            Ok(0) => return Ok(total),
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(unwritable(e)),
        };
        total += n as u64;
        if total > limit {
            return Err(fail(TOO_LARGE));
        }
        to.write_all(&buf[..n]).map_err(unwritable)?;
    }
}

/// Creates the links, then checks where each really leads: a chain of links can leave the
/// folder although every link looks harmless on its own.
fn write_links(items: &[Item], target: &Path, cancel: &AtomicBool) -> Result<(), DownloadError> {
    let links = || {
        items.iter().filter_map(|i| match &i.kind {
            Kind::Link(to) => Some((&i.path, to)),
            _ => None,
        })
    };
    for (path, to) in links() {
        check_cancel(cancel)?;
        real_folders(target, path.parent().unwrap_or(Path::new("")))?;
        symlink(to, target.join(path)).map_err(unwritable)?;
    }
    let root = fs::canonicalize(target).map_err(unwritable)?;
    for (path, _) in links() {
        if !fs::canonicalize(target.join(path)).is_ok_and(|real| real.starts_with(&root)) {
            return Err(fail(format!(
                "archive contains a link that is broken or leaves its folder: {}",
                path.display()
            )));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
