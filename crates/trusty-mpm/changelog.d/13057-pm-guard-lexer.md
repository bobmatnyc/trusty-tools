Fixed
- pm-guard GP-006 and GP-023 read a `\`-escaped `;`, `&` or `|` as part of its word (`sed -n 1p\;5p`), and a command that ends in `\`-newline before `&&` on the next line, as bash does; both were refused as a verb whose arguments do not lex. A two-byte operator after a `\` still ends the command (#13057).
