Fixed

- `palace reclaim` no longer selects trusty-code turns. It chose them by their prompt text (for example "say hi"), and a user's own turn is saved in the same shape. `palace reclaim --apply` reports a `fixture_drawer` item on an older reviewed list and does not touch it (Refs #14285).
- The drawer removal step of `palace reclaim --apply` never deletes a complete export. After an error it reads the store back, and the printed report and the trash manifest say whether the drawer is removed, still there or unknown, and where the export is. Before, an error after the removal deleted the only copy (Refs #14285).
- The drawer removal step exports the parts of a split memory too, each to `<part id>.json` beside the export of the head, before it asks for the removal. Before, it exported the head only, and the daemon removed all parts. If a part cannot be read, nothing is removed (Refs #14285).
