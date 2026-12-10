Added

- `setup --scopes readonly-calendar` (and `add_account` `scopes: "readonly-calendar"`) requests the five `readonly` scopes plus `calendar.readonly`. The granted-scope check refuses a grant that lacks any of the six or carries any other scope, and stores nothing. On such a profile `query_free_busy` and the `list` action of `manage_events` and `manage_calendars` run; write tools stay refused. `--scopes readonly` is unchanged ([#13118](https://github.com/bobmatnyc/trusty-tools/issues/13118), refs [#12453](https://github.com/bobmatnyc/trusty-tools/issues/12453)).
