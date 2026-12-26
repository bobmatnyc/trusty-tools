Added

- A PDF, DOCX, PPTX or HTML document that needs more than 512 MB of memory in the converter worker is refused with `worker_memory_limit`, which names the limit. `--memory-limit-mb N`, for the CLI and for `mcp`, sets another limit; in the library it is `Options::convert.memory_limit_mb` (#14382)
