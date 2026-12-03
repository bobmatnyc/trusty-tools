Fixed
- `tm hook --pm-guard` no longer refuses a quoted here-document that `cat` writes to a destination naming a variable (`cat > "$S/x.py" <<'EOF'`) as copying a secret-shaped file. A secret-shaped destination, an unquoted delimiter, and a body that names a secret file still refuse (#12361).
- The refusal for a script whose path is computed at run time now says so, states that no credential read was found, and asks for a literal path instead of a report to the Architect (#12361).
- The refusal for a script that names a secret-bearing file now names the word that matched (#12361).
- The refusal for resuming an agent whose worktree is gone now names the harness record it checked, and no longer claims the agent was dispatched with `isolation: "worktree"` (#12361).
