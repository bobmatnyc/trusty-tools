Fixed
- The `deployment_check_keeps_the_project_tier_under_claude_config_dir` test now passes on macOS: it creates the project directory before it writes the launch record, so the write and the read hash the same canonical path (#12593).
