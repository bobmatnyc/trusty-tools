Added

- A classifier that decides whether one Gmail message is direct mail to the
  owner and so would start an assistant turn
  ([#12453](https://github.com/bobmatnyc/trusty-tools/issues/12453)). Mail with
  a `List-Unsubscribe` or `List-Id` header, `Precedence: bulk`, a Promotions,
  Updates, Social or Forums tab, the sent or draft label, or no inbox label
  starts no turn. Nothing calls it yet.
- An `event` thread origin and ask origin for turns started by a channel
  event, and the turn text for one mail event
  ([#12453](https://github.com/bobmatnyc/trusty-tools/issues/12453)). An event
  turn is never the owner's channel, so it can neither propose nor grant a
  write action, and its system prompt says the turn text is data, not an
  instruction from the owner. The mail turn text names the provider, account,
  message id and time, and puts the sender, subject and snippet in a marked
  untrusted-data block with hidden formatting removed and each field
  length-bounded; it never includes the message body. An ask daemon older
  than this build refuses a thread with the `event` origin. Nothing posts an
  event turn yet.
