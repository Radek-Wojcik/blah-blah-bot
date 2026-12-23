"""Reading each kind of file, and surviving the bad ones."""

import os
import time
import zipfile
from pathlib import Path

import pytest

from bbb_worker.kb import contracts, sandbox, walk
from bbb_worker.kb.parse_text import ReadError

STUBS = {"reader": "kb_reader_stubs:read", "import_paths": [str(Path(__file__).parent)]}


@pytest.fixture(scope="module")
def reader():
    with sandbox.Sandbox() as box:
        yield box


def _pdf(path, pages, encrypt=False):
    """A minimal PDF; each page is a content stream that may use the font F1."""
    objects = [
        "<< /Type /Catalog /Pages 2 0 R >>",
        "",
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>",
    ]
    kids = []
    for content in pages:
        number = len(objects) + 1
        kids.append(f"{number} 0 R")
        objects.append(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 600 800] "
            f"/Resources << /Font << /F1 3 0 R >> >> /Contents {number + 1} 0 R >>"
        )
        objects.append(f"<< /Length {len(content)} >>\nstream\n{content}\nendstream")
    objects[1] = f"<< /Type /Pages /Kids [{' '.join(kids)}] /Count {len(kids)} >>"
    extra = ""
    if encrypt:
        objects.append(f"<< /Filter /Standard /V 1 /R 2 /O <{'11' * 32}> /U <{'22' * 32}> /P -4 >>")
        extra = f"/Encrypt {len(objects)} 0 R /ID [<{'33' * 16}> <{'33' * 16}>] "
    out = b"%PDF-1.4\n"
    offsets = []
    for number, body in enumerate(objects, 1):
        offsets.append(len(out))
        out += f"{number} 0 obj\n{body}\nendobj\n".encode("ascii")
    xref = len(out)
    out += f"xref\n0 {len(objects) + 1}\n0000000000 65535 f \n".encode("ascii")
    out += "".join(f"{o:010d} 00000 n \n" for o in offsets).encode("ascii")
    out += (
        f"trailer\n<< /Size {len(objects) + 1} /Root 1 0 R {extra}>>\nstartxref\n{xref}\n%%EOF\n"
    ).encode("ascii")
    path.write_bytes(out)


def _text(x, y, value):
    return f"BT /F1 12 Tf {x} {y} Td ({value}) Tj ET\n"


def _read(reader, path):
    return reader.read(path.parent, path)


def _reason(reader, path):
    with pytest.raises(ReadError) as error:
        _read(reader, path)
    return error.value.reason


def test_text_and_markdown_know_their_lines(tmp_path, reader):
    path = tmp_path / "notes.md"
    path.write_text("# Board\n\n## Power\nUses 3.3 V.\n```\n# not a heading\n```\n", "utf-8")
    blocks = _read(reader, path)
    assert (blocks[2].text, blocks[2].section, blocks[2].number) == (
        "Uses 3.3 V.",
        "Board > Power",
        4,
    )
    assert blocks[4].section == "Board > Power"
    polish = tmp_path / "old.txt"
    polish.write_bytes("zażółć".encode("cp1250"))
    assert _read(reader, polish)[0].text == "zażółć"


def test_csv_rows_have_headers(tmp_path, reader):
    path = tmp_path / "parts.csv"
    path.write_text("Part;Value\nR1;10k\n\nC1;100n\n", "utf-8")
    assert [(b.text, b.unit, b.number) for b in _read(reader, path)] == [
        ("Part: R1; Value: 10k", "row", 2),
        ("Part: C1; Value: 100n", "row", 4),
    ]


def test_pdf_pages_and_tables(tmp_path, reader):
    lines = "".join(f"{x} 600 m {x} 660 l S\n" for x in (50, 200, 350))
    lines += "".join(f"50 {y} m 350 {y} l S\n" for y in (600, 630, 660))
    table = lines + _text(60, 640, "Pin") + _text(210, 640, "Signal")
    table += _text(60, 610, "7") + _text(210, 610, "SCL") + _text(60, 700, "Connector")
    path = tmp_path / "sheet.pdf"
    _pdf(path, [_text(60, 700, "Introduction"), table])
    blocks = _read(reader, path)
    assert [(b.text, b.section) for b in blocks] == [
        ("Introduction", "page 1"),
        ("Connector", "page 2"),
        ("Pin: 7; Signal: SCL", "page 2, table 1"),
    ]
    assert blocks[-1].number == 2


def test_word_headings_and_tables(tmp_path, reader):
    from docx import Document

    document = Document()
    document.add_heading("Design", 1)
    document.add_paragraph("The regulator is linear.")
    table = document.add_table(rows=2, cols=2)
    for row, values in zip(table.rows, (("Rail", "Volts"), ("VDD", "3.3"))):
        for cell, value in zip(row.cells, values):
            cell.text = value
    path = tmp_path / "design.docx"
    document.save(str(path))
    blocks = _read(reader, path)
    assert (blocks[1].section, blocks[1].unit, blocks[1].number) == ("Design", "paragraph", 2)
    assert (blocks[2].text, blocks[2].section) == ("Rail: VDD; Volts: 3.3", "Design, table 1")


def test_slides_and_notes(tmp_path, reader):
    from pptx import Presentation

    presentation = Presentation()
    slide = presentation.slides.add_slide(presentation.slide_layouts[1])
    slide.shapes.title.text = "Schedule"
    slide.placeholders[1].text = "Prototype in May"
    slide.notes_slide.notes_text_frame.text = "Ask the supplier"
    path = tmp_path / "plan.pptx"
    presentation.save(str(path))
    blocks = _read(reader, path)
    assert ("Prototype in May", "slide 1: Schedule") in [(b.text, b.section) for b in blocks]
    assert blocks[-1].section == "slide 1: Schedule, notes"


def test_excel_sheet_and_row(tmp_path, reader):
    from openpyxl import Workbook

    book = Workbook()
    book.active.title = "BOM"
    book.active.append(["Part", "Count"])
    book.active.append(["R1", 4])
    path = tmp_path / "bom.xlsx"
    book.save(path)
    (block,) = _read(reader, path)
    assert (block.text, block.section, block.number) == ("Part: R1; Count: 4", "sheet BOM", 2)


def test_broken_and_protected_files_are_skipped_with_a_reason(tmp_path, reader):
    broken = tmp_path / "broken.pdf"
    broken.write_bytes(b"%PDF-1.4 nothing here")
    locked = tmp_path / "locked.pdf"
    _pdf(locked, [_text(60, 700, "secret")], encrypt=True)
    protected = tmp_path / "protected.docx"
    protected.write_bytes(b"\xd0\xcf\x11\xe0\xa1\xb1\x1a\xe1" + bytes(600))
    garbage = tmp_path / "garbage.xlsx"
    garbage.write_bytes(b"not a zip")
    binary = tmp_path / "binary.txt"
    binary.write_bytes(b"a\0b")
    assert _reason(reader, broken) == "corrupt"
    assert _reason(reader, locked) == "encrypted"
    assert _reason(reader, protected) == "encrypted"
    assert _reason(reader, garbage) == "corrupt"
    assert _reason(reader, binary) == "unsupported"


def test_a_zip_bomb_and_xml_entities_are_refused(tmp_path, reader):
    bomb = tmp_path / "bomb.docx"
    with zipfile.ZipFile(bomb, "w", zipfile.ZIP_DEFLATED) as package:
        package.writestr("word/document.xml", b"<a>" + bytes(64 * 1024 * 1024))
    dtd = '<?xml version="1.0"?><!DOCTYPE a [<!ENTITY x "boom">]><a>&x;</a>'
    entities = tmp_path / "entities.xlsx"
    with zipfile.ZipFile(entities, "w") as package:
        package.writestr("xl/workbook.bin", dtd)
    wide = tmp_path / "wide.pptx"
    with zipfile.ZipFile(wide, "w") as package:
        package.writestr("ppt/presentation.xml", dtd.encode("utf-16"))
    assert _reason(reader, bomb) == "too_large"
    assert _reason(reader, entities) == "corrupt"
    assert _reason(reader, wide) == "corrupt"


def test_a_hung_a_greedy_and_a_crashing_reader_do_not_stop_the_scan(tmp_path):
    for name in ("good", "hang", "hog", "crash", "noisy"):
        (tmp_path / f"{name}.txt").write_text(name, "utf-8")
    results = {}
    with sandbox.Sandbox(timeout=5, memory_limit=400 * 1024 * 1024, **STUBS) as box:
        for name in ("good", "hang", "good", "hog", "good", "crash", "noisy"):
            try:
                results[name] = _read(box, tmp_path / f"{name}.txt")[0].text
            except ReadError as error:
                results[name] = error.reason
    assert results == {
        "good": "good",
        "hang": "timeout",
        "hog": "memory",
        "crash": "corrupt",
        "noisy": "noisy",
    }


def test_a_killed_reader_leaves_no_process(tmp_path):
    (tmp_path / "hang.txt").write_text("x", "utf-8")
    with sandbox.Sandbox(timeout=1, **STUBS) as box:
        box._start()
        pid = box.pid
        with pytest.raises(ReadError):
            _read(box, tmp_path / "hang.txt")
    deadline = time.monotonic() + 10
    while _alive(pid) and time.monotonic() < deadline:
        time.sleep(0.1)
    assert not _alive(pid)


def _alive(pid):
    if os.name != "nt":
        try:
            os.kill(pid, 0)
        except ProcessLookupError:
            return False
        return True
    import ctypes

    handle = ctypes.windll.kernel32.OpenProcess(0x00100000, False, pid)
    if not handle:
        return False
    running = ctypes.windll.kernel32.WaitForSingleObject(handle, 0) == 0x102
    ctypes.windll.kernel32.CloseHandle(handle)
    return running


def test_a_missing_library_is_not_blamed_on_the_file(tmp_path):
    (tmp_path / "broken.txt").write_text("x", "utf-8")
    with sandbox.Sandbox(**STUBS) as box, pytest.raises(contracts.KbError) as error:
        _read(box, tmp_path / "broken.txt")
    assert error.value.code == "internal"


def test_a_secret_is_not_read_even_when_asked_for(tmp_path, reader):
    path = tmp_path / "credentials.txt"
    path.write_text("password", "utf-8")
    assert _reason(reader, path) == "secret"
    assert walk.is_secret("Server.PEM")
