"""Reading Excel and CSV files: rows with their column names."""

from __future__ import annotations

import csv
import datetime
import io
from collections.abc import Iterable, Sequence
from pathlib import Path

from .chunk import row_block
from .parse_text import Blocks, decode

MAX_COLUMNS = 512


def table_blocks(blocks: Blocks, rows: Iterable[tuple[int, Sequence[str]]], section: str) -> None:
    """Add the rows of a table. The first row with a value names the columns."""
    header: list[str] | None = None
    header_number = 0
    written = False
    for number, row in rows:
        if blocks.full:
            break
        values = [" ".join(value.split()) for value in row[:MAX_COLUMNS]]
        if not any(values):
            continue
        if header is None:
            header, header_number = values, number
            continue
        names = [
            (header[i] if i < len(header) else "") or f"column {i + 1}" for i in range(len(values))
        ]
        blocks.add(row_block(zip(names, values), section, number, start=not written))
        written = True
    if header is not None and not written:
        # A table of one row has no column names to repeat.
        blocks.add(row_block((("", v) for v in header), section, header_number, start=True))


def read_csv(path: Path) -> Blocks:
    text = decode(path.read_bytes())
    csv.field_size_limit(1_000_000)
    if path.suffix.lower() == ".tsv":
        delimiter = "\t"
    else:
        # The one that the line of column names holds most often.
        header = next((line for line in io.StringIO(text) if line.strip()), "")
        delimiter = max(",;\t|", key=header.count)
    blocks = Blocks()
    reader = csv.reader(io.StringIO(text, newline=""), delimiter=delimiter)
    table_blocks(blocks, enumerate(reader, 1), "")
    return blocks


def _cell(value: object) -> str:
    if value is None:
        return ""
    if isinstance(value, datetime.datetime) and value.time() == datetime.time():
        return value.date().isoformat()
    if isinstance(value, float) and value.is_integer():
        return str(int(value))
    return str(value)


def read_xlsx(path: Path) -> Blocks:
    """The stored values of every sheet; formulas are not computed."""
    from openpyxl import load_workbook

    from .parse_office import check_package

    check_package(path)
    blocks = Blocks()
    workbook = load_workbook(path, read_only=True, data_only=True, keep_links=False)
    try:
        for sheet in workbook.worksheets:
            # A file may declare millions of empty columns; read what is really there.
            sheet.reset_dimensions()
            rows = (
                (number, [_cell(value) for value in row[:MAX_COLUMNS]])
                for number, row in enumerate(sheet.iter_rows(values_only=True), 1)
            )
            table_blocks(blocks, rows, f"sheet {sheet.title}")
    finally:
        workbook.close()
    return blocks
