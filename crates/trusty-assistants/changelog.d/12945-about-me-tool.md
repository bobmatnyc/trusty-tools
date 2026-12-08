Added

- `ta ask` registers a read-only `about_me` tool inside the registry gate: it reports the assistant's model and provider, build, registered tools by class, own palace, MCP connectors, limits, and this turn (assistant, thread, origin, request kind, client surface), capped at 4 KiB, with no environment value, key, absolute path or other instance id ([#12945](https://github.com/bobmatnyc/trusty-tools/issues/12945)).
- The ask daemon request takes an optional `client_surface`; it is display-only, printed by `about_me` alone, and an unknown value prints as `unknown` ([#12945](https://github.com/bobmatnyc/trusty-tools/issues/12945)).
- The ask system prompt tells the model to call `about_me` for its model, tools, limits or palace instead of guessing ([#12945](https://github.com/bobmatnyc/trusty-tools/issues/12945)).
