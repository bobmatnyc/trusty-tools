Fixed

- Broker: a session still closes a tab it opened after the extension's worker restarts (Chrome stopping and waking an idle MV3 worker). The broker now links an opened tab to the browser incarnation, which a worker restart keeps and a browser restart replaces, instead of the worker connection, so `browser_close_tab` no longer refuses the agent's own tab ([#13361](https://github.com/bobmatnyc/trusty-tools/issues/13361))
