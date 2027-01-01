Added

- `setup --scopes personal` (and `add_account` `scopes: "personal"`) requests the full default scope set without `gmail.settings.basic`. The list is derived from `OAUTH_SCOPES`, needs its own `--profile`, and a grant that adds or drops a scope, or names none, stores nothing. `setup --dry-run` prints the profile and the exact scopes and exits with no browser, network call or write; `setup --help` lists every preset's scopes ([#14744](https://github.com/bobmatnyc/trusty-tools/issues/14744)).
