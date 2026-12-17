Fixed

- `tm presence local` run from the Architect's `!` shell or Bash tool, where `CLAUDE_PROJECT_DIR` is unset, now takes the project from the one recorded Architect, as `tm fleet bind` does, and runs every identity check against it. It refused with "`CLAUDE_PROJECT_DIR` is unset or empty" ([#13682](https://github.com/bobmatnyc/trusty-tools/issues/13682)).
