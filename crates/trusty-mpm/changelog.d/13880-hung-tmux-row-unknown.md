Fixed
- `tm doctor` now always reports a tmux server that hangs during the `tmux_options` check as Unknown, "did not answer". Before, such a server could read as "no tmux binary, or no server running", or as Ok when it had answered some options before it hung ([#13880](https://github.com/bobmatnyc/trusty-tools/issues/13880))
