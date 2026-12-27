Security

- Reads of the assistant configuration, the turn history and the handoffs apply the same owner rule as writes. A refused read is a `403` and returns no data ([#14320](https://github.com/bobmatnyc/trusty-tools/issues/14320)).
- Update the Mac app before the console: an older app build shows no access in its settings panes. The new app works with an older console.
