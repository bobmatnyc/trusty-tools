Added

- `trusty-architect-mcp forward --task <task id> <id> <PM message id>` stores the text of a PM message, byte for byte, as the reply to a Codex message and sends it through the same checks, pin questions, claim and formatter as `reply --task`, then acks the PM message (Refs #14516). Its source must be a PM's own message; one that came through the server, the message answered and an unknown id are refused before anything is sent. The same body through `reply` and through `forward` gives the same bytes.
