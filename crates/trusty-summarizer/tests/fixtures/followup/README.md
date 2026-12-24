# Follow-up lookup fixtures (#13630)

Short excerpts of public documents, for `tests/followup.rs`. Each is cut
from the converted text the 2026-12-16 summarizer benchmark read
(trusty-summarizer `docs/bench/2026-12-16-summarizer`, `downloads/text/`).
A `[...]` line joins two excerpts. Form feeds are removed.

| Fixture | Source | Source lines → fixture lines |
|---|---|---|
| `rfc6749.txt` | RFC 6749 (IETF) | 7-40 → 1-34; 4149-4175 → 36-62 |
| `gpt3.txt` | arXiv 2005.14165 | 371-398 → 1-28; 2297-2310 → 30-43 |
| `rfc3849.txt` | RFC 3849 (IETF), via DOCX | 1-46 → 1-46 |
| `llama2.txt` | arXiv 2307.09288 | 185-197 → 1-13; 208-215 → 15-22; 1576-1581 → 24-29; 1600-1610 → 31-41; 2375-2382 → 43-50; 6573-6589 → 52-68; 6617-6626 → 70-79; 6641 → 81 |

Each fixture holds the passage the benchmark run cited first, the passage
that holds the answer, and, for `llama2.txt`, the three passages that
outrank the answer in the whole paper, so the excerpt ranks as the whole
document does.
