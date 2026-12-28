Fixed

- A search whose `path_prefix` names one Markdown, TOML, YAML or XML file again returns that file's named chunks (headings, tables, top-level keys, elements). The path filter took their ids for outdated ones on every index past the chunk-id migration. No reindex is needed. Removing such a file also deletes vectors it left orphaned ([#14263](https://github.com/bobmatnyc/trusty-tools/issues/14263))
