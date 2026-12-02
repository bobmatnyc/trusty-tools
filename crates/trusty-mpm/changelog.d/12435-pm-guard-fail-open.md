Changed
- The `tm hook --pm-guard` `PreToolUse` entry a PM or agent Claude Code session gets no longer sets `onFailure: "block"`: a guard that times out, crashes or cannot start lets the call through. A deny the guard prints still refuses. The Architect's exec-form entry keeps `onFailure: "block"`, and trusty-code sessions are unchanged (#12435).
