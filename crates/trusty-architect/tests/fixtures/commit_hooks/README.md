# Commit hook goldens (#12282)

Synthetic inputs for the `commit_hooks/` port of the Architect's
`commit_hooks.py` and `install-commit-hooks.py`.

- `il/` is a ledger (`state.json`, `archive.jsonl`) with code `zz`; the
  example id the script prints for its own ledger is written as `zz-T5n`.
- `msgs.sql` builds the `msgs` table of `tasks.db`.
- `scripts/` holds stand-ins for `datg.py` and `task_progress.py` that log
  their arguments, so the post-commit worker's calls are compared.
- `cases.json` lists the `commit-msg` messages and `il_note` inputs.

Regenerate from this directory:

```sh
python3 -I gen.py <architect checkout>/scripts
```

Each case runs in a fresh temporary git repo with no user or system git
config and fixed author and committer dates; `tests/commit_hooks_parity.rs`
builds the same repo and runs the shipped binary. Repo paths are written as
`<REPO>`, commit ids as `<SHA>`/`<SHA9>`.
