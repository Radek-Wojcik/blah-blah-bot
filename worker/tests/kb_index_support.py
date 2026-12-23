"""Shared helpers of the index and search tests: a fake search model and a small index."""

from __future__ import annotations

import zlib

import numpy as np

from bbb_worker import models
from bbb_worker.kb import db

REVISION = models.MODELS["search"].revision
DIMENSIONS = 64


class WordEmbedder:
    """Stands in for the search model: texts that share words get close vectors."""

    revision = REVISION

    def __init__(self, synonyms: dict[str, str] | None = None):
        self.synonyms = synonyms or {}

    def embed(self, texts):
        rows = np.zeros((len(texts), DIMENSIONS), dtype=np.float32)
        for row, text in zip(rows, texts, strict=True):
            for word in db.fold(text).split():
                row[zlib.crc32(self.synonyms.get(word, word).encode()) % DIMENSIONS] += 1.0
            row /= max(float(np.linalg.norm(row)), 1e-12)
        return rows


def open_index(kb_dir, revision: str = REVISION, chunker: str = "1"):
    return db.open_writer(kb_dir, model_revision=revision, chunker_version=chunker)


def add(conn, path, *texts, **more):
    passages = [db.NewPassage(t, f"line {i + 1}") for i, t in enumerate(texts)]
    db.replace_file(conn, "s1", path, passages, **more)
