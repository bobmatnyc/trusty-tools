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
  An approved archive or label proposal now records the account and each
  message's preview digest it was checked against; just before the approved
  call runs, code reads each message again as that account, and a changed
  digest, another account or a failed read runs nothing and answers `review`
  with the reason.
  "No action" and "no important information" now also need positive
  evidence of routine content: a routine-marketing phrase such as `% off`
  or `sale` in the subject and in the body, with no action or important
  phrase in either. The promotions category and bulk headers alone no
  longer make a message eligible; such a message answers `review`.
