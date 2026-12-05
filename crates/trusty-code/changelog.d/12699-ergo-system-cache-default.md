Changed

- Amazon Ergo on Bedrock now gets one prompt-cache point by default, right after the system prompt, in `DailyDriver` runs. Cache points in history, after tool results and on the tool list stay stripped for Ergo, so the #12453 "Cache point cannot be inserted" rejection cannot return; a Bedrock rejection of the system cache point still retries the turn without cache points. An explicit `TCODE_CACHE_PLACEMENT` still replaces the default. Other provider + model pairs are sent the same requests as before (#12699).
