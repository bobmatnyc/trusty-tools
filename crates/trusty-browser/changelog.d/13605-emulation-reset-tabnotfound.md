Fixed

- An emulation reset answered `TabNotFound` now drops the closed tab's record instead of retrying it every second; other refused resets retry with a backoff capped at 60 s and log only their first failure (closes [#13605](https://github.com/bobmatnyc/trusty-tools/issues/13605))
