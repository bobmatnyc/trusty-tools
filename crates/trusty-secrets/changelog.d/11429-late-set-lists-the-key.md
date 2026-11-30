Fixed
- A `tm secrets set` that answered `keychain_access_prompt` and then landed once the macOS Keychain prompt was approved now records the key in the index, so `tm secrets list`, the check the error names, shows it. Before, the value was stored but `list` still showed the key as missing, and the approved write looked failed (#11429).
