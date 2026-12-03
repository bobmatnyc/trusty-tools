Fixed
- `tctl install --yes` no longer downloads and runs `https://claude.ai/install.sh` when Claude Code is missing; it prints the command and continues, as #1818 specified. The script fetch after an interactive yes, and the npm route, now fail within 30s on a dead network, and a failed download is reported as a failure instead of passing through `sh` as success (#12473)
