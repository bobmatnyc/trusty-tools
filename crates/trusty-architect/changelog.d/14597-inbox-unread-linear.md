Performance

- `trusty-architect-inbox unread` and the hook's inbox block read a long PM queue in time proportional to its size. Each message was compared with every earlier message and with every ack, which took 7.9 s of CPU at about 63,000 messages and as many acks. Output and order are unchanged (#14597).
