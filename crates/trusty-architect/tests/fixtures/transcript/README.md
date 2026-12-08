# Transcript reader goldens (#12277)

Goldens for `tests/transcript_parity.rs`, the parity test of `src/transcript/`.

- `basic.jsonl`, `bad_lines.jsonl`, `timestamps.jsonl`: synthetic Claude Code
  transcripts. Every name, id and text in them is made up. `bad_lines.jsonl`
  holds blank, non-JSON, non-object, truncated and invalid-UTF-8 lines, a CRLF
  line and a last line with no newline.
- `goldens.json`: what the Architect's Python readers make of them. Written by
  `gen_goldens.py`; never edit it by hand and never regenerate it from the Rust.

`gen_goldens.py` imports `chat_activity.py`, `chat_turns.py`, `task_tokens.py`
and `token_watch.py` from the Architect's `scripts/` directory and only reads
it. It frames each fixture with `chat_activity.Tail`, takes prompts from
`chat_turns.ConvTail`, timestamps from `token_watch.parse_ts` and
`task_tokens.epoch`, usage from `task_tokens.usage_counts`, and the line and
error counts from `token_watch.py`'s loop. The `tail` section covers a cut
start, an append that completes a half-written line, and a replaced file.

## Regenerate

From this directory, with CPython 3.14 and the Architect checkout's scripts:

    TZ=UTC python3 -I gen_goldens.py <architect checkout>/scripts

`TZ=UTC` is required: chat_activity.py and token_watch.py read a naive stamp
in the host's zone, the Rust reader (like task_tokens.py) reads it as UTC.
