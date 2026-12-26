Security

- The offline replay harness runs only on a model proven local: `ReplayHarness::new` takes a loopback Ollama endpoint instead of a model client, and refuses a tunnel, a proxy, a missing, unknown or second listener, a failed lookup, an Ollama cloud model, and a listener that changes during the run, with no fallback to another provider (refs [#14169](https://github.com/bobmatnyc/trusty-tools/issues/14169))
