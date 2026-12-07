Fixed

- `run-task` on a Bedrock model that rejects the `temperature` field no longer fails before turn 1 with a 400 `ValidationException`; the Bedrock transport sends the turn once more without `temperature` (#12517).
