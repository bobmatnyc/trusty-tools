Fixed
- `ta ask` no longer marks a file it just saved with an approved `save_markdown` as missing: a citation of the saved `media/<kind>/<doc-id>.md` path, relative or absolute, keeps no "no file … exists" note. A cited path that was not saved this turn and is not in the knowledge base still gets the note (#12795).
