Security

- Reads of the assistant configuration under `/api/console/assistants` (project folder, search indexes, skills, sign-ins, profile, owner projects) apply the same owner rule as writes. On the tailnet listener they need the configured owner's login. On loopback they need the console's own `Origin`, or `X-TA-Console-Read: 1` from a console page. A refused read is a `403` and runs no `ta` ([#14320](https://github.com/bobmatnyc/trusty-tools/issues/14320)).
- A Mac app build older than this change sends neither on a settings read, so its settings panes show no access until the app is updated. Update the app before the console; the new app works with an older console.
