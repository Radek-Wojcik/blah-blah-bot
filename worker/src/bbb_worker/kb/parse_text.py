"""Reading plain text, Markdown and source code."""

from __future__ import annotations

import codecs
import re
from dataclasses import replace
from html.parser import HTMLParser
from pathlib import Path

from .chunk import Block

MARKDOWN = (".md", ".markdown")
_HEADING = re.compile(r"^ {0,3}(#{1,6})\s+(.*?)[\s#]*$")
_FENCE = re.compile(r"^ {0,3}(```|~~~)")

# Text files that only a machine reads: PCB drill and plot files, tool paths.
_MACHINE_LINE = re.compile(r"(?:%.*|\*|(?:[A-Z][+-]?(?:\d+(?:\.\d*)?|\.\d+)\s*)+\*?%?)")
_COORDINATE = re.compile(r"(?:[GN]\d+\s*)*[XY][+-]?\.?\d")
_MACHINE_MIN_LINES = 20

# Code and data written for a program: passages of them only crowd out the real text.
MINIFIABLE = (".js", ".jsx", ".css", ".json", ".xml")
_MINIFIED_MIN_CHARS = 4000
_MINIFIED_LINE = 1000

_HTML_HIDDEN = frozenset(("script", "style", "template"))
_HTML_BLOCKS = frozenset(
    [
        "address",
        "article",
        "aside",
        "blockquote",
        "body",
        "br",
        "caption",
        "dd",
        "div",
        "dl",
        "dt",
        "fieldset",
        "figcaption",
        "figure",
        "footer",
        "form",
        "h1",
        "h2",
        "h3",
        "h4",
        "h5",
        "h6",
        "head",
        "header",
        "hr",
        "li",
        "main",
        "nav",
        "ol",
        "p",
        "pre",
        "section",
        "table",
        "tbody",
        "tfoot",
        "thead",
        "title",
        "tr",
        "ul",
    ]
)
_HTML_HEADINGS = ("h1", "h2", "h3", "h4", "h5", "h6")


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


def _is_machine_data(lines: list[str]) -> bool:
    """Nearly every line is a code of a machine, and at least half of them are coordinates."""
    kept = [line for line in map(str.strip, lines) if line and not line.startswith(";")]
    if len(kept) < _MACHINE_MIN_LINES:
        return False
    if sum(bool(_COORDINATE.match(line)) for line in kept) < len(kept) / 2:
        return False
    return sum(bool(_MACHINE_LINE.fullmatch(line)) for line in kept) >= 0.9 * len(kept)


def _is_minified(name: str, text: str) -> bool:
    """Most of the text sits in very long lines, or the name says so."""
    if name.endswith((".min.js", ".min.css")):
        return True
    if len(text) <= _MINIFIED_MIN_CHARS:
        return False
    return sum(len(x) for x in text.split("\n") if len(x) > _MINIFIED_LINE) > len(text) / 2


class _VisibleText(HTMLParser):
    """The text a browser would show, a block per paragraph, item or table row.

    Tags and their attributes, so also the targets of links, are left out.
    """

    def __init__(self) -> None:
        super().__init__(convert_charrefs=True)
        self.blocks = Blocks()
        self._parts: list[str] = []
        self._number = 0
        self._hidden = 0
        self._headings: list[tuple[int, str]] = []

    def handle_starttag(self, tag: str, attrs: list) -> None:
        if tag in _HTML_HIDDEN:
            self._hidden += 1
        elif tag in _HTML_BLOCKS:
            self.flush()
        elif tag in ("td", "th") and self._parts:
            self._parts.append(" ")

    def handle_endtag(self, tag: str) -> None:
        if tag in _HTML_HIDDEN:
            self._hidden = max(0, self._hidden - 1)
        elif tag in _HTML_HEADINGS:
            level, title = int(tag[1]), self._text()
            if title:
                self._headings = [h for h in self._headings if h[0] < level] + [(level, title)]
            self.flush()
        elif tag in _HTML_BLOCKS:
            self.flush()

    def handle_data(self, data: str) -> None:
        if self._hidden:
            return
        if not self._parts:
            if not data.strip():
                return
            leading = data[: len(data) - len(data.lstrip())]
            self._number = self.getpos()[0] + leading.count("\n")
        self._parts.append(data)

    def _text(self) -> str:
        return " ".join("".join(self._parts).split())

    def flush(self) -> None:
        text = self._text()
        self._parts = []
        if text:
            section = " > ".join(title for _, title in self._headings)
            self.blocks.add(
                Block(text, section=section, unit="line", number=self._number, start=True)
            )


def _read_html(text: str) -> Blocks:
    parser = _VisibleText()
    parser.feed(text)
    parser.close()
    parser.flush()
    return parser.blocks


def read(path: Path) -> Blocks:
    """One block per line, so that a passage knows its line numbers.

    Of HTML only the visible text is read. Machine data and minified files are refused.
    """
    text = decode(path.read_bytes()).replace("\r\n", "\n").replace("\r", "\n")
    suffix = path.suffix.lower()
    if suffix == ".html":
        return _read_html(text)
    if suffix == ".txt" and _is_machine_data(text.split("\n")):
        raise ReadError("unsupported")
    if suffix in MINIFIABLE and _is_minified(path.name.lower(), text):
        raise ReadError("unsupported")
    markdown = path.suffix.lower() in MARKDOWN
    blocks = Blocks()
    headings: list[tuple[int, str]] = []
    fenced = False
    blank = True
    for number, line in enumerate(text.split("\n"), 1):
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
