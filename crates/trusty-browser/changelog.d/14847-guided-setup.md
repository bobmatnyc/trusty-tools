Added

- `trusty-browser setup` installs, upgrades or repairs in one guided run: it registers and starts the broker, names the Chrome clicks with the real folder, waits up to 5 minutes for Connect, asks once whether to register the MCP server with `tm` (default no; a no is remembered), and ends with a proof of the connection or its cause. It works without a signing certificate, passes over finished steps, and restarts a broker of an old build at once; attached agents must connect again, grants and pairings stay (#14847, #14978)
- `trusty-browser check [--profile ID]` proves the round trip from the broker through the extension to Chrome without showing a page title, address or tab list, and names the next step when it fails (#14847)
