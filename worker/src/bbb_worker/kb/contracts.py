"""Shared names of the knowledge base: operations, events, codes and record shapes.

The documents are described by `schemas/knowledge-*.schema.json`; the application and the user
interface use the same values. Changing one means changing all of them.
"""

from __future__ import annotations

from typing import Any, TypedDict

from .. import protocol

VERSION = 1

# Operation -> the module and function that run it. Each takes the validated request.
HANDLERS: dict[str, tuple[str, str]] = {
    "preview": ("bbb_worker.kb.scan", "preview"),
    "scan": ("bbb_worker.kb.scan", "run"),
    "status": ("bbb_worker.kb.scan", "status"),
    "ask": ("bbb_worker.answer.engine", "run"),
    "brief": ("bbb_worker.kb.brief", "run"),
    "meetings": ("bbb_worker.kb.meetings", "run"),
}
OPS = tuple(HANDLERS)

# The only text a failed `kb` process may report.
ERROR_CODES = (
    "bad_request",
    "gpu_busy",
    "index_busy",
    "internal",
    "llm_not_local",
    "model_missing",
    "newer_database",
    "no_knowledge_base",
    "not_implemented",
)

# Kinds of the `{"event": "kb", "kind": ..., "data": ...}` lines.
EVENT_KINDS = ("progress", "preview", "status", "skipped", "passages", "answer")

# Why a file is not in the index.
SKIP_REASONS = (
    "cloud_placeholder",
    "corrupt",
    "encrypted",
    "excluded",
    "ignored",
    "link",
    "memory",
    "secret",
    "timeout",
    "too_large",
    "unreadable",
    "unsupported",
)

# How much an answer can be trusted; decided by code, not by the model.
MARKS = ("project", "general", "not_in_files")

SOURCE_KINDS = ("folder", "file")
PASSAGE_KINDS = ("document", "meeting", "task")
SCAN_PHASES = ("words", "meaning", "brief")


class Source(TypedDict):
    id: str
    path: str
    kind: str
    index_only: bool
    exclude: list[str]


class LlmOptions(TypedDict, total=False):
    kind: str
    model_path: str
    base_url: str
    model: str
    ctx: int


class Request(TypedDict, total=False):
    version: int
    op: str
    # The folder of one project: `<local data>/knowledge/<cycle_id>/`.
    kb_dir: str
    sources: list[Source]
    question: str
    # Ask: only find the passages, while something else has the graphics card.
    passages_only: bool
    llm: LlmOptions
    # Meetings whose passages an answer may use; a deleted or excluded one is absent.
    allowed_meetings: list[str]
    # The export of approved meetings written by the application.
    meetings_path: str
    language: str


class Passage(TypedDict):
    kind: str
    file: str
    # Page, slide, heading, sheet and row, or line, as text for the reader.
    location: str
    date: str | None
    text: str


class Fact(TypedDict):
    text: str
    # Index into the passages of the same question; `None` without a source.
    passage: int | None


class Answer(TypedDict):
    mark: str
    text: str
    facts: list[Fact]
    note: str | None


class KbError(Exception):
    """A failure that the user can be told about, as a code."""

    def __init__(self, code: str):
        if code not in ERROR_CODES:
            raise ValueError("unknown knowledge base error code")
        super().__init__(code)
        self.code = code


def emit(kind: str, data: dict[str, Any]) -> None:
    """Send one result or progress event of a `kb` operation."""
    if kind not in EVENT_KINDS:
        raise ValueError("unknown knowledge base event kind")
    protocol.emit("kb", kind=kind, data=data)
