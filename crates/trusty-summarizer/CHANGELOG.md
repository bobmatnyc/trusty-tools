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

## [0.3.0] — 2026-12-26

### Breaking

- Upgrade notes:
  - Install the matching converter worker together with the CLI. The archive of this release carries both; with cargo, `cargo install --locked trusty-summarizer trusty-summarizer-convert`. An older worker is still accepted for plain text, but it has no memory limit.
  - Restart running MCP sessions that convert documents after you upgrade: a running process keeps the old program until it restarts.
  - A document that needs more than 512 MB of memory to convert is now refused until you raise `convert.memory_limit_mb`. The limit is on the memory the conversion needs, not on the size of the file (#14382)
  - Library: code written for 0.2.2 may need these updates (#13630, #13950, #13965, #14382):
    - `ConvertConfig` has a new public field, `memory_limit_mb`, and `Config` a new one, `read`. Code that builds either one field by field needs an update.
    - `record::estimate_tokens(chars: usize)` is now `estimate_tokens(text: &str)`.
    - `worker::proto::Hello` has a new public field, `outputs`, and `worker::proto::Request` a new one, `output`.
    - `worker::proto::Response` has a new variant, `Markdown`. The enum is not `#[non_exhaustive]`, so a match without a wildcard arm needs it.
    - `WorkerFailure` has a new variant, `MemoryLimit`.

### Added

- `trusty-summarizer open FILE [--root DIR]... [--cached-only]`: one read call. At or under `[read] full_max_tokens` (default 8,000, one setting for every format) it returns the full text with no model call and no warm server; over it, the cached summary plus an outline with line ranges. `--cached-only` answers `not_ready` with the outline and queues one background build. A summary build that fails answers `form: outline` with the reason. With the backend's API key unset, a read that needs a new summary answers `not_ready` with reason `no_api_key` and the outline, makes no model call and queues nothing; small documents and cached summaries are still returned. A real path outside every `--root` is refused (`outside_root`), symlinks included. `size` prints `full_max_tokens` and `fits` (#13630)
- `Reader::follow_up` (library, `followup` module): a second evidence lookup when the first cited passage lacks the answer. It scores 3-line windows by the question's rare key terms, skips the cited lines, and serves up to three windows with `tokens_est`, the retry's cost for the savings rows. No model call (#13630)
- `load-dynamic` feature: the binary dlopen()s ONNX Runtime from `ORT_DYLIB_PATH` instead of linking the prebuilt archive (glibc 2.38+). Release builds it as the `x86_64-linux-al2023` and `aarch64-linux-al2023` assets, which run on glibc 2.34. The default build is unchanged (#13712).
  - The `x86_64-unknown-linux-gnu` and `aarch64-unknown-linux-gnu` release assets are unchanged: they bundle ONNX Runtime and need no `ORT_DYLIB_PATH`.
- Opt-in Markdown output from the converter worker: a request with `output: markdown` gets Xberg 1.3.10's Markdown renderer and a `markdown` answer; `WorkerConverter::with_output` asks for it. Plain stays the default, and a plain request line is byte-identical to before. HTML converts to its body content only, with code blocks kept line for line. Markdown is cached under the converter name `xberg-1.3.10+w1+t2+md2` (#13950, #14355)
- The converter worker is published on crates.io as its own crate, `trusty-summarizer-convert`, after this one. Once it is there, `cargo install --locked trusty-summarizer trusty-summarizer-convert` installs both binaries side by side. The worker links this crate with default features off (no fastembed, no ONNX Runtime download at build time) and needs Rust 1.94 or later (#13966)
- The converter worker has a memory limit, `convert.memory_limit_mb`, 512 by default, for every format on macOS and Linux. A document that needs more is refused with the new error kind `worker_memory_limit`, which names the limit, and the next document converts in a new worker. The wire protocol is unchanged (#14382)

### Fixed

- `trusty-summarizer-convert --version` (and `-V`) prints `trusty-summarizer-convert <version>` and exits 0; it no longer writes the worker hello line and waits on stdin. The host still starts the worker with no arguments (#13430)
- `size` no longer reads a file refused as `too_large` whole to hash it for the usage log (#13630)
- A converter worker stuck in a document no longer outlives a killed host. The worker now watches its stdout and exits within about half a second of the host dying by any means, SIGKILL included, on macOS, Linux and other Unix targets; on other targets nothing changes. A live host is unaffected, and the wire protocol is unchanged. The watch is in the worker binary, so it needs the matching `trusty-summarizer-convert` (#13950)
- A reused converter worker no longer grows without end. After each document the host reads the memory the worker holds (physical footprint on macOS, `RssAnon` + `VmSwap` on Linux) and replaces a worker above 64 MB before the next document. Answers, records and the wire protocol are unchanged. When the figure cannot be read, conversion goes on with the same worker and one warning is printed on stderr (#14377)

### Changed

- `tokens_est` counts word, number and punctuation pieces instead of characters / 4. The estimate is now much closer to the measured count for laid-out PDF and DOCX files (#13630)
- The result cache key carries a cache-affecting version (`CACHE_SCHEMA` 7), not the crate version, so a release that changes no cache-affecting setting keeps its cache. Two simultaneous builds of one key make one model call (#13630)
- `hooks/route-documents` names `trusty-summarizer open` and takes the limit from `size`; a converted document is routed only when it is over the limit (#13630)
- The new `tokens` module exposes `count_pieces`, `Counts`, `estimate_from` and `estimate_tokens`, which now takes the text; see the upgrade notes (#13630)
- `fastembed` and `ureq` are now optional, behind the default-on `embed` and `openai` features. The CLI and every default build are unchanged; a library consumer that needs only conversion (trusty-markdown) sets `default-features = false` and links neither ONNX Runtime nor an HTTP client. Without `embed` the `extractive`, `local` and `type = "embedding"` backends are not registered; without `openai` the `type = "openai"` backend is not (#13964)
- The converter worker protocol stays at `PROTOCOL` 1, under a written additive-field rule (`worker::proto`, "Versioning"). The worker's hello now lists the outputs it serves (`"outputs":["plain","markdown"]`). A host that asks for Markdown refuses a worker that does not list it, such as a 0.2.2 worker, before it sends any document. Cached plain-text conversions keep their converter names (#13965)
- When no converter worker is found, the `worker_missing` message names the install command, `cargo install --locked trusty-summarizer-convert` (`worker::WORKER_INSTALL`), and lists each searched directory once (#13967)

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

