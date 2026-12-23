Fixed

- `workspace_edit` proposals show the owner every character a Doc or Sheet
  write would make ([#12453](https://github.com/bobmatnyc/trusty-tools/issues/12453)).
  The proposal returned a display that cut each field at 2,000 characters,
  while the approval covered and the write sent the full payload. The
  proposal now returns the approval gate's own display of the full payload,
  for `append_doc`, `replace_doc` and `write_sheet`.
- Every `workspace_edit` read-back is checked against the file state read
  before the write ([#12453](https://github.com/bobmatnyc/trusty-tools/issues/12453)).
  A lost write was reported as `written_verified`, or as a read-back that
  shows the change, when the file already matched: an `append_doc` on a
  document that already ended with the text, a `replace_doc` on a document
  that already held the replacement text, and a `write_sheet` on cells that
  already held the values. A `write_sheet` on cells that already held the
  values is now `written_not_confirmed`, because the read-back cannot show it.
- A `workspace_edit` write whose file cannot be read before the write now
  writes nothing ([#12453](https://github.com/bobmatnyc/trusty-tools/issues/12453)).
  The file is read before the owner's permission is checked, so the
  permission is not used, and the answer says the file could not be read and
  nothing was written.
