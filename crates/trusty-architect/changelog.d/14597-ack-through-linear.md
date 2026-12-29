Performance

- `trusty-architect-inbox ack-through` sweeps a long PM queue in time proportional to its size. Each message was compared with every ack, and each unacked message with every queued message and every reply. The acked and skipped messages, their order and the written ack rows are unchanged (#14597).
