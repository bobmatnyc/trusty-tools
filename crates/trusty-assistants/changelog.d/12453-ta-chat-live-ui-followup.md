Added
- Web chat prototype: while a turn runs, Send shows a spinner labelled "Sending message" until the server takes the turn, then "Receiving reply" (#12453).
- Web chat prototype: a reply's copy, branch and clip row stays hidden until the reply is hovered or holds keyboard focus; each reply is focusable (#12453).
- Web chat prototype: a reply's work fold shows only once a tool step or a delegation runs, and its line carries the counts, for example "2 tool calls · 1 delegation"; a reply with neither has no fold (#12453).
- Web chat prototype: a tool step shows its own name when its stream event or saved step names one (else "Tool step N"), and `delegation` and `handoff` stream events and saved steps show as "Delegated to <target> · <task>" steps (#12453).
