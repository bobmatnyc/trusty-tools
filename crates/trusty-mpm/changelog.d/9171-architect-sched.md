Added
- `tm architect sched [args...]` runs the installed `trusty-architect-sched` with every argument passed through and exits with its exit code. It finds the binary on `PATH`, then in the cargo bin directory; a `plist` call gains `--exe <resolved path>`. A missing scheduler exits 1 with a message that names the binary and the install command. It installs nothing (#9171).
