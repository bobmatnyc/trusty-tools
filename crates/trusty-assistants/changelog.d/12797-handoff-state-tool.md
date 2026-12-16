Added

- An owner's ask can read where a keyed handoff stands with the new
  read-only `handoff_status` tool
  ([#12797](https://github.com/bobmatnyc/trusty-tools/issues/12797)). Given a
  key, it reads the handoff and approvals ledgers and the target's live state,
  and returns the key, a plain state word and the result: the target's output
  once finished, `not finished` while pending, or `no handoff with that key`.
  No session id, socket path or token is shown. It proposes, dispatches and
  writes nothing, so asking twice changes nothing. Only full-scope (owner)
  turns are offered it; chat, event and unknown-origin turns are not.
