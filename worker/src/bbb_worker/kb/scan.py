"""Scanning the sources of a project into its index."""

from __future__ import annotations

from . import contracts


def preview(request: contracts.Request) -> None:
    raise contracts.KbError("not_implemented")


def run(request: contracts.Request) -> None:
    raise contracts.KbError("not_implemented")


def status(request: contracts.Request) -> None:
    raise contracts.KbError("not_implemented")
