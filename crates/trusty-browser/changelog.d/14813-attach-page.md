Added

- The Architect panel sends the page of the window's active tab with a message, and the new MCP tool `browser_panel_page` opens exactly that page. Only the session named by `architect_session` in `panel.json` may call it; without the setting it refuses. The lease is fixed to that tab, document and address: after any change, route changes in the page included, every read, action and capture answers `DocumentChanged` and nothing reaches another page. The page's title and address stay in memory, for 30 minutes at most. Reload the extension to use it (#14813)
