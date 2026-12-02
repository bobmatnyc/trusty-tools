# W3d3 parity fixtures (#12471)

Each `<name>.json` is printed by `gen_<name>.py`, which runs the Python script on synthetic inputs.
No generator reads a private path; the script source is named on the command line.

| Golden | Generator | Script source | Test |
|---|---|---|---|
| `block.json` | `gen_block.py` | `python/trusty-architect/scripts` | `tests/tasks_w3d3_block.rs` |

Regenerate one: `python3 -I -B gen_<name>.py <scripts dir> > <name>.json`.
