# Per-turn hook goldens (#12291 W3c-1)

Goldens for `tests/hooks_parity.rs`, the parity test of `src/hooks/`.

- `gen.py` runs `dash-footer-stop.py` and `ilio-start.py` from the W3c
  baseline `703709e56f` (one baseline for both W3c slices, in `FREEZES`;
  re-recorded from the P3 freeze `2088d57a4b` with identical cases) as
  subprocesses on synthetic worlds, and writes `golden.json`: per case the
  stdin, the transcript, the store files, the environment, stdout and the exit
  code.
- Placeholders: `<W>` is the world directory, `<REPO>` the frozen checkout,
  `<CHAT>` the owner chat prefix without its trailing space. `gen.py` reads the
  prefix from the frozen script, so no owner name is written here; the Rust
  test substitutes a synthetic one.
- `transcript-bad-utf8` writes its transcript as bytes (an invalid UTF-8 line);
  `golden.json` records it as `null` and the Rust test writes the same bytes.

Regenerate: `python3 -I gen.py <architect checkout> 703709e56f > golden.json`.

## W3c-2 (#12291): `ilio-stop.py`, `pending_hook_dedupe.py`

Goldens for `tests/hooks_w3c2_parity.rs`.

- `gen_w3c2.py` runs `ilio-stop.py`'s `main()` and the functions of
  `pending_hook_dedupe.py` in process at the Architect checkout commit
  `703709e56f`, the W3c baseline (the P3 freeze predates the shared
  `NON_OWNER` and the current `owner_prompt`). `ilio.apply_block` and the
  sibling modules `build_output` reads are fakes each case describes, and the
  clock is fixed, so nothing live is read or written.
- Placeholders: `<W>` is the world directory; `<OWNER>` the owner's name in
  the reminders line, read from the script, never written here.
- Ids are synthetic `aq-` ids.

Regenerate: `python3 -I gen_w3c2.py <architect checkout> 703709e56f > golden_w3c2.json`.
