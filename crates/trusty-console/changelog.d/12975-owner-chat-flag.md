Security

- The verified owner's ask now reaches the assistant as `chat` with
  `owner_channel: true` at ask protocol 5, not as `cli`. The assistant then
  asks for presence at this Mac before it grants a write action. Against an
  assistant daemon that does not speak protocol 5, an owner ask fails with
  502 `protocol_mismatch`; it is never answered as plain `chat` and never
  falls back to `cli`. Deploy the assistant daemon first, then the console
  (Refs #12975).
