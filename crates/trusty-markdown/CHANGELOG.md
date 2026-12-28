# Changelog

All notable changes to `trusty-markdown` are documented here. The format
follows [Keep a Changelog](https://keepachangelog.com/en/1.0.0/); this crate
uses independent semantic versioning per the workspace convention.
Pending entries live in `changelog.d/` and land in the next released section.

---

## [0.6.0] — 2026-12-26

### Added

- First release on crates.io. `trusty-markdown` is a library, a CLI (`trusty-markdown [PATH|-]`) and, as `trusty-markdown mcp`, an MCP stdio server. It converts local PDF, DOCX, PPTX and HTML through the converter worker with Markdown output, CSV to a Markdown table (UTF-8, UTF-16 with a BOM, or Shift_JIS), and passes text, Markdown and JSON through as UTF-8. XLSX follows the worker build and is refused in the default build. The MCP server reads only inside its allowed roots and has no fetch tool (#13950)
- PDF, DOCX, PPTX and HTML need the converter worker: `cargo install --locked trusty-markdown trusty-summarizer-convert` installs both side by side. A missing worker fails those formats with `worker_missing`, which names the install command (#13967)
- HTML converts to its body content only: title, meta, canonical and base tags add nothing, code blocks keep every line, `<br>` is a Markdown hard line break, and a page with no body text fails with `no_text_extracted` (#14355)
- Converted output is limited to `convert.max_output_bytes` (64 MiB by default). A larger result fails with `output_too_large` for CSV, and with `worker_output_too_large` for PDF, DOCX, PPTX and HTML (#13950)
- A worker stuck in a document exits when its host is killed, and a worker that holds more than 64 MB after a document is replaced before the next one, on macOS and Linux (#13950, #14377)
- The library builds without fastembed, ONNX Runtime, ureq or reqwest (#13964)
- Before you use or upgrade it:
  - Install the matching `trusty-summarizer-convert`, also over a worker you built from a checkout or took from an older trusty-summarizer archive. A worker from trusty-summarizer 0.2.x is refused; a worker built from a checkout may be accepted, but can lack the memory limit and give the old output.
  - Restart running MCP sessions after an upgrade: a running server keeps the old program until it restarts.
  - A document that needs more than 512 MB of memory to convert is refused with `worker_memory_limit` until you raise the setting: `--memory-limit-mb N` for the CLI and for `mcp`, or `Options::convert.memory_limit_mb` in the library. The limit is on the memory the conversion needs, not on the size of the file (#14382)
  - `Options::convert` is trusty-summarizer's `ConvertConfig`, which has a new public field, `memory_limit_mb`. Code that builds it field by field needs an update (#14382)
