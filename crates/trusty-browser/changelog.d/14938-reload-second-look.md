Fixed

- `browser_console_read` with `reload=true` no longer sometimes answers `DocumentChanged` with no entries although the page was reloaded and shown. When the first look at the reloaded page fails or still finds the old document, the extension looks once more after the window; a page that moved on or may not be read is still refused. Reload the extension in `chrome://extensions` to load it (#14938).
