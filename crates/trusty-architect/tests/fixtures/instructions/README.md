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

## Open cases (#14222)

`goldens.json` was recorded from an export of architect `7ed7c2638c`, which
holds the script's `57cb71a473` and `ed5ef9b910`.
`../open_cases/14222-instructions.txt` lists each generator step that has no
recording; `cargo test` prints each as `NOT RECORDED`, and the list is empty.
A step added to `gen_goldens.py` before a run of it is listed there until the
command below records it; then delete its line (a test fails until then) and
raise the pinned count of compared steps in `tests/instructions_parity.rs`.

## Regenerate

From this directory, with CPython 3.14 and the Architect checkout:

    python3 -I gen_goldens.py --scrub-pattern <regex> <architect checkout>

`<regex>` matches the owner name the scripts hard-code; the generator
replaces it with `Pat`. You can set `ARCHITECT_GOLDENS_SCRUB_PATTERN`
instead of passing the flag. The name is not stored in this repository, so
the generator exits with status 2 when neither is set: a run without the
pattern would write the real name into `goldens.json`.

It imports `scripts/instructions.py` (which imports the other three scripts,
`dashboard_store.py` and `dashboard_schema.py`) and only reads the checkout.
It pins the clock (`instructions_verify.now_iso`), the checkout path
(`instructions_verify.REPO`), the schema folder and the tm project registry
(`instructions.Ctx._registered`), and sets the environment the scripts read.
