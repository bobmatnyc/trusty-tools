Added

- `SandboxedBashTool`, a `bash` tool whose commands can write only to a work root and one temp directory per run. The directory is the shell's `TMPDIR` and is removed when the run ends. macOS enforces this with `sandbox-exec`, Linux with Landlock (kernel 6.2 or newer). Where the sandbox is not available, every command is refused instead of running unconfined. Reads and the network stay open, and on Linux so do changes to the permissions, ownership, attributes and timestamps of outside files. No mode uses the tool yet, and `BashTool` is unchanged. (#13775)
