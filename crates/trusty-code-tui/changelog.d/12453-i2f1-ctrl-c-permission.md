Changed
- Ctrl-C while a permission prompt is open now denies the pending tool call and cancels the turn, the same cancel Ctrl-C sends with no prompt open. The deny reaches the daemon before the cancel. If the deny fails, the turn is still cancelled and the failure shows in the scrollback; if the cancel also does not stop the run, the prompt reopens with its retry line (#12453).
