"""Transcription per track with word timestamps (faster-whisper)."""

from __future__ import annotations

import contextlib
import ctypes
import os
import sys
from pathlib import Path
from typing import Any

from .. import models, protocol, terms
from ..manifest import SAMPLE_RATE, Manifest, load_track_audio
from . import write_json

# In the order they depend on each other; cuDNN loads its own parts from its folder.
_CUDA_LIBRARIES = ("libcudart.so.12", "libcublasLt.so.12", "libcublas.so.12", "libcudnn.so.9")


def _nvidia_packages() -> list[Path]:
    """Folders of the installed nvidia-* wheels."""
    bases = (Path(root) / "nvidia" for root in sys.path)
    return [package for base in bases if base.is_dir() for package in base.iterdir()]


def _add_dll_folders(packages: list[Path]) -> None:
    for package in packages:
        bin_dir = package / "bin"
        if bin_dir.is_dir():
            os.add_dll_directory(str(bin_dir))
            os.environ["PATH"] = str(bin_dir) + os.pathsep + os.environ.get("PATH", "")


def _preload_shared_libraries(packages: list[Path]) -> None:
    """Load the libraries now: the loader finds a loaded library by its name, while a change of
    LD_LIBRARY_PATH has no effect on a running process."""
    for name in _CUDA_LIBRARIES:
        for library in (package / "lib" / name for package in packages):
            if library.is_file():
                ctypes.CDLL(str(library), mode=ctypes.RTLD_GLOBAL)
                break


def _prepare_cuda_libraries() -> None:
    """Make cuBLAS and cuDNN from the nvidia-* wheels findable by CTranslate2."""
    if sys.platform == "win32":
        _add_dll_folders(_nvidia_packages())
    elif sys.platform == "linux":
        _preload_shared_libraries(_nvidia_packages())


def _env_int(name: str, default: int, low: int = 1, high: int = 64) -> int:
    """A whole number from the environment within [low, high]; `default` when unset or invalid."""
    try:
        value = int(os.environ.get(name, ""))
    except ValueError:
        return default
    return value if low <= value <= high else default


# The glossary is a hint inside the decoder prompt, which also holds the previous text and leaves
# what remains for the output. A 500-character list left nothing to decode with.
HOTWORDS_MAX_CHARS = 200


def _hotwords(glossary: list[str]) -> str:
    """Whole terms of the glossary, comma separated, in order and each once.

    A term that no longer fits in `HOTWORDS_MAX_CHARS` is skipped; shorter ones after it still go in.
    """
    joined = ""
    seen: set[str] = set()
    for raw in glossary:
        term = " ".join(raw.split())
        if not term or term.casefold() in seen:
            continue
        longer = f"{joined}, {term}" if joined else term
        if len(longer) > HOTWORDS_MAX_CHARS:
            continue
        seen.add(term.casefold())
        joined = longer
    return joined


def run(manifest: Manifest) -> None:
    protocol.progress("asr", 0.05, "loading model")
    _prepare_cuda_libraries()
    from faster_whisper import WhisperModel

    key = models.asr_key(manifest.options.get("asr_model", "turbo"))
    path = models.local_path(key)
    model = WhisperModel(str(path), device="cuda", compute_type="int8_float16")
    # BBB_ASR_BATCH (default unset = off): transcribe with faster-whisper's batched pipeline,
    # N audio chunks per decoding pass. Faster; chunks follow the VAD and do not see the text
    # of the previous one, so the words can differ slightly from the sequential run.
    batch_size = _env_int("BBB_ASR_BATCH", 0)
    transcriber: Any = model
    if batch_size:
        from faster_whisper import BatchedInferencePipeline

        transcriber = BatchedInferencePipeline(model=model)

    language = manifest.language
    raw_glossary = manifest.options.get("glossary") or []
    glossary_terms = terms.normalize_glossary(raw_glossary)
    glossary_path = manifest.work_dir / "glossary.json"
    if glossary_terms:
        write_json(glossary_path, glossary_terms)
    else:
        with contextlib.suppress(OSError):
            glossary_path.unlink()
    hotwords = _hotwords(raw_glossary)
    kwargs: dict[str, Any] = {
        "word_timestamps": True,
        "vad_filter": True,
        # BBB_ASR_BEAM (default 5): beam width; lower is faster and slightly less accurate.
        "beam_size": _env_int("BBB_ASR_BEAM", 5),
    }
    if batch_size:
        kwargs["batch_size"] = batch_size
    if language != "auto":
        kwargs["language"] = language
    if hotwords:
        # No `initial_prompt` besides: it would take more of the same prompt.
        kwargs["hotwords"] = hotwords

    protocol.progress("asr", 0.10, "transcribing")
    out_dir = manifest.work_dir / "asr"
    total = max(1, len(manifest.tracks))
    for index, track in enumerate(manifest.tracks):
        track_start = 0.10 + 0.88 * (index / total)
        track_span = 0.88 / total
        if index > 0:
            protocol.progress("asr", track_start, f"track {track.name}")
        existing_out = out_dir / f"{track.name}.json"
        if existing_out.is_file() and any(
            not (manifest.meeting_dir / rel).is_file() for rel in track.segments
        ):
            protocol.progress(
                "asr",
                min(0.98, track_start + track_span),
                f"track {track.name} reused",
            )
            continue
        audio = load_track_audio(manifest, track)
        duration_s = len(audio) / SAMPLE_RATE
        segments_out: list[dict[str, Any]] = []
        detected = "und"
        if duration_s > 0:
            segments, info = transcriber.transcribe(audio, **kwargs)
            detected = info.language
            for seg in segments:
                words = [
                    {
                        "start_ms": round(track.offset_ms + w.start * 1000),
                        "end_ms": round(track.offset_ms + w.end * 1000),
                        "text": w.word,
                    }
                    for w in (seg.words or [])
                ]
                segments_out.append(
                    {
                        "start_ms": round(track.offset_ms + seg.start * 1000),
                        "end_ms": round(track.offset_ms + seg.end * 1000),
                        "text": seg.text.strip(),
                        "words": words,
                    }
                )
                seg_frac = min(1.0, max(0.0, seg.end / duration_s))
                protocol.progress(
                    "asr",
                    min(0.98, track_start + track_span * seg_frac),
                    f"track {track.name}",
                )
        write_json(
            out_dir / f"{track.name}.json",
            {"track": track.name, "language": detected, "segments": segments_out},
        )
        protocol.progress(
            "asr",
            min(0.98, track_start + track_span),
            f"track {track.name} done",
        )
    protocol.progress("asr", 1.0, "done")
