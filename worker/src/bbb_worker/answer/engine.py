"""One question: find passages, then answer from them.

The passages are sent as soon as they are found, so the owner reads them while the model loads,
and keeps them when no answer can be written. The question and the passages only ever reach a
language model on this computer.
"""

from __future__ import annotations

from collections.abc import Sequence
from pathlib import Path
from typing import Any
from urllib.parse import urlparse

from .. import lang, llama, llm_client
from ..kb import contracts, db, embed, search
from . import prompt, verify

# Room for the facts and two sentences.
MAX_TOKENS = 900


def _is_local(url: str) -> bool:
    """Whether `url` points at this computer and is reached without a proxy.

    `llm_client` bypasses the system proxy for these three hosts only, so any other spelling of
    a loopback address is refused: a proxy could carry the passages away.
    """
    try:
        return urlparse(url).hostname in ("localhost", "127.0.0.1", "::1")
    except ValueError:
        return False


def _config(request: contracts.Request) -> llm_client.LlmConfig:
    cfg = llm_client.config_from(dict(request))
    if cfg.kind == "external":
        if not cfg.base_url or not _is_local(cfg.base_url):
            raise contracts.KbError("llm_not_local")
    elif cfg.kind != "managed":
        raise contracts.KbError("llm_not_local")
    return cfg


def _find(request: contracts.Request) -> list[contracts.Passage]:
    conn = db.open_reader(Path(request["kb_dir"]))
    try:
        searcher = search.Searcher(
            conn, embed.load_embedder(), allowed_meetings=request["allowed_meetings"]
        )
        return searcher.search(request["question"])
    finally:
        conn.close()


def _card_is_full(model: Path) -> bool:
    free = llama.free_vram_mib()
    return free is not None and free < model.stat().st_size // (1024 * 1024)


def _ask_model(
    cfg: llm_client.LlmConfig, question: str, passages: Sequence[contracts.Passage]
) -> tuple[dict[str, Any], int]:
    """The reply of the model and how many of the passages it was given (the best ones)."""
    if cfg.kind == "managed" and not (cfg.model_path and Path(cfg.model_path).is_file()):
        raise contracts.KbError("model_missing")
    started = False
    try:
        with llm_client.open_backend(cfg) as backend:
            started = True
            used = len(passages)
            while True:
                try:
                    done = llm_client.complete_json(
                        backend,
                        system=prompt.SYSTEM,
                        user=prompt.user_message(question, passages[:used]),
                        schema=prompt.ANSWER_SCHEMA,
                        name="answer",
                        max_tokens=MAX_TOKENS,
                    )
                    return done.data, used
                except llm_client.ContextSizeError:
                    if not used:
                        raise
                    used //= 2
    except (RuntimeError, TimeoutError):
        # A server that does not start on a card without room for the model: something else
        # holds it.
        if not started and cfg.kind == "managed" and _card_is_full(Path(cfg.model_path)):
            raise contracts.KbError("gpu_busy") from None
        raise


def run(request: contracts.Request) -> None:
    question = db.storable(request["question"])
    passages = _find(request)
    contracts.emit("passages", {"passages": passages})
    cfg = _config(request)
    reply, used = _ask_model(cfg, question, passages)
    language = lang.dominant([question], request.get("language", "und"))
    contracts.emit("answer", dict(verify.decide(reply, passages[:used], question, language)))
