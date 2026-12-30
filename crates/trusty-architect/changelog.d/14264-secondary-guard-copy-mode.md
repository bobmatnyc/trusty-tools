Fixed
- While a secondary user is served, the guard no longer refuses the documented by-hand send `tmux copy-mode -q -t T \; send-keys -t T …`: it gets the verdict the plain `send-keys` gets, and the documented submit step `… send-keys -t T Enter` is allowed for a whitelisted session when the user has at least one granted class ([#14264](https://github.com/bobmatnyc/trusty-tools/issues/14264)).
