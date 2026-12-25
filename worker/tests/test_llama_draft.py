"""The MTP draft model: when `llama-server` is started with it, and the fallback without it."""

from __future__ import annotations

import http.client
import subprocess
from pathlib import Path
from types import SimpleNamespace

import pytest

from bbb_worker import llama

MODEL = Path("gemma-4-12B-it-Q4_K_M.gguf")
SIZE = 16


class FakeProcess:
    def __init__(self, cmd: list[str], exit_code: int | None):
        self.cmd = cmd
        self.returncode = exit_code
        self.terminated = False

    def poll(self):
        return self.returncode

    def terminate(self):
        self.terminated = True

    def wait(self, timeout=None):
        return 0

    def kill(self):
        pass


def fake_popen(monkeypatch: pytest.MonkeyPatch, popen) -> None:
    """Replace `Popen` for `llama` only: libraries that start processes keep the real one."""
    fake = SimpleNamespace(**vars(subprocess))
    fake.Popen = popen
    monkeypatch.setattr(llama, "subprocess", fake)


class Server:
    """Fake `Popen` and health check. `plan` says what each start does: ok, exit or hang."""

    def __init__(self, monkeypatch: pytest.MonkeyPatch):
        self.plan: list[str] = []
        self.started: list[FakeProcess] = []
        self.mode = "ok"
        fake_popen(monkeypatch, self.popen)
        monkeypatch.setattr(llama, "_get", self.get)
        monkeypatch.setattr(llama.time, "sleep", lambda seconds: None)

    def popen(self, cmd, **_):
        self.mode = self.plan.pop(0) if self.plan else "ok"
        proc = FakeProcess(list(cmd), 1 if self.mode == "exit" else None)
        self.started.append(proc)
        return proc

    def get(self, url, timeout=2.0):
        if self.mode == "hang":
            raise OSError("not ready")
        return b'{"status": "ok"}'


@pytest.fixture
def server(monkeypatch) -> Server:
    return Server(monkeypatch)


@pytest.fixture
def draft(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> Path:
    """A downloaded draft of the expected size on a GPU with enough free memory."""
    monkeypatch.delenv("BBB_LLAMA_DRAFT", raising=False)
    monkeypatch.delenv("BBB_LLAMA_SERVER", raising=False)
    monkeypatch.setattr(llama, "DRAFT_SIZE", SIZE)
    monkeypatch.setattr(llama, "free_vram_mib", lambda: llama.DRAFT_MIN_FREE_MIB)
    path = tmp_path / "mtp-draft.gguf"
    path.write_bytes(b"x" * SIZE)
    monkeypatch.setenv("BBB_LLAMA_DRAFT_FILE", str(path))
    return path


def plain_command(model: Path = MODEL, *, ctx: int = 16384, parallel: int = 1) -> list[str]:
    return [
        "llama-server", "-m", str(model), "-c", str(ctx * parallel), "-ngl", "99",
        "--port", "9999", "--host", "127.0.0.1", *llama.parallel_args(parallel),
    ]  # fmt: skip


def run(model: Path = MODEL, **kwargs) -> str:
    kwargs = {"ctx": 16384, "port": 9999, "startup_timeout_s": 0, **kwargs}
    with llama.running(model, **kwargs) as base:
        return base


def assert_draft_flags(command: list[str], draft: Path) -> None:
    plain = plain_command()
    assert command[: len(plain)] == plain
    flags = command[len(plain) :]
    assert flags[:3] == ["--spec-type", "draft-mtp", "--spec-draft-model"]
    assert len(flags) == 4 and Path(flags[3]).samefile(draft)


def test_all_conditions_met_adds_exactly_the_draft_flags(server, draft, capsys):
    run()
    assert len(server.started) == 1
    assert_draft_flags(server.started[0].cmd, draft)
    assert server.started[0].terminated
    assert capsys.readouterr().err == "llama-server: MTP draft on\n"


def test_the_model_name_is_compared_without_case(server, draft):
    run(Path(str(MODEL).upper()))
    assert "--spec-type" in server.started[0].cmd


@pytest.mark.parametrize(
    "broken",
    [
        "name",
        "mmproj",
        "slots",
        "ctx",
        "no path",
        "missing",
        "size",
        "low vram",
        "unknown vram",
        "off",
    ],
)
def test_one_broken_condition_gives_the_plain_command(server, draft, monkeypatch, capsys, broken):
    model, kwargs, expected = MODEL, {}, plain_command()
    if broken == "name":
        model = Path("other.gguf")
        expected = plain_command(model)
    elif broken == "mmproj":
        kwargs = {"mmproj": Path("mmproj.gguf")}
        expected = [*plain_command(), "--mmproj", "mmproj.gguf"]
    elif broken == "slots":
        kwargs = {"parallel": 2}
        expected = plain_command(parallel=2)
    elif broken == "ctx":
        kwargs = {"ctx": 32768}
        expected = plain_command(ctx=32768)
    elif broken == "no path":
        monkeypatch.delenv("BBB_LLAMA_DRAFT_FILE")
    elif broken == "missing":
        draft.unlink()
    elif broken == "size":
        draft.write_bytes(b"x" * (SIZE - 1))
    elif broken == "low vram":
        monkeypatch.setattr(llama, "free_vram_mib", lambda: llama.DRAFT_MIN_FREE_MIB - 1)
    elif broken == "unknown vram":
        monkeypatch.setattr(llama, "free_vram_mib", lambda: None)
    else:
        monkeypatch.setenv("BBB_LLAMA_DRAFT", "off")
    run(model, **kwargs)
    assert [p.cmd for p in server.started] == [expected]
    assert capsys.readouterr().err == ""


@pytest.mark.parametrize("failure", ["exit", "hang"])
def test_a_failed_start_with_the_draft_is_retried_without_it(server, draft, capsys, failure):
    server.plan = [failure, "ok"]
    with llama.running(MODEL, ctx=16384, port=9999, startup_timeout_s=0) as base:
        first, second = server.started
        assert base == "http://127.0.0.1:9999"
        assert first.terminated and not second.terminated
    assert_draft_flags(first.cmd, draft)
    assert second.cmd == plain_command()
    assert second.terminated
    assert capsys.readouterr().err == "llama-server: MTP draft failed, started without it\n"


@pytest.mark.parametrize(
    ("failure", "starts", "error", "message"),
    [
        # The third start is the one with only a part of the model on the GPU.
        ("exit", 3, RuntimeError, "llama-server exited early with code 1"),
        ("hang", 2, TimeoutError, "llama-server did not become ready"),
    ],
)
def test_failed_starts_give_the_usual_error(server, draft, failure, starts, error, message):
    server.plan = [failure] * starts
    with pytest.raises(error) as e:
        run()
    assert str(e.value) == message
    assert len(server.started) == starts
    assert all(p.terminated for p in server.started)


def test_a_model_too_large_for_the_card_is_started_again_with_what_fits(server, capsys):
    model = Path("other.gguf")
    server.plan = ["exit", "ok"]
    run(model)
    full, fitted = server.started
    assert full.cmd == plain_command(model)
    assert fitted.cmd == [a for a in full.cmd if a not in ("-ngl", "99")]
    assert full.terminated and fitted.terminated
    assert "only the part of the model on the GPU that fits" in capsys.readouterr().err


@pytest.mark.parametrize("error", [RuntimeError, TimeoutError])
def test_an_error_of_the_caller_never_starts_a_second_server(server, draft, error):
    with (
        pytest.raises(error, match="from the caller"),
        llama.running(MODEL, ctx=16384, port=9999),
    ):
        raise error("from the caller")
    assert len(server.started) == 1
    assert server.started[0].terminated


@pytest.mark.parametrize("error", [FileNotFoundError, PermissionError])
def test_a_binary_that_cannot_be_run_is_tried_once(draft, monkeypatch, error):
    calls = []

    def popen(cmd, **_):
        calls.append(cmd)
        raise error("no")

    fake_popen(monkeypatch, popen)
    with pytest.raises(RuntimeError) as e:
        run()
    if error is FileNotFoundError:
        assert str(e.value) == llama.not_found_message("llama-server")
    else:
        assert "could not be started" in str(e.value)
    assert len(calls) == 1


def test_the_expected_size_is_the_one_of_the_pinned_download():
    assert llama.DRAFT_SIZE == 465_109_152


def test_an_answer_that_is_never_ok_times_out(server, monkeypatch):
    calls = []

    def loading(url, timeout=2.0):
        calls.append(url)
        assert len(calls) < 1_000_000, "the wait never ends"
        return b'{"status": "loading"}'

    monkeypatch.delenv("BBB_LLAMA_SERVER", raising=False)
    monkeypatch.setattr(llama, "_get", loading)
    with pytest.raises(TimeoutError):
        run(Path("other.gguf"))
    assert server.started[0].terminated


@pytest.mark.parametrize("plan", [["ok"], ["exit", "ok"], ["exit", "exit", "ok"]])
def test_a_closed_stderr_leaves_no_server_running(server, draft, monkeypatch, plan):
    def broken(*_):
        raise BrokenPipeError("closed")

    server.plan = list(plan)
    stderr = SimpleNamespace(write=broken, flush=broken)
    monkeypatch.setattr(llama, "sys", SimpleNamespace(stderr=stderr))
    with pytest.raises(BrokenPipeError):
        run()
    assert all(p.terminated for p in server.started)


def test_free_vram_is_read_from_nvidia_smi(monkeypatch):
    def answer(cmd, **kwargs):
        assert cmd[0] == "nvidia-smi" and "--id=0" in cmd and kwargs["timeout"] == 10
        return subprocess.CompletedProcess(cmd, 0, stdout="11034\n")

    monkeypatch.setattr(llama.subprocess, "run", answer)
    assert llama.free_vram_mib() == 11034


@pytest.mark.parametrize(
    "failure",
    [
        FileNotFoundError("nvidia-smi"),
        subprocess.TimeoutExpired("nvidia-smi", 10),
        subprocess.CalledProcessError(9, "nvidia-smi"),
        "[N/A]\n",
        "",
    ],
)
def test_free_vram_is_unknown_without_a_number(monkeypatch, failure):
    def answer(cmd, **_):
        if isinstance(failure, Exception):
            raise failure
        return subprocess.CompletedProcess(cmd, 0, stdout=failure)

    monkeypatch.setattr(llama.subprocess, "run", answer)
    assert llama.free_vram_mib() is None


@pytest.mark.parametrize(
    "broken_answer", [http.client.IncompleteRead(b""), http.client.BadStatusLine("x")]
)
def test_a_server_that_dies_while_answering_is_retried_without_the_draft(
    server, draft, monkeypatch, broken_answer
):
    def get(url, timeout=2.0):
        if len(server.started) == 1:
            server.started[0].returncode = 1
            raise broken_answer
        return b'{"status": "ok"}'

    monkeypatch.setattr(llama, "_get", get)
    run()
    first, second = server.started
    assert_draft_flags(first.cmd, draft)
    assert second.cmd == plain_command()
