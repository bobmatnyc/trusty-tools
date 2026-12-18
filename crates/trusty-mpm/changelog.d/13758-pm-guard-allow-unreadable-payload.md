Changed
- In a PM or agent session, `tm hook --pm-guard` now lets a tool call run when it cannot read its stdin payload (empty, unreadable, truncated or not a JSON object, GP-001) and writes one stderr line naming the reason, instead of denying the call; the Architect's session still refuses that input ([#13758](https://github.com/bobmatnyc/trusty-tools/issues/13758))
