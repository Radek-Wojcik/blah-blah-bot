"""Listing the files of the sources, with the exclusions and limits.

Nothing here opens a file: it looks only at names, sizes and attributes, so that a file that
exists only in a cloud is never downloaded.
"""

from __future__ import annotations

import os
import re
import stat
from collections.abc import Iterator, Sequence
from dataclasses import dataclass
from fnmatch import fnmatchcase
from pathlib import Path

from . import contracts

TEXT_EXTENSIONS = frozenset(
    (
        ".txt",
        ".md",
        ".markdown",
        ".rst",
        ".adoc",
        ".org",
        ".tex",
        ".py",
        ".rs",
        ".js",
        ".jsx",
        ".ts",
        ".tsx",
        ".java",
        ".kt",
        ".c",
        ".h",
        ".cpp",
        ".hpp",
        ".cs",
        ".go",
        ".rb",
        ".php",
        ".swift",
        ".m",
        ".ino",
        ".sql",
        ".sh",
        ".ps1",
        ".bat",
        ".toml",
        ".yaml",
        ".yml",
        ".json",
        ".xml",
        ".ini",
        ".cfg",
        ".html",
        ".css",
    )
)
TABLE_TEXT_EXTENSIONS = frozenset((".csv", ".tsv"))
DOCUMENT_EXTENSIONS = frozenset((".pdf", ".docx", ".docm", ".pptx", ".pptm", ".xlsx", ".xlsm"))

# Never read, whatever the extension and whatever the user selected. Compared in lower case.
SECRET_PATTERNS = (
    ".env*",
    "*.env",
    "*.pem",
    "*.key",
    "*.pfx",
    "*.p12",
    "*.ppk",
    "*.kdbx",
    "*.jks",
    "*.keystore",
    "id_rsa*",
    "id_dsa*",
    "id_ecdsa*",
    "id_ed25519*",
    "credentials*",
    "aws_credentials*",
    "client_secret*.json",
    "service*account*.json",
    "token*.json",
    "secret.*",
    "secrets.*",
    ".netrc",
    "_netrc",
    ".npmrc",
    ".pypirc",
    ".htpasswd",
    "appsettings*.json",
    "local.settings.json",
    "google-services.json",
)
# The same words behind a prefix ("prod-secrets.json", "oauth_token.txt"), in settings and
# plain files only: a document with such a name ("secret-santa.docx") stays readable.
_SECRET_STEMS = (
    "*[-_.]secret",
    "*[-_.]secrets",
    "*[-_.]credentials",
    "*auth*token",
    "*access[-_]token",
    "*refresh[-_]token",
    "*api[-_]token",
)
_SECRET_TYPES = ("cfg", "ini", "json", "toml", "txt", "xml", "yaml", "yml")
SECRET_PATTERNS += tuple(f"{stem}.{kind}" for stem in _SECRET_STEMS for kind in _SECRET_TYPES)
SECRET_FOLDERS = frozenset((".ssh", ".gnupg", ".aws", ".azure", ".kube"))
# Folders of tools and of generated files that hold no documents of the project. To read one
# anyway, the owner adds it as a source of its own: the root of a source is never skipped.
IGNORED_FOLDERS = frozenset(
    (
        ".git",
        ".hg",
        ".svn",
        "node_modules",
        "__pycache__",
        ".venv",
        "venv",
        "$recycle.bin",
        "system volume information",
        "obj",
        "dist",
        ".vs",
        ".idea",
        ".gradle",
        ".next",
        ".nuxt",
        ".pio",
        ".tox",
        ".pytest_cache",
        ".mypy_cache",
        ".ruff_cache",
    )
)
# Usually build output, but real source folders have these names too (`src/bin`, `build`).
BUILD_FOLDERS = frozenset(("bin", "build", "out", "target", "artifacts"))
# Ordinary words ("release notes"): build output only when the content says so.
CONFIGURATION_FOLDERS = frozenset(("debug", "release"))
_BUILT = frozenset(
    [".exe", ".dll", ".pdb", ".o", ".obj", ".so", ".a", ".lib", ".class", ".jar", ".pyc", ".map"]
)
_BUILT_NAMES = frozenset(("cmakecache.txt", "cachedir.tag", "asset-manifest.json"))
_BUILT_FOLDERS = frozenset(("debug", "release", "cmakefiles", "intermediates"))
# What a .NET publish writes next to the binaries.
_PUBLISHED_ENDINGS = (".deps.json", ".runtimeconfig.json")

# Files that say what the project is; their names without the extension, in lower case.
_OVERVIEW_NAME = re.compile(r"read[ _-]?me.*|overview|about|introduction|opis([ _-]projektu)?")
_OVERVIEW_TYPES = (".md", ".markdown", ".rst", ".adoc", ".txt", ".pdf", ".docx")
# Folders below a source within which such a file speaks for the whole project.
OVERVIEW_DEPTH = 1

MAX_TEXT_BYTES = 10 * 1024 * 1024
MAX_TABLE_BYTES = 20 * 1024 * 1024
MAX_DOCUMENT_BYTES = 100 * 1024 * 1024
MAX_DEPTH = 32
MAX_FILES = 50_000

_CLOUD_ATTRIBUTES = 0x0000_1000 | 0x0004_0000 | 0x0040_0000
_REPARSE_ATTRIBUTE = 0x0000_0400
# Set in the tag of every reparse point that stands for another path (symlink, junction).
_NAME_SURROGATE = 0x2000_0000
_DRIVE_REMOTE = 4


@dataclass(frozen=True)
class Found:
    """A file to read."""

    source_id: str
    root: Path
    path: Path
    # Path below the source with forward slashes; the file name for a single file.
    file: str
    size: int
    mtime_ns: int
    index_only: bool


@dataclass(frozen=True)
class Skipped:
    """A file or folder that is not read. A folder ends with "/"; the source itself is "."."""

    source_id: str
    file: str
    reason: str


class SourceUnavailable(Exception):
    """A source cannot be reached now (a disconnected drive): keep what the index has."""


class FileLimit(Exception):
    """A source holds more than `MAX_FILES` files."""


def is_link(info: os.stat_result) -> bool:
    """A symlink or junction. Cloud providers' own reparse points are not links."""
    if stat.S_ISLNK(info.st_mode):
        return True
    attributes = getattr(info, "st_file_attributes", 0)
    return bool(attributes & _REPARSE_ATTRIBUTE and info.st_reparse_tag & _NAME_SURROGATE)


def is_cloud_placeholder(info: os.stat_result) -> bool:
    return bool(getattr(info, "st_file_attributes", 0) & _CLOUD_ATTRIBUTES)


def is_secret(name: str) -> bool:
    lower = name.lower().rstrip(" .")
    return any(fnmatchcase(lower, pattern) for pattern in SECRET_PATTERNS)


def max_bytes(name: str) -> int | None:
    """The size limit of a supported file, `None` for an unsupported one."""
    suffix = os.path.splitext(name)[1].lower()
    if suffix in TEXT_EXTENSIONS:
        return MAX_TEXT_BYTES
    if suffix in TABLE_TEXT_EXTENSIONS:
        return MAX_TABLE_BYTES
    if suffix in DOCUMENT_EXTENSIONS:
        return MAX_DOCUMENT_BYTES
    return None


def file_reason(name: str, info: os.stat_result, folder: str = "") -> str | None:
    """Why a file must not be read, or `None`. The secrets list is checked before anything."""
    # The registry passwords of Docker; the rest of its folder is ordinary settings.
    docker = folder.lower() == ".docker" and name.lower().rstrip(" .") == "config.json"
    if docker or is_secret(name):
        return "secret"
    if is_link(info):
        return "link"
    if name.startswith("~$"):
        return "ignored"
    limit = max_bytes(name)
    if limit is None:
        return "unsupported"
    if is_cloud_placeholder(info):
        return "cloud_placeholder"
    if not stat.S_ISREG(info.st_mode):
        return "unsupported"
    if info.st_size > limit:
        return "too_large"
    return None


def is_overview(path: str) -> bool:
    """Whether a file is a README or the like, by its name."""
    name = path.rsplit("/", 1)[-1].casefold()
    stem, suffix = os.path.splitext(name)
    return suffix in _OVERVIEW_TYPES and bool(_OVERVIEW_NAME.fullmatch(stem))


def is_build_output(name: str, path: Path, *, below_artifacts: bool = False) -> bool:
    """Whether a folder with an ambiguous name holds build output. Looks at names only.

    A folder such as `bin`, `build` or `release` is skipped only when it directly holds something
    that only a build makes: without that proof it may hold documents or code of the project.
    Build tools nest their output under `artifacts` in folders of any name, so every folder below
    it is looked at in the same way, as is a `publish` folder anywhere.
    """
    ambiguous = name in BUILD_FOLDERS or name in CONFIGURATION_FOLDERS
    if not (ambiguous or below_artifacts or name == "publish"):
        return False
    built = False
    try:
        with os.scandir(path) as scan:
            for entry in scan:
                lower = entry.name.lower()
                if entry.is_dir(follow_symlinks=False):
                    built = built or lower in _BUILT_FOLDERS
                    continue
                suffix = os.path.splitext(lower)[1]
                built = built or suffix in _BUILT or lower in _BUILT_NAMES
                built = built or lower.endswith(_PUBLISHED_ENDINGS)
    except OSError:
        # Listed like any folder, so that it is reported as unreadable and its index is kept.
        return False
    return built


def forbidden_folders() -> tuple[Path, ...]:
    """Windows and application data, which are never a source."""
    names = ("SystemRoot", "APPDATA", "LOCALAPPDATA", "ProgramData")
    found = [Path(os.environ[n]) for n in names if os.environ.get(n)]
    if os.environ.get("USERPROFILE"):
        found.append(Path(os.environ["USERPROFILE"]) / "AppData")
    return tuple(found)


def _key(path: Path | str) -> str:
    return os.path.normcase(os.path.realpath(path)).rstrip("\\/")


def _inside(path: str, folders: Sequence[str]) -> bool:
    return any(path == f or path.startswith(f + os.sep) for f in folders)


def _is_remote(path: Path) -> bool:
    if os.name != "nt":
        return False
    if str(path).startswith(("\\\\", "//")):
        return True
    import ctypes

    return ctypes.windll.kernel32.GetDriveTypeW(path.anchor) == _DRIVE_REMOTE


def _root_reason(root: Path, forbidden: Sequence[str]) -> str | None:
    """Why a source is refused as a whole."""
    if not root.is_absolute() or ".." in root.parts or _is_remote(root):
        return "ignored"
    # Neither the source nor a folder above it may be a link.
    for part in (*reversed(root.parents), root):
        if part.parent != part and is_link(os.lstat(part)):
            return "link"
    real = Path(os.path.realpath(root))
    if real.parent == real or _inside(_key(root), forbidden):
        return "ignored"
    named_secret = real.is_dir() and is_secret(real.name)
    if named_secret or any(p.lower() in SECRET_FOLDERS for p in real.parts):
        return "secret"
    return None


def _excluded_names(source: contracts.Source) -> tuple[str, ...]:
    """Exclusions are files or folders, relative to the source (or absolute inside it)."""
    root = source["path"].replace("\\", "/").rstrip("/").casefold() + "/"
    names = []
    for entry in source["exclude"]:
        name = entry.replace("\\", "/").casefold()
        name = name.removeprefix(root).removeprefix("./").strip("/")
        if name:
            names.append(name)
    return tuple(names)


def is_excluded(path: str, names: tuple[str, ...]) -> bool:
    """Whether a file below its source, or a folder above it, is in `_excluded_names`."""
    parts = path.casefold().split("/")
    return any("/".join(parts[:n]) in names for n in range(1, len(parts) + 1))


def walk(
    source: contracts.Source, forbidden: Sequence[Path] | None = None
) -> Iterator[Found | Skipped]:
    """The files of one source in a stable order, and what is left out and why."""
    root = Path(source["path"])
    source_id = source["id"]
    refused = tuple(_key(p) for p in (forbidden_folders() if forbidden is None else forbidden))
    try:
        info = os.lstat(root)
        reason = _root_reason(root, refused)
    except OSError:
        raise SourceUnavailable(source_id) from None
    if reason:
        yield Skipped(source_id, ".", reason)
        return

    def found(path: Path, file: str, meta: os.stat_result) -> Found:
        return Found(
            source_id, root, path, file, meta.st_size, meta.st_mtime_ns, source["index_only"]
        )

    if source["kind"] == "file":
        # The real name, so that a short 8.3 name does not hide a secret.
        real = Path(os.path.realpath(root))
        reason = file_reason(real.name, info, real.parent.name)
        # Without the leading slash of a Linux path, which `_excluded_names` strips as well.
        full = source["path"].replace("\\", "/").strip("/").casefold()
        names = _excluded_names(source)
        if not reason and (root.name.casefold() in names or full in names):
            reason = "excluded"
        yield Skipped(source_id, root.name, reason) if reason else found(root, root.name, info)
        return
    if not stat.S_ISDIR(info.st_mode):
        raise SourceUnavailable(source_id)

    excluded = _excluded_names(source)
    count = 0
    stack: list[tuple[Path, str, int]] = [(root, "", 0)]
    while stack:
        folder, prefix, depth = stack.pop()
        try:
            with os.scandir(folder) as scan:
                entries = sorted(scan, key=lambda e: e.name.casefold())
        except OSError:
            if not prefix:
                raise SourceUnavailable(source_id) from None
            yield Skipped(source_id, prefix, "unreadable")
            continue
        folders = []
        for entry in entries:
            file = prefix + entry.name
            try:
                meta = entry.stat(follow_symlinks=False)
            except OSError:
                yield Skipped(source_id, file, "unreadable")
                continue
            is_folder = stat.S_ISDIR(meta.st_mode)
            shown = file + "/" if is_folder else file
            lower = entry.name.lower()
            path = Path(entry.path)
            folded = file.casefold()
            if any(folded == x or folded.startswith(x + "/") for x in excluded):
                yield Skipped(source_id, shown, "excluded")
            elif is_folder:
                if is_secret(lower) or lower in SECRET_FOLDERS:
                    yield Skipped(source_id, shown, "secret")
                elif is_link(meta):
                    yield Skipped(source_id, shown, "link")
                elif (
                    lower in IGNORED_FOLDERS
                    or lower.startswith("cmake-build-")
                    or depth >= MAX_DEPTH
                    or _inside(_key(path), refused)
                    or is_build_output(
                        lower, path, below_artifacts="artifacts" in prefix.lower().split("/")
                    )
                ):
                    yield Skipped(source_id, shown, "ignored")
                else:
                    folders.append((path, shown, depth + 1))
            else:
                reason = file_reason(entry.name, meta, folder.name)
                if reason:
                    yield Skipped(source_id, file, reason)
                    continue
                count += 1
                if count > MAX_FILES:
                    raise FileLimit(source_id)
                yield found(path, file, meta)
        stack.extend(reversed(folders))


def recheck(root: Path, path: Path) -> str | None:
    """Check a found file again right before it is opened: it may have been replaced."""
    parts = path.relative_to(root).parts
    # A folder above the source may have been replaced by a link during a long scan.
    for above in reversed(root.parents):
        if above.parent != above and is_link(os.lstat(above)):
            return "link"
    current = root
    info = os.lstat(current)
    for part in parts:
        if is_link(info):
            return "link"
        current = current / part
        info = os.lstat(current)
    # The real names, so that a short 8.3 name does not hide a secret.
    real = Path(os.path.realpath(path))
    return file_reason(path.name if parts else real.name, info, real.parent.name)
