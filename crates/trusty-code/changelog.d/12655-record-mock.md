Added

- `TCODE_MOCK_LLM=record`, a test mock that answers like `echo` and appends one line per model request to the file named by `TCODE_MOCK_LLM_RECORD_LOG`: `{"ts_ms":<epoch ms>,"call":<n>,"tools":[<tool names>]}`. Live checks use it to see when each request is made and which tools it lists (#12655).
