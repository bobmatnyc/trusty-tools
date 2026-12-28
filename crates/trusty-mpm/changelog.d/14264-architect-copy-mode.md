Fixed
- The Architect's scripts and poller, and tm's own sends into `tm-architect`, take the receiving pane out of copy mode in the same tmux call, so a scrolled-up session gets the whole message and no tmux prompt opens. A message still in the box after Enter is reported as not delivered. Text that ends in `;` keeps it ([#14264](https://github.com/bobmatnyc/trusty-tools/issues/14264)).
