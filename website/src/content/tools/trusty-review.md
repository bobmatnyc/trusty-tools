## Get started

Setup takes two steps. You do not configure anything by hand.

1. **Run the installer.** It installs the binaries and content and sets up the
   harness. It does not start a session.

   Before you run it, install Claude Code, git, curl, tmux and python3 3.9 or newer. On Ubuntu, run `sudo apt-get update && sudo apt-get install -y curl ca-certificates git python3 tmux` (as root, leave out `sudo`), and install Claude Code separately.

   ```bash
   curl -sSf https://raw.githubusercontent.com/bobmatnyc/trusty-tools/main/install.sh | sh
   ```

   Then open a new terminal, or run `export PATH="$HOME/.cargo/bin:$PATH"`.

   On Linux, the installer does not start the memory and search services. Start them with `trusty-memory start` and `trusty-search start`. On Linux, `trusty-search start` may print Terminated and exit with status 143; the service still starts, and `trusty-search health` confirms it.

2. **Start the Architect.** The installer prints this as its next step:

   ```
   Next step:
     tm architect
   The Architect configures the rest.
   ```

The Architect configures the rest. The installer does every setup step that
has one right answer; the Architect handles the configuration that needs a
decision.

**Manual route.** Run `cargo install --git https://github.com/bobmatnyc/trusty-tools trusty-review --locked`, then `trusty-review run owner repo 123`.

## Context first, opinion second

A model handed a bare diff will find style nits and miss the thing that matters,
because the caller it breaks is in a file it never saw. trusty-review fixes the
input rather than the prompt: it retrieves code context from trusty-search and
complexity data from trusty-analyze before the reviewer model is called at all.

That is also why it will refuse. A review produced without that context is worse
than no review — it reads exactly like a real one. When a required dependency is
unreachable, a hosted review is skipped and the caller is told the reason, in a
shape distinct from any verdict so it cannot be mistaken for one.

## Point it at anything

- A GitHub pull request: `trusty-review run owner repo 123`.
- A ref range, with no manual diff step:
  `trusty-review run --base origin/main`.
- A patch on stdin: `git diff origin/main...HEAD | trusty-review run --local-diff -`.
- A checkout the search daemon has never seen, via `--source-root`.

Only a GitHub PR review can post a comment, and only once you turn dry-run off.
Every other source is dry-run by construction — a local diff cannot reach your
repository's review thread however it is invoked.

`trusty-review compare` runs the same diff past several models at once, which is
the honest way to decide whether a cheaper reviewer is good enough for your
codebase.

## A verdict, not a wall of prose

Every review returns a letter grade, a verdict — APPROVE, APPROVE with
reservations, REQUEST_CHANGES, BLOCK, or UNKNOWN when the diff was too truncated
to judge — and findings carrying their own severity and confidence. The verdict
is derived from the grade, then clamped so it can never come out weaker than the
findings' own severity floor already requires. Token counts and an estimated
cost ride along in the footer.

UNKNOWN exists deliberately. A reviewer that cannot see enough to form an
opinion should say so, not approve.

## Every finding is anchored or explained

A review result splits every finding, withheld findings included, into two
lists. `inline_comments[]` holds the findings that have an anchor in the diff.
`unanchored[]` holds the rest, each with the reason it has none. No finding
appears in both, and none is missing from both.

An `inline_comments[]` entry carries `path`, `line`, `side` (`LEFT` or
`RIGHT`), `severity`, `category` and `finding_index`. It may also carry
`start_line` for a multi-line anchor and `subject_type: file` for a file-level
anchor. `finding_index` counts the findings first, then the withheld findings.

An `unanchored[]` entry is `{finding_index, reason}`. The reason is one of:

- `off_diff`: the finding cites a line outside the diff.
- `no_line`: the finding cites no line, and its file is not in the diff.
- `deleted_line`: the finding cites a removed line that cannot anchor.
- `nit_cap`: a low-severity nit past the inline cap. It still appears in the
  summary.
- `withheld:<class>`: a gate withheld the finding. `<class>` names the gate.

The anchor rule is short. A finding anchors on the new side first. A finding
at a removed line with no new-side match anchors on `LEFT`. A finding with a
file but no line, where the diff names that file, gets a file-level anchor.

GitHub rejects a file-level comment in a review and fails the whole review.
When posting, trusty-review therefore lists file-level entries in the review
summary instead of as inline comments. The result JSON still reports them in
`inline_comments[]`.

The new fields are additive. A consumer written for the older JSON keeps
working.

## Every finding quotes its code

Each finding carries `quoted_snippet`: the code it is about, copied from its
cited `file` at `line`. The cited line must hold that code. If it does not, the
finding moves to the one line that does, or it is withheld.

A note the reviewer cannot quote code for, such as "confirm X is imported", is
not a finding. It goes in the result's `questions` list. No grade or verdict
reads that list. A finding with no quote is withheld before grading, and
`withheld_by_reason` counts it as `no_quote_pregate`.

A pregate drop is not a gate withhold. An APPROVE with no surviving finding
whose only withholds are `no_quote_pregate` reads `verdict_status: parsed`
and carries `pregate_only_approve: true`. `all_withheld` still means a gate
withheld at least one finding, alone or beside pregate drops. A review that
asks for changes stays `suppressed_reject` whatever the reason. The gate
count is `withheld_count` minus `withheld_by_reason.no_quote_pregate`.

These fields are additive and absent when empty or false.

## Standards that live in the repo

Drop a `.trusty-review.toml` at your repository root and every contributor and
CI run picks up the same review standards with no per-machine setup — a voice
package, and optionally a named template that appends extra scrutiny on top of
the stock rubric. Template names are validated as bare identifiers precisely
because that file is attacker-controlled: any PR author can add one.

A template only appends. It never replaces the grade scale, the verdict table,
or the severity anchors, so a project cannot quietly redefine what BLOCK means.

The same file can name review skills that live in the repository, at
`.claude/skills/<name>/SKILL.md`, each with optional `apply_to` path globs.
trusty-review reads the list and each skill at the pull request's base commit,
so a pull request cannot edit the skill that reviews it, and a fork pull
request loads none. A missing, invalid or oversized skill is skipped and named
in the review; it never fails the review.

## Due-diligence reports

`trusty-review report --manifest <file>` generates a structured technical
due-diligence report across one or more repositories: executive summary,
per-application scorecards, findings by severity, and graph-ready data
appendices in Markdown and JSON.

The default run is fully deterministic — measured from the checkouts themselves,
no model involved. `--synthesize` layers LLM prose over the summary and the
non-healthy findings only, and fails closed to the deterministic output rather
than emit a partially-trusted result. Every value carries a marker saying
whether it was measured, declared, or inferred, and a figure that appears
nowhere in the underlying data is rejected before it can reach the page.

The data appendix is not left as pipe tables alone. Each populated dataset
carries a declared chart type, and the renderer turns it into a Mermaid chart
under its table — an `xychart-beta` for bar and stacked-bar data, a `radar-beta`
for radar. That pass is pure rendering from the rows already in the table: no
model, no network. The table stays the authoritative source and the chart is a
derived view of it, so a dataset that stayed empty simply gets no chart.

`--analyze` fills the complexity sections from a running trusty-analyze daemon —
the complexity distribution and the RED/AMBER finding bands, mapped from the
daemon's own measurements rather than from prose. It fails open per dataset:
whatever answered is kept and whatever did not is named under Gaps & Caveats,
and a run where the daemon is absent falls back to the built-in scan and
produces the same output a run without the flag would.

## Telling it what to look for

A report can carry an analyst brief: a free-form markdown file naming the focus
areas, the concerns to chase, and the questions this particular review has to
answer. Pass it with `--instructions <path>`, name it under the manifest's
`[report].instructions` key, or drop a file called `instructions.md` next to
`manifest.toml` and it is picked up with no flag and no key. Those three are a
precedence order, highest first.

The brief is recorded verbatim in the report as its Analyst Instructions
section, so every report says what it was asked to look for. Under
`--synthesize` it also steers where the prose puts its emphasis. What it cannot
do is loosen a guard: a figure the numeric guardrail cannot trace back to the
collected data is withheld whether or not the brief asked for it, and the report
discloses the withholding. Leave the file out and the run is unchanged.
[The instructions.md guide](/docs/guides/audit-instructions) has the mechanism
and a template to start from.
