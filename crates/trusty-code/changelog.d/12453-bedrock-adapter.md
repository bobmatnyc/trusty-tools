Fixed

- `run-task` on a Bedrock model that rejects the `cachePoint` field (for example `us.amazon.ergo-1.0`) no longer fails before turn 1 with a 400 `ValidationException`; the Bedrock transport sends the turn again without cache markers. Models that cache keep their cache points, and a model that rejects both `cachePoint` and `temperature` gets one retry per field (#12453).
