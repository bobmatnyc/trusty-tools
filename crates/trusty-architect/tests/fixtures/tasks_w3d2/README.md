# W3d2 parity fixtures (#12293)

Each `<name>.json` is printed by `gen_<name>.py`, which runs the Python script on synthetic inputs.
Rig values the scripts hard-code (session names, the owner's label, the gate host's name) are replaced
with synthetic ones in the generator and in the Rust test.

| Golden | Generator | Script source | Test |
|---|---|---|---|
| `driver.json` | `gen_driver.py` | Architect `scripts/` at freeze `052219389e` | `tests/tasks_w3d2.rs` |
| `goals.json` | `gen_goals.py` | Architect `scripts/` | `tests/tasks_w3d2.rs` |
| `steer.json` | `gen_steer.py` | Architect `scripts/` | `tests/tasks_w3d2.rs` |
| `reconcile.json` | `gen_reconcile.py` | Architect `scripts/` | `tests/tasks_w3d2.rs` |
| `factory.json` | `gen_factory.py` | Architect `scripts/` | `tests/tasks_w3d2_factory.rs` |
| `tag.json` | `gen_tag.py` | Architect `scripts/` | `tests/tasks_w3d2_tag.rs` |
| `pulse.json` | `gen_pulse.py` | `python/trusty-architect/scripts` | `tests/tasks_w3d2_pulse.rs` |
| `build.json` | `gen_build.py` | Architect `scripts/` | `tests/tasks_w3d2_build.rs` |

Regenerate one: `python3 -I -B gen_<name>.py <scripts dir> > <name>.json`.
`driver.json` (#12294 C4b) exports the freeze itself and records it under `source`:
`python3 -I -B gen_driver.py <architect checkout> 052219389e > driver.json`.
