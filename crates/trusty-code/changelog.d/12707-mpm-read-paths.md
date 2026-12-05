Added

- tcode now reads user-level agents and skills from Claude Code's user folder (`~/.claude`, or `CLAUDE_CONFIG_DIR`) and from trusty-mpm's config folder (`~/.trusty-tools/trusty-mpm/claude-config`). It finds both through `~/.trusty-tools/install.toml`, the same install paths trusty-mpm uses. A project agent or skill beats a user-level one of the same name, `~/.claude` beats trusty-mpm's folder, and both beat the bundled roster. A user-level file that does not parse is skipped with a warning. tcode only reads these folders and never writes to them (#12707).
