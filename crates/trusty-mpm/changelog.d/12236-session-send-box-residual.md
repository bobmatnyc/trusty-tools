Fixed

- A `session_send` answer of `not_echoed_uncleared` now carries `box_residual`, the text the last read after the clear saw in the target's input box: control sequences stripped, cut at 200 characters with a `…[truncated]` marker, box rows only. A failed read reports `{"known": false, "text": null}` instead of an empty text. The clear also reads the box once more after its 1 s deadline, so a paste that lands after the last clear is reported (refs [#12236](https://github.com/bobmatnyc/trusty-tools/issues/12236))
