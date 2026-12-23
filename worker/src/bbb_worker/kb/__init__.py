"""Project knowledge base: `python -m bbb_worker kb <op> --request FILE`.

A `kb` process reads the content of the owner's files, so nothing it says may repeat that
content: a failure is reported as one code of `contracts.ERROR_CODES`, never as the text of an
exception or a traceback.
"""

from __future__ import annotations

import importlib
import json
import os
import sys
from pathlib import Path

from .. import protocol, schema
from . import contracts


def load_request(path: Path, op: str) -> contracts.Request:
    try:
        request = json.loads(path.read_text(encoding="utf-8"))
        schema.validate("knowledge-request", request)
    except Exception:  # noqa: BLE001 - any failure to read it is one code
        # `from None`: the original message quotes the rejected document.
        raise contracts.KbError("bad_request") from None
    if request["op"] != op:
        raise contracts.KbError("bad_request")
    return request


def main(op: str, request_path: Path) -> int:
    """Run one operation; returns the exit code."""
    # No step of the knowledge base downloads anything or may see a Hugging Face token.
    os.environ["HF_HUB_OFFLINE"] = "1"
    os.environ.pop("HF_TOKEN", None)
    os.environ.pop("HUGGING_FACE_HUB_TOKEN", None)
    try:
        request = load_request(request_path, op)
        module, function = contracts.HANDLERS[op]
        getattr(importlib.import_module(module), function)(request)
    except Exception as e:  # noqa: BLE001 - every failure must reach the application
        code = e.code if isinstance(e, contracts.KbError) else "internal"
        # The class name only; the message and the traceback may hold file content.
        print(f"{type(e).__name__}: {code}", file=sys.stderr)
        protocol.error("kb", code)
        return 1
    protocol.done("kb")
    return 0
