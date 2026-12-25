# 0030. Linux support

**Status:** Proposed. Extends [0001](0001-technology-stack.md), [0002](0002-audio-capture.md) and [0011](0011-secret-storage.md). Until it is accepted, Windows stays the only supported release target.

## Context

The application was written for Windows. Most of it is portable (Tauri, the worker, the queue, the stores, the publishers), but recording, screenshots, the wake lock, process control, secrets and the `llama-server` download used Windows directly. Linux was out of scope for 1.0. The request was the same application on Linux, without new features and without a change on Windows.

## Decision

- **One application, two platform modules.** Code that needs the system is in `crates/recorder/src/windows/` and `crates/recorder/src/linux/`: the same modules with the same functions, one of which is compiled as `platform`. The shared modules (`capture`, `sessions`, `screenshot`, `session`) hold everything that does not depend on the system. There are no traits, because only one implementation exists in a build. The application has the small differences in `crates/app/src/platform.rs`, the UI in `ui/src/platform.ts`.
- **Audio: the PulseAudio protocol** (`libpulse-binding`). PipeWire answers it as well, so one implementation covers current and older distributions. One application is recorded by monitoring its playback streams (`pa_stream_set_monitor_stream`), before they are mixed.
- **Screenshots: X11** (`x11rb`). **Wake lock:** `org.freedesktop.login1` (`zbus`). **Secrets:** the Secret Service (`zbus-secret-service-keyring-store`), which GNOME Keyring and KWallet provide.
- **Processes:** a child runs in its own process group, and a small `sh` watchdog on a pipe kills the group when the application ends in any way. It replaces the Job Object.
- **Models:** the official Linux CUDA archives of the same pinned `llama.cpp` release, checked by size and SHA-256. PyTorch and torchaudio come from the CUDA 12.8 index, so that only one cuDNN version is in the environment.
- **A Debian package** with the worker and a pinned `uv`, built with `scripts/build-deb.sh`. A release build runs only a worker that was installed with it, so a bare executable is not enough. The settings of the package are in `crates/app/tauri.linux.conf.json`, which Tauri reads on Linux only.
- **Release:** the release workflow builds the package on Ubuntu 24.04 after the Windows job and adds it to the draft release as experimental. A failure there does not affect the Windows files.
- **Smaller cards:** Linux has no shared video memory to fall back on, so `llama-server` is started again with automatic fitting when the full model does not fit.

## Alternatives

- **The native PipeWire API:** no support for PulseAudio systems, and more code for the same result.
- **Recording the monitor of the output device only:** simple, but it mixes all applications.
- **`xdg-desktop-portal` for screenshots:** works on Wayland, but asks the user or shows its own window, which does not fit a hotkey that freezes the screen. It is the way to add Wayland later.
- **`prctl(PR_SET_PDEATHSIG)` instead of the watchdog:** it does not reach grandchildren, and it fires when the starting thread ends, not the process.

## Consequences

- Every change of a platform function has to be made twice, and both systems have to be compiled. Windows can be checked from Linux: `cargo check --workspace --all-targets --target x86_64-pc-windows-gnu`.
- Accepting this record needs a Linux job in CI, a Linux target in `deny.toml`, and a recording test on Windows, because the Windows code was moved into its module.
- What does not work on Linux is in [LIMITATIONS.md](../LIMITATIONS.md#linux).
