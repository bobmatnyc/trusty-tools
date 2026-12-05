Fixed

- `agents.create`, `agents.delete`, `skills.create` and `skills.delete` no longer write to or delete from another product's directory. When the catalog directory resolves to `<project>/.claude/agents`, `<project>/.claude/skills` or a projectless `~/.claude/agents`, the call is refused with `-32001 permission_denied`, naming the refused path and the `.trusty-code` directory to create. Listing is unchanged. A target whose metadata cannot be read or resolved is refused too (#12707).
