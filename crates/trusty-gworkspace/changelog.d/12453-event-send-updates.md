Added

- `manage_events` `update` takes an optional `send_updates` whose only
  accepted value is `none`, sent as `sendUpdates=none`, so a caller can ask
  Google to notify nobody. Without it the request is unchanged; any other
  value is refused before a request is sent (Refs #12453).
