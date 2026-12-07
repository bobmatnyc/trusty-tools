Changed

- The tcode PM card runs on Opus 5.5 on Bedrock (`bedrock/us.anthropic.claude-opus-5-5`) and no longer pins `max_tokens: 8192`, so PM turns get the 16384 Bedrock default. `--pm-model`, `TCODE_PM_MODEL` and a project `pm.md` still override the model (#12707).
