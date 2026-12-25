use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;

use flate2::write::GzEncoder;
use flate2::Compression;
use tar::{Builder, Header};
use test_tmp::TestDir;

use super::super::{extract_archives_atomic, find_file_in_tree, MAX_UNPACKED_BYTES};
use super::*;

enum Made<'a> {
    Folder,
    File(&'a [u8]),
    Program(&'a [u8]),
    Link(&'a str),
    Other(EntryType, &'a str),
}

/// Writes the header names byte by byte: the builder itself refuses the hostile ones.
fn write_tar(path: &Path, entries: &[(&str, Made<'_>)]) {
    let gz = GzEncoder::new(File::create(path).expect("create"), Compression::fast());
    let mut builder = Builder::new(gz);
    for (name, made) in entries {
        let (kind, data, mode, link): (_, &[u8], _, _) = match made {
            Made::Folder => (EntryType::Directory, b"", 0o755, ""),
            Made::File(data) => (EntryType::Regular, data, 0o644, ""),
            Made::Program(data) => (EntryType::Regular, data, 0o755, ""),
            Made::Link(to) => (EntryType::Symlink, b"", 0o777, *to),
            Made::Other(kind, to) => (*kind, b"", 0o644, *to),
        };
        let mut header = Header::new_gnu();
        header.as_old_mut().name[..name.len()].copy_from_slice(name.as_bytes());
        header.as_old_mut().linkname[..link.len()].copy_from_slice(link.as_bytes());
        header.set_entry_type(kind);
        header.set_mode(mode);
        header.set_size(data.len() as u64);
        header.set_cksum();
        builder.append(&header, data).expect("append");
    }
    builder
        .into_inner()
        .expect("finish tar")
        .finish()
        .expect("finish gzip");
}

fn run(dir: &TestDir, entries: &[(&str, Made<'_>)]) -> Result<u64, DownloadError> {
    let archive = dir.path().join("a.tar.gz");
    write_tar(&archive, entries);
    extract(
        &archive,
        &dir.path().join("out"),
        MAX_UNPACKED_BYTES,
        &AtomicBool::new(false),
    )
}

fn refused(label: &str, why: &str, entries: &[(&str, Made<'_>)]) {
    let dir = TestDir::new(label);
    match run(&dir, entries) {
        Err(DownloadError::Failed(message)) => assert!(message.contains(why), "{message}"),
        other => panic!("{label}: {other:?}"),
    }
    assert!(!dir.path().join("evil").exists(), "{label}");
}

#[test]
fn a_release_layout_is_flattened_with_working_links_and_executable_bits() {
    let dir = TestDir::new("tar-release");
    let llama = dir.path().join("llama.tar.gz");
    let cudart = dir.path().join("cudart.tar.gz");
    write_tar(
        &llama,
        &[
            ("llama-b1/", Made::Folder),
            ("llama-b1/libfoo.so", Made::Link("libfoo.so.1")),
            ("llama-b1/libfoo.so.1", Made::Link("./libfoo.so.1.0")),
            ("llama-b1/libfoo.so.1.0", Made::Program(b"library")),
            ("llama-b1/llama-server", Made::Program(b"program")),
            ("llama-b1/LICENSE", Made::File(b"text")),
        ],
    );
    write_tar(
        &cudart,
        &[
            ("cudart-b1/", Made::Folder),
            ("cudart-b1/libcudart.so.12", Made::Program(b"cuda")),
        ],
    );
    let out = dir.path().join("llama").join("b1");
    let cancel = Arc::new(AtomicBool::new(false));
    extract_archives_atomic(&[llama, cudart], &out, MAX_UNPACKED_BYTES, &cancel).expect("extract");

    assert_eq!(fs::read(out.join("libfoo.so")).unwrap(), b"library");
    assert_eq!(
        fs::read_link(out.join("libfoo.so")).unwrap(),
        Path::new("libfoo.so.1")
    );
    assert!(out.join("libcudart.so.12").is_file());
    let mode = |name: &str| fs::metadata(out.join(name)).unwrap().permissions().mode();
    assert_eq!(mode("llama-server") & 0o111, 0o111);
    assert_eq!(mode("LICENSE") & 0o111, 0);
    assert_eq!(
        find_file_in_tree(&out, "llama-server", 3),
        Some(out.join("llama-server"))
    );
}

#[test]
fn an_archive_without_a_top_folder_keeps_its_paths() {
    let dir = TestDir::new("tar-flat");
    run(
        &dir,
        &[("a", Made::File(b"a")), ("sub/b", Made::File(b"b"))],
    )
    .expect("extract");
    assert!(dir.path().join("out/a").is_file());
    assert!(dir.path().join("out/sub/b").is_file());
}

#[test]
fn paths_that_leave_the_target_are_refused() {
    for (label, name) in [("tar-parent", "../evil"), ("tar-inner", "a/../../evil")] {
        refused(label, "unsafe path", &[(name, Made::File(b"x"))]);
    }
    refused(
        "tar-absolute",
        "unsafe path",
        &[("/evil", Made::File(b"x"))],
    );
}

#[test]
fn links_that_leave_the_target_or_lead_nowhere_are_refused() {
    let why = "link that leaves";
    refused("tar-link-abs", why, &[("l", Made::Link("/etc/passwd"))]);
    refused("tar-link-up", why, &[("l", Made::Link("../evil"))]);
    refused("tar-link-deep", why, &[("d/l", Made::Link("../../evil"))]);
    refused("tar-link-empty", "unsafe path", &[("l", Made::Link(""))]);
    // Each looks harmless; together `b` is the folder above the target.
    refused(
        "tar-link-chain",
        "broken or leaves",
        &[
            ("x", Made::File(b"x")),
            ("a", Made::Link(".")),
            ("b", Made::Link("a/..")),
        ],
    );
    refused(
        "tar-link-dangling",
        "broken or leaves",
        &[("l", Made::Link("missing"))],
    );
}

#[test]
fn hard_links_devices_and_pipes_are_refused() {
    for (label, kind, to) in [
        ("tar-hard-out", EntryType::Link, "/etc/passwd"),
        ("tar-hard-in", EntryType::Link, "a"),
        ("tar-char", EntryType::Char, ""),
        ("tar-block", EntryType::Block, ""),
        ("tar-fifo", EntryType::Fifo, ""),
    ] {
        refused(
            label,
            "hard link or a special file",
            &[("a", Made::File(b"a")), ("h", Made::Other(kind, to))],
        );
    }
}

#[test]
fn nothing_is_written_through_a_link() {
    // The link of the same archive is made after the files, and then finds a folder there.
    refused(
        "tar-through-own",
        "could not extract",
        &[
            ("real/", Made::Folder),
            ("d", Made::Link("real")),
            ("d/f", Made::File(b"x")),
        ],
    );
    // A later archive meets the links an earlier one left.
    let dir = TestDir::new("tar-through-earlier");
    run(
        &dir,
        &[
            ("real/", Made::Folder),
            ("real/f", Made::File(b"old")),
            ("d", Made::Link("real")),
            ("g", Made::Link("real/f")),
        ],
    )
    .expect("first");
    for name in ["d/new", "g"] {
        let entries = [(name, Made::File(b"new")), ("other", Made::File(b"o"))];
        assert!(run(&dir, &entries).is_err(), "{name}");
    }
    assert!(!dir.path().join("out/real/new").exists());
    assert_eq!(fs::read(dir.path().join("out/real/f")).unwrap(), b"old");
}

#[test]
fn the_unpacked_size_is_limited_before_anything_is_written() {
    let dir = TestDir::new("tar-size");
    let archive = dir.path().join("a.tar.gz");
    write_tar(
        &archive,
        &[("a", Made::File(&[0; 600])), ("b", Made::File(&[0; 600]))],
    );
    let out = dir.path().join("out");
    let err = extract(&archive, &out, 1000, &AtomicBool::new(false)).unwrap_err();
    assert_eq!(err, DownloadError::Failed(TOO_LARGE.to_string()));
    assert!(!out.exists());
}

#[test]
fn a_cancelled_extraction_leaves_the_previous_install() {
    let dir = TestDir::new("tar-cancel");
    let archive = dir.path().join("a.tar.gz");
    write_tar(&archive, &[("a", Made::File(b"new"))]);
    let out = dir.path().join("b1");
    fs::create_dir_all(&out).unwrap();
    fs::write(out.join("a"), b"old").unwrap();
    let cancel = Arc::new(AtomicBool::new(true));
    assert_eq!(
        extract(
            &archive,
            &dir.path().join("direct"),
            MAX_UNPACKED_BYTES,
            &cancel
        ),
        Err(DownloadError::Cancelled)
    );
    assert_eq!(
        extract_archives_atomic(&[archive], &out, MAX_UNPACKED_BYTES, &cancel),
        Err(DownloadError::Cancelled)
    );
    assert_eq!(fs::read(out.join("a")).unwrap(), b"old");
}
