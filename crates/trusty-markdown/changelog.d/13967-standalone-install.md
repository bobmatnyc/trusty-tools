Added

- `scripts/check_markdown_standalone.sh`: installs trusty-markdown and the converter worker with `cargo install --locked` into a fresh root and CARGO_HOME, then converts PDF, DOCX, PPTX and CSV through the CLI, the `mcp` server and the library example `convert` under `env -i`; with only trusty-markdown installed, each fails the PDF naming the worker install command (#13967)
