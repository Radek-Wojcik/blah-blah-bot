"""What every step of the knowledge base that talks to a language model has to share."""

from __future__ import annotations

import re
from pathlib import Path
from urllib.parse import urlparse

from .. import llama, llm_client
from . import contracts

_FENCE = re.compile(r"<{3,}|>{3,}")
# The start of a chat control token ("<end_of_turn>", "<|im_end|>", "<|turn>", "<turn|>"),
# which llama-server would read as the token itself, also inside a message.
_TAG = re.compile(
    # "<0x0A>" is a byte token, the only tag that starts with a digit.
    r"<(?=[^\s\d=<]|0x[0-9A-Fa-f]{2}>)|(?<=\|)(?=>)"
    r"|\[(?=/?(?:INST|SYSTEM_PROMPT|TOOL_CALLS|AVAILABLE_TOOLS|TOOL_RESULTS|THINK)\])"
)


def fence_safe(text: str) -> str:
    """Text that cannot open or close a block or a chat turn: long runs of angle brackets are
    spread out and the start of a tag is separated."""
    text = _FENCE.sub(lambda m: " ".join(m.group()), text)
    return _TAG.sub(lambda m: f"{m.group()} ", text)


def local_llm_config(request: contracts.Request) -> llm_client.LlmConfig:
    """Only a model on this computer. `llm_client` skips the system proxy for these three hosts
    only, so any other spelling of a loopback address is refused: a proxy could carry the
    passages away."""
    cfg = llm_client.config_from(dict(request))
    if cfg.kind == "external":
        try:
            host = urlparse(cfg.base_url or "").hostname
        except ValueError:
            host = None
        if host not in ("localhost", "127.0.0.1", "::1"):
            raise contracts.KbError("llm_not_local")
    elif cfg.kind != "managed":
        raise contracts.KbError("llm_not_local")
    return cfg


def card_is_full(model: Path) -> bool:
    free = llama.free_vram_mib()
    return free is not None and free < model.stat().st_size // (1024 * 1024)
