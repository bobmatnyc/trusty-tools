# trusty-markdown — documentation

`trusty-markdown` converts local documents to Markdown. It is one crate,
`crates/trusty-markdown`, with a library and one binary, `trusty-markdown`.
The binary is the command-line converter; its `mcp` subcommand is an MCP
stdio server for agents. Issue: [#13950](https://github.com/bobmatnyc/trusty-tools/issues/13950).

See also the [crate README](../../crates/trusty-markdown/README.md) for the
full behavior, and the [roadmap](../roadmap/trusty-markdown.md) for what is
shipped.

## Formats

| Input | How it is converted |
|---|---|
| PDF, DOCX, PPTX, HTML | The converter worker, with Markdown output |
| CSV | A Markdown table, first row as the header |
| JSON | UTF-8 text, passed through unchanged |
| Markdown, plain text | Passed through |
| XLSX | Off in the default build; refused with `unsupported_format` |

The format comes from `--format`, else the file extension, else the bytes of
the input. An unknown extension is refused, not read as text. Text and CSV
accept UTF-8, UTF-16 with a BOM, and Shift_JIS.

XLSX is off because the worker links Xberg 1.3.10 without its `excel`
feature: its spreadsheet dependency, calamine 0.36.1, carries
RUSTSEC-2026-0436. A build whose worker converts XLSX sends it to the worker.

## Worker process isolation

The crate never links the document parsers. PDF, DOCX, PPTX and HTML go to a
separate `trusty-summarizer-convert` process, run through a process pool with
a time limit and an output-size limit. A parser crash or hang fails one
document and leaves the caller running. A missing worker fails those formats
with `worker_missing`; CSV, JSON and text still convert.

An HTML page nested deeper than the 1,024 levels the converter reads fails
with `depth_limit` instead of converting with the deep text missing.

The worker is found from `--worker`, then `$TRUSTY_SUMMARIZER_CONVERT`, then
beside the executable, then `PATH`.

## Command line

```
trusty-markdown report.pdf > report.md
trusty-markdown - --format csv < sales.csv
cat slides.pptx | trusty-markdown
```

Markdown goes to stdout. A failure prints
`trusty-markdown: error: <kind>: <message>` and exits 1; a usage error exits 2.
A URL argument is read as a file name; the tool has no URL input.

## MCP server

```
trusty-markdown mcp --root /path/to/docs [--root /other/dir]
```

- One tool, `convert_to_markdown`, taking `path` and an optional `format`.
- Allowed roots are the `--root` directories, or the working directory when
  none is given. The server resolves every `..` and symlink before reading a
  byte, and refuses a path whose real location is outside a root with
  `outside_root`.
- The server has no fetch tool and opens no socket. It speaks JSON-RPC on
  stdin and stdout only, so it makes no network access.

## Install

```
cargo install --locked trusty-markdown trusty-summarizer-convert
```

This installs the converter and the matching worker side by side; it needs
Rust 1.94 or later. After an upgrade, install both again and restart running
MCP sessions.

## Compared with MarkItDown

A comparison suite runs 15 MarkItDown test documents (74 content checks)
against the CLI. In the default build 6 documents and 58 checks match. The
other documents differ in Markdown details that come from the Xberg 1.3.10
renderer, such as image references, spacing between text runs, speaker notes
and table headers; the XLSX document is refused. The crate README lists each
difference.
