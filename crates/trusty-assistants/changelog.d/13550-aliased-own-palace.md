Fixed
- An assistant whose own palace is configured as an alias keeps its own recall hits. The own-palace filter also accepts the canonical id the daemon reports as `resolved_palace`, and only on the response to a request that named the own palace; hits from any other palace are still dropped. A daemon that sends no `resolved_palace` gets the strict own-name check as before (Refs #13550).
