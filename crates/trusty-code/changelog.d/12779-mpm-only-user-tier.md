Fixed

- Outside a tm session, tcode no longer reads user-level agents and skills from `~/.claude` by default; the user tier is trusty-mpm's managed config folder only. A Claude Code dir named by `CLAUDE_CONFIG_DIR` or `install.toml` `claude_config_dir` is still read, above the MPM tier. A daemon started without `--project` lists and loads its disk agents from `~/.trusty-code/agents`, no longer `~/.claude/agents`. `~/.claude/CLAUDE.md` loading is unchanged (#12779).
