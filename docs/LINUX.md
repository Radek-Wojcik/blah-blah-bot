# Building and running on Linux

Linux support is experimental ([ADR 0030](decisions/0030-linux-support.md), Proposed). It was developed and tested on Ubuntu 24.04 (x86_64, X11, PipeWire 1.0.5) with an RTX 5060 Laptop GPU with 8 GB. Releases after 1.1.0 have a `.deb` for Ubuntu 24.04 attached, with its checksum in `SHA256SUMS-linux.txt`; you can also build it yourself.

## Requirements

- x86_64, an X11 session (under Wayland, screenshots and the global hotkeys do not work, and recording was not tested), PipeWire (with `pipewire-pulse`) or PulseAudio.
- An NVIDIA card with the driver for CUDA 12.8 or newer.
- A keyring that provides the Secret Service (GNOME Keyring or KWallet), for tokens.
- About 25 GB of free disk space for the Python environment and all models.

## Build and install the package

Install Rust, Node.js 22 and the development packages:

```bash
sudo apt install build-essential pkg-config clang libclang-dev curl git libssl-dev \
  libgtk-3-dev libwebkit2gtk-4.1-dev libayatana-appindicator3-dev librsvg2-dev \
  libxdo-dev libpulse-dev libdbus-1-dev
```

Then build and install:

```bash
scripts/build-deb.sh
sudo apt install ./target/installer/blah-blah-bot_1.1.0_amd64.deb
```

The package holds the application, the worker and a pinned `uv`. Start **Blah Blah Bot** from the menu or with `blah-blah-bot`, and follow the setup. The speaker model needs a free Hugging Face token, as on Windows.

To remove it: `sudo apt remove blah-blah-bot`. Your data stays.

## Run from source

```bash
cd ui && npm ci && npm run build && cd ..
cargo run -p app --features custom-protocol
```

This needs [uv](https://docs.astral.sh/uv/) on `PATH`. A release build without the package does not find `worker/` by itself, for safety: set the folder in **Settings > Processing**.

## Where files live

| What | Where |
|---|---|
| Settings | `~/.config/com.github.radek-wojcik.blah-blah-bot` |
| Database, worker environment, `llama-server`, downloads, logs | `~/.local/share/com.github.radek-wojcik.blah-blah-bot` |
| Speech and screenshot models | `~/.cache/huggingface/hub` |
| Recordings | `BlahBlahBot/recordings` in your documents folder |

## Tests

`cargo test --workspace` needs no audio server. The audio tests need one, and one of them measures the loudness of every playing application, so give them a server of their own, for example in a container with `pipewire`, `wireplumber`, `pipewire-pulse` and a D-Bus session:

```bash
cargo test -p recorder --test linux_audio -- --ignored --test-threads=1
```

They load their own silent output devices and never change the defaults. The screenshot tests need an X server (`xvfb-run`).

What does not work, or was not tested, is in [Limitations](LIMITATIONS.md#linux).
