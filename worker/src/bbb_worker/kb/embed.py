"""Vectors of passages and questions from the search model, on the CPU."""

from __future__ import annotations

import json
import os
import sqlite3
import sys
from collections.abc import Callable, Sequence
from pathlib import Path
from typing import Protocol

import numpy as np

from .. import models
from . import db

MAX_TOKENS = 512
# Small batches and 8 threads were the fastest setting measured (benchmarks/README.md).
BATCH_SIZE = 4
THREADS = 8
# Passages embedded and committed together: what a killed process loses at most.
COMMIT_SIZE = 32
MODEL_FILE = "onnx/model_quint8_avx2.onnx"


class TextEmbedder(Protocol):
    # The model commit its vectors belong to; they are only comparable within one.
    revision: str

    def embed(self, texts: Sequence[str]) -> np.ndarray:
        """One normalized float32 row per text, in the order of the texts."""


def quantize(vectors: np.ndarray) -> np.ndarray:
    """Normalized float vectors as the int8 rows that are stored."""
    return np.clip(np.rint(vectors * 127.0), -127, 127).astype(np.int8)


class Embedder:
    """The search model in onnxruntime. Raises when the folder does not hold a usable model."""

    def __init__(
        self, model_dir: Path, *, revision: str | None = None, threads: int = THREADS
    ) -> None:
        import onnxruntime as ort
        from tokenizers import Tokenizer

        model_dir = Path(model_dir)
        self.revision = revision or models.MODELS["search"].revision
        pooling = json.loads((model_dir / "1_Pooling" / "config.json").read_text(encoding="utf-8"))
        self._cls = bool(pooling.get("pooling_mode_cls_token"))
        self._tokenizer = Tokenizer.from_file(str(model_dir / "tokenizer.json"))
        self._tokenizer.no_padding()
        self._tokenizer.enable_truncation(max_length=MAX_TOKENS)
        options = ort.SessionOptions()
        options.intra_op_num_threads = max(1, min(threads, os.cpu_count() or 1))
        options.inter_op_num_threads = 1
        self._session = ort.InferenceSession(
            str(model_dir / MODEL_FILE), sess_options=options, providers=["CPUExecutionProvider"]
        )

    def _run(self, ids: list[list[int]]) -> np.ndarray:
        width = max(len(row) for row in ids)
        input_ids = np.zeros((len(ids), width), dtype=np.int64)  # the pad token is 0
        mask = np.zeros_like(input_ids)
        for i, row in enumerate(ids):
            input_ids[i, : len(row)] = row
            mask[i, : len(row)] = 1
        hidden = self._session.run(None, {"input_ids": input_ids, "attention_mask": mask})[0]
        if self._cls:
            pooled = hidden[:, 0, :]
        else:
            pooled = (hidden * mask[..., None]).sum(axis=1) / mask.sum(axis=1, keepdims=True)
        norms = np.linalg.norm(pooled, axis=1, keepdims=True)
        return (pooled / np.maximum(norms, 1e-12)).astype(np.float32)

    def embed(self, texts: Sequence[str]) -> np.ndarray:
        if not texts:
            return np.zeros((0, 0), dtype=np.float32)
        ids = [e.ids for e in self._tokenizer.encode_batch(list(texts))]
        # Texts of similar length share a batch, which saves the work on padding.
        order = sorted(range(len(ids)), key=lambda i: len(ids[i]))
        batches = [order[i : i + BATCH_SIZE] for i in range(0, len(order), BATCH_SIZE)]
        rows = np.vstack([self._run([ids[i] for i in batch]) for batch in batches])
        result = np.empty_like(rows)
        result[order] = rows
        return result


def load_embedder() -> Embedder | None:
    """The downloaded search model, or `None`: then search works by words only."""
    try:
        return Embedder(models.local_path("search"))
    except Exception as e:  # noqa: BLE001 - a missing or broken model must not stop search
        # The class name only: messages must not repeat paths or content.
        print(f"search model unavailable: {type(e).__name__}", file=sys.stderr)
        return None


def embed_pending(
    conn: sqlite3.Connection,
    embedder: TextEmbedder,
    *,
    progress: Callable[[int, int], None] | None = None,
    should_stop: Callable[[], bool] | None = None,
) -> int:
    """Compute the missing vectors, committing in small groups; returns how many were stored.

    Does nothing when the index was built for another model commit than the embedder's.

    `progress(done, total)` counts all passages of the index, so a resumed run continues the bar.
    """
    stored = 0
    state = db.counts(conn)
    done, total = state["embedded_chunks"], state["chunks"]
    if db.meta(conn, "model_revision") != embedder.revision:
        return 0
    while not (should_stop and should_stop()):
        pending = db.pending_chunks(conn, COMMIT_SIZE)
        if not pending:
            break
        rows = quantize(embedder.embed([text for _, text in pending]))
        vectors = [(chunk_id, rows[i].tobytes()) for i, (chunk_id, _) in enumerate(pending)]
        if not db.store_vectors(conn, vectors, revision=embedder.revision):
            break
        stored += len(pending)
        done += len(pending)
        if progress:
            progress(min(done, total), total)
    return stored
