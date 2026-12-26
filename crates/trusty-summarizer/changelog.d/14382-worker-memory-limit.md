Added

- The converter worker has a memory limit, `convert.memory_limit_mb`, 512 by default, for every format on macOS and Linux. A document that needs more is refused with the new error kind `worker_memory_limit`, which names the limit, and the next document converts in a new worker. `ConvertConfig` gains the field `memory_limit_mb`, `WorkerFailure` the variant `MemoryLimit`, and `worker::memory_limit` holds the worker's side. The wire protocol is unchanged; an older worker ignores the setting and has no limit (#14382)
