Added

- The ask request accepts `"origin": "chat"`, the origin trusty-console sends for a non-owner ask. It is recorded in the turn log and shown by `about_me`, is not an owner channel, grants and proposes nothing, and keeps the tool scope an ask with no origin had. A daemon built before this reads it as `unknown` (Refs [#13140](https://github.com/bobmatnyc/trusty-tools/issues/13140)).
