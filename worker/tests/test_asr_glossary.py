"""The project glossary reaches faster-whisper as `hotwords`."""

from __future__ import annotations

import inspect
import sys
import types
from pathlib import Path
from typing import Any

import numpy as np
import pytest

from bbb_worker import manifest, models, protocol
from bbb_worker.steps import asr


def _transcribe_kwargs(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, glossary: list[str], batch: int = 0
) -> dict[str, Any]:
    """Run the `asr` step with a fake faster-whisper and return what it was called with."""
    seen: dict[str, Any] = {}

    class FakeModel:
        def __init__(self, *args: Any, **kwargs: Any) -> None:
            pass

        def transcribe(self, audio: Any, **kwargs: Any):
            seen.update(kwargs)
            return [], types.SimpleNamespace(language="en")

    fake = types.ModuleType("faster_whisper")
    fake.WhisperModel = FakeModel  # type: ignore[attr-defined]
    fake.BatchedInferencePipeline = FakeModel  # type: ignore[attr-defined]
    monkeypatch.setitem(sys.modules, "faster_whisper", fake)
    monkeypatch.setattr(models, "local_path", lambda _key: tmp_path)
    monkeypatch.setattr(protocol, "progress", lambda *_args: None)
    monkeypatch.setattr(asr, "_prepare_cuda_libraries", lambda: None)
    monkeypatch.setattr(asr, "load_track_audio", lambda _m, _t: np.zeros(16_000, np.float32))
    monkeypatch.setenv("BBB_ASR_BATCH", str(batch))

    asr.run(
        manifest.Manifest(
            meeting_id="m",
            meeting_dir=tmp_path,
            tracks=(manifest.Track("mic", "microphone", 0.0, ("mic/000000.wav",)),),
            screenshots=(),
            options={"glossary": glossary},
        )
    )
    return seen


@pytest.mark.parametrize("batch", [0, 4])
def test_the_glossary_is_passed_as_hotwords(tmp_path, monkeypatch, batch):
    kwargs = _transcribe_kwargs(tmp_path, monkeypatch, ["CAN bus", "GNSS"], batch)
    assert kwargs["hotwords"] == "CAN bus, GNSS"
    assert "initial_prompt" not in kwargs
    assert "prefix" not in kwargs


@pytest.mark.parametrize("glossary", [[], ["", "  "]])
def test_an_empty_glossary_adds_no_hint(tmp_path, monkeypatch, glossary):
    kwargs = _transcribe_kwargs(tmp_path, monkeypatch, glossary)
    assert "hotwords" not in kwargs
    assert "initial_prompt" not in kwargs


def test_a_long_glossary_is_cut_at_whole_terms_in_list_order(tmp_path, monkeypatch):
    terms = [f"term-{i:03d}" for i in range(60)]  # 8 characters each
    hotwords = _transcribe_kwargs(tmp_path, monkeypatch, terms)["hotwords"]
    # 20 terms and 19 separators are 198 characters; the next one does not fit.
    assert hotwords == ", ".join(terms[:20])
    assert len(hotwords) <= asr.HOTWORDS_MAX_CHARS == 200


def test_the_cap_counts_the_separators():
    assert asr._hotwords(["a" * 100, "b" * 98]) == "a" * 100 + ", " + "b" * 98
    assert asr._hotwords(["a" * 100, "b" * 99, "c"]) == "a" * 100 + ", c"


def test_one_term_longer_than_the_cap_is_left_out():
    assert asr._hotwords(["x" * 201, "CAN  bus\n"]) == "CAN bus"


def test_a_repeated_term_goes_in_once():
    assert asr._hotwords(["CAN bus", "GNSS", "can  BUS", "GNSS"]) == "CAN bus, GNSS"


def test_the_installed_faster_whisper_accepts_hotwords():
    faster_whisper = pytest.importorskip("faster_whisper")
    for cls in (faster_whisper.WhisperModel, faster_whisper.BatchedInferencePipeline):
        assert "hotwords" in inspect.signature(cls.transcribe).parameters
