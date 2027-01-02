Fixed

- `tctl ensure` outside a project folder no longer writes `.mcp.json` or `.mcp.json.bak`, and leaves an existing `.mcp.json` there unchanged. It reports the patch as a skipped `mcp-json` stage, as `tctl install` does, and exits 0 when the rest succeeds. The home folder is never a project folder (#13454).
- `tctl ensure` and `tctl install` no longer write `.mcp.json` or `.mcp.json.bak` in a folder they cannot examine. They report the `mcp-json` stage as failed with the reason and exit 2, as before (#13454).
