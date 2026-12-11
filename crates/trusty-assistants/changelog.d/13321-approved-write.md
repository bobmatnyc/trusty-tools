Security

- Outside write tools of the ask path (today `own_tasks` and `own_calendar`)
  now run by a per-tool class read from `[write_classes]` in the instance's
  `config.toml` at every call: `free` runs the tool, `refused` runs nothing,
  and `approve` records the exact arguments as a pending action in
  `stores/pending_actions.jsonl` and runs nothing
  ([#13321](https://github.com/bobmatnyc/trusty-tools/issues/13321)). A write
  tool with no row is `approve`, so a granted `own_tasks` or `own_calendar`
  now needs approval unless its row says `free`. A table that does not parse
  refuses every write. Only an owner-channel turn may propose.
  `ta approve <instance> <pa-id> --yes` asks for Touch ID or the password
  through the existing presence gate, seals a proof with audience
  `assistant-action`, and runs the stored arguments once; arguments changed
  since the proposal, a tool now `refused`, and any presence result other
  than Granted run nothing. Without `--yes` it shows the action.
  `send_email`, `propose_handoff`, the private invite copy, `save_markdown`
  and the own-palace memory writes keep their own gates.
- Behaviour change: an instance with `[grants] own_tasks = "free"` now gets
  approval-gated task writes unless `[write_classes] own_tasks = "free"` is
  also set (no row = approve).
- `ta approve` for a write action runs the exact copy the owner approved: a
  store line changed during the Touch ID prompt, a call from inside an ask
  turn of any origin, and a stored line naming a tool outside the wrapper
  (such as `send_email`) are refused and run nothing.
