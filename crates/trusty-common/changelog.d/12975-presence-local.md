Added

- `presence_local` module (feature `presence-local`, off by default): the local presence check moved from trusty-mpm — the `Authenticator` trait, `PresenceOutcome`, `LocalAuthenticator` (Touch ID or the login password through macOS LocalAuthentication, refused over SSH, 120-second prompt timeout) and `headless_reason`. `objc2` and `block2` are optional macOS-only dependencies of the feature; off macOS the authenticator answers `Unavailable` as before (Refs [#12975](https://github.com/bobmatnyc/trusty-tools/issues/12975))
