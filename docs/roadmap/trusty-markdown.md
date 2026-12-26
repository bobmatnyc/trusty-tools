# trusty-markdown roadmap

`trusty-markdown` converts local documents to Markdown, as a library, a CLI
and an MCP stdio server. See the [tool page](../trusty-markdown/README.md)
and the [crate README](../../crates/trusty-markdown/README.md). The
cross-crate plan is the [trusty-tools roadmap](trusty-tools.md).

## Shipped

| Slice | Delivers | Issue |
|---|---|---|
| 1 | The crate: library, CLI and `trusty-markdown mcp`; worker-isolated PDF, DOCX, PPTX and HTML; CSV, JSON and text; allowed roots and no network | [#13950](https://github.com/bobmatnyc/trusty-tools/issues/13950) |
| 2 | Optional fastembed and ureq in trusty-summarizer; optional reqwest in trusty-mcp | [#13964](https://github.com/bobmatnyc/trusty-tools/issues/13964) |
| 3 | trusty-summarizer 0.3.0 in the source tree: the worker protocol stays at 1, under an additive-field rule | [#13965](https://github.com/bobmatnyc/trusty-tools/issues/13965) |
| 4 | trusty-summarizer-convert packaged as its own worker crate | [#13966](https://github.com/bobmatnyc/trusty-tools/issues/13966) |
| 5 | Standalone worker discovery, an install hint when the worker is missing, and a clean-install check | [#13967](https://github.com/bobmatnyc/trusty-tools/issues/13967) |
| 6 | crates.io package metadata for trusty-markdown | [#13968](https://github.com/bobmatnyc/trusty-tools/issues/13968) |
| 7 | The [tool page](../trusty-markdown/README.md) and this roadmap | [#13969](https://github.com/bobmatnyc/trusty-tools/issues/13969) |

Shipped means merged into the source tree. None of these crate versions is on
crates.io yet.

## Next

All of this work sits in the Backlog · summarizer milestone.

| Work | Issue |
|---|---|
| Publish trusty-summarizer 0.3.0 | [#13965](https://github.com/bobmatnyc/trusty-tools/issues/13965) |
| Pass the worker's `cargo publish --dry-run`, which needs trusty-summarizer 0.3.0 on crates.io; the issue stays open until then | [#13966](https://github.com/bobmatnyc/trusty-tools/issues/13966) |
| Initial crates.io release | [#13970](https://github.com/bobmatnyc/trusty-tools/issues/13970) |

## Release

The initial crates.io release,
[#13970](https://github.com/bobmatnyc/trusty-tools/issues/13970), is version 0.6.0 and is
pending. It publishes, in order: trusty-mcp 0.2.6, trusty-summarizer 0.3.0,
trusty-summarizer-convert, then trusty-markdown.
