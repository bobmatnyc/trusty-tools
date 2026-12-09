Fixed

- An ask turn that holds `memory_recall` (its trusty-memory server loaded the tool) is now told that facts the owner gave it earlier live in its memory palace, and to recall them before `okg_search` or before saying it does not know; the prompt names no MCP tool the turn's MCP set did not load ([#12453](https://github.com/bobmatnyc/trusty-tools/issues/12453))
