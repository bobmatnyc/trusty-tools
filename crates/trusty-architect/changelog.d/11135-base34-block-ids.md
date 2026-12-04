Changed
- `tasks::track::tag_block` takes base-34 ids in an `il` block (`<code>-<G|D|A|T>` and two digits from `0-9` and `a-z` without `o` and `l`), matching the seeded `task_tag.py`. A hex id is still accepted; an id holding `o` or `l` is refused, and the refusal now reads `<b34x2>` where it read `<hex2>`. The `block.json` recording is regenerated from the changed script (#11135).
