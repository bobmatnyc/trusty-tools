Changed
- The console's mirror of the trusty-assistants ask protocol follows protocol 2: `AskRequest` carries the optional `kind` field, and `PROTOCOL_VERSION`, `MIN_PROTOCOL_VERSION` and `request_protocol` are mirrored. The console still sends a plain ask at protocol 1, which every daemon build answers, and accepts a reply only in the version it sent (#12453).
