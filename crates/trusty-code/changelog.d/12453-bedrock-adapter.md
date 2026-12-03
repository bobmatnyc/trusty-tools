Fixed

- `run-task` on a Bedrock model that rejects the `cachePoint` field (for example `us.amazon.ergo-1.0`) no longer fails before turn 1 with a 400 `ValidationException`; the Bedrock transport sends the turn again without cache markers. Models that cache keep their cache points, and a model that rejects both `cachePoint` and `temperature` gets one retry per field (#12453).

- When a run fails, `run-task` now reports why: the session result carries an `error` field with the provider or loop error text (access key ids and AWS account ids masked), the `summary` ends with it, and the human output prints an `error:` line. Before, a run Bedrock rejected before turn 1 reported only `failed: no changes` (#12453).

- A Bedrock reasoning model's reasoning blocks (including encrypted `redactedContent`) are kept on the assistant turn in the transcript and replayed on the next request (#12453).
