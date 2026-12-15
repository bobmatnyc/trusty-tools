Fixed
- `tm hook --pm-guard` no longer refuses a script whose `"$(… | awk '…')"` or `sed '…'` program carries a regex bracket class such as `[-+][0-9A-Za-z.+-]*`. A single-quoted awk or sed program is regex text, not a glob. Secret-file reads in a substitution, globbed or not, still refuse (#13531).
