Added
- The chat server accepts `input` (`"typed"`, `"spoken"` or absent) on a chat
  turn and refuses any other value with a 400. The receipt echoes the mark it
  kept. A typed turn goes to the console ask with `input: "typed"`. A spoken
  turn, or one with `spoken: true`, keeps going as `spoken: true`, and the
  spoken mark wins over a typed one. The Architect relay refuses a spoken mark
  ([#14811](https://github.com/bobmatnyc/trusty-tools/issues/14811)).
