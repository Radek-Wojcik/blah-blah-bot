"""Reading each kind of file, and surviving the bad ones."""

import io
import os
import queue
import shutil
import struct
import time
import zipfile
import zlib
from pathlib import Path

import pytest

from bbb_worker.kb import contracts, parse_office, parse_pdf, parse_table, parse_text, sandbox, walk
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


def _rewrite(path, change, extra=()):
    """Change the entries of an Office package and add some."""
    original = path.with_suffix(".orig")
    shutil.copy(path, original)
    with zipfile.ZipFile(original) as source, zipfile.ZipFile(path, "w") as target:
        for entry in source.infolist():
            target.writestr(entry.filename, change(entry.filename, source.read(entry)))
        for name, data in extra:
            target.writestr(name, data)


def _document(path, text="Macro text"):
    from docx import Document

    document = Document()
    document.add_paragraph(text)
    document.save(str(path))


@pytest.mark.parametrize("suffix", ["docm", "pptm", "xlsm"])
def test_macro_enabled_office_files_are_read(tmp_path, reader, suffix):
    path = tmp_path / f"macro.{suffix}"
    if suffix == "docm":
        _document(path)
        plain = "wordprocessingml.document.main+xml"
        macro = "application/vnd.ms-word.document.macroEnabled.main+xml"
    elif suffix == "pptm":
        from pptx import Presentation

        presentation = Presentation()
        slide = presentation.slides.add_slide(presentation.slide_layouts[1])
        slide.shapes.title.text = "Macro text"
        presentation.save(str(path))
        plain = "presentationml.presentation.main+xml"
        macro = "application/vnd.ms-powerpoint.presentation.macroEnabled.main+xml"
    else:
        from openpyxl import Workbook

        book = Workbook()
        book.active.append(["Macro text"])
        book.save(path)
        plain = "spreadsheetml.sheet.main+xml"
        macro = "application/vnd.ms-excel.sheet.macroEnabled.main+xml"
    old = f"application/vnd.openxmlformats-officedocument.{plain}".encode()

    def change(name, data):
        return data.replace(old, macro.encode()) if name == "[Content_Types].xml" else data

    _rewrite(path, change)
    assert "Macro text" in _read(reader, path)[0].text


def test_repeated_column_names_do_not_count_against_the_limit(tmp_path, monkeypatch):
    path = tmp_path / "wide.csv"
    names = [f"a rather long column name {n}" for n in range(5)]
    path.write_text(",".join(names) + "\n" + "1,2,3,4,5\n" * 200, "utf-8")
    monkeypatch.setattr(parse_text.Blocks, "MAX_CHARS", 2000)
    blocks = parse_table.read_csv(path)
    assert blocks[-1].number == 201
    # Past the cap of the expanded text the rows read so far are kept.
    monkeypatch.setattr(parse_text.Blocks, "MAX_EXPANDED_CHARS", 5000)
    kept = parse_table.read_csv(path)
    assert kept and kept[-1].number < 201


def test_many_short_lines_become_few_blocks(tmp_path, reader):
    path = tmp_path / "short.txt"
    path.write_text("ab\n\ncd\n" * 40_000, "utf-8")
    blocks = _read(reader, path)
    assert len(blocks) < 51_000
    assert (blocks[0].number, blocks[-1].last) == (1, 120_000)


def test_slow_tables_give_way_to_plain_text(tmp_path, monkeypatch):
    lines = "".join(f"{x} 600 m {x} 660 l S\n" for x in (50, 200, 350, 500))
    path = tmp_path / "long.pdf"
    _pdf(path, [lines + _text(60, 700, f"page{n}") for n in range(5)])
    calls = []

    def slow(page, plain):
        calls.append(1)
        time.sleep(0.1)
        return plain, []

    monkeypatch.setattr(parse_pdf, "TABLE_SECONDS", 0.05)
    monkeypatch.setattr(parse_pdf, "_with_tables", slow)
    blocks = parse_pdf.read(path)
    assert len(calls) == 1
    assert [b.text for b in blocks] == [f"page{n}" for n in range(5)]


_SVG = '<?xml version="1.0"?><!DOCTYPE svg PUBLIC "-//W3C//DTD SVG 1.1//EN" "x"><svg/>'


@pytest.mark.parametrize(("relation", "reason"), [("image", None), ("officeDocument", "corrupt")])
def test_a_doctype_in_a_picture_is_no_attack(tmp_path, reader, relation, reason):
    path = tmp_path / "svg.docx"
    _document(path)
    link = (
        '<Relationship Id="rId99" Type="http://schemas.openxmlformats.org/officeDocument/2006/'
        f'relationships/{relation}" Target="media/image1.svg"/></Relationships>'
    )

    def change(name, data):
        if name == "[Content_Types].xml":
            svg = b'<Default Extension="svg" ContentType="image/svg+xml"/></Types>'
            return data.replace(b"</Types>", svg)
        if name == "word/_rels/document.xml.rels":
            return data.replace(b"</Relationships>", link.encode())
        return data

    _rewrite(path, change, [("word/media/image1.svg", _SVG)])
    if reason:
        assert _reason(reader, path) == reason
    else:
        assert _read(reader, path)[0].text == "Macro text"


def test_the_parsers_are_loaded_before_the_first_file(tmp_path):
    (tmp_path / "modules.txt").write_text("x", "utf-8")
    with sandbox.Sandbox(**STUBS) as box:
        (block,) = _read(box, tmp_path / "modules.txt")
    assert block.text == "all loaded"


def test_a_library_that_cannot_be_loaded_does_not_stop_the_other_readers(monkeypatch):
    def blocked(name):
        raise OSError("blocked")

    monkeypatch.setattr(sandbox.importlib, "import_module", blocked)
    sandbox._preload()


def test_only_the_visible_text_of_html_is_read(tmp_path, reader):
    path = tmp_path / "page.html"
    path.write_text(
        "<!DOCTYPE html>\n<html><head><title>Board</title>\n"
        "<style>.a { color: red }</style></head>\n<body><!-- hidden note -->\n"
        "<h1>Power</h1>\n"
        '<p>Uses <a href="file:///C:/Users/someone/board.sch">the schematic</a>\n'
        "at 3.3&nbsp;V.</p>\n<script>var secretCode = '<p>no</p>';</script>\n"
        "<table><tr><td>R1</td><td>10k</td></tr></table></body></html>\n",
        "utf-8",
    )
    blocks = _read(reader, path)
    assert [(b.text, b.section, b.number) for b in blocks] == [
        ("Board", "", 2),
        ("Power", "Power", 5),
        ("Uses the schematic at 3.3 V.", "Power", 6),
        ("R1 10k", "Power", 9),
    ]


def test_machine_data_and_minified_files_are_refused(tmp_path, reader):
    holes = "".join(f"X{i:06d}Y{i * 7:06d}\n" for i in range(40))
    drill = tmp_path / "board.TXT"
    drill.write_text(f";drill file\nM48\nMETRIC,TZ\nT01C0.300\n%\nT01\n{holes}M30\n", "utf-8")
    assert _reason(reader, drill) == "unsupported"
    for name, text in (
        ("app.js", "var a=1;" * 1000),
        ("data.xml", "<a>" + "<b/>" * 2000 + "</a>"),
        ("lib.min.js", "var a = 1;\n"),
    ):
        (tmp_path / name).write_text(text, "utf-8")
        assert _reason(reader, tmp_path / name) == "unsupported"
    # Prose in long lines, a list of parts and ordinary code are read.
    for name, text in (
        ("notes.txt", "The motor turns. " * 1000),
        ("parts.txt", "R1 C2 U3\n" * 40),
        ("app2.js", "var a = 1;\n" * 1000),
    ):
        (tmp_path / name).write_text(text, "utf-8")
        assert _read(reader, tmp_path / name)


@pytest.mark.parametrize(
    "part",
    [
        b"\x4c\x6f\xa7\x94" + b"\x40" * 40,
        b'<?xml version="1.0"' + b" " * 600 + b'encoding="UTF-7"?><a/>',
        b'<?xml version="1.0"' + b" " * (2 << 20) + b'encoding="UTF-7"?><a/>',
    ],
)
def test_xml_that_hides_its_encoding_is_refused(tmp_path, part):
    path = tmp_path / "hidden.docx"
    with zipfile.ZipFile(path, "w") as package:
        package.writestr("word/document.xml", part)
    with pytest.raises(ReadError) as refused:
        parse_office.check_package(path)
    assert refused.value.reason == "corrupt"


def _understate(path, name, declared):
    """Make the headers of `name` claim `declared` bytes, with the checksum of those."""
    with zipfile.ZipFile(path) as package:
        info = package.getinfo(name)
        data = package.read(name)
    raw = bytearray(path.read_bytes())
    checksum = zlib.crc32(data[:declared])
    # The local header, then the entry of the central directory.
    struct.pack_into("<I", raw, info.header_offset + 14, checksum)
    struct.pack_into("<I", raw, info.header_offset + 22, declared)
    entry = raw.find(b"PK\x01\x02")
    while raw[entry + 46 : entry + 46 + len(name)] != name.encode():
        entry = raw.find(b"PK\x01\x02", entry + 4)
    struct.pack_into("<I", raw, entry + 16, checksum)
    struct.pack_into("<I", raw, entry + 24, declared)
    path.write_bytes(bytes(raw))


def test_a_package_that_understates_a_size_is_refused(tmp_path):
    path = tmp_path / "bomb.docx"
    with zipfile.ZipFile(path, "w", zipfile.ZIP_DEFLATED) as package:
        package.writestr("word/document.xml", "<a>" + " " * 100_000 + "</a>")
    _understate(path, "word/document.xml", 10)
    with pytest.raises(ReadError):
        parse_office.check_package(path)


def test_a_package_of_another_compression_is_refused(tmp_path):
    path = tmp_path / "odd.docx"
    with zipfile.ZipFile(path, "w", zipfile.ZIP_BZIP2) as package:
        package.writestr("word/document.xml", "<a/>")
    with pytest.raises(ReadError) as error:
        parse_office.check_package(path)
    assert error.value.reason == "corrupt"


def test_a_reply_cut_off_by_a_dying_reader_is_a_broken_file(tmp_path, monkeypatch):
    box = sandbox.Sandbox()
    lines = queue.Queue()
    lines.put(b'{"blocks": [["half of a li')

    class Process:
        stdin = io.BytesIO()

    def start():
        box._process, box._lines = Process(), lines

    monkeypatch.setattr(box, "_start", start)
    monkeypatch.setattr(box, "close", lambda: None)
    with pytest.raises(ReadError) as error:
        box.read(tmp_path, tmp_path / "a.txt")
    assert error.value.reason == "corrupt"
