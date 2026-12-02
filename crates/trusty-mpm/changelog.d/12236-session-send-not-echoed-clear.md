Fixed

- `session_send` no longer reports `not_echoed` ("the box was cleared") while the unsent text stays in the target's input box. After a send that did not echo, it clears the box and re-reads it until it shows empty; when no read confirms the clear, it answers the new `not_echoed_uncleared` state, which says the box may still hold the text (closes [#12236](https://github.com/bobmatnyc/trusty-tools/issues/12236))
