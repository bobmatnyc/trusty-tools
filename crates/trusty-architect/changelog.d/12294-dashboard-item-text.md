Fixed
- `trusty-architect-dashboard-db` refuses a decision, blocker or action with no `title` or with neither `summary` nor `detail` on `create`, `set`, `update` and `batch`, as the Architect's Python at b06f75973c does. An `update` checks only the fields it writes, so an old untitled item can still be closed. `validate` warns `open item has no title` for each open one (#12294).
