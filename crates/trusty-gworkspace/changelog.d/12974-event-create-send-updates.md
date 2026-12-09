Added

- `manage_events` `create` takes the same optional `send_updates` as `update`: only `none` is accepted, sent as `sendUpdates=none`, so a caller can insert an event without Google notifying anyone. Without it the request is unchanged ([#12974](https://github.com/bobmatnyc/trusty-tools/issues/12974)).
