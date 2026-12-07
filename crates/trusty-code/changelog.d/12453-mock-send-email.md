Added

- `TCODE_MOCK_LLM=send-email`: a mock that calls the write tool `send_email` once with a synthetic draft to `mock-recipient@example.invalid`, then answers with the tool's result. When the request history names a pending action (`Pending action <id>`), the call carries that id as `approval_id`, so a "yes" ask tries to grant it. For the #12453 approval live check.
