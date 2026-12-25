Changed

- `fastembed` and `ureq` are now optional, behind the default-on `embed` and `openai` features. The CLI and every default build are unchanged; a library consumer that needs only conversion (trusty-markdown) sets `default-features = false` and links neither ONNX Runtime nor an HTTP client. Without `embed` the `extractive`, `local` and `type = "embedding"` backends are not registered; without `openai` the `type = "openai"` backend is not (#13964)
