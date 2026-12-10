Fixed
- `trusty-architect-il-agent handback` rejects on the first `check_all` line (grammar, planning and the apply dry run), as `il_agent.py` does at the Architect freeze `2b2096bf06` (#13041); a PCT-STALE, LONG or size refusal now reaches the agent, not only a grammar reject.
