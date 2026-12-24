Fixed

- The Secrets page no longer shows a partial mirrored `set` as success. When the answer carries `backends`, it lists one line per store (`keychain: updated`, `onepassword: failed (locked)`), shows the mask only when every store confirmed, and otherwise shows a reconciliation-needed or failed state with no mask ([#14103](https://github.com/bobmatnyc/trusty-tools/issues/14103)).
