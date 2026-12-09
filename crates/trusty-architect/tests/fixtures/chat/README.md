# Chat parity fixtures (W1c)

`goldens.json` holds the Architect `chat_*.py` scripts' answers on synthetic
input, read by `tests/chat_parity.rs`. No daemon, network, real chat or owner
text is involved; every input is written inside `gen_goldens.py`.

Regenerate from the repository root, pointing at the Architect checkout's
`scripts/` directory (read only):

```bash
python3 -I crates/trusty-architect/tests/fixtures/chat/gen_goldens.py --scrub-pattern <regex> <architect>/scripts
```

`<regex>` matches the owner name the scripts hard-code; the generator replaces
every whole-word match, in any case, with `Owner` (`owner` for a lower-case
match). You can set `ARCHITECT_GOLDENS_SCRUB_PATTERN` instead of passing the
flag. The name is not stored in this repository, so the generator exits with
status 2 when neither is set. The parity test passes `Owner` as the owner name.

The generator pins three seams the Rust test mirrors: the clock
(2026-01-02T03:04:05Z), one random byte counter from 0x10 (rejection at 238 for
`secrets.choice`), and an identity `chat_activity.redact`. Paths under the
temporary chat dir are written as `<D>`.

`gen_ucat.py` regenerates `src/chat/ucat.rs` (Unicode Cf and Cn ranges):

```bash
python3 -I crates/trusty-architect/tests/fixtures/chat/gen_ucat.py
```
