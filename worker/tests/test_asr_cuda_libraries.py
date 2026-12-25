"""CTranslate2 finds cuBLAS and cuDNN of the nvidia-* wheels on Linux."""

from __future__ import annotations

import sys
from pathlib import Path

import pytest

from bbb_worker.steps import asr


def _install(site: Path, package: str, *libraries: str) -> None:
    folder = site / "nvidia" / package / "lib"
    folder.mkdir(parents=True)
    for library in libraries:
        (folder / library).touch()


@pytest.fixture
def loaded(monkeypatch: pytest.MonkeyPatch) -> list[str]:
    names: list[str] = []
    monkeypatch.setattr(asr.ctypes, "CDLL", lambda path, mode: names.append(Path(path).name))
    monkeypatch.setattr(sys, "platform", "linux")
    return names


def test_libraries_are_loaded_after_the_ones_they_need(tmp_path, monkeypatch, loaded):
    _install(tmp_path, "cudnn", "libcudnn.so.9", "libcudnn_ops_infer.so.9")
    _install(tmp_path, "cublas", "libcublas.so.12", "libcublasLt.so.12")
    _install(tmp_path, "cuda_runtime", "libcudart.so.12")
    monkeypatch.setattr(sys, "path", [str(tmp_path / "missing"), str(tmp_path)])
    asr._prepare_cuda_libraries()
    assert loaded == list(asr._CUDA_LIBRARIES)


def test_no_wheels_leave_the_system_libraries_in_charge(tmp_path, monkeypatch, loaded):
    monkeypatch.setattr(sys, "path", [str(tmp_path)])
    asr._prepare_cuda_libraries()
    assert loaded == []
