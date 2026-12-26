Fixed
- `ta settings projects set` gives the owner project list a new revision on every write. Before, two writes within one second that cancel out, such as `hide` then `show`, returned the list to its earlier revision, so a write holding that revision was accepted instead of refused as `stale_revision`. `owner-projects.json` gains a random `write_id`; a file without one still loads (#14120).
