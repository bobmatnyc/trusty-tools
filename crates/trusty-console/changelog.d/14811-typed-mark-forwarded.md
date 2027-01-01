Security

- The ask route accepts `"input": "typed"` or `"input": "spoken"` and forwards it to the ask daemon at protocol 9 (Refs #14811). The daemon grants an owner chat yes with no Touch ID only on a typed turn. A spoken mark, or `"spoken": true`, is also sent as `"spoken": true` and wins over a typed mark. Any other `input` value, `null` included, is a `400` before any dial. An ask with no mark keeps its bytes.
