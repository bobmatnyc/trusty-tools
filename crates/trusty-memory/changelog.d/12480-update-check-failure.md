Fixed
- `trusty-memory upgrade` and the MCP `upgrade` tool no longer report "already up to date" when the crates.io lookup fails; the command exits non-zero and the tool returns an error naming the failure (#12480).
