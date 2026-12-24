"""The child process that reads files under a time and memory limit.

One child reads file after file, as starting one for each of thousands of files is too slow.
A child that takes too long, runs out of memory or crashes is killed and a new one is started
for the next file. What comes back is blocks of text or a reason code, never an error message.
"""

from __future__ import annotations

import contextlib
import importlib
import json
import os
import queue
import signal
import subprocess
import sys
import threading
from collections.abc import Sequence
from pathlib import Path
from typing import Self

from . import contracts, walk
from .chunk import Block
from .parse_text import ReadError

TIMEOUT_SECONDS = 120.0
START_TIMEOUT_SECONDS = 60.0
MEMORY_LIMIT_BYTES = 1536 * 1024 * 1024
READER = "bbb_worker.kb.sandbox:read_file"

_BOOTSTRAP = (
    "import json, sys; sys.path[:0] = json.loads(sys.argv[1]); "
    "from bbb_worker.kb import sandbox; sandbox.child_main(int(sys.argv[2]), sys.argv[3])"
)


class Sandbox:
    """Reads files in a child process. Use it as a context manager."""

    def __init__(
        self,
        timeout: float = TIMEOUT_SECONDS,
        memory_limit: int = MEMORY_LIMIT_BYTES,
        reader: str = READER,
        import_paths: Sequence[str] = (),
    ):
        self.timeout = timeout
        self.memory_limit = memory_limit
        self.reader = reader
        self.import_paths = [str(Path(__file__).resolve().parents[2]), *import_paths]
        self.pid: int | None = None
        self._process: subprocess.Popen | None = None
        self._lines: queue.Queue = queue.Queue()

    def __enter__(self) -> Self:
        return self

    def __exit__(self, *_exc) -> None:
        self.close()

    def read(self, root: Path, path: Path) -> list[Block]:
        """The blocks of one file; `ReadError` names why it is skipped."""
        self._start()
        request = {"root": str(root), "path": str(path), "timeout": self.timeout}
        try:
            self._process.stdin.write(json.dumps(request).encode("ascii") + b"\n")
            self._process.stdin.flush()
        except OSError:
            self.close()
            raise ReadError("unreadable") from None
        try:
            line = self._lines.get(timeout=self.timeout)
        except queue.Empty:
            self.close()
            raise ReadError("timeout") from None
        except BaseException:
            self.close()
            raise
        if line is None:
            # The child died while reading: the file broke the parser.
            self.close()
            raise ReadError("corrupt")
        try:
            reply = json.loads(line)
        except ValueError:
            # The child died in the middle of its reply.
            self.close()
            raise ReadError("corrupt") from None
        if reply.get("fatal"):
            self.close()
            raise contracts.KbError("internal")
        if "reason" in reply:
            if reply["reason"] == "memory":
                self.close()
            raise ReadError(reply["reason"])
        return [Block(*b[:5], cells=tuple(map(tuple, b[5])), last=b[6]) for b in reply["blocks"]]

    def close(self) -> None:
        process, self._process = self._process, None
        if process is None:
            return
        # A virtual environment starts Python through a launcher: end the interpreter too.
        if self.pid is not None and self.pid != process.pid and process.poll() is None:
            try:
                os.kill(self.pid, signal.SIGTERM)
            except OSError:
                pass
        process.kill()
        process.wait()
        for stream in (process.stdin, process.stdout):
            try:
                stream.close()
            except OSError:
                pass
        self.pid = None

    def _start(self) -> None:
        if self._process is not None and self._process.poll() is None:
            return
        self.close()
        lines: queue.Queue = queue.Queue()
        process = subprocess.Popen(
            [
                sys.executable,
                "-I",
                "-c",
                _BOOTSTRAP,
                json.dumps(self.import_paths),
                str(self.memory_limit),
                self.reader,
            ],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            # The numeric library that a parser pulls in would otherwise reserve hundreds of
            # megabytes for its threads, out of the memory limit of the reader.
            env={**os.environ, "OPENBLAS_NUM_THREADS": "1"},
            # Library warnings can quote the file.
            stderr=subprocess.DEVNULL,
            creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0),
        )

        def pump() -> None:
            try:
                for line in process.stdout:
                    lines.put(line)
            except (OSError, ValueError):
                pass
            lines.put(None)

        threading.Thread(target=pump, daemon=True).start()
        self._process, self._lines = process, lines
        try:
            line = lines.get(timeout=START_TIMEOUT_SECONDS)
        except queue.Empty:
            line = None
        if line is None:
            self.close()
            raise contracts.KbError("internal")
        self.pid = json.loads(line)["pid"]


def read_file(root: Path, path: Path) -> list[Block]:
    """Read one file with the reader of its extension. Runs in the child."""
    reason = walk.recheck(root, path)
    if reason:
        raise ReadError(reason)
    suffix = path.suffix.lower()
    if suffix == ".pdf":
        from . import parse_pdf

        return parse_pdf.read(path)
    if suffix in (".docx", ".docm"):
        from . import parse_office

        return parse_office.read_docx(path)
    if suffix in (".pptx", ".pptm"):
        from . import parse_office

        return parse_office.read_pptx(path)
    if suffix in (".xlsx", ".xlsm"):
        from . import parse_table

        return parse_table.read_xlsx(path)
    if suffix in walk.TABLE_TEXT_EXTENSIONS:
        from . import parse_table

        return parse_table.read_csv(path)
    from . import parse_text

    return parse_text.read(path)


def _limit_memory(limit: int) -> None:
    """Make allocations past `limit` bytes fail in this process."""
    if os.name != "nt":
        import resource

        resource.setrlimit(resource.RLIMIT_AS, (limit, limit))
        return
    import ctypes
    from ctypes import wintypes

    class Basic(ctypes.Structure):
        _fields_ = [
            ("PerProcessUserTimeLimit", ctypes.c_int64),
            ("PerJobUserTimeLimit", ctypes.c_int64),
            ("LimitFlags", wintypes.DWORD),
            ("MinimumWorkingSetSize", ctypes.c_size_t),
            ("MaximumWorkingSetSize", ctypes.c_size_t),
            ("ActiveProcessLimit", wintypes.DWORD),
            ("Affinity", ctypes.c_size_t),
            ("PriorityClass", wintypes.DWORD),
            ("SchedulingClass", wintypes.DWORD),
        ]

    class Extended(ctypes.Structure):
        _fields_ = [
            ("Basic", Basic),
            ("IoInfo", ctypes.c_uint64 * 6),
            ("ProcessMemoryLimit", ctypes.c_size_t),
            ("JobMemoryLimit", ctypes.c_size_t),
            ("PeakProcessMemoryUsed", ctypes.c_size_t),
            ("PeakJobMemoryUsed", ctypes.c_size_t),
        ]

    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    kernel.CreateJobObjectW.restype = wintypes.HANDLE
    kernel.GetCurrentProcess.restype = wintypes.HANDLE
    kernel.SetInformationJobObject.argtypes = [
        wintypes.HANDLE,
        ctypes.c_int,
        ctypes.c_void_p,
        wintypes.DWORD,
    ]
    kernel.AssignProcessToJobObject.argtypes = [wintypes.HANDLE, wintypes.HANDLE]
    job = kernel.CreateJobObjectW(None, None)
    info = Extended()
    info.Basic.LimitFlags = 0x100  # JOB_OBJECT_LIMIT_PROCESS_MEMORY
    info.ProcessMemoryLimit = limit
    ok = job and kernel.SetInformationJobObject(job, 9, ctypes.byref(info), ctypes.sizeof(info))
    if not (ok and kernel.AssignProcessToJobObject(job, kernel.GetCurrentProcess())):
        raise OSError(ctypes.get_last_error(), "cannot limit the memory of the reader")


_LIBRARIES = (
    "lxml.etree",
    "PIL.Image",
    "pypdfium2",
    "pdfplumber",
    "docx",
    "pptx",
    "openpyxl",
)


def _preload() -> None:
    """Load the parsers and their DLLs while memory is not limited yet.

    A DLL that cannot load under the limit would look like a broken installation and end the
    whole scan. A library that is really missing is reported by the file that needs it.
    """
    for name in (*_LIBRARIES, "bbb_worker.kb.parse_office", "bbb_worker.kb.parse_pdf"):
        # A DLL that exists but is blocked raises OSError.
        with contextlib.suppress(ImportError, OSError):
            importlib.import_module(name)


def child_main(memory_limit: int, reader: str) -> None:
    """Answer one JSON line per requested file until the input closes."""
    import faulthandler

    # Libraries may print: keep the protocol on a private copy of stdout.
    output = os.fdopen(os.dup(1), "wb")
    devnull = os.open(os.devnull, os.O_WRONLY)
    os.dup2(devnull, 1)
    sys.stdout = sys.stderr

    def send(message: dict) -> None:
        output.write(json.dumps(message).encode("ascii") + b"\n")
        output.flush()

    module, function = reader.split(":")
    read = getattr(importlib.import_module(module), function)
    _preload()
    _limit_memory(memory_limit)
    send({"pid": os.getpid()})
    for line in sys.stdin.buffer:
        request = json.loads(line)
        # Ends a stuck child even when the parent is gone.
        faulthandler.dump_traceback_later(request["timeout"] * 2, exit=True)
        try:
            blocks = read(Path(request["root"]), Path(request["path"]))
            send(
                {
                    "blocks": [
                        (
                            _clean(b.text),
                            _clean(b.section),
                            b.unit,
                            b.number,
                            b.start,
                            [(_clean(n), _clean(v)) for n, v in b.cells],
                            b.last,
                        )
                        for b in blocks
                    ]
                }
            )
            del blocks
        except ReadError as error:
            send({"reason": error.reason})
        except MemoryError:
            send({"reason": "memory"})
        except ImportError:
            # A broken installation is not a property of the file.
            send({"fatal": True})
        except OSError:
            send({"reason": "unreadable"})
        except Exception:  # noqa: BLE001 - any parser failure is one code
            send({"reason": "corrupt"})
        finally:
            faulthandler.cancel_dump_traceback_later()


def _clean(text: str) -> str:
    """Text that the tokenizer and SQLite accept."""
    return text.encode("utf-8", "replace").decode("utf-8").replace("\0", "")
