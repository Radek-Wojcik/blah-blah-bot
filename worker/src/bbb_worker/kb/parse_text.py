"""Reading plain text, Markdown and source code."""

from __future__ import annotations

import codecs
import re
from dataclasses import replace
from pathlib import Path

from .chunk import Block

MARKDOWN = (".md", ".markdown")
_HEADING = re.compile(r"^ {0,3}(#{1,6})\s+(.*?)[\s#]*$")
_FENCE = re.compile(r"^ {0,3}(```|~~~)")


class ReadError(Exception):
    """Why a file cannot be read, as one of `contracts.SKIP_REASONS`."""

    def __init__(self, reason: str):
        super().__init__(reason)
        self.reason = reason


class Blocks(list):
    """The blocks of one file, with limits on what they may hold together.

    In a very long file short neighbours are joined as they arrive, so that millions of short
    lines do not become millions of blocks.
    """

    # Text of the file itself; the column names that table rows repeat are not counted.
    MAX_CHARS = 10_000_000
    # Text including the repeated column names. A table is cut here, not dropped.
    MAX_EXPANDED_CHARS = 30_000_000
    MAX_BLOCKS = 150_000
    # Below this many blocks every line and row stays on its own, which packs passages better.
    MERGE_AFTER = 50_000
    # A joined block stays below the token target of a passage.
    MERGE_CHARS = 400
    MAX_SECTION_CHARS = 200

    def __init__(self):
        super().__init__()
        self.chars = 0
        self.expanded = 0
        self.full = False

    def add(self, block: Block) -> None:
        if self.full or not block.text.strip():
            return
        row = block.unit == "row"
        self.chars += sum(len(v) for _, v in block.cells) if block.cells else len(block.text)
        if self.chars > self.MAX_CHARS:
            raise ReadError("too_large")
        if self.expanded + len(block.text) > self.MAX_EXPANDED_CHARS:
            if not row:
                raise ReadError("too_large")
            self.full = True
            return
        self.expanded += len(block.text)
        if len(block.section) > self.MAX_SECTION_CHARS:
            block = replace(block, section=block.section[: self.MAX_SECTION_CHARS])
        if len(self) >= self.MERGE_AFTER and self._joins(self[-1], block):
            previous = self[-1]
            self[-1] = replace(
                previous, text=f"{previous.text}\n{block.text}", last=block.number, cells=()
            )
            return
        if len(self) >= self.MAX_BLOCKS:
            if not row:
                raise ReadError("too_large")
            self.full = True
            return
        self.append(block)

    def _joins(self, previous: Block, block: Block) -> bool:
        if (previous.section, previous.unit) != (block.section, block.unit):
            return False
        if len(previous.text) + len(block.text) >= self.MERGE_CHARS:
            return False
        # Keep a paragraph boundary once there is enough before it.
        return block.unit == "row" or not block.start or len(previous.text) < self.MERGE_CHARS // 2


def decode(data: bytes) -> str:
    """UTF-8, UTF-16 with a mark, else the Central European Windows code page."""
    if data.startswith((codecs.BOM_UTF16_LE, codecs.BOM_UTF16_BE)):
        return data.decode("utf-16", "replace")
    if b"\0" in data:
        raise ReadError("unsupported")
    try:
        return data.decode("utf-8-sig")
    except UnicodeDecodeError:
        return data.decode("cp1250", "replace")


def read(path: Path) -> Blocks:
    """One block per line, so that a passage knows its line numbers."""
    text = decode(path.read_bytes())
    markdown = path.suffix.lower() in MARKDOWN
    blocks = Blocks()
    headings: list[tuple[int, str]] = []
    fenced = False
    blank = True
    for number, line in enumerate(text.replace("\r\n", "\n").replace("\r", "\n").split("\n"), 1):
        line = line.rstrip()
        if not line:
            blank = True
            continue
        if markdown:
            if _FENCE.match(line):
                fenced = not fenced
            found = None if fenced else _HEADING.match(line)
            if found:
                level = len(found[1])
                headings = [h for h in headings if h[0] < level] + [(level, found[2])]
                blank = True
        section = " > ".join(title for _, title in headings)
        blocks.add(Block(line, section=section, unit="line", number=number, start=blank))
        blank = False
    return blocks
