Fixed
- `tm fleet init` seeds the Architect's `scripts/pm_intake.py` with the held reason `mcp message already acked or replied`: a wake for an MCP message whose id already has an ack or a reply row is held. The bundle provenance and the seed history record the new bytes, so an unedited older copy is refreshed (#11826).
