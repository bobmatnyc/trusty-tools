Changed

- The `engineer` agent now runs on Amazon Ergo on Bedrock (`bedrock/us.amazon.ergo-1.0`), the same model as `research`, through an `assets::ROSTER_MODEL_OVERRIDES` entry. Its instructions and tool grant are the shared body's; every other agent keeps its model (#12707).
