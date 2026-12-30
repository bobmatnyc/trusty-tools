Added
- The assistants reach Bedrock through an IAM Identity Center (SSO) sign-in,
  with no long-lived key. A new `[aws_signin]` section of the assistants'
  `config.toml` names the isolated AWS config and credentials files (both
  required, so a key file beside the config is never read) and the profile. At start,
  ta refuses a Bedrock engine whose profile resolves outside that file, ends at
  anything but an `sso-session`, meets a static key, or would read the owner's
  SSO token cache; the token cache must sit under an isolated, 0700 HOME, with
  0600 files.
- ta refreshes the SSO token before the SDK would, one refresh for every
  assistant. A lapsed sign-in is its own state, "AWS sign-in needed"
  (`AskError::SignInNeeded`), decided before any model call and never retried.
- One shared approval flow per lapse: by `self_start` (`off`, `notify`, or the
  default `start-device-code`), an assistant only reports, sends one notice,
  or starts the one device-code sign-in the owner approves. `session_hours`
  (default 7 days) is the expected sign-in length, used only for a startup
  warning and an "expires soon" notice. `ta aws-sign-in status|start` shows
  the state and a pending code, or starts a sign-in by hand.
- `scripts/sandbox_assistants_ask.sh --aws-sso PROFILE [--aws-sso-cache FILE]`
  runs an ask on the SSO sign-in with an owner-only sandbox HOME and its own
  token cache; `scripts/sandbox_sso_expiry_check.sh` checks a lapsed sign-in
  end to end: "AWS sign-in needed", one notice, no model call.
- Key mode (`key_profile`, `sso_profile`, `models` in `[aws_signin]`): Bedrock
  inference signs with one dedicated chain, a `role_arn` profile over a source
  profile whose static key may sit only in that profile of the isolated
  credentials file (0600 in a 0700 directory, checked before it is read; key
  values are never kept or logged). A static key anywhere else is still
  refused, and a Bedrock model outside `models` is refused before any call.
  The SSO sign-in runs beside it, checked in the background, so a lapsed
  sign-in never stops inference. `--aws-key-profile NAME` in
  `scripts/sandbox_assistants_ask.sh` admits that one key section.
