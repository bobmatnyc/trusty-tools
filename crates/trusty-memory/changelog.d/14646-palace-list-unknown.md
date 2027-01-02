Fixed

- When `console_metrics` did not finish listing palaces (an earlier collection still running, the reply deadline, or a listing error), the reply now sends `palaces: null` instead of `[]`, so a reader cannot take it for an empty store. A finished listing of an empty store still sends `[]`, and a full reply is unchanged (Refs #14646).
