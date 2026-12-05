Fixed
- When a client hangs up mid-ask, the ask daemon drops the ask at once, including a model call in flight. Before, the call ran to its end and its answer was written to the turn log. The dropped ask writes nothing to the turn log, counts as abandoned, and the daemon serves the next ask (#12453).
