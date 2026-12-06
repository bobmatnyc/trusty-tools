Fixed

- Outside a tm session, tcode no longer reads user-level agents and skills from `~/.claude` by default; the user tier is trusty-mpm's managed config folder only. A Claude Code dir named by `CLAUDE_CONFIG_DIR` or `install.toml` `claude_config_dir` is still read, above the MPM tier. A daemon started without `--project` reads no agents from `~/.claude/agents`; its disk agents path is `~/.trusty-code/agents`, a read-only path tcode never creates, and its `agents.create` and `agents.delete` are refused with a "no project bound" error. `~/.claude/CLAUDE.md` loading is unchanged (#12779).
