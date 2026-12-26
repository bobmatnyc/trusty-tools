Fixed

- An unknown `TCODE_MOCK_LLM` value (a typo, a mode this tcode does not know, or whitespace) is now an error that names the value and the known modes, and tcode builds no client. It used to fall through to the real provider client, so a stale tcode that did not know a new mode made a live Bedrock call. Unset or empty still takes the normal provider path.
