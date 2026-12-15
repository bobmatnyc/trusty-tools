Fixed
- `tm hook --pm-guard` no longer refuses a script whose `"$(… | awk '…')"` program carries a regex bracket class such as `[-+][0-9A-Za-z.+-]*`. A single-quoted awk program is regex text, not a glob. A sed program, an awk program that reaches a shell or reads a file (`system`, `|`, `getline`), and every secret-file read in a substitution still refuse (#13531).
