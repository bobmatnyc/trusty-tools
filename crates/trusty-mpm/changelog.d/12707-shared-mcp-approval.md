Changed

- The `.mcp.json` approval reporter behind `tm mcp list` and `tm doctor` now comes from `trusty_mcp::config::claude_approval`, shared with tcode, which loads a project's `.mcp.json` servers under the same approval. `core::project_mcp_approval` re-exports it; output is unchanged (#12707).
