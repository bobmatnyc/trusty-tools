Fixed
- The poller's wake, the `/usage` probe and Remote Control sends take the receiving pane out of copy mode in the same tmux call, so a scrolled-up session gets the whole message and no tmux prompt opens ([#14264](https://github.com/bobmatnyc/trusty-tools/issues/14264)).
