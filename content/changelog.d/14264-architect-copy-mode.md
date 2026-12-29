Fixed
- The Architect's by-hand sends leave copy mode in the same tmux command, so a message to a scrolled-up session opens no tmux prompt and is not lost. The steps say to write a final `;` as `\;`, which tmux would otherwise drop ([#14264](https://github.com/bobmatnyc/trusty-tools/issues/14264)).
