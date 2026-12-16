Fixed

- The dashboard store applies an owner answer once: a repeat write carrying the same `answer_key` (the page's `op_id`) writes nothing and returns the current version with `replayed: true`; an `answer_key` write over an item already answered, relayed, done, cancelled or wont_do with another key is 409 naming the stored answer; a write acknowledgment names `answer_key` and `answer`. Matches the Python store (#13516, #13515)
