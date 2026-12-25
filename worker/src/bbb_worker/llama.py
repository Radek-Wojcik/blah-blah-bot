"""A managed `llama-server` process and a small client for its OpenAI-compatible API."""

from __future__ import annotations

import http.client
import json
import os
import subprocess
import sys
import time
import urllib.parse
import urllib.request
from collections.abc import Iterator, Sequence
from contextlib import contextmanager, suppress
from pathlib import Path

# The only setup the draft was measured with: this model, one slot, at most this context.
DRAFT_TARGET_MODEL = "gemma-4-12B-it-Q4_K_M.gguf"
DRAFT_SIZE = 465_109_152
DRAFT_MAX_CTX = 16384
# Measured peak with the draft (9,905 MiB) plus a margin. A start that does not fit may not
# fail: the driver can spill to system memory and run slower.
DRAFT_MIN_FREE_MIB = 10_300
# "off" never uses the draft (for support and for benchmark baselines).
DRAFT_VARIABLE = "BBB_LLAMA_DRAFT"
# Where the draft is: the application downloads it and passes the path here.
DRAFT_FILE_VARIABLE = "BBB_LLAMA_DRAFT_FILE"


def llama_env() -> dict[str, str]:
    """Environment for `llama-server`, without Hugging Face credentials."""
    env = dict(os.environ)
    env.pop("HF_TOKEN", None)
    env.pop("HUGGING_FACE_HUB_TOKEN", None)
    return env


def server_binary() -> str:
    """`$BBB_LLAMA_SERVER` (set by the application from its settings) or PATH."""
    return os.environ.get("BBB_LLAMA_SERVER", "llama-server")


def not_found_message(binary: str) -> str:
    """What the user sees when `llama-server` cannot be started: where it was looked for and
    what to do about it."""
    where = f"at '{binary}'" if os.path.dirname(binary) else f"on the PATH (looked for '{binary}')"
    return (
        f"llama-server was not found {where}. "
        "Set its location in Settings > Processing or run the setup again."
    )


_LOOPBACK = ("127.0.0.1", "localhost", "::1")


def _open(target: str | urllib.request.Request, timeout: float):
    # A server on this computer: a system proxy must not see the request. A remote one
    # keeps the normal route.
    url = target if isinstance(target, str) else target.full_url
    if urllib.parse.urlsplit(url).hostname in _LOOPBACK:
        return urllib.request.build_opener(urllib.request.ProxyHandler({})).open(
            target, timeout=timeout
        )
    return urllib.request.urlopen(target, timeout=timeout)


def _get(url: str, timeout: float = 2.0) -> bytes:
    with _open(url, timeout) as resp:
        return resp.read()


FLASH_ATTN_VALUES = ("on", "off", "auto")


def parallel_args(slots: int) -> list[str]:
    """`--parallel N` for N > 1 slots; nothing for one (the server default is kept)."""
    return ["--parallel", str(slots)] if slots > 1 else []


def cache_args(kv_cache_type: str | None, flash_attn: str | None) -> list[str]:
    """Flags for flash attention and the KV cache type. A quantized V cache needs flash
    attention, so a non-f16 type without an explicit setting switches it on."""
    if flash_attn is not None and flash_attn not in FLASH_ATTN_VALUES:
        raise ValueError(f"flash attention must be one of {FLASH_ATTN_VALUES}, not {flash_attn!r}")
    kv = kv_cache_type if kv_cache_type and kv_cache_type != "f16" else None
    if kv is not None and flash_attn is None:
        flash_attn = "on"
    args: list[str] = []
    if flash_attn is not None:
        args += ["-fa", flash_attn]
    if kv_cache_type:
        args += ["--cache-type-k", kv_cache_type, "--cache-type-v", kv_cache_type]
    return args


def free_vram_mib() -> int | None:
    """Free memory of GPU 0 as `nvidia-smi` reports it; None when there is no answer."""
    cmd = ["nvidia-smi", "--query-gpu=memory.free", "--format=csv,noheader,nounits", "--id=0"]
    try:
        out = subprocess.run(
            cmd, capture_output=True, text=True, timeout=10, check=True, env=llama_env()
        )
        return int(out.stdout.strip())
    except (OSError, subprocess.SubprocessError, ValueError):
        return None


def draft_args(model: Path, *, mmproj: Path | None, ctx: int, slots: int) -> list[str]:
    """The flags that start the server with the MTP draft model, or nothing.

    All conditions are required; the cheap ones come first, so other models cost nothing.
    """
    if model.name.lower() != DRAFT_TARGET_MODEL.lower() or mmproj:
        return []
    if slots != 1 or ctx > DRAFT_MAX_CTX:
        return []
    if os.environ.get(DRAFT_VARIABLE, "").strip().lower() == "off":
        return []
    given = os.environ.get(DRAFT_FILE_VARIABLE, "").strip()
    if not given:
        return []
    draft = Path(given)
    try:
        if draft.stat().st_size != DRAFT_SIZE:
            return []
    except OSError:
        return []
    free = free_vram_mib()
    if free is None or free < DRAFT_MIN_FREE_MIB:
        return []
    return ["--spec-type", "draft-mtp", "--spec-draft-model", str(draft)]


def without_gpu_layers(cmd: list[str]) -> list[str]:
    """The command without `-ngl`: llama-server then keeps on the GPU what fits and the rest
    in normal memory."""
    at = cmd.index("-ngl")
    return cmd[:at] + cmd[at + 2 :]


class _ExitedEarly(RuntimeError):
    """The server process ended before it was ready."""


def _stop(proc: subprocess.Popen) -> None:
    proc.terminate()
    try:
        proc.wait(timeout=20)
    except subprocess.TimeoutExpired:
        proc.kill()
        # Wait for the exit, so the GPU memory is free before another start.
        with suppress(subprocess.TimeoutExpired):
            proc.wait(timeout=20)


def _start(cmd: list[str], base: str, startup_timeout_s: float) -> subprocess.Popen:
    """Start the server and wait until it is healthy. A failed wait stops the process."""
    binary = cmd[0]
    try:
        proc = subprocess.Popen(
            cmd, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, env=llama_env()
        )
    except FileNotFoundError as e:
        raise RuntimeError(not_found_message(binary)) from e
    except OSError as e:
        raise RuntimeError(
            f"llama-server at '{binary}' could not be started ({e}). "
            "Check the file in Settings > Processing or run the setup again."
        ) from e
    try:
        deadline = time.time() + startup_timeout_s
        while True:
            if proc.poll() is not None:
                raise _ExitedEarly(f"llama-server exited early with code {proc.returncode}")
            # A server that dies while answering raises `HTTPException`, which is no `OSError`.
            with suppress(OSError, ValueError, http.client.HTTPException):
                if json.loads(_get(f"{base}/health")).get("status") == "ok":
                    return proc
            # Also reached by an answer that is not "ok", so that one cannot loop for ever.
            if time.time() > deadline:
                raise TimeoutError("llama-server did not become ready")
            time.sleep(1.0)
    except BaseException:
        _stop(proc)
        raise


@contextmanager
def running(
    model: Path,
    *,
    mmproj: Path | None = None,
    ctx: int = 8192,
    parallel: int = 1,
    kv_cache_type: str | None = None,
    flash_attn: str | None = None,
    port: int = 0,
    extra_args: Sequence[str] = (),
    startup_timeout_s: float = 300.0,
) -> Iterator[str]:
    """Run llama-server and yield its base URL. All layers go on the GPU; if the server exits
    early with that, it is started once more and chooses itself how many fit.

    The process is always terminated on exit, so no model stays loaded between stages.
    `port=0` picks a free port.

    `ctx` is the context of one request. With `parallel` > 1 the server gets that many slots
    and a total context of `ctx * parallel`, so every slot keeps `ctx`. `parallel` = 1 passes
    neither `-np` nor a changed `-c`: the command line is the one used before slots existed.
    `kv_cache_type` ("q8_0", "f16", ...) sets both KV cache types and needs flash attention;
    `flash_attn` is "on", "off" or "auto". Both are left to the server when None.

    When `draft_args` allows it, the server is started with the draft model; if that start
    exits early or never becomes ready, it is started once more without it.
    """
    if port == 0:
        import socket

        with socket.socket() as s:
            s.bind(("127.0.0.1", 0))
            port = s.getsockname()[1]
    binary = server_binary()
    slots = max(1, int(parallel))
    cmd = [
        binary,
        "-m",
        str(model),
        "-c",
        str(ctx * slots),
        "-ngl",
        "99",
        "--port",
        str(port),
        "--host",
        "127.0.0.1",
        *parallel_args(slots),
        *cache_args(kv_cache_type, flash_attn),
        *extra_args,
    ]
    if mmproj:
        cmd += ["--mmproj", str(mmproj)]
    base = f"http://127.0.0.1:{port}"
    draft = draft_args(model, mmproj=mmproj, ctx=ctx, slots=slots)
    proc = None
    if draft:
        with suppress(_ExitedEarly, TimeoutError):
            proc = _start([*cmd, *draft], base, startup_timeout_s)
    with_draft = proc is not None
    fitted = False
    if proc is None:
        try:
            proc = _start(cmd, base, startup_timeout_s)
        except _ExitedEarly:
            # Most often the model does not fit on the card. Slower, but it works.
            proc = _start(without_gpu_layers(cmd), base, startup_timeout_s)
            fitted = True
    try:
        # Inside the `try`: writing to a closed stderr must not leave the server running.
        if draft:
            note = "on" if with_draft else "failed, started without it"
            print(f"llama-server: MTP draft {note}", file=sys.stderr, flush=True)
        if fitted:
            note = "started again with only the part of the model on the GPU that fits"
            print(f"llama-server: {note}", file=sys.stderr, flush=True)
        yield base
    finally:
        _stop(proc)


def chat(base: str, payload: dict, timeout: float = 600.0) -> dict:
    req = urllib.request.Request(
        f"{base}/v1/chat/completions",
        data=json.dumps(payload).encode("utf-8"),
        headers={"Content-Type": "application/json"},
    )
    with _open(req, timeout) as resp:
        return json.loads(resp.read())
