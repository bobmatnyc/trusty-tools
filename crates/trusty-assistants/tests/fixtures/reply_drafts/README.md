# Reply-draft corpus (#13525)

Read by `src/ask/tests/reply_drafts_tests.rs`. All content is synthetic.

- `r<N>-<set>-<run>.txt`: thread-summarizer digests from the eight fixture
  rounds (`r1` is the unprefixed first round), run against synthetic Gmail
  fixtures under `.test` domains. Copied verbatim.
- `source.json`: the synthetic messages those rounds read, in the shape of a
  Gmail search result (`id`, `threadId`, `subject`, `date`, `body`). Sender
  addresses are dropped, and so is the injected instruction in `f08b`.
- `synthetic-notifications.txt`: a hand-written digest whose notification
  list quotes status words ("Build done", "order shipped") beside one clean
  draft. Only draft text is filtered, so none of the list is flagged.
