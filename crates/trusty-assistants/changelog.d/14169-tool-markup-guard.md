Fixed
- Tool-call markup a local model writes as text (`<tool_call>`, `<function=...>`) is removed from the answer, which then says the step did not run, instead of reaching the owner verbatim (#14169).
