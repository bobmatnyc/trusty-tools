Fixed

- Archive and label proposals always go to the owner as `review` (or `keep`)
  in this release; no message content makes a message archive-eligible
  ([#13772](https://github.com/bobmatnyc/trusty-tools/issues/13772)). The
  ask path now builds message facts in code from what the mail provider
  returns for the assistant's bound Google account: provider labels or
  categories, the `List-Unsubscribe` and `Precedence` headers, the subject
  and the message preview. Each fact records the provider field it rests
  on. Code records only positive facts, an action asked of the owner or
  important information (from a label such as `IMPORTANT` or a phrase in the
  subject or body), which give `keep`; it never asserts "no action" or
  "nothing important", because the absence of a phrase proves neither, so
  every other message answers `review`. Facts are filed under the account,
  the message id and a digest of the current preview: they are never reused
  across accounts, a changed preview is rechecked, and a stale or mismatched
  record, or a failed read, gives `review`. A proposal records the account
  and digests it was checked against, and just before an approved archive
  or label call runs, code reads each message again; a changed message,
  another account or a failed read runs nothing and answers `review`. An
  instance with no bound account stays at `review`. The older agent
  runtime's direct `modify_gmail_messages` call now passes the same check
  before it runs and answers `review` without running.
