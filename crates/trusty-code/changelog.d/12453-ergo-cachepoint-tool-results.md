Fixed

- A turn to `bedrock/us.amazon.ergo-1.0` that answers two or more parallel tool calls no longer fails with a 400 `ValidationException` ("Cache point cannot be inserted after the preceding content block"): the Bedrock transport sends no cache point after those tool results for Ergo. Other models, and Ergo turns with zero or one trailing tool result, keep their cache points (#12453).
