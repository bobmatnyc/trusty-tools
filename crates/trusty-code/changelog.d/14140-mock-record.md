Added

- `TCODE_MOCK_RECORD=<path>`: with a `TCODE_MOCK_LLM` mock selected, every model request (`chat` and `chat_stream`) appends one JSON line to `<path>`: the call number, the agent (`pm`, `coder` or `unknown`, read from the request's tools), the model, the tool names and every message's role, text, tool call id and tool-call names. Tool results and `session.send` steers are in it. A write error is logged and never fails the call; unset or empty writes nothing, and a live model is never recorded. (#14140)
- `TCODE_MOCK_LLM=echo-edit`: the PM delegates to `python-engineer`, whose one `bash` call appends `tc-mock-edit` to `tc_mock_edit.txt` in the project and then sleeps 10 s, so the patch is non-empty and a `session.send` in that window is in the PM's next request. (#14140)
