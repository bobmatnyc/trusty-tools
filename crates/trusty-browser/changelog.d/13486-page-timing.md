Added

- `page_timing` reports a leased page's navigation, paint, largest contentful paint, interaction and layout-shift timings as one read-only `agent.sock` op and MCP tool; settings are data only, focus emulation for a hidden tab is opt-in (`focus_emulation`, default off) and is restored on every exit path, a background-loaded tab reports `background_load` with no largest contentful paint, and the result carries origin plus path and element tag names only ([#13486](https://github.com/bobmatnyc/trusty-tools/issues/13486))
