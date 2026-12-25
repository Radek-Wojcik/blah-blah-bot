# Documentation

Index of all project documentation for Blah Blah Bot. Start with the [main README](../README.md) for a high-level overview.

## Getting started & usage

- [Installing on Windows](INSTALL.md) — per-user NSIS installer payload, SHA-256 verification, SmartScreen and Defender guidance, first-run downloads, build steps, and clean-machine test checklist
- [Building and running on Linux](LINUX.md) — packages, build, differences from Windows, and the audio tests
- [User guide](USER-GUIDE.md) — first-run wizard, projects and briefings, recording and media import, processing queue, speaker labeling, draft editing, publishing, and 6-tab Settings
- [Browser extension: install and pair](guides/extension.md) — loading the unpacked Chrome extension, pairing over `127.0.0.1`, capturing tabs and tab groups, and Google Meet detection
- [Screenshots & visual tour](SCREENSHOTS.md) — full gallery of demo-mode screenshots and workflow GIFs
- [Troubleshooting](TROUBLESHOOTING.md) — `setup_*` readiness codes and common recovery steps

## How it works & data formats

- [How it works](HOW-IT-WORKS.md) — 9-stage processing pipeline, report modes, LLM backends, and on-device models
- [Project repository format](CYCLES.md) — `cycle.yaml`, `topics.yaml`, `meeting.json`, Markdown templates, and Git layout
- [Architecture](ARCHITECTURE.md) — crate structure, IPC boundary, worker lifecycle, and storage model
- [Architecture decision records](decisions/README.md) — ADRs 0001–0030 documenting technical choices and trade-offs

## Benchmarks, quality & limitations

- [Limitations](LIMITATIONS.md) — platform boundaries, unmet 1.0 targets, and open gaps (G1–G13)
- [Measured benchmarks](BENCHMARKS.md) — per-stage measurements from the reference RTX 3080 machine and honest target verdicts
- [Testing strategy](TESTING.md) — test levels, synthetic datasets, quality metrics, thresholds, and resilience cases
- [Regression suite and ten hour run](REGRESSION.md) — running the CPU/GPU release regression gate (`scripts/regression.ps1`)
- [Requirements traceability](TRACEABILITY.md) — 52 product requirements mapped to tests, measurements, and open gaps
- [Risks and prototypes](RISKS-AND-POC.md) — Stage 0 risk register and prototype gate criteria
- [Benchmark harness](../benchmarks/README.md) — metric code, test datasets, and result files under `benchmarks/results/`

## Security, licensing & releases

- [Security policy](../SECURITY.md) — private vulnerability reporting, scope, and supported versions
- [Security review](SECURITY-REVIEW.md) — threat model, audit findings, and remediations
- [Dependency audit](DEPENDENCY-AUDIT.md) — license and advisory audit process (`scripts/audit-deps.ps1`, `deny.toml`)
- [Code signing policy (Draft)](CODE-SIGNING-POLICY.md) — draft signing scope and governance if code signing is adopted
- [Third-party notices](../NOTICE) — dependency and downloadable model attributions
- [Changelog](../CHANGELOG.md) — release history in Keep a Changelog format
- [Roadmap](ROADMAP.md) — release stages and post-1.0 improvement plan

## Contributing

- [Contributing guide](../CONTRIBUTING.md) — commit rules, local test commands (`scripts/test-all.ps1`), and temp-folder hygiene
