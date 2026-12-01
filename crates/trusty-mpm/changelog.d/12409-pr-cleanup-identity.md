Fixed

- The daemon's post-merge cleanup sweep runs `gh` under the same per-repo identity the PR watch binds (registry pin, then the static `github:` binding), instead of the empty launchd environment that failed `gh` authentication on every run. A repo with no bound identity is skipped without spawning `gh`, with one info line per daemon start (#12409).
