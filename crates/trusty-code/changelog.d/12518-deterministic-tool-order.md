Fixed

- `tcode` now sends its tool list sorted by tool name on every request, so a provider prompt cache can read the cached prefix. The tool registry iterated a `HashMap` whose order differs per registry instance, so two requests in one session carried their tools in a different order and never read the cache (#12518).
