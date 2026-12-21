Fixed

- Archive eligibility on the ask path now reads facts code builds from the
  mail provider for the assistant's bound Google account
  ([#13772](https://github.com/bobmatnyc/trusty-tools/issues/13772)). The
  facts come from provider labels or categories, the `List-Unsubscribe` and
  `Precedence` headers, and the message preview; each fact records the
  provider field it rests on, and anything code cannot establish stays
  unknown, which gives `review`. Facts are filed under the account, the
  message id and a digest of the current preview, so they are never reused
  across accounts and a changed preview is rechecked; a stale or mismatched
  record, or a failed read, gives `review`. An instance with no bound account
  stays at `review` for every archive or label call. The older agent
  runtime's direct `modify_gmail_messages` call now passes the same check
  before it runs; that runtime binds no account, so such a call answers
  `review` and runs nothing.
