Added
- The chat server accepts `spoken` (true, false or absent) on a chat turn and
  refuses any other value. A marked turn is stored with the marker, echoed in
  the receipt and sent to the console ask as `spoken: true`. Each entry of
  `GET /api/assistants` carries the `features` of that assistant's daemon
  ([#14811](https://github.com/bobmatnyc/trusty-tools/issues/14811)).
