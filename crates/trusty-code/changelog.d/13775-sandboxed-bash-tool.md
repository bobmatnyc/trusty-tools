Added

- `SandboxedBashTool`, a `bash` tool whose commands can write only to a work root and one temp directory per run. The directory is the shell's `TMPDIR` and is removed when the run ends. macOS enforces this with `sandbox-exec`. Where no sandbox is available, which today includes Linux, every command is refused instead of running unconfined. Reads and the network stay open. No mode uses the tool yet, and `BashTool` is unchanged. (#13775)
