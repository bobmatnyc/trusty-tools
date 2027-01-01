Changed
- `tctl ensure` and the install tail no longer add a `trusty-review` entry to a project's `.mcp.json`, even with the trusty-review binary on the host, and leave an existing review entry unchanged instead of rewriting it to the standard one (#11795).
