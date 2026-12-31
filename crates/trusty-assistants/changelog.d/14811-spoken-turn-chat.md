Added
- The chat server accepts `spoken` (true, false or absent) on a chat turn and
  refuses any other value. A marked turn is stored with the marker, echoed in
  the receipt and sent to the console ask as `spoken: true`. A marked turn that
  a daemon refuses as too old fails with `code: "spoken_marker_unsupported"`.
  Each entry of `GET /api/assistants` carries the `features` of that
  assistant's daemon, and no `features` key when the daemon gave no answer
  ([#14811](https://github.com/bobmatnyc/trusty-tools/issues/14811)).
