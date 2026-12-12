Fixed
- Visualize view: a project path holding `_` now matches its Claude Code directory name, because the dashboard's path encoding turns every character outside `[A-Za-z0-9]` into `-`, as Claude Code does. Before, `_` was kept, so a registered checkout not on disk, or a projects root holding `_`, lost its project and goal (#12910).
