Added

- The assistant ask route accepts reply ratings, validates them, and forwards them separately from the question. A malformed or out-of-thread rating list is refused with `bad_reply_feedback`. (Refs [#14168](https://github.com/bobmatnyc/trusty-tools/issues/14168))
