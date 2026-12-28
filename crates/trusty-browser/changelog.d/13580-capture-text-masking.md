Changed

- `page_capture_network` masks text in JSON strings, header values and status text by one shared set of names and patterns, in the extension and again in the broker. The tool help and the README state the general limit: unnamed secrets and personal data can still pass. Reload the extension to pick up the change (#13580).
