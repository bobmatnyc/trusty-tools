Added

- `ta okg import-contacts state|preview|apply|undo` adds the contacts of this Mac to the people of the one assistant whose `config.toml` has `[okg.contacts]`. The contacts come as JSON on stdin; the answer is counts only, `apply` needs the seal of a preview, and `undo` takes one run back. The CTO Assistant is always refused ([#14462](https://github.com/bobmatnyc/trusty-tools/issues/14462)).
