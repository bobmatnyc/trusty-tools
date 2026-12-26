Fixed

- Killing `trusty-markdown` or `trusty-markdown mcp`, with SIGKILL included, no longer leaves a stuck converter worker running: the worker exits within about half a second of its host dying, on macOS, Linux and other Unix targets. It needs the matching `trusty-summarizer-convert` (#13950)
