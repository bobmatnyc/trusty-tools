# trusty-markdown roadmap

`trusty-markdown` converts local documents to Markdown, as a library, a CLI
and an MCP stdio server. See the [tool page](../trusty-markdown/README.md)
and the [crate README](../../crates/trusty-markdown/README.md). The
cross-crate plan is the [trusty-tools roadmap](trusty-tools.md).

## Shipped

| Slice | Delivers | Issue |
|---|---|---|
| 1 | The crate: library, CLI and `trusty-markdown mcp`; worker-isolated PDF, DOCX, PPTX and HTML; CSV, JSON and text; allowed roots and no network | [#13950](https://github.com/bobmatnyc/trusty-tools/issues/13950) |

## Next

All of this work sits in the Backlog · summarizer milestone.

| Work | Issue |
|---|---|
| Feature-gate fastembed and ureq in trusty-summarizer; make reqwest optional in trusty-mcp | [#13964](https://github.com/bobmatnyc/trusty-tools/issues/13964) |
| trusty-summarizer 0.3.0: worker protocol decision and publish | [#13965](https://github.com/bobmatnyc/trusty-tools/issues/13965) |
| trusty-summarizer-convert as a publishable worker crate | [#13966](https://github.com/bobmatnyc/trusty-tools/issues/13966) |
| Standalone worker discovery and a clean-install test | [#13967](https://github.com/bobmatnyc/trusty-tools/issues/13967) |
| crates.io package metadata | [#13968](https://github.com/bobmatnyc/trusty-tools/issues/13968) |
| This doc page and roadmap | [#13969](https://github.com/bobmatnyc/trusty-tools/issues/13969) |
| Initial crates.io release | [#13970](https://github.com/bobmatnyc/trusty-tools/issues/13970) |

## Release

The initial crates.io release,
[#13970](https://github.com/bobmatnyc/trusty-tools/issues/13970), is pending
the owner's version decision. It follows the work above.
