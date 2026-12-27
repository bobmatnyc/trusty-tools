Added
- Route policy: a `result` message kind for a finished task's labeled result DM. It is carried on Slack only, and it is opt-in at the host ceiling: a channel whose `kinds` is unset keeps its earlier kinds, so a ceiling must list `result` and a route must name it before any result is sent ([#13316](https://github.com/bobmatnyc/trusty-tools/issues/13316))
