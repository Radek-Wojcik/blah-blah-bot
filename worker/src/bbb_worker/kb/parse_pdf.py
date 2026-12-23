"""Reading PDF files: text per page and tables."""

from __future__ import annotations

import time
from pathlib import Path

from .chunk import Block
from .parse_table import table_blocks
from .parse_text import Blocks, ReadError

MAX_PAGES = 2000
# A page with fewer drawn paths than this cannot hold a ruled table.
_TABLE_MIN_PATHS = 4
# Time for tables in one file; the pages after it give their plain text only, well inside the
# time limit of the whole file.
TABLE_SECONDS = 60.0


def read(path: Path) -> Blocks:
    import pypdfium2 as pdfium
    import pypdfium2.raw as pdfium_c

    try:
        document = pdfium.PdfDocument(str(path))
    except pdfium.PdfiumError as error:
        raise ReadError("encrypted" if "password" in str(error).lower() else "corrupt") from None
    blocks = Blocks()
    plumber = None
    table_seconds = 0.0
    try:
        if len(document) > MAX_PAGES:
            raise ReadError("too_large")
        for index in range(len(document)):
            page = document[index]
            textpage = page.get_textpage()
            text = textpage.get_text_bounded()
            paths = page.get_objects(filter=[pdfium_c.FPDF_PAGEOBJ_PATH], max_depth=2)
            ruled = sum(1 for _, _ in zip(range(_TABLE_MIN_PATHS), paths)) == _TABLE_MIN_PATHS
            textpage.close()
            page.close()
            section = f"page {index + 1}"
            tables: list[list[list[str]]] = []
            if ruled and table_seconds < TABLE_SECONDS:
                # The second reader is slow, so it only sees pages that may hold a table.
                started = time.monotonic()
                try:
                    if plumber is None:
                        import pdfplumber

                        plumber = pdfplumber.open(str(path))
                    text, tables = _with_tables(plumber.pages[index], text)
                except (ImportError, MemoryError):
                    raise
                except Exception:  # noqa: BLE001 - keep the plain text of the page
                    tables = []
                table_seconds += time.monotonic() - started
            start = True
            for line in text.splitlines():
                if line.strip():
                    blocks.add(Block(line.strip(), section=section, start=start))
                    start = False
                else:
                    start = True
            for number, table in enumerate(tables, 1):
                table_blocks(blocks, enumerate(table, 1), f"{section}, table {number}")
    finally:
        if plumber is not None:
            plumber.close()
        document.close()
    return blocks


def _with_tables(page, plain: str) -> tuple[str, list[list[list[str]]]]:
    """The tables of a page, and its text without them."""
    try:
        found = page.find_tables()
        tables = [[[cell or "" for cell in row] for row in t.extract()] for t in found]
        # A frame around the page is not a table.
        kept = [
            (t.bbox, rows)
            for t, rows in zip(found, tables)
            if len(rows) > 1 and max(len(r) for r in rows) > 1
        ]
        if not kept:
            return plain, []

        def outside(obj) -> bool:
            x = (obj.get("x0", 0) + obj.get("x1", 0)) / 2
            y = (obj.get("top", 0) + obj.get("bottom", 0)) / 2
            return not any(b[0] <= x <= b[2] and b[1] <= y <= b[3] for b, _ in kept)

        return page.filter(outside).extract_text() or "", [rows for _, rows in kept]
    finally:
        page.close()
