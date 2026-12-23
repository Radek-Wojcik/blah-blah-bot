"""The project summary written by the language model."""

from __future__ import annotations

from . import contracts


def run(request: contracts.Request) -> None:
    raise contracts.KbError("not_implemented")
