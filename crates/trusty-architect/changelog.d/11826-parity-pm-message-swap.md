Fixed
- Scheduler parity, window 8: the PM-message intake holds an MCP message whose id already has an ack row (`pm-acks.jsonl`) or a reply row (`mcp-replies.jsonl`), with the reason `mcp message already acked or replied`, after the dedupe and the classification, as `pm_intake.py` does. A PM's own message still alerts when acked (#11826).
- Scheduler parity, window 8: a `swap` alert re-emits after 4 h instead of 30 min, or at once when its figure moved 20% or more from the last alerted figure, which the dedup state now keeps as `mb`, as `fleet-poll.py` does (#11826).
