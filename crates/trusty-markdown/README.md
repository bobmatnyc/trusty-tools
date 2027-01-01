# trusty-markdown

`trusty-markdown` converts local documents to Markdown. It is one crate with
a library and one binary, `trusty-markdown`: the CLI, whose `mcp`
subcommand is the MCP stdio server. Issue: #13950.

Docs: the [tool page](../../docs/trusty-markdown/README.md) and the
[roadmap](../../docs/roadmap/trusty-markdown.md).

## Install

Install the CLI and the converter worker side by side (Rust 1.94 or later):

```sh
cargo install --locked trusty-markdown trusty-summarizer-convert
```

The worker must match the release: after an upgrade, install both again, and
restart running MCP sessions. A library user adds `trusty-markdown = "0.6"`
and installs the worker the same way:
`cargo install --locked trusty-summarizer-convert`.

The crates publish in this order: trusty-mcp 0.2.6, trusty-summarizer 0.3.0,
`trusty-summarizer-convert`, then trusty-markdown 0.6.0.

## Formats

| Input | How it is converted |
|---|---|
| PDF, DOCX, PPTX, HTML | The converter worker `trusty-summarizer-convert` (Xberg 1.3.10), with Markdown output |
| XLSX | Default build: refused with `unsupported_format` (see below) |
| CSV | A Markdown table, first row as the header |
| JSON | UTF-8 text, passed through unchanged (a UTF-8 BOM is dropped) |
| Markdown, plain text | Passed through |

An HTML page converts to its body only: title, meta, canonical and base tags
add nothing to the output, and a page with no body text fails with
`no_text_extracted`. A page nested deeper than the 1,024 levels the converter
reads fails with `depth_limit`, and the message names the limit: the
converter would drop the text below it (#14378). Each element is a level, and so
is the text itself, so nested tables use three levels each. Code blocks keep every line, and `<br>` is a Markdown
hard line break (two spaces).

The format comes from `--format`, else the file extension, else (for stdin
or a file with no extension) the bytes: `%PDF-`, an Office ZIP (`word/`,
`ppt/`, `xl/` parts), HTML, or JSON; anything else is text. CSV is never
guessed; name it with `--format csv` on stdin. An unknown extension (for
example `.doc`) is refused, not read as text.

Text and CSV are decoded in this order: a BOM (UTF-8 or UTF-16), strict
UTF-8, then strict Shift_JIS (WHATWG, which is CP932 and covers extension
kanji such as 髙). A Shift_JIS reading that contains half-width katakana is
refused, because Latin-1 bytes most often decode that way. JSON must be
UTF-8.

A CSV table has one cell per column in every row. The Markdown can be larger
than the file, and it has its own limit. The table's size is computed first,
and one over `convert.max_output_bytes` (64 MiB by default, the limit worker
formats have) fails with `output_too_large` before any of it is built.

### XLSX

The worker in this repository links Xberg 1.3.10 without its `excel` feature,
because calamine 0.36.1 has RUSTSEC-2026-0436. In that default build an XLSX
input fails with `unsupported_format` and the summarizer's message
(`XLSX is off in the Xberg 1.3.10 build ...`). `trusty-markdown` follows the
worker build through `trusty_summarizer::worker::WORKER_FORMATS`: a build
whose worker converts XLSX (the `xberg14` build) sends it to the worker.

## Parser isolation

This crate never links Xberg. Worker formats go to the separate
`trusty-summarizer-convert` process through `trusty_summarizer::WorkerConverter`
(its process pool, time limit, output-size limit and memory limit), so a parser
crash or hang fails one document. A document that needs more than 512 MB of
memory in the worker is refused with `worker_memory_limit`, and the message
names the limit; `--memory-limit-mb N`, for the CLI and for `mcp`, or
`Options::convert.memory_limit_mb` in the library sets another (at least 1,
#14382). A worker that holds more than 64 MB after a
document is replaced before the next one, so a long `trusty-markdown mcp`
session does not grow with every document (#14377). The worker is found the
way the summarizer finds it: `--worker`, then `$TRUSTY_SUMMARIZER_CONVERT`, then beside the executable,
then `PATH`. A missing worker fails worker formats with `worker_missing`,
and the message names the install command,
`cargo install --locked trusty-summarizer-convert`; CSV, JSON and text
still convert.

Markdown is an opt-in field of the worker request (`output: markdown`). The
summarizer never sets it, so its plain output and its request lines are
unchanged.

## CLI

```
trusty-markdown report.pdf > report.md
trusty-markdown - --format csv < sales.csv
cat slides.pptx | trusty-markdown
trusty-markdown --memory-limit-mb 1024 long-report.pdf
```

Markdown goes to stdout. A failure prints
`trusty-markdown: error: <kind>: <message>` and exits 1; a usage error exits 2.
There is no URL input: a URL argument is read as a file name. A file named
`mcp` is converted as `./mcp`, since `mcp` is the server subcommand.

## MCP server

```
trusty-markdown mcp --root /path/to/docs [--root /other/dir] [--worker PATH] [--memory-limit-mb N]
```

- Allowed roots: the `--root` directories, or the working directory when none
  is given. Each is canonicalized at start; a missing root stops the server.
  The roots are printed to stderr, returned in `initialize` as
  `serverInfo.allowed_roots`, and named in the tool description.
- One tool, `convert_to_markdown` (`path`, optional `format`). A relative
  path is taken against the first root. The path is canonicalized (every
  `..` and symlink resolved) before any byte is read, and the real path must
  lie inside a root, compared by path component, and be a regular file.
  `../x`, an absolute path elsewhere, and a symlink pointing out of a root
  are refused with `outside_root`.
- No fetch tool and no network access. The server opens no socket; it speaks
  JSON-RPC on stdin and stdout only.

## Compatibility with MarkItDown

The comparison suite runs 15 MarkItDown 3ad018d test documents (74 content
checks) against the CLI. Result for the default build: 6 of 15 documents and
58 of 74 content checks pass; 8 documents diverge and 1 is refused.

| Document | Result | Difference |
|---|---|---|
| test.docx | Divergence | Images are `![alt](media/image1.png)` references; MarkItDown writes a truncated `data:image/png;base64...` URI |
| test.xlsx | Refused (the suite lists it as a parse failure) | XLSX is off in the default build (RUSTSEC-2026-0436); exit 1, `unsupported_format` |
| test.pptx | Divergence | Xberg puts a space between text runs (`AutoGen : Enabling`); image alt text is escaped (`\![...]`) and the target is the media part, not the shape name |
| pptx_empty_title_run.pptx, pptx_empty_body_run.pptx | Divergence | Run spacing as above; speaker notes are not in Xberg 1.3.10's Markdown output |
| pptx_notes_empty_run.pptx, pptx_notes_missing_body_frame.pptx | Divergence | Run spacing as above |
| pdf_cleanup_form.pdf, pdf_cleanup_mixed.pdf | Divergence | The form table header renders as `\| Customer \| Information \|`; the total is bold text, not a table row |
| test.pdf, pdf_cleanup_plain.pdf, test_blog.html, test_mskanji.csv, test.json, json_late_non_ascii.json | Pass | |

Every divergence comes from Xberg 1.3.10's Markdown renderer, not from this
crate. The only non-zero exit is the deliberate XLSX refusal.

## Tests

`cargo test -p trusty-markdown` covers the library (`tests/library.rs`), the
CLI (`tests/cli.rs`) and the MCP server (`tests/mcp.rs`). The worker is a
separate workspace (pinned to 1.98.1, MSRV 1.94, packaged as
`trusty-summarizer-convert`) that this workspace does not compile, so the
tests that convert through it compile
only with `--features worker-tests`, and then fail unless
`TRUSTY_SUMMARIZER_CONVERT` names a built worker:

```
TRUSTY_SUMMARIZER_CONVERT=/path/to/trusty-summarizer-convert \
  cargo test -p trusty-markdown --features worker-tests --no-fail-fast
```

The worker side of Markdown output is tested in
`workers/summarizer-convert/tests/markdown.rs`.
