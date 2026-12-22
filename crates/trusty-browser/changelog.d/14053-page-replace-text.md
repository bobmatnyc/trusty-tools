Added

- New MCP tool `page_replace_text` replaces one named range of text inside a rich-text editor in one edit, and keeps links, formatting and adjacent content. `occurrence` chooses among several matches. A range that would remove a link the text does not go into is refused as `LinkInRange`. It compares the editor with the expected result and returns `TextDamaged` with the content before and after when anything else changed. Reload the extension to use it (#14053)
