Security
- Typing into password, new-password and one-time-code fields (`page_type`, `page_type_at` and character `page_press`) now answers `NotTypable` with `tab` and `origin` unless the owner allowed typing for that exact site from the extension popup. Grants live in broker memory and end with Disconnect or a browser restart; no agent, operator or MCP request can create one (#12246).
- `page_read` and `page_find` no longer report the value of a field whose `autocomplete` is `current-password`, `new-password` or `one-time-code`, in any frame (#12246).
