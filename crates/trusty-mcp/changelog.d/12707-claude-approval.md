Added

- `config::claude_approval` (behind the `config` feature): the Claude Code `.mcp.json` approval resolver moved here from trusty-mpm so trusty-mpm and trusty-code share it. `project_mcp_state` keeps trusty-mpm's diagnostic read unchanged; the new `operator_approval_tiers` reads only the operator-owned `settings.json` and `.claude.json` (the `projects` record matched on the literal and the canonical cwd) and reports a file it cannot read or parse as an error (#12707).
