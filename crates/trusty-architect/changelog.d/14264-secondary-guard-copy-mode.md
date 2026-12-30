Fixed
- While a secondary user is served, the guard no longer refuses the documented by-hand send `tmux copy-mode -q -t T \; send-keys -t T …`; it gets the verdict the plain `send-keys` gets ([#14264](https://github.com/bobmatnyc/trusty-tools/issues/14264)).
