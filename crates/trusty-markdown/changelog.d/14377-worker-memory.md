Fixed

- `trusty-markdown mcp` no longer keeps a converter worker that grows with every document: a worker that holds more than 64 MB after a document is replaced before the next one, on macOS and Linux (#14377)
