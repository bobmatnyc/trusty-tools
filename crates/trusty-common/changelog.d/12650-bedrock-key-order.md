Fixed

- Bedrock `Converse` and `ConverseStream` request bodies are now byte-identical for identical requests: every JSON object key is sorted before signing, so tool schemas, replayed tool-use inputs and `additionalModelRequestFields` no longer change key order between calls and the prompt cache can hit (#12650).
