# Instructions port goldens (#12283)

Goldens for `tests/instructions_parity.rs` and the vectors test in
`src/instructions/tests.rs`.

- `goldens.json`: a synthetic world (`initial`: a dashboard store, a
  transcript, an MCP inbox, an IL state file, two ADR folders, the
  instructions schema), the steps run on it (`steps`: each command line with
  its stdout, stderr and exit code, plus the page clicks written as store
  files, a transcript removed and restored, and the pass hook's line), the
  files left at the end (`final`), and citation-rule vectors (`vectors`).
  Written by `gen_goldens.py`; never edit it by hand and never regenerate it
  from the Rust.

Every name, id, quote and path in the world is made up. The generator runs in
a temporary folder and records it as `<W>` (and its transcript folder name as
`{PROJ}`). The scripts write the owner's name into some of their own
sentences; the generator records it as `Pat`, and the Rust test runs with
owner `Pat`. The schema's descriptions get the same treatment.

## Regenerate

From this directory, with CPython 3.14 and the Architect checkout:

    python3 -I gen_goldens.py <architect checkout>

It imports `scripts/instructions.py` (which imports the other three scripts,
`dashboard_store.py` and `dashboard_schema.py`) and only reads the checkout.
It pins the clock (`instructions_verify.now_iso`), the checkout path
(`instructions_verify.REPO`), the schema folder and the tm project registry
(`instructions.Ctx._registered`), and sets the environment the scripts read.
