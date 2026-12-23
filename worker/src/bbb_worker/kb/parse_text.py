"""Reading plain text, Markdown and source code."""

from __future__ import annotations

import codecs
import re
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
    """The blocks of one file, with a limit on the text they may hold together."""

    MAX_CHARS = 10_000_000

    def __init__(self):
        super().__init__()
        self.chars = 0

    def add(self, block: Block) -> None:
        self.chars += len(block.text) + len(block.section)
        if self.chars > self.MAX_CHARS:
            raise ReadError("too_large")
        if block.text.strip():
            self.append(block)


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
