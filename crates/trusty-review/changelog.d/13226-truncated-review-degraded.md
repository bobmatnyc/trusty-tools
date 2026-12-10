Fixed
- A reviewer reply cut at the output-token ceiling now returns a named partial result instead of an empty `no_reviewer_output`: status `degraded`, verdict `UNKNOWN`, `verdict_status` `parse_failed`, and the error `partial: truncated at token ceiling (n/m), 0 findings parsed`. The CLI still exits non-zero (#13226).
- The reviewer call now honors `[models.reviewer].max_tokens` when it is set; unset, the per-model default (4096, or 8192 for Gemini) stays (#13226).
