Fixed

- `tctl install` run outside a project folder no longer writes `.mcp.json` into the current folder, and no longer exits 2 when that folder is not writable, such as `/` for a non-root user in a clean container. The `.mcp.json` patch is skipped there like `index-register` and `palace-create`, and prints `mcp-json skipped, no project folder` with the command to run inside a project. Inside a project folder a failed patch still exits 2. `tctl ensure` is unchanged (#13454, #12443, #13349).
