Fixed

- `ta tui` ends a turn with a visible failure when the chat server's turn
  stream sends no bytes for 240 s, instead of waiting forever
  ([#12453](https://github.com/bobmatnyc/trusty-tools/issues/12453)). The
  bound is per read, so a slow stream that keeps sending is not cut.
- `ta tui` holds at most 4 MiB of one unfinished stream event; a longer event
  ends the turn with an error instead of growing memory without limit
  ([#12453](https://github.com/bobmatnyc/trusty-tools/issues/12453)).
- `ta tui` ends a turn with a visible failure when the chat server accepts
  the turn stream's connection but sends no response for 240 s, instead of
  waiting forever
  ([#12453](https://github.com/bobmatnyc/trusty-tools/issues/12453)).
