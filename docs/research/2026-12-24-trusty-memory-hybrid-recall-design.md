# Trusty Memory: find a memory by its issue number or exact name

**Status:** approved by the owner on 2026-12-25 on [#14206](https://github.com/bobmatnyc/trusty-tools/issues/14206): exact lookup first, shown against today's search before it ships, and turned on only with the owner's word; the text index is measured and stays off (epic [#14205](https://github.com/bobmatnyc/trusty-tools/issues/14205), bug [#14232](https://github.com/bobmatnyc/trusty-tools/issues/14232))
**Date:** 2026-12-24, revised after independent review
**Target:** Trusty Memory's own next version (1.2.0, section 10), when ready, for bug #14232; trusty-mpm 2.4.0 for epic #14205

## Page one: for the owner

**You asked us to compare today's search with a text index, and to ship the fix in 2.1.** We still measure both. We recommend a third, simpler method as the fix: exact lookup. Memory already holds its text in RAM, so exact lookup reads it directly and needs no index to build and maintain. We expect it to cost less. The test compares all three.

**The problem.** Ask Memory for "#5290" and it can miss memories that contain "#5290". In one live check, three memories held it and Memory returned one. Memory picks about 60 memories by meaning and looks for exact words only in those. The likely reason for the miss is that a number mentioned once in a long note does not get that far. We inferred this; we did not measure it. Today's text index would not help: it cannot add a memory to that list.

**What changes for you**

- Ask for an issue number or exact name, and you get a memory that contains it, from the store being searched, old status notes included. If that is all you ask, matches come first.
- If many memories match, the answer says how many it shows and the total.
- If none match, the answer says so. If part of the search failed, it says that instead.
- Replaced memories stay hidden, as today, but are counted.
- Questions with no number or exact name should give the same answers. The test checks this.
- Not covered: a plain number or a hyphenated name inside a sentence, lists such as "PRs 5290 and 5291", partial or misspelled names, and ordinary words.

**What it costs.** Nothing here is measured yet.

| | Exact lookup | Text index |
|---|---|---|
| Extra RAM (estimate) | almost none | about 25 MB per store, up to three stores loaded at once |
| Extra time per question | not measured; expected to be small | not measured; expected to be small |
| Extra upkeep | none | a file per store, and repairs when it falls behind |

**The main risk:** a memory that only mentions a number may rank above a better answer. The test includes such cases.

**Decisions for you**

| # | Decision | Options | We recommend |
|---|---|---|---|
| 1 | Which method fixes the bug? | A. Exact lookup. B. Text index. C. Both. | **A.** The text index is built and measured, but stays off. |
| 2 | May the fix ship before the text index results? | A. Yes, once you see exact lookup against today's search. B. No, wait for all results. | **A.** The fix does not need the index. You see that comparison afterwards. |
| 3 | When is exact lookup turned on? | A. In the release that carries it, if it passes the limits and you agree. B. Ship it off. | **A.** |
| 4 | When is the text index turned on? | A. Only if it clearly adds to exact lookup, and you say so. B. If it beats today's search. C. Never. | **A.** |
| 5 | What if part of a search fails? | A. Answer, and say what is missing. B. Refuse to answer. | **A.** |
| 6 | What do we test on? | A. Public text from this project. B. A copy of real memories. | **A.** Private memories stay out of the test. |
| 7 | Memory's next version? | A. 1.2.0. B. 1.1.4. | **A.** Our compatibility rule requires it. |

---

The rest is for engineers. Evidence with file and line is in [2026-12-24-trusty-memory-recall-path-evidence.md](2026-12-24-trusty-memory-recall-path-evidence.md), cited as E1 to E12. **The benchmark harness is built from sections 4 and 8 only.** Other sections point to them and do not repeat their numbers.

## 1. Rulings this design follows

- 2026-12-24, 17:26Z: test the compact index in Memory, and show recall quality and RAM use before enabling it.
- 2026-12-24, 20:36Z: benchmark vector-only against hybrid recall with compact BM25, for quality, latency and memory, "particularly for exact identifiers and issue numbers". Treat it as a bug and ship the fix in 2.1.

Exact lookup is not the method named in the second ruling. Both named methods are still measured. Decisions 1 and 2 ask the owner to accept the difference.

## 2. The three methods

| | Exact lookup | Compact BM25, text-only hits admitted | Shrink change `a846eca879` |
|---|---|---|---|
| Finds a drawer outside the vector top 60 | yes, for literals in section 4 | yes, for any word | **no** |
| Checks the whole name | yes | no; the tokenizer splits it (6.2) | no |
| Helps rare ordinary words | no | yes | no |
| Can be stale after a write | no, in the process that writes | yes: queue, repair, snapshot | yes |
| New state | none | index, text copy, snapshot, pending set | none |
| Extra RAM, checked palace | near zero (estimate) | 10 to 15 MB index plus 12 MB text (estimate, E8) | saves spare capacity only |
| Touches Trusty Search | no | no, separate type | **yes**, the shared type |

The shrink change does not fix this bug. Judge it for Trusty Search on its own.

## 3. How hits enter, score and stay

### 3.1 Order of steps

```
raw question -> literals (section 4) -> scan of all drawers --+
expanded question -> embedding -> vector top 60 --------------+-> admit -> score -> window
question -> text index, if on --------------------------------+
window -> rulings -> supersession -> demotion -> rulings floor
       -> min_score -> guarantee exact matches -> top_k -> size cap -> report counts
```

- Literals come from the **raw question**, before `expand_query` adds words such as `DashMap`.
- The scan runs on the blocking pool, beside the embedding call. It clones the `Arc` of the drawer table, so callers with only `&PalaceHandle` can use it too. It never runs on an async worker.
- All literals are matched in one pass. The scan stops at 500 ms and reports `failed`.

### 3.2 Rules that stay correct

| Rule | How |
|---|---|
| Palace | The scan reads the opened palace. The index is keyed by the resolved palace id. |
| Room and wing | `RoomGate::admits` runs on each drawer **before** any count or limit. The index filters before its cut. An unresolved scope admits nothing. |
| Expired | Skipped before any count, with `is_expired_at`. |
| Supersession | Looked up for **all** holders that could be guaranteed, plus the window. A replaced drawer is left out by default, never guaranteed, and counted as `superseded`. If only replaced holders exist, the answer says so. With `include_superseded`, they are returned after live holders. If the lookup times out, the existing `supersession_unverified` is set and the state is `partial`. |
| Demotion | The displayed score is demoted as today. The guarantee (3.4) does not depend on the score. |
| `min_score` | Ordinary hits: unchanged. Text-only hits have layer 4, which the floor already examines. Guaranteed exact matches are exempt, as identity and essential drawers are today. Each carries `exact_match`, so a caller can tell. The tool text must say this. |
| Rulings floor | Runs first. A guaranteed match does not push out a lifted ruling, except that one exact match for each literal always stays, up to `top_k`. |
| Size cap | The response cap drops rows without `exact_match` first. `shown` is counted after the cap. |

### 3.3 Score

One 0 to 1 scale, so `min_score` keeps its meaning.

- **Exact match:** `rank_score(true similarity, importance, 0.15 + 0.30)`. The 0.30 replaces the short-id boost and never adds to it. A drawer without a vector gets similarity 0, so it scores 0.45 before demotion.
- **True similarity** needs a new lookup by drawer id in the vector store.
- **Text index hit:** the rule in 3.5.
- **Warm-up:** the same, with similarity 0. This removes the unbounded BM25 scores there (E4).

Rejected: rank fusion for all hits, because it changes every score and breaks every caller's `min_score`; and BM25 scaled to 0 to 1, because its scale moves with the question.

### 3.4 The guarantee: an exact holder reaches the answer

This meets #14232 AC2, old status notes included. An aged Status note at similarity 0.16 would score about 0.24 after demotion and fall out. The score alone is not enough.

1. A question is **literal-only** if nothing is left after its literals and the filler words in section 4.5 are removed.
2. **Literal-only:** exact matches come first, by score, up to `top_k`. Each literal gets one place before any gets a second. Other hits fill the rest.
3. **Literal inside a longer question:** hits sort by score. If a literal's holders fell out, they replace the lowest hits without an exact match, at the end of the list. The places held for them are half of `top_k`, rounded up, or one for each literal if that is more, and never more than `top_k`. Each literal, common ones included, gets one place before any gets a second.
4. **Common literal** (section 4.4): no boost, and one place at the end if no holder is in the list.
5. If `top_k` is smaller than the number of literals, the first ones win and the rest are reported.
6. The answer gives `shown` and `found` for each literal: "10 shown of 350".

A question cannot get a match that is out of scope, expired, or replaced. Those are existing rules.

### 3.5 Hybrid score, fixed before the run

A low similarity must not sink a strong text hit. So a strong text hit gets the score of the vector hit with the same rank.

- Let `V[r]` be the score of the r-th vector hit, after today's boosts and before any merge. Past the end of the list, use its last score.
- A text hit is **strong** if it is in the text index's first 10 and holds at least one question token that at most 1% of the drawers in scope hold (at least 1 drawer).
- Strong hit at text rank r: `max(rank_score(own similarity, importance, today's boosts), V[r]) + 1 / (60 + r)`, with r from 1.
- Other text hits: `rank_score(own similarity, importance, today's boosts) + 1 / (60 + r)`.
- If the vector list is empty, `V[r]` is 0.45.
- All later steps apply. There is no exact boost or guarantee in arm H. That is what separates it from exact lookup.

The first text hit therefore ties or beats the first vector hit. The 1%, the 10 and the 60 are design values. **They are not changed after the first run.**

### 3.6 What each path uses

| Path | Exact lookup | Text index, when on |
|---|---|---|
| `memory_recall`, `memory_recall_deep`, chat | yes | yes |
| `memory_recall_all` | yes, each palace searched | only palaces whose index is loaded; others are reported. Loading each would push out the 3 that may stay. |
| Prompt hook | yes, with literals from the full prompt (5.2) | yes |
| Rulings from other palaces | yes; rulings only, inside the 500 ms limit | yes, same |
| Warm-up | yes | yes |
| trusty-mpm session and portfolio memory | yes, in the engine | **no**; they open the palace themselves |

**Open gap:** the text index cannot reach the last row in the first release. If it is ever turned on, move those callers to the daemon first. Exact lookup has no such gap.

For cross-palace recall, scans run on the blocking pool, at most 4 at a time. `found` is the sum over the palaces searched, with drawer ids counted once. A palace that was not searched makes the state `partial`.

---

## 4. LITERAL RULE (harness contract, version 1)

The matcher and the benchmark's answer key both follow this section. Matching ignores case. "Letter" and "digit" are Unicode classes.

### 4.1 Issue numbers

N is a run of digits, without leading zeros.

| Form | Rule | Examples |
|---|---|---|
| **Hash** | `#` then N, 1 to 7 digits. **Any character may come before `#`.** | `#5290`, `owner/repo#5290`, `PR#5290`, `(#5290)` |
| **Word** | A tracker word, then 1 to 3 separators, then N, 2 to 7 digits | `PR 5290`, `issue 5290`, `epic 5290`, `ticket 5290`, `bug 5290`, `GH-5290`, `pull/5290`, `issues/5290`, `EPIC_5290`, `pr:5290/state` |

- **Tracker words:** `issue`, `issues`, `pr`, `prs`, `pull`, `pulls`, `pull request`, `epic`, `ticket`, `bug`, `gh`. No letter directly before the word.
- **Separators:** space, tab, `#`, `:`, `-`, `_`, `/`.
- **Right boundary of N:** the next character is not a letter or digit, and not `.` or `,` followed by a digit. An apostrophe, `_`, `-` or `/` may follow. So `#5290's` and `pr-5290-fix` match; `#52901`, `#5290a` and `issue 5290.5` do not.
- Both forms mean the same number. A question in one form finds a memory in the other.
- The repository name is not compared. `a/x#5290` also finds `b/y#5290`.

**Plain number.** N alone, with none of the forms above, such as "5290 ms" or "merged 5290".

- In a question, a plain number of 3 to 7 digits is a literal **only if the question is literal-only**.
- In a memory, a plain number counts as a match only for such a question. Otherwise it is reported as `plain`, and gets no boost or place: "No memory in this store holds #5290. 4 hold the plain number 5290."
- **Reason:** most plain numbers are counts, sizes, times and years. For `2784` in the checked palace, five drawers hold the number and one has the `#` form. Boosting plain matches would lift unrelated text. Ignoring them would hide memories written that way. Counting them does neither, and the user can ask for the plain number alone.

### 4.2 Exact names, in a question

Remove issue numbers. Split on whitespace. Trim `( ) [ ] { } < > " ' , ; ! ?` and a final `.` or `:`. Then remove a final `'s` or `’s`. Drop a line suffix such as `:277`. A token is a name if it fits one row:

| Kind | Rule | Is a name | Is not |
|---|---|---|---|
| Underscore | parts joined by `_`, 3 or more letters in total | `fuse_bm25_into_recall`, `TRUSTY_BM25_DAEMON` | `a_1` |
| Path of parts | contains `::` between parts | `RoomGate::admits` | |
| Inner capital | a lowercase letter then a capital, or two capitals then two lowercase letters | `PalaceHandle`, `HNSWIndex`, `GitHub` | `PRs`, `IDs` |
| Letters and digits | 4 or more characters, starts with a letter, has a digit | `bm25` | `10th`, `e12` (today's short-id rule keeps it) |
| Hyphen with digit | parts joined by `-`, at least one letter and one digit | `x86-64`, `UTF-8` | `2026-12-24`, `read-only` |
| Version | `v` and at least one dot, or two dots; an optional suffix | `v1.1.3`, `1.1.3-rc1`, `v2.1` | `1.5` |
| Hexadecimal id | 7 to 40 characters 0-9 and a-f, with a letter and a digit; or a UUID | `620d0e4ee3` | `5290123` |
| File or path | a stem of 2 or more characters, `.`, then 1 to 10 lowercase letters or digits that start with a letter; folders allowed | `candidates.rs`, `tools/bm25.rs` | `e.g.` |
| In backticks | one token of 3 or more characters | `` `trusty-memory` `` | |
| Hyphenated, alone | the question is only this token | `trusty-memory` | the same inside a sentence |

At most 8 literals per question, in order, without duplicates. The answer lists any that were skipped and the state is `partial`.

### 4.3 Exact names, in a memory

- The whole name must appear, with no letter, digit or `_` directly before or after it. `fuse_bm25_into_recall_v2` and `PalaceHandleRef` do not match the shorter names.
- **Hyphen, version and file kinds:** a `-` directly before or after also blocks the match. For a version, `.` and a digit after it blocks as well. The leading `v` is optional on both sides.
- **Hexadecimal id:** more hexadecimal characters may follow, so a short hash finds the full one. The reverse is not covered.

**Where a match can be:** the content, the tags, or the `fact_key`. `creator:*` and `superseded-by:*` tags are not searched. `exact_match` says where it was found, because the caller may not see a `fact_key`.

### 4.4 Rarity rule

- `limit = max(3, min(20, floor(live drawers in scope / 500)))`.
- A **name**, or a number of 1 or 2 digits, is **rare** if it has at most `limit` holders in scope. Otherwise it is **common**.
- A number of 3 or more digits is never common.
- In a literal-only question, no literal is common.
- Rare: boost and guarantee. Common: no boost, one place at the end (3.4).

This keeps "How does GitHub sign-in work?" from lifting every memory that says GitHub. The count uses all holders in scope, not only the vector candidates. In a small palace a common name can still have 3 or fewer holders. The benchmark has a set for this.

### 4.5 Filler words

Case ignored: `a about all any are did do does find for give in is it me memories memory mention mentions of on or recall related say says search show that the to was what what's when where which who why`, and the tracker words.

### 4.6 Test vectors

| Question | Memory text | Result |
|---|---|---|
| `#5290` | `see owner/repo#5290.` | exact |
| `epic 5290` | `#5290's follow-up` | exact |
| `#5290` | a drawer with only `fact_key` `pr:5290/state` | exact, in `fact_key` |
| `#5290` | `took 5290 ms` | plain, not exact |
| `5290` | `took 5290 ms` | exact; the user typed only the number |
| `#5290` | `#52901`, `#529`, `#5291` | none |
| `it took 5290 ms` | any | no literal |
| `fuse_bm25_into_recall` | `fuse the bm25 list into recall` | none |
| `v1.1.3` | `1.1.3`, `v1.1.3,` | exact |
| `v1.1.3` | `v1.1.30`, `1.1.3-rc1` | none |
| `620d0e4ee3` | the full 40-character hash | exact |
| `is this read-only?` | any | no literal |
| `PRs 5290 and 5291` | any | literal 5290 only; 5291 is not covered |
| `what does PalaceHandle's open do?` | `PalaceHandle opens the store` | exact |

---

## 5. Failures must be visible

### 5.1 The response field

Additive under ADR-0066, on every recall answer:

```json
"text_search": {
  "state": "ok | partial | failed",
  "reasons": [],
  "exact": [{ "literal": "#5290", "found": 3, "shown": 3, "superseded": 0, "plain": 1, "common": false }],
  "skipped": [],
  "index": { "state": "off | ready | behind | building | failed", "missing": 0 },
  "note": "3 shown of 3 that hold #5290."
}
```

| State | When |
|---|---|
| `ok` | Every live drawer in scope was checked. An index that is `off` is still `ok`. |
| `partial` | Some drawers could not be read (`drawer_load_degraded`); a similarity or supersession lookup failed; a literal was skipped; a palace was not searched; the index is `behind`, `building` or `failed`; or the vector search is still warming up. |
| `failed` | The scan did not finish. `found` is null, never 0. The other results are still returned. |

- "No memory in this store holds #5290" is printed **only** for `ok` with `found` 0 and `superseded` 0. For a scoped search it says "in this room" or "in this wing", and for cross-palace recall "in the N stores searched". With `superseded` above 0 it says: "The only memory that holds #5290 was replaced." For more than one: "All N memories that hold #5290 were replaced." For `partial`: "No match found, but some memories could not be checked." `found` counts the searched store. A match in a ruling from another store is named apart.
- The daemon writes `note`, so every surface shows the same sentence. `reasons` are fixed codes. Paths and error text go to the log only.
- `memory.health` and doctor report the index state, the unreadable-drawer flag, and the loaded model and precision.

### 5.2 How the user sees it, path by path

| Path | Today | Change |
|---|---|---|
| **MCP** `memory_recall`, `memory_recall_deep` | object with `results` | Add `text_search`. The model reads `note`. |
| **Command line** | prints the results | Prints `note` as the last line when the question has a literal or the state is not `ok`. `--json` carries the field. |
| **Chat tool** `recall_memories` | a bare list, or an error object | Returns an object with `results` and `text_search`. It is not in the MCP contract. Check for other readers at build. |
| **Chat context** | one line per hit, and one line if recall fails | Adds `note` as one more line under the same conditions as the command line. |
| **Prompt hook** | keeps only `results`; an error or timeout gives an empty list and no message; the prompt is shortened before it is sent; a memory is cut to 220 characters | See below. |
| **Cross-palace** | object with coverage | Add `text_search`, summed over the palaces searched, with one state per palace that is not `ok`. The note says "in the N stores searched". |
| **trusty-mpm session memory** (chat and delegation) | a list of hits; errors go to the log or are dropped | Calls a new engine function that returns hits and the report. Adds `note` to its memory block. An error becomes one line in that block. |
| **trusty-mpm portfolio memory** | a list; no production caller was found | Uses the same new function. |
| **Trusty Assistants** | calls `memory_recall` | Passes `note` to the assistant with the results. |

The engine's existing public functions return a plain list and are frozen in 1.x. They get the exact matches and the guarantee, but cannot carry the state. They log it. Both trusty-mpm callers move to the new function in the same change. Any other user of the old functions sees no state.

**Prompt hook, in detail**

1. It extracts literals from the **full** prompt, with the same code, and sends them in a new optional `literals` param on `memory_recall`. Otherwise shortening could remove the number.
2. Its 0.35 floor keeps rows with `exact_match`.
3. The preview of an exact match is cut around the match, so the number is visible.
4. It adds one line with `note` when there is a literal or the state is not `ok`. After an error or timeout it adds "Memory search did not answer this turn." This line comes before the memories, so the size limit cannot cut it.
5. Its tag filter and project filter still apply. If they remove an exact match, the line says how many were held back.
6. The 8-literal limit applies. Pasted logs often have more. The line then says that some were not looked up.

## 6. The compact index

### 6.1 A separate type

`CompactBm25Index` sits beside `BM25Index` in trusty-common. Only Trusty Memory selects it. `BM25Index`, `tokenize()`, k1 1.5, b 0.75 and the tie order (score, then id) do not change. Trusty Search needs no notice beyond that statement. Starting point: the prototype `c1.rs` (E8).

Acceptance: over one random sequence of adds, updates and deletes, both types return the same ids and the same score bits.

### 6.2 The tokenizer and exact names

`#5290` becomes `5290`, which works, but cannot be told from "5290 ms". `fuse_bm25_into_recall` becomes six common parts. Hashes and versions fall apart too. Memory solves this with exact lookup. The shared tokenizer stays as it is. Text in tags and `fact_key` is not in the index today, and this design does not add it.

### 6.3 Each way it could miss silently

| Cause | Today | Design |
|---|---|---|
| **Delete or update without the exact old text** | not needed; each document's terms are stored | The wrapper reads the old text from its own map and passes it in **before** it changes the map. The type refuses an update of a known id without old text. If a term to remove is not found, the index is `failed` and is rebuilt from the drawers. |
| **Existing snapshots** | JSON list of id and text | Same file and format. The compact type is rebuilt from it at load. A damaged file is set aside as today, and the state is `building`. |
| **Corpus cap, 50,000** | new documents dropped, one log line per process, and coverage counts them as present | The type returns "full". The text map is not changed, so coverage sees the gap. State `behind`, with the count. |
| **Dropped queue entries** | repaired within 300 s, no sign in answers | A pending set of drawer ids that never drops. Ids leave it after indexing. A non-empty set means `behind`. The worker reads the text from the drawer table. |
| **Restart** | background sweep, 120 s for each palace, partial result only logged | `building` until every drawer id and text is confirmed. A partial sweep stays `behind`. |
| **Question right after a write** | the index may not have it yet | The id enters the pending set before the write returns, so the state is `behind`. Exact lookup reads the live table and finds it at once. |
| **Background merge or split changes text** | stale until repair | The same pending set, filled where the drawer table changes. |
| **Index search error** | log line, vector-only answer | State `failed` in the answer. |
| **Palace pushed out to free memory** | reload on next use; all palaces wait on one lock | One lock per palace. A load over 200 ms answers without the index, as `building`. |

**Limits of exact lookup.** It misses drawer rows that could not be read when the palace was opened. The handle records this only as yes or no, so the answer says "some". It also misses writes made by another process after it opened the palace. That case is not checked (section 11).

**The text map** stays. It gives the exact old text by construction, for about 12 MB in the checked palace.

**Snapshot writes** copy all text in memory at each flush. The benchmark records that peak. If it fails its limit, flush less often; the snapshot can be rebuilt.

## 7. Regression cases

Each red case places its target outside the vector top 60: 80 distractors with a higher fixed similarity, using the `at_cosine` helper from `tests/recall_short_id_tokens.rs`. "Red" is predicted from reading the code, with the text index off **and** on. The build must show each red case failing on the pre-fix commit first. "Guard" means it should pass today and must keep passing.

**Issue numbers**

| Case | Question | Must hold | Today |
|---|---|---|---|
| N1 | `#5290` | The one holder, late in a long drawer, is first | red |
| N2 | each word form in 4.1 | Same, one case for each tracker word | red |
| N3 | `#5290` | Drawers with only `owner/repo#5290`, `PR#5290`, `#5290's` or `#5290/#5291` are returned | red |
| N4 | `#5290` | A drawer with the number only in a tag, and one only in a `fact_key`, are returned | red |
| N5 | `#5290` | `#52901` and "5290 ms" are not found as exact; "5290 ms" counts as plain | red (no field) |
| N6 | a number in no drawer | `found` is 0, state `ok`, and the hits equal the vector-only hits | red (no field) |
| N7 | `#5290` | **An aged Status note with a snapshot tag, the only holder, is returned**, also with `min_score` 0.35 | red |
| N8 | `#5290`, 30 holders | 10 shown by score, `found` 30, note says "10 shown of 30" | red |
| N9 | `#5290`, only holder replaced | Not returned; `superseded` 1; the note says so | red (no field) |

**Exact identifiers**

| Case | Question | Must hold | Today |
|---|---|---|---|
| I1 | `fuse_bm25_into_recall` | The holder is first | red |
| I2 | same | A drawer with those words apart is not exact | guard |
| I3 | `PalaceHandle` | The holder is returned; `PalaceHandleRef` is not exact | red |
| I4 | a 10-character hash | The holder of the full hash is first | red |
| I5 | `v1.1.3` | The holder is returned; `v1.1.30` is not exact | red |
| I6 | each other kind in 4.2 | The holder is returned | red |
| I7 | "How does GitHub sign-in work?", 40 of 200 drawers say GitHub | Same order as vector-only, except at most the last place | guard |
| I8 | "Is it safe to share across a thread?" | No literal from the words that `expand_query` adds | guard |

**Rules**

| Case | Must hold |
|---|---|
| S1 | A holder in another room or wing is not returned and not counted |
| S2 | A replaced holder is left out and its replacement stays |
| S3 | An expired holder is not returned or counted |
| S4 | A holder written one call earlier is returned |
| S5 | A literal inside a longer question keeps its place in the first 10 |
| S6 | Two literals each keep a place when one has 30 holders. With `top_k` 5, four literals each keep a place |
| S7 | A response over the size cap drops rows without an exact match first |
| S8 | N1, N7 and I1 pass on every path in 3.6, the prompt hook with a prompt that is shortened |

**Failures.** Each shows its state and note on **every path in 5.2**: unreadable drawer rows; scan timeout; failed similarity lookup; more than 8 literals; a palace not searched. For the text index: overfull pending set, corpus cap, damaged snapshot, partial sweep, search error, update without old text. All are red today, because the field does not exist.

---

## 8. BENCHMARK AND LIMITS (harness contract, version 1, for #14208)

Arms, sets and limits are fixed before the first run. A later change needs a new version number and a full rerun.

### 8.1 Arms

Five arms. **All five always run.** Each is its own process, with the same stored corpus, vectors, settings and host.

| Arm | Setup |
|---|---|
| **V** | Vector-only: today's default |
| **F** | Hybrid as fused today: text index on, bonus only |
| **H** | Hybrid with text-only hits admitted, compact index, scoring rule 3.5 |
| **X** | Exact lookup only: sections 3 and 4 |
| **HX** | H and X together. A hit found by both keeps the higher score; the guarantee applies to exact matches |

F runs once with the shared index and once with the compact one. Answers must be identical. The memory difference shows what the compact type saves.

### 8.2 Corpus

- **Source:** public text of this repository at a pinned commit: commit messages and changelog entries. It has 6,984 non-merge commits.
- **Two sizes.** *Small*: 10,000 drawers, close to the checked palace. Its row count must stay under 24,576, so that search takes the exact-scan path, as in that palace. The harness prints rows and path, and stops if they are wrong. *Large*: 20,000 drawers, about 40,000 rows, which uses the graph path. Quality limits use Small. Speed and memory are reported for both and never mixed.
- **Shape:** fixed seed; median length about 840 bytes, 95th percentile about 3,600.
- **Status and history:** 600 aged Status notes with a snapshot tag, 100 replaced pairs, and 200 drawers with a number only in a tag or `fact_key`. These copy the mechanisms that `recall_eval.rs` uses.
- **Common numbers:** at least 20 numbers with 11 to 350 holders.
- **Privacy:** no memory drawer is read. The generator strips author lines, sign-off trailers and e-mail addresses. Only lengths and counts come from the real palace.
- **In the repository:** the generator, pinned commit, seed, questions, answer key and a checksum. Not the text.

### 8.3 Questions

| Set | Count | Answer key |
|---|---|---|
| Q1 Issue number, one holder | 60 | the holder; half mention it once, after the first 1,000 characters |
| Q2 Issue number, 2 to 10 holders | 20 | all holders |
| Q3 Issue number, 11 or more holders | 20 | all holders; total |
| Q4 Written forms: tracker words, joined forms, tag, `fact_key` | 30 | the holder |
| Q5 Only holder is an aged Status note | 20 | the holder |
| Q6 Only holder is replaced | 10 | no hit, `superseded` 1 |
| Q7 Exact name, one holder | 60 | the holder; every kind in 4.2 at least 4 times |
| Q8 Near matches and literals in no drawer | 40 | none may count as exact |
| Q9 Passing mention against the better answer | 20 | "What did #N change?" The commit that is N itself, among others that mention N |
| Q10 Meaning only | 60 | written and checked by hand before any arm runs |
| Q11 Meaning, with a common mixed-case name such as GitHub, macOS or UTF-8 | 40 | same |
| Q12 Rare ordinary words | 40 | one holder |

That is 420 questions. A seeded script draws Q1 to Q9 and Q12 without looking at how any arm ranks them. The person who writes Q10 and Q11 does not tune an arm.

### 8.4 What is reported

- For each set and arm: right answer first; recall at 5 and at 10; misses by question id.
- **Warm latency**, p50 and p95: 300 questions after 20 warm-up questions, 5 runs, median of runs, both sizes.
- **Cold latency**, p50, p95 and maximum: 30 new processes for each arm, palace files evicted from the file cache, first question after the model is ready. The p95 is reported because #14208 asks for it. With 30 samples it is close to the maximum, so no limit uses it. Time to open the palace is apart.
- **Load cases**, p50 and p95: 10 palaces in one cross-palace recall; a literal with 350 holders; 8 literals in one question; recall while drawers are written, with write latency too.
- **Process memory:** steady (60 s idle after the warm run) and peak, as Linux PSS and `VmHWM`.
- **Text index memory:** index heap and text map apart, with the counting allocator of the existing bench (`alloc.rs`), and the peak of a snapshot write.
- **Model:** name, precision and execution provider, printed by the loaded model.

### 8.5 Limits

**A. The run is valid only if:**

| Check | Limit |
|---|---|
| V misses in the first 10, set Q1 | at least 10 of 60. Fewer means that the corpus does not show the bug |
| Model fingerprint | cosine 0.999 or better, and all details printed |
| 1-minute load before each timed block | below 2 |
| Search path | as stated in 8.2 |

**B. Exact lookup (X) may be turned on only if all hold.** Size Small unless stated.

| Measure | Limit |
|---|---|
| Q1: right answer first | at least 57 of 60 |
| Q1, Q4, Q5, Q7: right answer in the first 10 | **all** |
| Q2: recall at 10 | all holders |
| Q3: holders shown, and total | 10 of 10; every total right |
| Q6: replaced drawer shown; count right | 0; all |
| Q7: right answer first | at least 57 of 60 |
| Q8: wrong drawer marked exact | 0 |
| Q9: right answer first | at least 14 of 20, and not below V |
| Q10: every hit list | identical to V |
| Q11: right answer first, and recall at 10 | each at most 1 question below V |
| `recall_eval`: right answer first | at least 27 of 32 |
| `recall_eval`: replaced drawer above its replacement | 0 |
| Warm p95, both sizes | at most 15 ms above V |
| Cold p50 | at most 10% above V |
| Cross-palace p95, 10 palaces | at most 50 ms above V |
| 350 holders, or 8 literals: warm p95 | at most 25 ms above V |
| Write p95 during recall | at most 25% above V |
| Steady process memory | at most 10 MB above V |

**C. The compact index may be offered to the owner only if all hold.** HX is the form that would ship, so B's limits apply to HX as well, except Q10 and memory.

| Measure | Limit |
|---|---|
| Q12: recall at 5, HX against X | at least 10 points higher |
| Q10 and Q11, HX: right answer first, and recall at 10 | not below V for Q10; at most 1 question below V for Q11 |
| Index heap | at most 25 MB |
| Text map | at most 1.3 times the text size |
| Steady process memory | at most 45 MB above V |
| Peak process memory | at most 100 MB above V |
| Warm p95 | at most 15 ms above V |
| Cold p50 | at most 25% above V |

H has no pass limit of its own. Its figures against V answer the owner's question and are shown in full.

These limits are choices, not measurements. The basis for time: a recall on the build host takes about 15 ms and one question embedding about 17 ms (E9). The scan runs beside the embedding.

---

## 9. Running the benchmark

**Reuse of `recall_eval.rs`.** Its loader, rank helper and fingerprint check move to `tests/recall_support`. Its 32 questions run unchanged in every arm. The new questions go in a separate file, and `baseline.json` does not change. After approval, cases N1 to N9 and I1 to I8 join the pre-publish gate.

**Model.** The live daemon should run all-MiniLM-L6-v2 in 32-bit. That is inferred from an unset variable (E2). Read it from the daemon's log or health output before the run. The build host is Linux and CPU: quality compares through the fingerprint, and speed compares only runs on that host.

**Where.** The build host, from a committed clean worktree, toolchain `+1.99.0`. It showed load 7.6, 32 cores and 38 GB available on 2026-12-24, so the run needs a quiet window. The live daemon is not used.

| Part | Estimate | Basis |
|---|---|---|
| Embed 20,000 drawers, about 40,000 pieces; Small is a subset | 13 min, once | 19.5 ms for each piece (E9) |
| Quality, 5 arms, 420 questions | 2 min | about 35 ms each |
| Warm speed, 5 arms, 5 runs, 2 sizes | 10 min | about 35 ms each |
| Cold speed, 5 arms, 30 starts | 12 to 25 min | assumes 5 to 10 s for each start |
| Load cases | 10 min | assumption |
| Idle settling and memory samples | 30 min | 60 s for each run, plus margin |
| **Total without the build** | **about 1.5 hours** | sum |

Memory need: under 4 GB for one arm at a time. This is an estimate. The live process, with several palaces open, uses 1.5 GB.

### Work order

1. Harness and regression cases, shown failing. The epic allows these before approval.
2. Exact lookup, the guarantee, the `text_search` field and every path in 5.2, behind a switch that is off.
3. Arms V and X. The owner sees the results. **Under decision 2 A, the fix can ship here.**
4. `CompactBm25Index`, its parity test, the pending set, per-palace locks and the index states. No index is created when `TRUSTY_BM25_DAEMON` is unset.
5. All five arms in one run. The owner sees the results on #14208. The text index stays off until the owner says otherwise.

Step 5 repeats V and X, so all five arms come from one run.

## 10. Release

Nine commits touch Trusty Memory since 1.1.3:

| Commit | PR | Adds an MCP field or param |
|---|---|---|
| `1e800eef37` | #13722 | no |
| `49959a3266` | #13753 | **yes:** param `hide_retired` and its echo field |
| `1f67798510` | #13776 | **yes:** response field `resolved_palace` |
| `8f600d2a90` | #13867 | no |
| `64b89343b6` | #13546 | **yes:** response field `palace_id` |
| `b936bc6ea4` | #13542 | no; socket method only |
| `8e0d193dac` | #13262 | no; a new socket error code |
| `a641e54156` | #13088 | no |
| `2282973c3b` | #12933 | no |

ADR-0066 D1 says: "Allowed in a 1.x minor: a new tool; a new **optional** param, whose absence gives the prior behaviour; a new response field (clients must ignore unknown fields)". Its patch rule covers only "behaviour that contradicts the documented contract".

**The next version is 1.2.0**, even without this work. `main` says 1.1.4 and must change. This design adds one optional param (`literals`) and two response fields (`text_search`, and `exact_match` on a hit), which also need a minor. Ranking order is outside the contract, except for the recall eval gate.

**To confirm at release review:** exact matches are exempt from `min_score`. A caller that sets a high floor can now get a hit below it, marked `exact_match`. We read this as allowed, like the exemption for identity and essential drawers. The ADR does not name this case.

The compact type and any new trusty-common functions are additive. They need a trusty-common release first.

## 11. Not known

1. The exact vector rank of the missed drawers. The cause is inferred by ruling out the other steps (E6).
2. Memory use of either index on real drawers. All index sizes here are estimates.
3. The scan cost in Rust, alone and across palaces. The only figure is 8 ms for one plain string in Python (E6), without case folding or several literals.
4. The precision of the model loaded in the live daemon.
5. How many real questions contain a number or an exact name.
6. How often other palaces miss. The checked palace has the largest database file on this machine (67 MB; the next is 26 MB). Drawer counts were not compared.
7. Whether 0.30, the rarity limit and the values in 3.5 are right. They are chosen, not tuned, and must not be tuned on the test questions.
8. How common mixed-case names spread over real drawers. Only names with underscores were counted.
9. Whether a palace opened by trusty-mpm itself sees writes made by the daemon.
10. Whether socket error code -32008 can reach an MCP client.
11. Whether anything besides the chat model reads the chat tool's bare list.

## 12. Technical choices to confirm at approval

| Choice | Recommendation |
|---|---|
| Exact holder with a low score | Keeps a place, whatever its score (3.4) |
| Text-only hit in the hybrid | Gets the score of the vector hit at the same rank (3.5) |
| Plain numbers | Counted, not boosted, unless the number is the whole question (4.1) |
| Where the lookup lives | In the engine, so every caller gets it (3.6) |
| Exact old text for deletes | The wrapper's own text copy (6.3) |
| Text index in cross-palace recall | Only palaces already loaded; report the others (3.6) |
