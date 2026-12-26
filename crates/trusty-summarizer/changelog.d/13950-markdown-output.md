Added

- Opt-in Markdown output from the converter worker: a request with `output: markdown` gets Xberg 1.3.10's Markdown renderer and a `markdown` answer; `WorkerConverter::with_output` asks for it. Plain stays the default, and a plain request line is byte-identical to before. A worker that answers plain text to a Markdown request fails the file with a protocol error (#13950)
