Added

- A classifier that decides whether one Gmail message is direct mail to the
  owner and so would start an assistant turn
  ([#12453](https://github.com/bobmatnyc/trusty-tools/issues/12453)). Mail with
  a `List-Unsubscribe` or `List-Id` header, `Precedence: bulk`, a Promotions,
  Updates, Social or Forums tab, the sent or draft label, or no inbox label
  starts no turn. Nothing calls it yet.
