# Dependency audit

Date: 2026-12-23 (initial full audit 2026-11-24; repeated for 1.1.0; findings 10 and 11 updated 2026-12-24). Scope: release 1.1.0. Windows 10 x64 is the only supported target.

## How to run

```powershell
pwsh scripts/audit-deps.ps1            # all checks
pwsh scripts/audit-deps.ps1 -SkipPython
```

The script is read-only. It writes reports to `target/audit/` and removes its temporary folder and its `uv` cache when it ends. Only package names and versions are sent to the advisory databases (osv.dev, npm, PyPI). It exits 1 on a finding that is neither fixed nor listed under accepted below.

| Area | Tool used | Notes |
|---|---|---|
| Rust advisories | `cargo deny` (or `cargo audit` fallback when installed, else osv.dev, which carries the RustSec database) | CI job `audit` (`.github/workflows/ci.yml`) installs `cargo-deny` and runs `scripts/audit-deps.ps1` using `deny.toml`. On local machines without `cargo-deny` or `cargo-audit`, the script falls back to osv.dev. |
| Rust licenses | `cargo metadata --filter-platform x86_64-pc-windows-msvc` | Reachable through normal dependencies, workspace crates excluded. |
| UI | `npm audit --omit=dev --audit-level=high`, plus a full `npm audit` | No install needed, the lock file is enough. |
| Worker, benchmarks | `uv export --frozen --no-hashes --no-dev`, then `uvx pip-audit --no-deps --disable-pip` | pip-audit 2.10.1 in an ephemeral environment under `target/audit`. |

Tool versions from the 2026-11-24 local audit: cargo 1.100.0, npm 11.20.0, node 26.13.1, uv 0.11.15, pip-audit 2.10.1.

## Stage 5, 6, 7 and 1.0.0 additions

- **Stage 5 (`publishers`):** `ureq 3.5` (`default-features = false`, `native-tls-no-default`). Already in the lock file through `cycle-store` on main, so no new third-party crate enters the build. TLS is Windows Schannel (`native-tls`, `schannel`); there is no OpenSSL and no rustls. `tempfile 3` is optional behind `test-support` and dev-only.
- **Stage 6 (`bridge`, `extension/`):** adds direct dependencies `tungstenite 0.30.0`, `getrandom 0.3.4` and `sha2 0.10.9` (`MIT OR Apache-2.0`), plus permissive transitive crates `chacha20 0.10.2`, `const-oid 0.10.3`, `data-encoding 2.11.1` (MIT), `hybrid-array 0.4.15`, `rand 0.10.4`, `rand_core 0.10.1` and `sha1 0.11.0`. The Chrome extension (`extension/`) has **zero runtime dependencies** (plain `tsc`); its dev tooling (`typescript-eslint` bumped to `^8.73.0` to match `ui/`) is not distributed.
- **Stage 7 (`discord_bot`, `notion`):** reuses `ureq 3.5`, `serde_json`, `store`, and `cycle-store`; adds **zero new third-party crates**.
- **Pinned first-run downloads (`crates/app/src/downloads.rs`):** adds `zip 9.8.2` (`default-features = false`, `features = ["deflate-flate2"]`, MIT) and its permissive transitive crates for extracting the pinned `llama.cpp` archives, bringing the Windows normal-dependency third-party crate count from `309` to `316` (verified via `cargo metadata --filter-platform x86_64-pc-windows-msvc`).
- **CI `audit` job:** `.github/workflows/ci.yml` installs `cargo-deny` and runs `scripts/audit-deps.ps1` (without `continue-on-error`), exercising `cargo deny check advisories bans licenses sources` against `deny.toml` (`[graph] targets = ["x86_64-pc-windows-msvc"]`) alongside `npm audit` and `pip-audit`. Unused `"Apache-2.0 WITH LLVM-exception"` was removed from `deny.toml`.

## Linux build (unreleased)

Not covered by `deny.toml` and the script, which check the Windows target only. `cargo metadata --filter-platform x86_64-unknown-linux-gnu` lists 412 third-party crates, 123 of them not in the Windows list (mostly the GTK and WebKit bindings of Tauri); all offer MIT, Apache-2.0, ISC or Zlib. Their advisories have not been checked. For Windows the same command now lists 318 instead of 316 crates: `cmov` and `ctutils` are enabled by a Linux dependency and are not built on Windows (`cargo tree --target x86_64-pc-windows-msvc` does not show them).

## 1.1.0 additions

Rust: the only new crate is the workspace crate `knowledge`; no third-party crate was added (316 as before). UI and extension: no new packages.

Worker: the knowledge base adds these packages to the user's environment (versions from `worker/uv.lock`; licences read from the metadata and licence files of the installed wheels). `tokenizers` and `onnxruntime` are now direct dependencies and were already installed.

| Package | Version | Licence | Why it is there |
|---|---|---|---|
| pypdfium2 | 5.16.0 | Apache-2.0 OR BSD-3-Clause; the wheel carries PDFium and its libraries (FreeType, ICU, libjpeg-turbo, libpng, OpenJPEG, zlib and others) under their own permissive licences | direct, PDF text |
| pdfplumber | 0.11.11 | MIT | direct, PDF tables |
| python-docx | 1.2.0 | MIT | direct |
| python-pptx | 1.0.2 | MIT | direct |
| openpyxl | 3.1.5 | MIT | direct |
| pdfminer.six | 20260107 | MIT | pdfplumber |
| lxml | 6.2.1 | BSD-3-Clause; the wheel links libxml2 and libxslt (MIT), zlib and iconv (LGPL-2.1) | python-docx, python-pptx |
| XlsxWriter | 3.3.7 | BSD-2-Clause | python-pptx |
| et-xmlfile | 2.0.0 | MIT (parts PSF) | openpyxl |
| cryptography | 51.0.1 | Apache-2.0 OR BSD-3-Clause; the wheel links OpenSSL (Apache-2.0) | pdfminer.six |
| cffi | 2.1.1 | MIT-0 | cryptography |
| pycparser | 3.12 | BSD-3-Clause | cffi |

All are installed by the user's own `uv sync` and are not redistributed. The iconv inside the lxml wheel is LGPL-2.1; like the FFmpeg inside PyAV it would matter only if the installer shipped the environment. PyMuPDF was rejected because it is AGPL.

`pip-audit` of the worker lock file on 2026-12-23, including the packages above: no known vulnerabilities apart from the accepted ones (findings 5, 6 and 9).

## Findings

| # | Area | Finding | Severity | Disposition |
|---|---|---|---|---|
| 1 | Rust | `url 2.5.8`: RUSTSEC-2026-0592, stack overflow in `Url::origin()` on deeply nested `blob:` URLs | Medium (denial of service, needs untrusted URLs) | Fixed: `cargo update -p url --precise 2.5.9` (also `form_urlencoded` 1.2.3). `cargo check --workspace --locked` passes. |
| 1b | Rust | `cookie 0.18.2`: RUSTSEC-2026-0594, private cookie nonces can repeat in processes that fork (pulled in by Tauri) | Medium (forking Unix processes only; Windows does not fork) | Fixed: `cargo update -p cookie` -> `0.18.3` (`osv.dev` clean). |
| 2 | Rust | `chrono 0.4.45`: RUSTSEC-2026-0543, unmaintained notice (informational, no vulnerability). Pulled in by `serde_with` inside the Tauri stack | Informational | Accepted. Not a direct dependency, nothing to bump; revisit when Tauri drops it. |
| 3 | Rust | `glib`, `proc-macro-error`, `zbus_names`, `zvariant`, `zvariant_derive` have notices in `Cargo.lock` (RUSTSEC-2024-0429, -2024-0370, -2026-0371, -0370, -0372) | Low | Not applicable: Linux-only crates of Tauri, not in the Windows build (`cargo metadata --filter-platform`). `deny.toml` restricts the graph to the Windows target. |
| 4 | UI | `minimatch` 7.0.0 - 11.0.0 via `typescript-eslint` 8.72.2: GHSA-g3hv-75wg-m249, ReDoS in glob matching. Seven moderate advisories, all one chain | Moderate, dev tooling only | Fixed: `typescript-eslint` 8.73.0 (`package.json` and lock file). `npm audit` reported 0 for all dependencies at the time (see finding 10). Lint was not re-run. |
| 5 | Worker | `torch 2.11.0`: PYSEC-2025-194 (CVE-2025-3000), memory corruption in `torch.jit.script`; fix in 2.13.0 | Medium (local attack surface) | Accepted. The worker never calls `torch.jit.script`; no newer torch exists on the pinned `cu128` index (`uv lock --upgrade-package torch --dry-run` finds nothing). Revisit when a newer cu128 build is published. |
| 6 | Worker | `setuptools 81.0.0`: PYSEC-2026-3447 (CVE-2026-59890, sdist glob on macOS) and GHSA-xmj3-9gf7-h52w (legacy wheel install path on Windows); fixes in 83.0.0 and 84.1.0 | Low | Accepted. setuptools is a dependency of torch and is not imported at run time. Raising it makes uv downgrade torch to 2.10.0 (`uv lock --upgrade-package "setuptools>=84.1.0" --dry-run`), so torch's pin holds it back. Both paths need building a source distribution or installing an attacker-made legacy wheel, which the application never does. |
| 7 | Benchmarks | `benchmarks/uv.lock`: no advisories | None | - |
| 8 | TTS tool (`benchmarks/tools/tts`) | 82 advisories in 7 packages (torch 2.6.0, pillow, transformers 5.2.0, starlette, gradio, diffusers, setuptools) | Not rated | Accepted. Development tooling in a separate environment, pinned by Chatterbox (it needs torch 2.6). It generates synthetic audio from our own text; it is not shipped and processes no untrusted input. Not part of the script. |
| 9 | Worker | `pillow 13.0.0`: GHSA-rr9w-vmjp-9cg9 (CVE-2026-137940), `ImageMath` integer divide or modulo can trigger a hardware exception; no patched release yet (published 2026-12-22) | Medium (crash only) | Accepted by the owner. The worker never imports `ImageMath`; pillow only resizes and saves slide frames decoded by the worker itself. Remove the entry and upgrade as soon as a patched pillow is released. |
| 10 | UI | New advisories found on 2026-12-23: `cross-spawn` (GHSA-ghv9-86vm-4v8m, GHSA-m6qr-m48x-3xhh, GHSA-w3gc-668g-rf8f, critical) and `minimatch` (GHSA-3924-r96c-gp9w, low), both in dev tooling | Critical by rating, dev tooling only | Fixed on 2026-12-24 (lock file only): `npm update cross-spawn minimatch` -> `cross-spawn` 7.1.2, `minimatch` 11.0.22 (with its dependencies `brace-expansion` 5.1.6 and `@isaacs/nonrecursive-glob-match` 1.1.10). `npm audit` reports 0 for all dependencies. |
| 11 | Worker | `av 18.1.0` (PyAV, Python < 3.12) was yanked from PyPI: memory corruption with non-standard channel layouts | Not rated | Fixed on 2026-12-24: `av` 18.1.1 in `worker/uv.lock`; `av` 19.0.2 for Python 3.12 is unchanged. `benchmarks/uv.lock` (development tooling, not shipped) still pins 18.1.0. |

The ignore list for the worker (findings 5, 6 and 9) lives in `$AcceptedPython` at the top of `scripts/audit-deps.ps1`.

## Licenses

Rust, Windows build, 316 third-party normal-dependency crates (`cargo metadata --filter-platform x86_64-pc-windows-msvc`): no GPL, AGPL, LGPL or unknown license. Five crates are MPL-2.0 (`cssparser`, `cssparser-macros`, `selectors`, `dtoa-short`, `option-ext`): file-level copyleft, used unmodified, source available on crates.io, so there is no obligation beyond naming them (done in `NOTICE`). 18 crates are Unicode-3.0 (the ICU family). `rusqlite` compiles SQLite, which is public domain.

UI shipped set: react, react-dom, scheduler (MIT), `@tauri-apps/api` (Apache-2.0 OR MIT). Dev tooling includes 12 MPL-2.0 and 3 BlueOak-1.0.0 packages; none is shipped.

Worker: all direct dependencies are MIT, BSD-3-Clause or Apache-2.0, apart from the NVIDIA CUDA wheels (proprietary, installed by the user's own `uv sync`, not redistributed).

Discrepancy to know about: the PyAV wheels (`av`, pulled in by faster-whisper) bundle FFmpeg. The upstream build links `x264` and `x265`, which are GPL libraries, so the bundled FFmpeg is probably GPL as a whole, although the PyAV package itself is BSD-3-Clause. This is not a problem for this project because the wheels come from PyPI into the user's environment and are not redistributed. It would become one if the installer ever shipped the worker environment. Recorded in `NOTICE`; the exact FFmpeg configuration was not verified.

## Model licenses (checked online 2026-11-21)

Source: Hugging Face model metadata and model cards. ADR 0012 expected permissive licenses; all agree except where noted.

| Model | Expected (ADR 0012, NOTICE) | Found | Result |
|---|---|---|---|
| Whisper large-v3 (Systran) | MIT | MIT | Match. |
| Whisper large-v3-turbo (mobiuslabsgmbh) | MIT, unverified in Stage 2 | MIT, now verified. The repository has moved to `dropbox-dash/faster-whisper-large-v3-turbo`; the old name redirects. The card says it is a CTranslate2 conversion of `openai/whisper-large-v3-turbo` (MIT). | Verified. The registry in `worker/src/bbb_worker/models.py` now names the new owner and pins a commit (see `docs/SECURITY-REVIEW.md`). |
| pyannote community-1 | CC-BY-4.0, gated | `cc-by-4.0`, gated (automatic approval), gate form asks for a use case. The card itself is only readable after login, so the exact citation text could not be read. | Match. `NOTICE` carries a generic CC-BY attribution; compare it with the card text after login before 1.0. |
| Qwen3-VL-8B-Instruct and its GGUF repository | Apache-2.0 | Apache-2.0 | Match. |
| Qwen3-14B | Apache-2.0 | Apache-2.0, `LICENSE` file present | Match. |
| Gemma 4 12B instruction-tuned | Apache-2.0 | Metadata and card: Apache-2.0 | Match with a caveat. The repository has no `LICENSE` file, and the license link on the card (`ai.google.dev/gemma/docs/gemma_4_license`) redirects to `gemma.ai`, a domain that cannot be confirmed as Google's. The page there shows the standard Apache-2.0 text. Confirm on Google's own site before 1.0. The Q4_K_M GGUF is a third-party conversion, downloaded on first run from `bartowski/gemma-4-12B-it-GGUF` or supplied by the user. |
| Gemma 4 12B MTP draft (`ggml-org/gemma-4-12B-it-GGUF`, checked 2026-12-23) | Apache-2.0 | Model card metadata at the pinned commit: `apache-2.0` | Match, with the same caveat as the base model. Optional, downloaded automatically for the default model. |
| Parakeet-TDT-0.6B-v3 | CC-BY-4.0 | CC-BY-4.0, "governing terms" in the card | Match. Used for benchmarks only. |
| Mistral-Nemo-Instruct-2407 | Apache-2.0 | Apache-2.0 | Match. Not a candidate. |
| granite-embedding-311m-multilingual-r2 (search model, pinned commit `44399559930365213510b1ee2eb15ded83374f0e`) | Apache-2.0 (ADR 0029) | Apache-2.0 per the model registry and ADR 0029 | Match. Optional download. The model card was not re-read on 2026-12-23. |
| Chatterbox (test tooling) | MIT | MIT | Match. |
| llama.cpp | MIT | MIT (GitHub) | Match. Downloaded on first run or supplied by the user; the installer does not carry it. |
| uv | MIT OR Apache-2.0 | GitHub reports Apache-2.0 for the repository; the project is dual-licensed | Match. |

Bielik 11B v3, Llama, DiariZen, Coqui XTTS and MMS-TTS stay excluded (reasons in `NOTICE` and ADR 0012).

## Not run

- `cargo about` and the `third-party-licenses.html` for the installer resources: not installed, not generated. `NOTICE` carries the direct dependencies and the per-license summary; the per-crate list is produced by `scripts/audit-deps.ps1` into `target/audit/rust-licenses.txt`.
- Local `cargo deny` / `cargo audit`: CI job `audit` runs `cargo-deny` against `deny.toml` on every pull request and on pushes to `main` and `stage/**`; local runs without `cargo-deny` installed fall back to querying osv.dev.
