Fixed
- The tmux session lookup reap test no longer fails with NotFound on a loaded host, where the stub was killed before it wrote its pid; it retries with a longer bound ([#12355](https://github.com/bobmatnyc/trusty-tools/issues/12355))
