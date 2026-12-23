"""Reading Word and PowerPoint files."""

from __future__ import annotations

import re
import zipfile
from pathlib import Path

from .chunk import Block
from .parse_table import table_blocks
from .parse_text import Blocks, ReadError

# A password-protected Office file is an OLE container instead of a zip.
_OLE_MAGIC = b"\xd0\xcf\x11\xe0\xa1\xb1\x1a\xe1"
MAX_ENTRIES = 10_000
MAX_UNPACKED_BYTES = 300 * 1024 * 1024
# Above this unpacked size, a package that shrank more than `MAX_RATIO` times is a bomb.
_RATIO_FROM_BYTES = 20 * 1024 * 1024
MAX_RATIO = 100
_ENCODING = re.compile(rb"<\?xml[^>]*?encoding\s*=\s*[\"']([^\"']*)")
_ENCODINGS = (b"utf-8", b"utf-16", b"us-ascii", b"ascii")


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
        # A part is XML because of its declared content type, not its name: check them all.
        for entry in entries:
            _check_xml(package, entry)


def _check_xml(package: zipfile.ZipFile, entry: zipfile.ZipInfo) -> None:
    with package.open(entry) as stream:
        data = stream.read(1 << 20)
        # Without the zero bytes, UTF-16 reads like ASCII.
        head = data[:400].replace(b"\0", b"").lstrip(b"\xef\xbb\xbf\xff\xfe \t\r\n")
        if head and not head.startswith(b"<"):
            return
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


def read_docx(path: Path) -> Blocks:
    """Paragraphs and tables in document order, under their headings."""
    from docx import Document
    from docx.table import Table

    check_package(path)
    blocks = Blocks()
    headings: list[tuple[int, str]] = []
    paragraph = tables = 0
    for item in Document(str(path)).iter_inner_content():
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
