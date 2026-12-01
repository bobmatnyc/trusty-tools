Fixed
- On macOS, `trusty-search stop` now stops only the daemon listening on the socket this environment resolves (`TRUSTY_DATA_DIR` aware), found by the kernel's peer pid, instead of every process named `trusty-search`. With nothing bound to the socket, `stop` signals nothing, exits non-zero and names the socket (#12227).
