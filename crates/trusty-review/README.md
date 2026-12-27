# trusty-review

`trusty-review` is an LLM-backed code review service that reviews GitHub PRs and unified diffs through AWS Bedrock or OpenRouter.

Set it up and configure it through the Architect: run the installer, then `tm architect`. The commands below are the manual route, kept for reference.

Fast local PR-review service — LLM-backed code review with search and analysis context.

`trusty-review` fetches GitHub PR diffs, retrieves code context from
[trusty-search](../trusty-search/), queries [trusty-analyze](../trusty-analyze/) for
complexity data, then calls an LLM (AWS Bedrock by default) to produce a structured
review verdict with actionable findings.

It ships as:

- a one-shot **CLI** (`run` / `compare` subcommands)
- a **JSON-RPC 2.0 / MCP stdio service** (`mcp` subcommand) for Claude Code integration
- a per-delivery **webhook drain** (`webhook-listen`), spawned by trusty-console

## Installation

### Install from prebuilt binary

Download the latest prebuilt binary for your platform from the
[GitHub Releases](https://github.com/bobmatnyc/trusty-tools/releases) page.
Binaries follow the tag convention `trusty-review-v<version>`:

| Platform | Archive name |
|----------|-------------|
| macOS arm64 | `trusty-review-aarch64-apple-darwin.tar.gz` |
| Linux x86\_64 (glibc) | `trusty-review-x86_64-unknown-linux-gnu.tar.gz` |

Extract and place the `trusty-review` binary on your `PATH`.

### Install with cargo

```bash
cargo install --git https://github.com/bobmatnyc/trusty-tools trusty-review --locked
```

This builds and installs the `trusty-review` binary from the latest `main` branch.

### With Homebrew (recommended)

Homebrew refuses to load a formula from a third-party tap until you trust it.

```bash
brew tap bobmatnyc/trusty
brew trust --formula bobmatnyc/trusty/trusty-review
brew install trusty-review
```

Or install directly without tapping:

```bash
brew install bobmatnyc/trusty/trusty-review
```

Homebrew provides:
- Automatic updates via `brew upgrade trusty-review`
- Standard macOS / Linux PATH integration
- Easy dependency management

### Prerequisites

> **Required:** A GitHub token (`GITHUB_TOKEN`) or GitHub App credentials for PR
> fetching and (optionally) posting review comments. `trusty-review run` is
> dry-run by default; pass `--live` explicitly to post a comment — the ambient
> `PR_INTELLIGENCE_DRY_RUN` env var alone can never enable posting for `run`
>. `run`
> prints the resolved posting mode before doing any work.
>
> **Model connector (required, #13701):** trusty-review is off until you
> configure one. With none, `run`, `compare`, `calibrate`, `report` and
> `webhook-listen` exit 1 before any search, GitHub or model call, and the MCP tools return a
> "not configured" error. Configure one of:
>
> - **OpenRouter:** `export OPENROUTER_API_KEY=<key>`.
> - **AWS Bedrock:** `export TRUSTY_REVIEW_PROVIDER=bedrock` (the canonical
>   opt-in; `--provider bedrock`, a report manifest's `[inference].provider`,
>   or `provider = "bedrock"` under `[models.reviewer]` in a file passed with
>   `--config` select it too), plus AWS credentials for that account. Ambient
>   AWS credentials (`AWS_*`, `~/.aws`, an instance role) alone do not turn
>   review on. An explicit `fireworks` provider with `FIREWORKS_API_KEY` set
>   is a connector too, but name a Fireworks model for each role: the
>   built-in role models are Bedrock ids.
>
> With a connector set, every role's default provider is that connector's:
> an OpenRouter key alone moves every role to OpenRouter. Under a connector
> other than Bedrock, a run in which any role's model id would run on Bedrock
> (a `us.` or `bedrock/` id) exits 1 naming each such role, unless that role
> sets `provider = "bedrock"` itself; name a model the connector serves, or
> set `TRUSTY_REVIEW_PROVIDER=bedrock`.
>
> `trusty-review status` prints the configured connector, or how to configure
> one, and exits 1 when none is set.
>
> **Contributor profiling** moved to `tga profile` in tga 2.19.0
>.
> `trusty-review profile` was removed in 0.16.0.
>
> **Optional analysis context** (degrades gracefully when absent):
> - **trusty-search** on `:7878` — code-context hybrid search for richer reviews
> - **trusty-analyze** on `PATH` — invoked per review; report mode communicates
>   with its on-demand daemon over the derived Unix socket
>
> ```bash
> cargo install --git https://github.com/bobmatnyc/trusty-tools trusty-search --locked
> cargo install --git https://github.com/bobmatnyc/trusty-tools trusty-analyze --locked
> trusty-search start
> trusty-analyze --version
> ```

## Quick start — one-shot review

```bash
# Review a GitHub PR (needs a model connector; see Prerequisites)
trusty-review run owner repo 123

# Review a local unified diff file
trusty-review run --local-diff /path/to/patch.diff

# Review a diff piped in on stdin
git diff origin/main...HEAD | trusty-review run --local-diff -

# Review an arbitrary git ref range directly (no manual `git diff` step) —
# runs `git diff -M <base>...<head>` in the current directory. `--head`
# defaults to HEAD (the last commit, not the working tree).
trusty-review run --base origin/main
trusty-review run --base origin/main --head my-feature-branch

# Point a review at a checkout the daemon has never indexed — no manual
# `trusty-search index <dir>` needed first.
trusty-review run --base origin/main --source-root ~/code/some-other-checkout

# Override the reviewer model
trusty-review run owner repo 123 --reviewer-model bedrock/us.anthropic.claude-haiku-4-5

# Post the review live to the PR — --live is required; the ambient
# PR_INTELLIGENCE_DRY_RUN env var alone can never enable posting
trusty-review run owner repo 123 --live

# Compare models
trusty-review compare owner repo 123
trusty-review compare --base origin/main --models bedrock/us.anthropic.claude-haiku-4-5,bedrock/us.anthropic.claude-sonnet-4-6
```

> `--local-diff` (file or `-` for stdin) and `--base`/`--head` (git ref range)
> are always dry-run — like every non-GitHub source, they can never post a
> live PR comment. `--base` and `--local-diff` are mutually
> exclusive.

### Explicit source context: `--source-root`

Code context normally flows through a trusty-search index keyed by
`TRUSTY_SEARCH_INDEX` (explicit) or auto-derived from the current directory's
git root against the daemon's index registry. That means reviewing an
arbitrary checkout — a fresh worktree, a repo the daemon has never seen —
required first running `trusty-search index <dir>` out of band.

`--source-root <dir>` (on both `run` and `compare`) resolves this explicitly:

- If `<dir>` already matches a registered trusty-search index (same
  longest-root-path matching as the CWD/env auto-derive, just against an
  explicit directory), that index is used — no behaviour change from today's
  auto-derive, just an ergonomic override for a one-off review of a directory
  other than the CWD.
- If `<dir>` does **not** match a registered index, the review proceeds in
  **diff-only mode**: no code-context retrieval, with a clear notice printed
  to stderr and prepended as a banner in the review body. Reviews never
  silently query the wrong project's index. (An ephemeral/ad-hoc index was
  considered but deferred — it interacts with the ephemeral-index-leak
  investigation and reliable cleanup isn't trivially safe from
  this crate alone; diff-only-with-notice is the safe default. Ephemeral
  indexing remains a documented follow-up.)
- `--source-root` wins over `TRUSTY_SEARCH_INDEX`, which can be inherited
  from a parent process's environment. On a GitHub-PR `run`, the
  index `--source-root` maps to is still checked against the PR's repo.
  Omitting `--source-root` entirely is a no-op: existing
  `TRUSTY_SEARCH_INDEX`/CWD-derive behaviour is unchanged.

`--context-path <glob>` (scoping which source paths are eligible as retrieved
context) was proposed alongside `--source-root` but is **not** implemented in
this pass — it is deferred to a follow-up issue.

## No daemon — reviews run per invocation

`trusty-review` has no `serve` daemon, no launchd unit, and no socket. Every
review is one process that starts, reviews, and exits. A cold start costs about
191 ms against a median review of 36.7 s, so residency bought nothing
it charged for.

If a machine still has the old LaunchAgent loaded, `tctl install` boots it out
and deletes its plist. Nothing else is needed. (`tctl up` does not: it has no
launchd pass.)

### The structured result

`run --json` prints the same object the retired `review.run` JSON-RPC method
returned — field for field, so a caller that parsed the daemon's answer parses
this unchanged:

```bash
trusty-review run --local-diff change.patch --json
trusty-review run acme widget 42 --json | jq '.verdict, .findings_count'
```

A review that could not complete — a bad diff, a provider outage — still prints
its JSON, with the reason in `error`, and exits non-zero. It never exits 0 on an
empty result.

### Optional PR context and the source ledger

- `--pr-description[-file]`, `--pr-discussion[-file]` and
  `--referenced-code[-file]` pass caller text to the reviewer, each capped at
  64,000 characters.
- `--include-pr-body` merges the fetched PR body into the reviewer's PR
  description, ahead of any `--pr-description` text. The body is capped at
  64,000 characters with its own visible marker and sits in a fenced block
  marked as data from the PR author. The verifier's author rationale and the
  citation corpus see the same capped text. A local diff has no PR body; the
  review runs and the ledger records the body `unavailable`.
- `--report-context` asks for the source ledger with no other new input.
- `--issue-docs-file <PATH>` gives the reviewer the issues the change
  addresses: a JSON array of `{"id": "#42", "title": "…", "body": "…",
  "url": "…"}` in a regular file of at most 256 KiB. Ids are GitHub issue
  numbers only. Each body is capped at 16,000 characters with a visible
  marker; at most 8 docs and 48,000 body characters are shown, and a doc past
  either limit is left out whole and recorded `omitted`. The docs render as
  `## Linked issues` under a note marking them as data; a `url` must be an
  `http(s)://` link and renders as `URL: <url>`. A `[gh: #N — "excerpt"]`
  citation resolves only against text the reviewer saw. The verifier never
  sees issue text. Works on a local diff.
- `--spec-docs` reads the ADR, spec and SLD docs the PR body names
  (`docs/adr`, `docs/specs`, `docs/design`, `docs/prd`, `docs/architecture`,
  `docs/reference`, `crates/*/docs`; an SLD `#anchor` reads the whole file),
  plus doc paths trusty-search finds. Each is read through the GitHub
  Contents API at the PR head SHA, never the default branch, and renders as
  `## Referenced docs`, fenced as data under a `path@sha` heading. Each doc is
  capped at 16,000 characters with a visible marker; at most 6 docs and
  48,000 characters are shown, and a doc past either limit is left out whole
  and recorded `omitted`. A doc the PR itself changes is marked "this PR
  modifies this doc". The verifier never sees doc text.
- `--claude-md` reads the root `CLAUDE.md` and up to 3 nested ones
  found by trusty-search, at the PR head SHA, as `## Repository conventions
  (CLAUDE.md)`, 16,000 characters in total.
- With either doc flag, a finding may cite `[doc: path@sha — "excerpt"]`. It
  resolves only when the path was read, the SHA is a 7+ character prefix of
  the head, and every excerpt is in the text the reviewer saw; otherwise the
  finding is withheld. A missing path is recorded `absent`; an API error, a
  directory, a fork head the base repository cannot resolve, or a failed
  search is `unavailable`; none stops the review. A local diff has no head
  SHA, so both sources are recorded `unavailable` and the review runs.
- `--changed-files` shows the PR's changed files whole, read through
  the GitHub Contents API at the PR head SHA, for the reviewer only, as
  `## Changed files (full text at the PR head)`. Each file is fenced as data
  under a `path@sha` heading, beneath a note that the whole section is
  PR-author text. `--changed-files-budget <BYTES>` sets the byte budget:
  default 120,000, at most 400,000 (a larger value is clamped and the clamp
  is named in the ledger), and 0 reviews the diff only. A budget without
  `--changed-files` does nothing. The file text is context only: citations,
  the verifier and inline comments still use the diff, and a finding that
  quotes a line outside the diff is withheld.
  - A file is shown whole or not at all. Over budget, test files drop first,
    then generated files (lock, snapshot, fixture, `dist/`, `generated/`),
    then the largest, ties broken by path. "The file a finding cites" cannot
    be known before the review runs, so the guarantee is this fixed order,
    in which source files drop last.
  - Every file left out is named under `Not shown:` in the prompt, with one
    fixed reason: `not UTF-8`, `binary` (a NUL byte), `too large` (no inline
    content, as for a file over 1 MB), `read failed` (a 404, a timeout, an API
    error, or a path that is not plain `[A-Za-z0-9._/-]` of at most 200
    characters), `over budget`, `over fetch cap`, `deleted`, `sensitive
    path`, or `not reviewed` (on the map-reduce path, a file no chunk prompt
    reviews, such as a rename with no hunk). The list is paid for out of the
    budget first, and each path in it is cut to 512 characters. The ledger
    item carries the error text; the prompt never does.
  - `.env*`, `*.pem`, `*.key`, `id_rsa*`, `*credentials*` and `*secret*`
    paths are never read, and credential-shaped text in a shown file is
    masked before it reaches the prompt.
  - At most 60 files are read, 8 at a time, each with a 10-second timeout.
    Size is unknown before a read, so past 60 files the fetch cap drops
    tests first, then generated files, then the files with the most diff
    lines, and names each one `over fetch cap`. This ranking stands in for
    the AC2 order until a file is read (Architect ruling C).
  - On the map-reduce path each chunk prompt carries the `Not shown:` list
    and only its own file's text, in that file's first chunk; the budget is
    for the whole PR.
  - A local diff has no head SHA, so the source is recorded `unavailable` and
    the review runs.
- `--symbol-context` shows, for each function or method the diff
  declares or edits, its callers, callees and tests from the trusty-search
  call graph, for the reviewer only, as
  `## Changed symbols: callers, callees and tests`. Each symbol is a
  `### path::name` block fenced as data, beneath a note that the graph is
  the indexed checkout's and may not be at the PR head. The text is context
  only: it is never citable and the verifier never sees it. It works on a
  local diff, against the configured index.
  - Symbols come from the diff alone: a changed line that declares a `fn`,
    `def`, `function` or `func` (Rust, Python, TS/JS, Go), else the name in
    the hunk's `@@` header, else the nearest declaration in the context above
    the first change. An indented Rust `fn` inside an `impl` the hunk shows
    still open takes that impl's self type exactly as written, which is how
    trusty-search keys it (`FilesCall<'a>::new`); a column-0 `fn`, or one
    after the impl's closing `}`, is a free function. A self type such as
    `dyn Shape` or `&'a mut T` is not used and the method is queried by
    name alone. A body edit whose declaration is outside the hunk is missed;
    the ledger counts the hunks that named no symbol. Test files, deleted files, generated files and
    sensitive paths get no query.
  - Each symbol is read as `path::name`, `direction=both`, depth 1, without
    function bodies. Callers in a test path or named `test_*` are listed as
    tests; an inline `#[cfg(test)]` module is not told apart. A symbol with
    none says "none found in the call graph".
  - Caps: at most 12 symbols (declared before edited, then most changed
    lines), 6 lines per list with a `... N more` line, 2,500 characters per
    symbol and 24,000 in total, each cut marked. Every symbol left out is
    named under `Not shown:` with one fixed reason: `over symbol cap`,
    `over section cap`, `ambiguous` (the name matches several definitions;
    none is picked), `wrong file` (the graph anchored it elsewhere), `not in
    the index` (typically a symbol the PR adds), `read failed`, `not
    reviewed` (map-reduce, no chunk prompt reviews the file) or `deadline`.
  - Reads run 4 at a time, 10 seconds each, within a 30-second phase. No
    index, a context gate that degraded trusty-search, a symbol graph that is
    not ready, and a daemon that is down or answers 503 (not ready, KG
    disabled, migrating) each leave the section out and record the source
    `unavailable`; the review runs. A failure that says the daemon cannot
    answer stops further reads. An unparseable report, a timeout or another
    error on one symbol marks only that symbol `read failed`.
  - On the map-reduce path each chunk prompt carries the `Not shown:` list
    and only its own file's symbols, in that file's first chunk.
  - A degraded run still consumes the head's dedup claim, as the other
    optional sources do.
- `--fetch-linked-issues` fetches the issues the raw PR body links
  with a keyword (`Fixes #12`, `Closes #12`, `Refs #12`, `See #12`, `Part of
  #12`, and the `owner/repo#12` form) from this repository's GitHub issues,
  with the token that read the diff, and shows them under `## Linked issues`
  after any `--issue-docs-file` docs, with the same caps, fence and `[gh:]`
  rule. The verifier never sees them.
  - Only the PR body the GitHub API returned is read: never
    `--pr-description`, `--pr-discussion`, the referenced code or the title.
    A bare `#N` with no keyword, a URL, a ref in a code block and a JIRA id
    are not links.
  - At most 5 issues are fetched, in body order, 10 seconds each. The PR's
    own number is skipped silently. A number a supplied doc already carries
    is not fetched, whatever that doc's body, and adds no ledger item: the
    supplied doc's own item stands. Refs to another repository are never
    fetched and are one
    `(other repositories)` item; refs past the 5 are one `(over the 5-issue
    fetch limit)` item. Neither takes a fetch.
  - Supplied docs are placed first and are never dropped for a fetched one.
    A fetched doc that does not fit the 48,000-character section is left out
    whole, with every fetched doc after it. When the supplied docs already
    fill the section, nothing is fetched and each linked issue is `omitted`.
  - A 404, a 403 or 429 rate limit, a server error and a timeout all read
    `unavailable` with the error text in `detail`, so a typo'd issue number
    reads `unavailable`, not `absent`; the review runs. An issue with an
    empty body is `absent`.
  - An answer is shown only when its `html_url` starts with
    `https://github.com/<owner>/<repo>/` of the reviewed repository (any
    case) and its number is the linked `N`. GitHub answers `/issues/N` for a
    pull request too; one in the same repository is shown as
    `### Issue #N`, with no open, closed or pull-request marker. A
    transferred issue redirects to another repository, possibly a private
    one: it is never shown (no block, title or URL) and is recorded
    `omitted`, "moved to another repository".
  - A local diff has no PR, and a failed PR metadata read has no body: the
    `issues` row is `unavailable` with the reason, nothing is fetched, and
    supplied docs still render.

With `--include-pr-body`, `--issue-docs-file`, `--spec-docs`, `--claude-md`,
`--changed-files`, `--symbol-context`, `--fetch-linked-issues` or
`--report-context`, `--json` prints
`{"result": <review>, "context_sources": [...]}`, and the human output prints
one line per source that was `absent`, `unavailable` or `truncated`. Without
any of them, `--json` prints the review object alone, exactly as before. The
text flags and a `# Context:` stdin preamble never turn the ledger on by
themselves.

The ledger lists every source, in this order:
`pr_body`, `caller_context`, `issues`, `spec_docs`, `claude_md`,
`changed_files`, `search`, `analyze`, `symbol_context` and
`external_sources`. Each row is `used`, `truncated`, `absent` (asked for, and
there was nothing: no hits, no hotspots or smells in the changed files, a
source with no results), `unavailable` (could not be read; `detail` says why,
one line of at most 200 characters with credentials redacted) or
`not_requested` (an input the request did not ask for, or no external source
configured). `analyze` has `hotspots` and `smells` items,
`external_sources` one item per enabled source, `changed_files` one item
per changed file, and `symbol_context` one item per changed symbol (`path::name`,
at most 64, the rest folded into one); a row takes its worst item. A
dependency the context gate degraded reads `unavailable` with the gate's
reason. A review skipped before its context was gathered lists no rows. The
ledger never changes the review: verdict, grade, findings and prompts are the
same with it on or off.

With the ledger off, a failed search query, analyze call or external source is
logged as a warning and nothing else: the default output stays byte-identical,
so the ledger is where such a failure shows. `github_issues` makes no GitHub
call for a local diff, which has no repository.

A repeat review of the same head with different context flags is skipped as a
duplicate when a dedup store is wired. Push a new head, or clear the claim. A
posted UNKNOWN is not a review: the head can be reviewed again until 3 UNKNOWN
results were posted for it.

| Retired | Now |
|---|---|
| `POST /review` → `review.run` | `trusty-review run … --json` |
| `GET /health` → `review.health` | binary on PATH + `trusty-review --version` |
| `GET /status` → `review.status` | nothing in flight; there is no resident process |

GitHub webhooks never arrived here. `trusty-console` verifies the HMAC once and
relays over UDS to `trusty-review webhook-listen` — a process console spawns per
delivery and SIGTERMs, which drains its own durable inbox through the review
pipeline (`POST /pr/github/webhook` does not exist).

A delivery is done once its review was posted, or once a run that was never going
to post (a dry run) reached a verdict, even when `error` names files that were not
reviewed. It is retried, at most 5 attempts in all, when the verdict is UNKNOWN
and `error` is set, or when a review that was meant to be posted was not. A
delivery for a commit that already has a finished review is recorded as ignored;
one for a commit whose review is still running, or crashed, is retried.

## MCP stdio service (Claude Code integration)

```bash
trusty-review mcp
```

Wire into Claude Code via `.mcp.json`:

```json
{
  "mcpServers": {
    "trusty-review": {
      "command": "trusty-review",
      "args": ["mcp"]
    }
  }
}
```

`args: ["serve", "--stdio"]` still works — `serve` is an alias for `mcp` and
`--stdio` is accepted and ignored, so no existing `.mcp.json` needs editing.

### MCP tools

| Tool | Description |
|------|-------------|
| `review_pr` | Review a GitHub PR by owner/repo/number |
| `review_diff` | Review a raw unified diff string |
| `review_health` | Probe service liveness and configuration |

#### `review_pr`

```json
{
  "name": "review_pr",
  "arguments": {
    "owner": "bobmatnyc",
    "repo":  "trusty-tools",
    "pr":    625,
    "reviewer_model": "bedrock/us.anthropic.claude-haiku-4-5"
  }
}
```

Optional PR context, all off by default:

| Param | Type | Effect |
|---|---|---|
| `include_pr_body` | boolean | Merge the fetched PR body (capped at 64,000 characters, fenced as data) into the PR description, ahead of `pr_description`. A non-boolean is an invalid-params error. |
| `pr_description` | string | PR description for the reviewer and the verifier. |
| `pr_discussion` | string | Review and issue comments for the reviewer and the verifier. |
| `referenced_code` | string | Related code the diff depends on, for the reviewer. |
| `issue_docs` | array | Issues the change addresses, `[{id, title?, body, url?}]`; also on `review_diff`. Same caps and rules as `run --issue-docs-file`. A malformed value is an invalid-params error. |
| `spec_docs` | boolean | Read the ADR, spec and SLD docs the PR body names, plus trusty-search hits, at the PR head SHA; also on `review_diff`, which has no head SHA and reports the source `unavailable`. Same caps and `[doc:]` rules as `run --spec-docs`. A non-boolean is an invalid-params error. |
| `claude_md` | boolean | Read the root `CLAUDE.md` and up to 3 nested ones at the PR head SHA; also on `review_diff`, as above. Same caps as `run --claude-md`. A non-boolean is an invalid-params error. |
| `report_context` | boolean | Report the context-source ledger with no other new input; also on `review_diff`. `null` and `false` are off. A non-boolean is an invalid-params error. |
| `changed_files` | boolean | Show the PR's changed files whole, read at the PR head SHA; also on `review_diff`, which has no head SHA and reports the source `unavailable`. Same rules as `run --changed-files`. A non-boolean is an invalid-params error. |
| `changed_files_budget` | integer | Byte budget for `changed_files`: default 120,000, at most 400,000 (a larger value is clamped); 0 reviews the diff only. Does nothing without `changed_files`. A negative, fractional or non-number value is an invalid-params error. |
| `symbol_context` | boolean | Show each changed symbol's callers, callees and tests from the trusty-search call graph; also on `review_diff`, which reads the configured index. Same rules as `run --symbol-context`. A non-boolean is an invalid-params error. |
| `fetch_linked_issues` | boolean | Fetch up to 5 issues the PR body links with a keyword, from this repository. `review_pr` only: `review_diff` has no PR body and ignores the name. Same rules as `run --fetch-linked-issues`. A non-boolean is an invalid-params error. |

A mistyped text param is ignored with a warning. When any of these is sent
(`changed_files_budget` alone does not count), the response envelope carries
`context_sources`: every source in the order `run --report-context` lists
them (`pr_body`, `caller_context`, `issues`, `spec_docs`, `claude_md`,
`changed_files`, `search`, `analyze`, `symbol_context`, `external_sources`), each
`used`, `truncated`, `absent`, `unavailable` or `not_requested`, with
per-item rows (`omitted` names a doc, a changed file or a changed symbol left out whole). A review skipped before
its context was gathered carries `"context_sources": []`. Without any of them
there is no such key, and with the ledger off a failed source is only logged
(see `run` above). The `ReviewResult` text inside the envelope, `isError`,
`mcp_status` and the status values are unchanged.

Returns a `ReviewResult` JSON object with:
- `grade` (A+ | A | A- | B+ | B | B- | C+ | C | C- | D+ | D | D- | F) — letter grade
- `verdict` (APPROVE | APPROVE* | REQUEST_CHANGES | BLOCK | UNKNOWN)
- `findings` (array of findings with severity + confidence)
- `status` (completed | degraded | skipped) — `degraded` marks a review that is
  not authoritative; its APPROVE is reported as APPROVE*. A map-reduce review is
  `degraded` when some changed code was not reviewed: a per-file call failed, a
  reply was cut off or did not parse, one hunk was over the per-file limit, or
  code was past the per-review limit of 40 calls or 1,000,000 characters
  (`TRUSTY_REVIEW_MAP_MAX_CALLS`, `TRUSTY_REVIEW_MAP_TOTAL_CHAR_BUDGET`).
  Deleted files, pure renames and binary files are not a gap
- `over_limit_files` — every file wholly or partly past one of those two limits;
  omitted when empty. A review whose only gap is a limit is not a failed run: it
  sets no `error`, and `run` exits 0
- `error` — why the run failed; `run` exits non-zero when it is set. A map-reduce
  review reports its coverage like this:
  - Some files reviewed, others failed (a failed call, an unreadable reply or a
    hunk over the per-file limit): `error` names every failed file and every file
    past a limit. The coverage notice in `review_body` names the same files, up
    to about 8,000 characters per list
  - Some files reviewed, a limit the only gap: only the notice and
    `over_limit_files` name the files
  - No file reviewed: the verdict is UNKNOWN and there is no notice. `error` names
    the files when a reply was unreadable or a file was past a limit; when every
    call simply failed it says only that no file was assessed
- `input_tokens` / `output_tokens` — LLM token usage of the counted calls (see
  `cost_estimate_usd`)
- `cache_read_input_tokens` / `cache_write_input_tokens` — Bedrock prompt-cache
  token usage, omitted when 0
- `cost_estimate_usd` — estimated API cost, including cache tokens. It counts the
  single-pass reviewer reply or, in a map-reduce review, every per-file reply
  plus the synthesis reply. It is `null` when a counted reply has no price.
  Verifier calls and calls that end in an error are not counted. It is `0.0`
  when no reviewer call succeeded
- `cost_unpriced` — `true` when `cost_estimate_usd` is `null`; omitted otherwise.
  An unpriced verifier model does not set it

#### Grade → Verdict mapping

The verdict is derived from the grade per a fixed product decision (APPROVE floor = B-):

| Grade band           | Verdict              |
|----------------------|----------------------|
| A+, A, A-, B+, B, B- | APPROVE              |
| C+, C, C-            | APPROVE*             |
| D+, D, D-            | REQUEST_CHANGES      |
| F                    | BLOCK                |

The final verdict is `max(grade_verdict, severity_floor(findings))` — the grade
never produces a verdict weaker than what the severity floor already requires.
After verification (Phase 2), the grade is re-clamped to stay consistent with
the post-verification verdict.

When posted to GitHub, the review comment includes a footer:

```
Grade: B+ · 🤖 Reviewed by Trusty-Review (`us.anthropic.claude-sonnet-5-5`) · tokens ↑1234 ↓567 · est. $0.01
```

(↑ = input tokens, ↓ = output tokens). The footer appears identically in dry-run output.

#### `review_diff`

```json
{
  "name": "review_diff",
  "arguments": {
    "diff": "diff --git a/src/lib.rs ...",
    "context": "Refactoring the auth module",
    "reviewer_model": "bedrock/us.anthropic.claude-sonnet-4-6"
  }
}
```

#### `review_health`

```json
{ "name": "review_health", "arguments": {} }
```

Returns a health status object:

```json
{
  "status": "ok",
  "version": "0.3.2",
  "dry_run": true,
  "reviewer_model": "us.anthropic.claude-sonnet-5-5",
  "inference": "ok",
  "deps": {
    "trusty_search": {
      "required": true,
      "reachable": true
    },
    "trusty_analyze": {
      "required": false,
      "reachable": true
    }
  }
}
```

**Status values:**
- `ok` — all dependencies healthy and inference reachable.
- `degraded` — a required dependency (trusty-search) or inference is unreachable.
- `unknown` — cannot determine health state.

**Inference field values:**
- `ok` — AWS Bedrock and/or OpenRouter accessible.
- `unreachable` — both inference providers unreachable (network/DNS error).
- `auth_error` — inference provider reachable but auth failed (bad API key).
- `unknown` — inference probe could not determine status.

#### Required context, infra outages, and interactive degrade

trusty-review's value comes from the code (trusty-search) and static-analysis
(trusty-analyze) context it injects into every review — a review produced
WITHOUT that context is actively harmful (false confidence). By default both
dependencies are **required**: if either is unreachable, the review is
**skipped** rather than silently run context-free.

**A Skip caused by a genuine infra outage is never mistaken for a real
verdict.** When `review_pr`/`review_diff` skip because a required dependency
is unreachable, the MCP response sets `"isError": true` and adds a top-level
`"mcp_status": "infrastructure_unavailable"` sentinel — distinct from both a
real verdict and any (hypothetical) policy-driven skip, which stay
`isError: false`. A caller must handle this explicitly rather than reading a
`verdict`/`status` field out of a payload that looks like a normal result.

**`require_search` resolves per invocation surface** when you have not set an
explicit override:

| Surface | Examples | Default when search is down |
|---------|----------|------------------------------|
| `Interactive` | MCP `review_pr`/`review_diff` tool calls; CLI `run --local-diff`/`--base`/`--source-root` | **Degrade** — a loudly-labelled, non-authoritative diff-only review still runs (the LLM is still called) |
| `Hosted` | The GitHub webhook drain (`webhook-listen`); CLI `run <owner> <repo> <pr>` | **Skip** — refuse to review without code context (unchanged) |

Neither MCP tool call nor a local-diff CLI review can post to a real GitHub
PR, so degrading them when search is down is safe and more useful than
wasting a developer's time with a hard-Skip. The webhook bot and a
GitHub-PR `run` invocation CAN post a live review, so they keep the strict
default.

An explicit override — `TRUSTY_REVIEW_REQUIRE_SEARCH=false`/`true` or
`[context] require_search = false`/`true` in the config file — always wins
regardless of surface. `require_analyze` has no per-surface default; it stays
required (`true`) everywhere unless explicitly opted out via
`TRUSTY_REVIEW_REQUIRE_ANALYZE`/`[context] require_analyze`.

## Environment variables

| Variable | Default | Purpose |
|----------|---------|---------|
| `PR_INTELLIGENCE_DRY_RUN` | `true` | Governs the webhook/service default. Does NOT gate `trusty-review run`, which requires the explicit `--live` flag to post |
| `TRUSTY_SEARCH_URL` | unset (Unix socket) | explicit trusty-search HTTP URL; unset uses the daemon socket, with no TCP fallback |
| `PR_INTELLIGENCE_ANALYZER_SOCKET` | derived data-directory path | Unix socket used by report-mode `--analyze` |
| `TRUSTY_ANALYZE_BIN` | `trusty-analyze` | Binary spawned on demand by the review pipeline |
| `TRUSTY_REVIEW_REQUIRE_SEARCH` | per-surface (see above) | Force search required (`true`) or allow degrade (`false`) regardless of invocation surface |
| `TRUSTY_REVIEW_REQUIRE_ANALYZE` | `true` | Force analyze required (`true`) or allow degrade (`false`) |
| `GITHUB_TOKEN` | — | GitHub personal access token for `review_pr` |
| `AWS_ACCESS_KEY_ID` / `AWS_SECRET_ACCESS_KEY` | — | AWS credentials for Bedrock |
| `OPENROUTER_API_KEY` | — | OpenRouter API key (when using OpenRouter provider) |
| `TRUSTY_REVIEW_VOICE_PACKAGE` | — | Voice package name; see [Per-project config & review templates](#per-project-config--review-templates) |
| `TRUSTY_REVIEW_PRINCIPLES` | `true` | Disable the universal principles layer (`false`) |
| `TRUSTY_REVIEW_TEMPLATE` | — | Named review-template addendum; see [Per-project config & review templates](#per-project-config--review-templates) |
| `TRUSTY_REVIEW_CONTENT_CHECKOUT` | — | Absolute root of a trusty-tools checkout whose `content/` serves the prompts, templates and voice instead of the installed bundle; the cwd is never used |
| `RUST_LOG` | `warn` | Tracing filter (logs to stderr) |

AWS credentials can also be supplied via `~/.aws/credentials`, IAM roles, or SSO.
The full AWS credential chain is supported.

## Context sources & the conformance gate

`trusty-review` enriches a review with external **context sources** (JIRA,
Confluence, GitHub Issues, and the intent/method-**conformance** back gate). Each
source resolves independently from layered config — an env var beats a TOML key
beats the built-in default (the `ContextSourcesConfig` struct):

| Source | Enable env var | Mode env var | TOML table | Default |
|--------|----------------|--------------|------------|---------|
| JIRA | `TRUSTY_REVIEW_CONTEXT_JIRA_ENABLED` | `…_JIRA_MODE` | `[context.sources.jira]` | auto (on creds) |
| Confluence | `TRUSTY_REVIEW_CONTEXT_CONFLUENCE_ENABLED` | `…_CONFLUENCE_MODE` | `[context.sources.confluence]` | auto (on creds) |
| GitHub Issues | `TRUSTY_REVIEW_CONTEXT_GITHUB_ISSUES_ENABLED` | `…_GITHUB_ISSUES_MODE` | `[context.sources.github_issues]` | auto (on creds) |
| **Conformance** | `TRUSTY_REVIEW_CONTEXT_CONFORMANCE_ENABLED` | `…_CONFORMANCE_MODE` | `[context.sources.conformance]` | **DISABLED** |

Enable values are lenient (`true`/`1`/`yes`/`on`); mode is `live` (only mode
supported today) or `semantic` (not yet implemented for these sources).

### The `conformance` back gate (DOC-15)

The conformance source is the **BACK gate** of the intent/method-conformance
capability ([`docs/specs/intent-conformance.md`](../../docs/specs/intent-conformance.md)).
During review it resolves "what method did the ticket/spec prescribe?" via the
shared intent-source resolver (ISR) and surfaces it so the reviewer LLM can flag a
diff that **explicitly contradicts** that method (matrix M5). A gap or an
unresolved intent surfaces nothing — the gate is conservative and fail-open, so it
never manufactures a false-positive finding.

It is **default-DISABLED** (unlike the other sources, it does not auto-enable on
mere credential presence) because it issues a GitHub ticket fetch and is opt-in.
Turn it on explicitly:

```bash
# Env (one-shot): applies to every review the MCP stdio process runs.
# `mcp` is a foreground stdio JSON-RPC process, not a daemon; it exits when
# its client closes stdin.
TRUSTY_REVIEW_CONTEXT_CONFORMANCE_ENABLED=true trusty-review mcp

# …or in $XDG_CONFIG_HOME/trusty-review/config.toml
[context.sources.conformance]
enabled = true
mode = "live"
```

The gate is backed by the `intent_source` module in **trusty-common**, gated
behind that crate's **`intent-source`** Cargo feature (which `trusty-review`
already enables). See the [Cargo features](#cargo-features) note below.

## Reviewer model

The default reviewer model is `us.anthropic.claude-sonnet-5-5` (Claude Sonnet 5.5) on AWS Bedrock.
The summarizer defaults to Haiku 4.5
(`us.anthropic.claude-haiku-4-5-20251001-v1:0`). The verifier defaults to a
different model family than the reviewer: Amazon Nova Pro
(`us.amazon.nova-pro-v1:0`) on Bedrock, Gemini 2.5 Flash
(`google/gemini-2.5-flash`) on OpenRouter. When the reviewer and verifier
resolve to the same model id, trusty-review logs a warning; the override
still applies.

The Bedrock verifier default needs `bedrock:InvokeModel` access to
`amazon.nova-pro-v1:0` (through the `us.` cross-region inference profile) in
the AWS account and region trusty-review runs in. When the startup liveness
probe gets `AccessDenied` or `ModelNotFound` for this built-in default,
trusty-review falls back to Haiku 4.5
(`us.anthropic.claude-haiku-4-5-20251001-v1:0`) and logs a warning naming
both models. The fallback is probed too; if it also fails, live mode refuses
to start. A verifier model you set explicitly never falls back: if it is
denied, live mode refuses to start. Pick another verifier with
`TRUSTY_REVIEW_VERIFIER_MODEL` (for example
`TRUSTY_REVIEW_VERIFIER_MODEL=bedrock/us.anthropic.claude-haiku-4-5-20251001-v1:0`),
`--verifier-model`, or `[models.verifier]` in the config file.

Override via:

- CLI flag: `--reviewer-model bedrock/us.anthropic.claude-haiku-4-5`
- Env var: `PR_INTELLIGENCE_REVIEWER_MODEL=bedrock/us.anthropic.claude-haiku-4-5`
- Config file: `$XDG_CONFIG_HOME/trusty-review/config.toml`

Provider prefix convention:
- `bedrock/<id>` — AWS Bedrock Converse API (no API key needed, uses AWS credential chain)
- `openrouter/<id>` — OpenRouter (requires `OPENROUTER_API_KEY`)
- Bare id — the id's own shape decides when it belongs to exactly one
  provider's catalogue; otherwise the configured default provider

A prefix that contradicts the id's shape resolves rather than failing:
the same model in the pinned provider's own dialect wins where one is verified
(`bedrock/anthropic/claude-sonnet-4.6` runs `us.anthropic.claude-sonnet-4-6` on
Bedrock), and otherwise the call routes to the provider whose catalogue the id
belongs to. Every adjustment is logged and, for `report`, printed on the page as
`requested → ran`.

### Reviewer output cap

The reviewer call's output-token cap resolves in this order, first match wins:

1. `[models.reviewer.max_tokens_by_model]` — an entry for the reviewer model id,
   matched exactly as configured (routing prefix and case included).
2. `[models.reviewer].max_tokens` — one cap for every reviewer model.
3. Built-in default: 8192 for a Gemini model, 4096 for any other.

```toml
[models.reviewer]
max_tokens = 8192

[models.reviewer.max_tokens_by_model]
"bedrock/us.anthropic.claude-opus-4-7" = 32000
```

A zero reads as unset. The cap applies to the single-pass review and to each
map-reduce per-file call. A per-model entry also raises two other limits for
that model: the map-reduce synthesis call sends `max(512, cap)` instead of 512,
and the `report` synthesis ladder starts at the cap and may escalate to
`max(16384, cap)` instead of 16384. A model with no entry sends the same
requests as before; an empty or absent table changes nothing.

### Reviewer reasoning setting

A Bedrock Converse reviewer model can be given a reasoning budget, so its
thinking does not use up the output the review's tool call needs. Set it per
model id in `[models.reviewer.reasoning_by_model]`, matched exactly as
configured, like `max_tokens_by_model`. An entry holds exactly one key:

| Key | Families | Sent to Bedrock |
|---|---|---|
| `budget_tokens = N` | Claude Sonnet 4.5, Haiku 4.5, Sonnet 4.6 | `thinking = {type = "enabled", budget_tokens = N}` |
| `effort = "low" \| "medium" \| "high"` | Claude Sonnet 5.5, Opus 5.5, Haiku 5.5, Opus 4.8, Sonnet 4.6 | `thinking = {type = "adaptive"}`, `output_config.effort` |

```toml
[models.reviewer.max_tokens_by_model]
"bedrock/us.anthropic.claude-sonnet-4-5-20250929-v1:0" = 16000

[models.reviewer.reasoning_by_model."bedrock/us.anthropic.claude-sonnet-4-5-20250929-v1:0"]
budget_tokens = 4096

[models.reviewer.reasoning_by_model."bedrock/us.anthropic.claude-opus-4-8"]
effort = "medium"
```

Thinking tokens count against the output cap and bill as output. A budget
must be at least 1024 and below the call's output cap, so raise the cap
above with `max_tokens_by_model` first. While a setting is on, the request
omits `temperature` and sends `toolChoice = auto` (with one system line asking
for the tool call). The setting reaches the single-pass review, each
map-reduce per-file call, and the map-reduce synthesis call, which is then
sent with at least the per-file cap. The `report` synthesis call does not
carry it.

A setting the model cannot take fails the review with an error that names
the model and the kinds it allows: a model outside both families, a model on
OpenRouter or Fireworks, an application inference profile ARN (which hides its
model), an entry with both keys or neither, an unknown key, or an effort that
is not `low`, `medium` or `high`. Amazon Ergo reasons at a fixed effort and
takes no setting; to give its reasoning room, raise its entry in
`max_tokens_by_model` instead. A bad entry never sends the rest of the config
file back to its defaults, and a model with no entry sends the same request as
before.

### `report --manifest`: the manifest decides

A report manifest may declare the run's inference identity:

```toml
[inference]
provider   = "openrouter"
reviewer   = "anthropic/claude-opus-4.8"
verifier   = "anthropic/claude-haiku-4.5"
summarizer = "anthropic/claude-haiku-4.5"
```

Precedence for `report` is **CLI flag > manifest `[inference]` > env var >
config file > built-in default**, per field. `trusty-audit` writes this section
into every manifest it grounds, so a delivered package re-renders on the
provider that produced it instead of inheriting the host's
`~/.config/trusty-review/config.toml` — the failure this replaced was a
June-dated local `provider = "bedrock"` hijacking an OpenRouter engagement.

The manifest carries identity, **never a credential**: the key stays in the
environment (`OPENROUTER_API_KEY`). A render whose declared provider has no
credential stops before any repository is walked, and the message names the
provider — no other provider is substituted for the one selected.

The rendered report's Report Metadata table and its JSON twin both state which
models ran, per role, with `requested → ran` wherever the resolver adjusted an
id.

## Per-project config & review templates

`run` and `compare` auto-discover a `.trusty-review.toml` at the git root of
the code under review (the same git-root walk the trusty-search index
auto-derive already uses) — commit it alongside your source so
every contributor and CI run picks up the project's review standards with no
per-machine setup. Supported keys today are `[voice]` (`package`,
`principles`), `[review]` (`template`, see below) and `[[review.skills]]`
(repo review skills, see below); anything else in the
global config schema is trivially addable following the same pattern in
`crates/trusty-review/src/config/`.

```toml
# .trusty-review.toml — committed at the repo root
[voice]
package = "house"

[review]
template = "strict-security"
```

**Precedence** (highest to lowest): `--config <path>` (an explicit config file
always wins and skips repo discovery entirely) → the repo `.trusty-review.toml`
→ the relevant `TRUSTY_REVIEW_*` env var → the caller-selected config file
(`$XDG_CONFIG_HOME/trusty-review/config.toml` by default). When no repo file
exists, only the env var and the config file apply (the env var overrides the
config file). `--review-template` on the CLI is the single highest-precedence
override for the template name specifically.

### Named review templates

`--review-template <name>` (or `[review] template = "<name>"`) selects a
named markdown addendum appended to the layered PR-review system prompt.
Resolution mirrors the `report` subcommand's template UX: the
`<config_dir>/trusty-review/templates/review/<name>.md` user override wins,
else `instructions/trusty-review/templates/review/<name>.md` in the installed
content bundle (`tm content update`) — same pattern as `VoiceLoader` and the
report `TemplateLoader` — where `<config_dir>` is
[`dirs::config_dir()`](https://docs.rs/dirs/latest/dirs/fn.config_dir.html) —
concretely:

- Linux: `~/.config/trusty-review/templates/review/<name>.md` (or under
  `$XDG_CONFIG_HOME` if set)
- macOS: `~/Library/Application Support/trusty-review/templates/review/<name>.md`

One template ships in the content: `strict-security` (extra scrutiny on injection,
authn/authz, secrets, crypto, input validation, and supply-chain risk).

`name` (from any source — CLI, repo file, env var, or config file) must be a
bare identifier: only ASCII letters, digits, `-`, and `_` — no path
separators, `..`, or absolute paths. This is a deliberate security guard: a review-template or voice-package name can originate from a
repo-scoped `.trusty-review.toml`, which is attacker-controlled (any PR
author can add one), so a path-like value is rejected before it can ever be
used in a filesystem path join.

A review template only **appends** a structured addendum section — it never
replaces the stock grade scale, verdict table, or severity anchors. It
composes with (never replaces) the voice/principles layers, landing LAST in
the layering order:

```
stock base prompt → principles → voice addendum → review template
```

The review template is the most project-specific layer, so it reads as the
final word after the broader principles/voice guidance. Wholesale rubric
replacement is intentionally out of scope.

### Repo review skills

A repository can name review skills that `run` and the MCP `review_pr` tool
apply to its own pull requests. Each skill is one
`[[review.skills]]` entry, and its text lives in the same repository at
`.claude/skills/<name>/SKILL.md`:

```toml
[[review.skills]]
name = "rust-error-handling"
apply_to = ["crates/**/*.rs"]   # optional; omit or leave empty for the whole PR

[[review.skills]]
name = "release-notes"
```

```markdown
---
name: rust-error-handling
description: Flags new unwrap and expect calls in non-test Rust code.
---

When a changed file under `crates/` adds `unwrap()` or `expect()` outside a
test module, report one finding at the call site.
```

Rules:

- `name` must be a bare identifier (ASCII letters, digits, `-`, `_`) and must
  equal the `name` in the skill's frontmatter exactly. `description` and a
  body are required. Other frontmatter keys are ignored.
- `apply_to` globs match repository-relative paths: `*` and `?` stay within
  one path segment, `**` crosses segments. The skill applies when any changed
  file matches one glob.
- The config entries and every `SKILL.md` are read through git at the pull
  request's **base** commit, from the git root of the working directory. A
  pull request cannot add or edit the skill that reviews it; a new skill takes
  effect after it merges. The base commit must be present in the local
  checkout (`git fetch` it first). A `--base <ref>` review reads at that ref.
- A pull request from a fork loads no skill. When the base config lists
  skills, or cannot be read (including when the fork's base commit is not in
  the local checkout), the review says so; a repo that configures no skill
  gets no notice, fork or not.
- Each `SKILL.md` is capped at 8 KiB and all loaded skills together at 24 KiB.
  At most 32 entries are processed; the rest are skipped as one summary
  entry. A symlinked skill or skill directory is never followed, and each git
  read is killed after 10 seconds and skipped.
- A skill whose text holds a `<<<` or `>>>` run, or the reserved word
  `REPO-SKILL` in any spelling (case, Unicode hyphens, zero-width or
  fullwidth characters), is skipped as unreadable, so it cannot forge the
  fence around its own text.
- A skill problem never fails the review. A missing, invalid, over-cap,
  duplicate or non-matching skill, or a malformed entry (an unknown key, a
  wrong type), is skipped and named with its reason at the end of the review
  body, each name and reason inside a code span, so none of it renders as a
  mention, link or image. The section is capped at 8,000 characters.
- A base `.trusty-review.toml` that cannot be read (a git error or timeout,
  over 64 KiB, a symlink) or is not valid TOML is recorded as a
  `config_unreadable` skip and named in the body, so configured skills never
  drop silently. The other `.trusty-review.toml` keys are read as before.
- Loaded skills are appended after the review template as one fenced block
  labelled as untrusted repository guidance, followed by a statement that the
  verdict rules and output schema take precedence. The output schema itself
  is enforced by the model call.
- The review JSON gains an optional `repo_skills` object: `base_sha`, `fork`,
  `loaded` (`name`, `sha256` of the exact file bytes, `bytes`) and `skipped`
  (`name`, `kind`, `reason`). It is absent when no skill is configured.

The hosted webhook path loads repo skills too: it reads `.trusty-review.toml` and `.claude/skills/<name>/SKILL.md` through the GitHub Contents API at the PR base SHA (test `hosted_review_options_read_through_the_contents_api`). A fork PR gets no skill text.

#### Skills for a diff file or stdin: `--skills-repo` and `--skills-base-sha`

A `--local-diff` file or stdin diff has no base commit, so by default it loads
no repo skill. Two opt-in `run` flags name the repository and the base commit
(#13456, DOC-93 RS-53 to RS-57):

```bash
git diff origin/main...HEAD | trusty-review run --local-diff - --json \
  --skills-repo acme/billing \
  --skills-base-sha 0123456789abcdef0123456789abcdef01234567
```

- Each flag requires the other. Both conflict with the positional
  `OWNER REPO PR` form and with `--base`, which already have a base commit.
  Callers detect support by finding both flags in `run --help`.
- `.trusty-review.toml` and each `SKILL.md` are read at `--skills-base-sha`
  through the GitHub Contents API, the same reader the webhook uses, never as
  a fork. The working tree and the working directory are never read. All the
  rules above apply unchanged.
- The token is `GITHUB_TOKEN`, then `GH_TOKEN`, then `gh auth token`. It is
  never passed on the command line and never printed.
- A failure never fails the review or changes its exit code. It is a named
  skip in `repo_skills`: a `--skills-repo` that is not `OWNER/REPO`, a
  `--skills-base-sha` that is not 40 lowercase hex characters, or no token
  (kind `no_base`, no request made); a 401, 403, rate limit, 5xx, timeout or
  unreadable config (kind `config_unreadable`); the same failure on a skill
  file (kind `unreadable`). A 404 for the config counts as "no config" only
  when the commit is readable with the token; a misspelled or inaccessible
  repository is a `config_unreadable` skip.
- Loading stops after 30 seconds in total; a file not read by then is a
  named skip.
- With the flags, `repo_skills` is always present in `--json`. A repository
  with no `.trusty-review.toml`, or one listing no skill, gets no prompt
  block and no notice, and the record reads `"none_configured": true` with
  empty `loaded` and `skipped`. An absent `repo_skills` means skills were not
  checked. Without the flags, prompts and `--json` output are unchanged.

## Report generation

`trusty-review report` generates a CAST-style technical due-diligence report
from repository inspection — a structured markdown + JSON pair with executive
summary, per-application scorecards, findings by severity, risk registers, and
graph-ready datasets. Full design detail:
[docs/trusty-review/spec/report-generation.md](../../docs/trusty-review/spec/report-generation.md).

```bash
trusty-review report --manifest dd/acme.toml \
  --template cast --code-only --out /tmp/dd-reports
```

The pipeline lives in the library
(`trusty_review::report::run_report`), so this binary and `trusty-analyze
report` are two front doors onto one implementation.

### `--code-only`

A code-only audit reads a repository and nothing else. The switch does not
shorten the report — it makes the report say what it could not measure:

- A **non-code** section keeps its heading and states its boundary. The CAST
  template marks two: Peer Benchmark (needs CAST's proprietary corpus of
  scanned applications) and Next Steps (needs interviews with the delivery
  organization). Each renders `Out of scope for a code-only audit — requires
  <what it needs>, not available from repository inspection alone.`
- A **partial** section — code-derived but never cross-checked — keeps its data
  and gains `Inferred from code; not validated by interview or operational
  data.` The CAST template marks three: OSS/CVE exposure, License/IP risk, and
  Remediation Economics.
- The Report Metadata table states the scope, so a reader never has to infer it.
- Every synthesized section's instruction gains the same boundary, so the
  executive summary cannot recommend a process change the audit never measured.

A template declares its own regions with `<!-- code_only:non_code <reason> -->`
/ `<!-- code_only:partial -->`, each closed by `<!-- code_only:end -->`; no
section name is hardcoded in Rust. Regions must not nest — a region that opens
another region before its own `code_only:end` is left untransformed and logged,
exactly as one that is never closed. Without the switch both are ordinary
comments and the output is unchanged. Parser: `src/report/code_only.rs`.

`--code-only` can also be set by the manifest key `[report] code_only = true`
or the environment variable `TRUSTY_AUDIT_REPORT_CODE_ONLY`, which is how
`trusty-audit` passes an engagement's declaration down. The switch turns the
mode ON only — omitting it never widens a scope one of the other two declared.

### Manifest

A single TOML file drives the run: a `[report]` section (title, optional
`template`/`analyst`/`corpus`) plus one or more `[[repositories]]` entries.
Each repository declares **exactly one** of `path` (local checkout) or
`remote` (`owner/repo`, with optional `username` for attribution), plus an
optional `ref` and a pre-produced trusty-analyze `metrics` JSON file:

```toml
[report]
title = "Acme Technical DD"

[[repositories]]
name    = "Acme Web"
path    = "/path/to/local/checkout"   # OR remote = "owner/repo"
ref     = "main"
metrics = "acme-metrics.json"
```

Local `path` entries get deterministic git enrichment (branch, short SHA,
origin, dirty flag); missing deterministic data renders as an explicit honesty
marker (e.g. `not stated in source data`) rather than being invented — a
convention enforced throughout the deterministic fill (M1).

### `--synthesize` (M2, opt-in LLM synthesis)

Off by default — without it, output is the byte-for-byte deterministic M1
fill. `--synthesize` layers LLM-written prose onto the executive summary, Top
Risks table, and RED/AMBER finding narratives only; **GREEN findings are
never synthesized** (filtered out before the prompt is built, so it's a
structural guarantee, not a prompt instruction). It reuses the crate's
existing reviewer LLM provider (no new client/dependency). Any provider,
parse, or guardrail failure **fails closed** to the deterministic output with
a visible `synthesis: unavailable (<reason>)` note — never a partial-trusted
result. A deterministic numeric guardrail additionally rejects any
synthesized field that cites a figure not present in the underlying report
data.

### `--corpus` / `--corpus-add` / `--benchmark` (M3, benchmark corpus)

Opt-in, fully deterministic cross-repo percentile/quartile placement against
a local corpus of accumulated per-repository metrics snapshots (the
trusty-review analogue of CAST's Appmarq peer benchmark). Snapshots are
privacy-redacted — the source path/URL is stored as a basename only, never
the full path or remote URL. `--corpus <dir>` resolves the corpus location
(falling back to the manifest's `[report].corpus` key, then a per-user XDG
data directory); `--corpus-add` appends a snapshot per analyzed repository
after a successful run; `--benchmark` computes and fills percentile/quartile
placement tables. A corpus with fewer than 5 peers is never ranked — the
report discloses `benchmark: corpus too small (n=<peers>)` instead of a
fabricated placement (the small-n honesty gate).

### `--instructions <md>` (analyst brief)

`--instructions <file>` (precedence over manifest `[report].instructions`)
hands the generator a free-form markdown brief — focus areas, deal concerns,
questions. It is always recorded verbatim as an `## Analyst Instructions`
section; under `--synthesize` it is additionally injected as focus
directives that steer emphasis in the executive summary and RED/AMBER prose.
Instructions steer emphasis only — they never authorize invention and never
relax the numeric guardrail or the no-green rule. A missing file is a hard
error; an empty file warns and proceeds as absent.

### Inference-first output: repo scanning, provenance, section instructions

Without `--synthesize`, and even without an external trusty-analyze metrics
file, a local-path repository still gets a substantive report: `src/report/scan.rs`
computes a **measured** baseline directly from the checkout — tracked file
list (`git ls-files`, or a filtered walk for non-git paths), total LoC + a
per-language breakdown, file counts, and top declared dependencies from
`package.json`/`Cargo.toml`/`pyproject.toml`/`go.mod`. An external metrics
JSON is treated as enrichment layered on top of the scan — where both provide
a figure, the declared metrics win; where only the scan has it, the measured
figure fills the field.

Every substantive value in the rendered report carries a trailing **provenance
marker** — `⁽ᵐ⁾` measured (from the repo), `⁽ᵈ⁾` declared (manifest/analyst/metrics
input), or `⁽ⁱ⁾` inferred (LLM judgement grounded in repo evidence); a
genuinely-unknowable field is dropped rather than shown with a marker. A
one-line legend renders once near the top of the report.

Templates may override the instruction given to each of the three
LLM-synthesized sections (`executive_summary`, `top_risks`,
`finding_elaboration`) with a `<!-- instruct:<section_id> ... -->` comment
anywhere in the template file; the override replaces the built-in generic
instruction for that section only and never reaches rendered output (it is
stripped like any other non-`dataset:` comment). The analyst `--instructions`
brief still layers on top as an additive emphasis overlay.

Full detail on the scan heuristics, provenance model, and instruction
layering: [docs/trusty-review/spec/report-generation.md](../../docs/trusty-review/spec/report-generation.md).

### `--analyze` (deterministic trusty-analyze integration)

`--analyze` populates the metrics-driven sections (the complexity-distribution
chart + RED/AMBER findings) from an on-demand trusty-analyze daemon over its
derived Unix socket
without an LLM or a hand-authored metrics JSON. It is fully deterministic and
fail-open: any probe, fetch, or parse failure degrades to the built-in scan
rather than erroring — a missing analyze index is never fatal. Full detail:
[docs/trusty-review/spec/report-generation.md](../../docs/trusty-review/spec/report-generation.md).

### Mermaid charts (`--no-mermaid`)

Every populated Graph-Ready Data Appendix table (tagged with a
`<!-- dataset: <slug> | chart: <type> | x: … | y: … -->` marker) gets a
Mermaid chart rendered directly beneath it — `bar`/`stacked-bar` as
`xychart-beta`, `radar` as `radar-beta` (Mermaid ≥ 11.6), `heatmap` has no
Mermaid equivalent and falls back to a note. This is on by default, purely
deterministic (no LLM, no network) — a rendering pass over already-filled
table rows. Disable it with `--no-mermaid` or the manifest `[report] mermaid
= false` key (the flag always wins); with it disabled the report is
byte-identical to the pre-Mermaid output.

### Templates

Two vendor-neutral, placeholder-only templates ship in the instructional
content (`content/instructions/trusty-review/templates/`, installed by `tm
content update`): `report-technical-dd` (generic) and
`report-technical-dd-cast` (CAST-specific health factors, ISO-5055 domains,
Appmarq-style benchmarks). Override either by dropping a same-named file in
the XDG template override directory (`~/.config/trusty-review/templates/`,
checked before the content — same pattern as the reviewer's `VoiceLoader`).
Content that lacks or empties the chosen template stops `report` before any
repository is walked, naming the file and the remedy.

`--template` also accepts the short aliases `cast` (→ `report-technical-dd-cast`)
and `default` / `generic` (→ `report-technical-dd`), resolved before the
override directory is searched so an XDG override of the full name still wins.
Precedence: `--template` > manifest `[report].template` >
`TRUSTY_AUDIT_REPORT_TEMPLATE` > `report-technical-dd`.

### No-green-analysis convention

Across the whole report-generation feature, GREEN (healthy) findings are
rendered as a one-line topic list only — no elaboration, root-cause prose, or
recommendation ever attaches to a GREEN item, whether from deterministic fill
or LLM synthesis. This keeps every report focused on what's actually
actionable.

## Cargo features

| Feature | Default | Description |
|---------|---------|-------------|
| `http-server` | yes | `AppState` and the three review operations. The name is historical (no axum, no daemon); renaming it would break every consumer manifest for no behaviour |
| `mcp` | yes | MCP stdio JSON-RPC service (`mcp` subcommand) |
| `report` | yes | Deterministic technical due-diligence report generator (`report` subcommand) |

> The conformance back gate (above) is backed by **trusty-common**'s
> **`intent-source`** feature, which `trusty-review` enables unconditionally
> (it is part of the dependency declaration, not a `trusty-review` feature). That
> feature gates the shared intent-source resolver (ISR) so the other trusty-common
> consumers that do not need it pay nothing.

Slim build (review pipeline only, no DD report generator):

```bash
cargo install --git https://github.com/bobmatnyc/trusty-tools trusty-review \
  --locked --no-default-features --features http-server,mcp
```

## License

MIT — see [LICENSE](LICENSE).
