# Changelog

All notable changes to `trusty-summarizer` are documented here. The format
follows [Keep a Changelog](https://keepachangelog.com/en/1.0.0/); this crate
uses independent semantic versioning per the workspace convention.

Versions 0.1.0 and 0.2.0 were GitHub releases (tags `v0.1.0`, `v0.2.0`) of
the standalone trusty-summarizer repository; neither was published to
crates.io. The `[0.2.0]` section below records the changes made since the
crate joined this workspace. They ship under the tag
`trusty-summarizer-v0.2.0`, and the section date is the day it was assembled.
Pending entries live in `changelog.d/` and land in the next released section
(issue #4476).

---

## [0.2.2] — 2026-12-12

Version 0.2.1 was tagged (`trusty-summarizer-v0.2.1`) but never released: release run 49014072383 failed because this file had no `## [0.2.1]` section. 0.2.2 carries its changes.

### Added

- `worker::locate_worker_from` takes the executable's directory so a test can exercise the beside-the-executable lookup under any Cargo build-dir layout; `locate_worker` behaves as before (#13001)

### Fixed

- The release binaries use rustls instead of native-tls (fastembed `ort-download-binaries-rustls-tls` and `hf-hub-rustls-tls`, ureq `rustls`), so the Linux build no longer needs the system `libssl.so.3` to start (#12262)

## [0.2.0] — 2026-12-05

### Added

- `trusty-summarizer` 0.2.0 joins the trusty-tools workspace as `crates/trusty-summarizer` (library and CLI, `publish = false`), with its README, `config.example.toml` and the `hooks/route-documents` Read hook. The converter worker that links Xberg 1.3.10 is `workers/summarizer-convert`, its own Cargo workspace on Rust 1.98.1; install both binaries into one directory so the CLI finds the worker beside itself.
- `trusty-summarizer worker` checks the PDF and Office converter worker (finds it, starts it, checks its hello) and exits 2 with the failure and the fallback when it cannot serve. A `worker_missing` record now ends with "read the document directly", and the Read hook lets a PDF or Office Read through only when the check reports `worker_missing`, `worker_protocol` or `worker_spawn_failed` (absent, of another build, or unable to start; a CLI without `worker`, a timeout or unparseable output keeps the deny), so the agent reaches its documented fallback ([#12470](https://github.com/bobmatnyc/trusty-tools/issues/12470)).

### Changed

- The release workflow builds `trusty-summarizer` for macOS arm64 and Linux x86_64/arm64 and attaches the archives to its `trusty-summarizer-v<version>` release; the crate no longer sets `publish = false`. The PDF and Office converter worker is not in the archive ([#12262](https://github.com/bobmatnyc/trusty-tools/issues/12262)).

