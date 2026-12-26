# trusty-summarizer-convert

The converter worker for
[trusty-summarizer](https://crates.io/crates/trusty-summarizer). It turns
PDF, DOCX, PPTX, HTML and EML files into plain text or Markdown with
[Xberg](https://crates.io/crates/xberg) 1.3.10, and answers the
summarizer's worker protocol on stdin and stdout. No OCR and no ML model;
XLSX is not converted.

The summarizer library never links Xberg. It starts this binary as a
separate process, so a parser crash or hang costs one file.

## Install

Install it next to the CLI, so the CLI finds the worker beside itself:

This crate is not on crates.io yet, and crates.io does not yet carry the
trusty-summarizer version it needs
([#13966](https://github.com/bobmatnyc/trusty-tools/issues/13966)). Until
then, install both from a checkout, at the repository root:

```sh
cargo install --locked --path crates/trusty-summarizer
cargo install --locked --path workers/summarizer-convert
```

The CLI also finds the worker through `convert.worker` in its config,
`$TRUSTY_SUMMARIZER_CONVERT`, or `PATH`. `trusty-summarizer worker` reports
whether a usable worker was found.

The worker links trusty-summarizer with default features off, so its build
compiles no fastembed and no ONNX Runtime and downloads nothing at build
time.

### Publish order

The worker depends on `trusty-summarizer = "0.3"`, which resolves only once
trusty-summarizer 0.3.0 is on crates.io. Publish in this order:

1. trusty-summarizer 0.3.0
2. trusty-summarizer-convert (this crate)
3. trusty-markdown

Until step 1, `cargo publish --dry-run` here fails with "failed to select a
version for the requirement `trusty-summarizer = "^0.3"`" (#13966).

## Toolchain

The minimum Rust version is 1.94 (`rust-version`). It is the floor
trusty-summarizer declares; Xberg 1.3.10 declares 1.92, and no other crate in
the locked graph declares more. A `cargo install --locked` on rustc 1.94.1
builds the worker (#13966). An earlier comment said Xberg needs 1.98; it does
not.

In this repository the worker is its own Cargo workspace with its own
`Cargo.lock`. Its `rust-toolchain.toml` pins rustc 1.98.1, the toolchain CI
and the release build use; the pin is not a minimum.

## Protocol

The worker writes one hello line, then answers one request per document
until stdin closes. The host ends a worker that holds more than 64 MB after
an answer and starts another for the next document (#14377). On macOS,
Linux and other Unix systems a worker also exits
within a second of its host dying, even during a conversion: it watches for
its stdout losing its reader. A document that needs more memory than the
worker's limit ends the process with exit status 86 and one line on stderr;
the host reports `worker_memory_limit` and starts another worker for the next
document (#14382). The limit is in MB, from `TRUSTY_CONVERT_MEMORY_LIMIT_MB`,
which the host sets from `convert.memory_limit_mb`; without it the limit is
512. A value that is not a whole number of at least 1 ends the worker with
status 1 before its hello. The hello names the converter build, the protocol
version and the outputs served:

```json
{"hello":"trusty-summarizer-convert","converter":"xberg-1.3.10+w1","protocol":1,"outputs":["plain","markdown"]}
```

The wire format, and the rule for changing it, live in trusty-summarizer's
`worker::proto` module. A host refuses a worker whose protocol or converter
name differs from its own, so install the worker and the CLI from matching
releases. `trusty-summarizer-convert --version` prints the version and
exits without reading stdin.

Markdown from HTML calls Xberg's `convert_html_to_markdown` instead of its
`extract`, because in 1.3.10 `extract` turns head metadata and some
code-block lines into headings
([#14355](https://github.com/bobmatnyc/trusty-tools/issues/14355)). Plain
output uses `extract` for every format.

## Features

| Feature | Default | Effect |
|---|---|---|
| `summarizer-backends` | off | Turns on trusty-summarizer's default features (fastembed, ureq). The release build compiles the CLI in this workspace beside the worker and needs it; a worker install does not. |

## Build and test

From the repository root. The size and orphan tests run the
`trusty-summarizer` binary from the worker's target directory, so build it
there first:

```sh
cargo build --locked --manifest-path workers/summarizer-convert/Cargo.toml -p trusty-summarizer
cargo build --locked --manifest-path workers/summarizer-convert/Cargo.toml --all-targets
cargo test --locked --manifest-path workers/summarizer-convert/Cargo.toml --no-fail-fast
```

The tests use the fixtures in `tests/fixtures/` and need no network.

## License

MIT
