"""Reading Word and PowerPoint files."""

from __future__ import annotations

import copy
import posixpath
import re
import zipfile
from pathlib import Path
from xml.etree import ElementTree

from .chunk import Block
from .parse_table import table_blocks
from .parse_text import Blocks, ReadError

# A password-protected Office file is an OLE container instead of a zip.
_OLE_MAGIC = b"\xd0\xcf\x11\xe0\xa1\xb1\x1a\xe1"
MAX_ENTRIES = 10_000
MAX_UNPACKED_BYTES = 300 * 1024 * 1024
# Content types and relationships are loaded whole; real ones are a few kilobytes.
MAX_DESCRIPTION_BYTES = 16 * 1024 * 1024
# Above this unpacked size, a package that shrank more than `MAX_RATIO` times is a bomb.
_RATIO_FROM_BYTES = 20 * 1024 * 1024
MAX_RATIO = 100
_ENCODING = re.compile(rb"<\?xml[^>]*?encoding\s*=\s*[\"']([^\"']*)")
_ENCODINGS = (b"utf-8", b"utf-16", b"us-ascii", b"ascii")
# "<?xm" in EBCDIC, which an XML parser recognises and the byte search below does not.
_EBCDIC = b"\x4c\x6f\xa7\x94"
_MACRO_DOCUMENT = "application/vnd.ms-word.document.macroEnabled.main+xml"
_MEDIA_TYPES = ("image/", "audio/", "video/")
# The last word of a relationship type whose target is shown or played, never parsed.
_MEDIA_RELATIONS = ("image", "media", "video", "audio", "hdphoto")


def check_package(path: Path) -> None:
    """Refuse an encrypted package, a zip bomb and XML that declares entities.

    No Office program writes a document type, so any of them is an attack or damage.
    """
    with path.open("rb") as file:
        if file.read(8) == _OLE_MAGIC:
            raise ReadError("encrypted")
    with zipfile.ZipFile(path) as package:
        entries = package.infolist()
        if any(entry.flag_bits & 0x1 for entry in entries):
            raise ReadError("encrypted")
        unpacked = sum(entry.file_size for entry in entries)
        packed = sum(entry.compress_size for entry in entries)
        if (
            len(entries) > MAX_ENTRIES
            or unpacked > MAX_UNPACKED_BYTES
            or (unpacked > _RATIO_FROM_BYTES and unpacked > packed * MAX_RATIO)
        ):
            raise ReadError("too_large")
        for entry in entries:
            _check_size(package, entry)
        # A part is XML because of its content type or a relationship, not its name.
        # First the parts that say what the others are, then everything that may be parsed.
        described = [e for e in entries if _describes(e.filename)]
        if sum(e.file_size for e in described) > MAX_DESCRIPTION_BYTES:
            raise ReadError("too_large")
        for entry in described:
            _check_xml(package, entry)
        media = _media_entries(package, entries)
        for entry in entries:
            if entry not in described and entry.filename not in media:
                _check_xml(package, entry)


def _check_size(package: zipfile.ZipFile, entry: zipfile.ZipInfo) -> None:
    """Refuse an entry that unpacks to more than it declares: the sizes above are only claims.

    The parsers unpack a whole entry at once before they cut it to the declared size.
    """
    # The only methods Office writes, and the only ones that unpack in bounded pieces.
    if entry.compress_type not in (zipfile.ZIP_STORED, zipfile.ZIP_DEFLATED):
        raise ReadError("corrupt")
    probe = copy.copy(entry)
    probe.file_size += 1
    size = 0
    try:
        with package.open(probe) as stream:
            while chunk := stream.read(1 << 20):
                size += len(chunk)
                if size > entry.file_size:
                    raise ReadError("too_large")
    except zipfile.BadZipFile:
        raise ReadError("corrupt") from None


def _describes(name: str) -> bool:
    return name.casefold() == "[content_types].xml" or name.casefold().endswith(".rels")


def _media_entries(package: zipfile.ZipFile, entries: list[zipfile.ZipInfo]) -> set[str]:
    """Pictures and sounds in a media folder that nothing reads as XML (an SVG has a DTD).

    All three must hold: the folder, the declared content type, and only media relationships.
    """
    defaults: dict[str, str] = {}
    overrides: dict[str, str] = {}
    relations: dict[str, set[str]] = {}
    for entry in entries:
        if not _describes(entry.filename):
            continue
        root = ElementTree.fromstring(package.read(entry))
        if not entry.filename.casefold().endswith(".rels"):
            for item in root:
                kind = item.get("ContentType", "").casefold()
                if item.get("Extension"):
                    defaults[item.get("Extension").casefold()] = kind
                elif item.get("PartName"):
                    overrides[item.get("PartName").lstrip("/").casefold()] = kind
            continue
        # "word/_rels/document.xml.rels" holds targets relative to "word".
        base = posixpath.dirname(posixpath.dirname(entry.filename))
        for item in root:
            if item.get("TargetMode") == "External":
                continue
            target = item.get("Target", "")
            full = target if target.startswith("/") else posixpath.join("/", base, target)
            name = posixpath.normpath(full).lstrip("/").casefold()
            relations.setdefault(name, set()).add(item.get("Type", "").rsplit("/", 1)[-1])
    media = set()
    for entry in entries:
        name = entry.filename.casefold()
        kind = overrides.get(name) or defaults.get(name.rsplit(".", 1)[-1], "")
        if (
            "/media/" in f"/{name}"
            and kind.startswith(_MEDIA_TYPES)
            and relations.get(name, set()) <= set(_MEDIA_RELATIONS)
        ):
            media.add(entry.filename)
    return media


def _check_xml(package: zipfile.ZipFile, entry: zipfile.ZipInfo) -> None:
    with package.open(entry) as stream:
        data = stream.read(1 << 20)
        if data.startswith(_EBCDIC):
            raise ReadError("corrupt")
        # Without the zero bytes, UTF-16 reads like ASCII.
        head = data.replace(b"\0", b"").lstrip(b"\xef\xbb\xbf\xff\xfe \t\r\n")
        if head and not head.startswith(b"<"):
            return
        # A declaration padded beyond what is looked at would hide its encoding.
        if head.startswith(b"<?xml") and b"?>" not in head:
            raise ReadError("corrupt")
        declared = _ENCODING.match(head)
        if declared and declared[1].lower() not in _ENCODINGS:
            raise ReadError("corrupt")
        tail = b""
        while data:
            text = tail + data.replace(b"\0", b"")
            if b"<!DOCTYPE" in text or b"<!ENTITY" in text:
                raise ReadError("corrupt")
            tail = text[-16:]
            data = stream.read(1 << 20)


def _clean(text: str) -> str:
    return " ".join(text.split())


def _cells(table) -> list[tuple[int, list[str]]]:
    return [(number, [cell.text for cell in row.cells]) for number, row in enumerate(table.rows, 1)]


def _word_document(path: Path):
    """Like `docx.Document`, which refuses the content type of a macro-enabled file.

    Only the text is read; a macro is never run.
    """
    from docx.opc.constants import CONTENT_TYPE
    from docx.opc.part import PartFactory
    from docx.package import Package
    from docx.parts.document import DocumentPart

    PartFactory.part_type_for[_MACRO_DOCUMENT] = DocumentPart
    part = Package.open(str(path)).main_document_part
    if part.content_type not in (CONTENT_TYPE.WML_DOCUMENT_MAIN, _MACRO_DOCUMENT):
        raise ReadError("unsupported")
    return part.document


def read_docx(path: Path) -> Blocks:
    """Paragraphs and tables in document order, under their headings."""
    from docx.table import Table

    check_package(path)
    blocks = Blocks()
    headings: list[tuple[int, str]] = []
    paragraph = tables = 0
    for item in _word_document(path).iter_inner_content():
        section = " > ".join(title for _, title in headings)
        if isinstance(item, Table):
            tables += 1
            name = f"table {tables}"
            table_blocks(blocks, _cells(item), f"{section}, {name}" if section else name)
            continue
        paragraph += 1
        text = _clean(item.text)
        if not text:
            continue
        style = (item.style.name or "") if item.style is not None else ""
        level = re.match(r"(?i)heading (\d)", style)
        if level or style == "Title":
            depth = int(level[1]) if level else 0
            headings = [h for h in headings if h[0] < depth] + [(depth, text)]
            section = " > ".join(title for _, title in headings)
        blocks.add(Block(text, section=section, unit="paragraph", number=paragraph, start=True))
    return blocks


def read_pptx(path: Path) -> Blocks:
    """The text and tables of every slide, and its notes."""
    from pptx import Presentation

    check_package(path)
    blocks = Blocks()

    def shapes(collection, depth: int = 0):
        for shape in collection:
            # A group has shapes of its own.
            if depth < 8 and hasattr(shape, "shapes"):
                yield from shapes(shape.shapes, depth + 1)
            else:
                yield shape

    for number, slide in enumerate(Presentation(str(path)).slides, 1):
        title = slide.shapes.title
        name = _clean(title.text_frame.text) if title is not None and title.has_text_frame else ""
        section = f"slide {number}: {name}" if name else f"slide {number}"
        tables = 0
        for shape in shapes(slide.shapes):
            if shape.has_text_frame:
                for line in shape.text_frame.text.splitlines():
                    blocks.add(Block(_clean(line), section=section))
            elif getattr(shape, "has_table", False):
                tables += 1
                table_blocks(blocks, _cells(shape.table), f"{section}, table {tables}")
        if slide.has_notes_slide and slide.notes_slide.notes_text_frame is not None:
            notes = _clean(slide.notes_slide.notes_text_frame.text)
            blocks.add(Block(notes, section=f"{section}, notes"))
    return blocks
