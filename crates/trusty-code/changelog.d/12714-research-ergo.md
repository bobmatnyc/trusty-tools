Changed

- The `research` agent now runs on Amazon Ergo on Bedrock (`bedrock/us.amazon.ergo-1.0`). tcode keeps its own copy of `research`, which differs from the shared agent only in the model line. The engineer agent's model is unchanged. Ergo calls are now costed at Bedrock's US-profile rates ($1.10 input, $3.30 output, $0.033 cache read and $1.375 cache write per million tokens), not at the Sonnet-class fallback (#12714).
