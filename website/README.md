# trusty-tools website

The public marketing and documentation site, deployed to Vercel from this
subdirectory. SvelteKit + Svelte 5 runes + Tailwind, themed with Foundry v2.

Cargo does not see this directory — the workspace glob in the root
`Cargo.toml` is `crates/*` — so nothing here affects a Rust build.

## Local development

```bash
cd website
pnpm install
pnpm dev        # http://localhost:5173
```

| Command             | What it does                                                                     |
| ------------------- | -------------------------------------------------------------------------------- |
| `pnpm dev`          | Dev server with HMR                                                              |
| `pnpm build`        | Production build into `.vercel/output/`                                          |
| `pnpm preview`      | Serve the production build locally                                               |
| `pnpm check`        | `svelte-check` typecheck                                                         |
| `pnpm lint`         | `prettier --check` + `eslint`                                                    |
| `pnpm format`       | Rewrite with Prettier                                                            |
| `pnpm test`         | Vitest `unit` + `smoke`: the code suites, none of which read the repository      |
| `pnpm test:corpus`  | Vitest `corpus`: every suite that DOES — changelog, docs, flagship, crate claims |
| `pnpm check:tokens` | Repo-wide Foundry drift gate (`scripts/check_token_drift.mjs`)                   |

pnpm `9.15.9`, pinned in `packageManager` to match the seven UI packages under
`crates/*/ui/`.

🟡 Run `pnpm test` by hand from INSIDE `website/` before pushing, where pnpm is
pinned. The workflow runs Node 22 — a newer local Node reports spurious
`localStorage` failures in `theme.test.ts`. (Moved from `CLAUDE.md` by #7423.)

`pnpm test` runs in CI as `.github/workflows/website-tests.yml` (#5200), on
Node 22 with Chromium installed for the mobile-overflow smoke test. It is a
separate workflow rather than a leg on `ci.yml`'s `ui-checks` matrix because
`scripts/detect-docs-only.sh` buckets `website/**` as docs-only, and every
`ui-checks` step is gated on `docs_only != 'true'` — a leg there would skip on
exactly the PRs it exists to check.

That workflow's three jobs carry no `paths:` filter: each runs every time and
gates only its costly steps on `scripts/ci-website-relevance.sh`, so a
changelog fragment or a `src/content/**` edit no longer drags the whole suite
behind it. Every suite that reads real repository content is its own project
and its own check — `pnpm test:corpus`, reported as `Website content corpus`,
which is the content gate a docs, `src/content/**` or changelog change owes.
A test that walks `crates/**`, `docs/**` or `src/content/**` belongs in a
`*.corpus.test.ts` file; the `unit` project excludes them by name. Policy and
the DOCS-ONLY definition:
[docs/reference/ci-gates.md](../docs/reference/ci-gates.md).

### `pnpm.overrides` — do not remove without checking Dependabot

Four transitive pins in `package.json`. Each exists to hold a security floor
no direct dependency reaches on its own, so dropping one reopens an alert.

| Override                            | Why                                                                                                                                                                                                                                                                                                                 |
| ----------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `cookie ^0.7.2`                     | GHSA-pxg6-pf52-xh8x. SvelteKit still declares `cookie ^0.6.0` and resolves 0.6.0; kit [#13037](https://github.com/sveltejs/kit/pull/13037) stopped overriding the default decoder precisely so consumers can raise this themselves. Bumping SvelteKit does not fix it — 2.6.2 moved to `^0.7.0` and 2.6.3 reverted. |
| `minimatch@>=7.0.0 <11.0.1 ^11.0.1` | Dependabot #415. Reached only through `glob` and `@typescript-eslint/typescript-estree` (dev/build). Scoped to the vulnerable range so eslint's `minimatch 3.x` stays.                                                                                                                                              |
| `nanoid ^3.3.18`                    | GHSA-2v37-7h3g-55p8. Reached only through `postcss`, which floors it at `^3.3.11`.                                                                                                                                                                                                                                  |
| `postcss ^8.4.31`                   | GHSA-fxqj-rqcc-2cmp / GHSA-r28c-9q8g-f849. Currently satisfied without the pin; it is a floor guard, not a correction.                                                                                                                                                                                              |

## Vercel project settings

The production domain is `trustytools.dev`, assigned in the Vercel project's
Domains setting — not in `vercel.json`, which adapter-vercel does not require
for a domain — and `SITE_URL` in `src/lib/site.ts` is the single in-repo
source of the canonical origin every page's canonical link and `og:url` use.

Three settings must be configured on the Vercel project. Only the first is
obvious; the other two produce confusing failures when missing.

| Setting                                            | Value     |
| -------------------------------------------------- | --------- |
| Root Directory                                     | `website` |
| Include source files outside of the Root Directory | **ON**    |
| Ignored Build Step                                 | see below |

**Include source files outside of the Root Directory** is not optional. The
documentation reader ([#5098](https://github.com/bobmatnyc/trusty-tools/issues/5098))
reads `docs/public-manifest.tsv` and the Markdown it points at, both of which
live above `website/`. With the setting off the build container has no
`../docs`, and the reader fails with `FAIL NO-REPO-ROOT …` naming this exact
setting — see `src/lib/docs/README.md`. The flagship pages
([#6960](https://github.com/bobmatnyc/trusty-tools/issues/6960)) read from the
same place through `include` directives, so the setting covers both.

### Ignored Build Step

```
git diff --quiet HEAD^ HEAD -- website/ docs/ Cargo.lock ':(glob)crates/*/Cargo.toml'
```

Vercel skips the build when this exits 0. Most commits in this repository touch
only Rust source, so a path filter is what keeps the deploy count sane.

**A crate release must redeploy the site.** An earlier revision of this file
filtered on `website/ docs/` alone, which is backwards for that goal: publishing
a crate bumps `crates/<name>/Cargo.toml` and `Cargo.lock` and touches neither
filtered path, so the site would have gone stale indefinitely. The two release
paths are therefore in the filter.

| Change                                       | Deploys? |
| -------------------------------------------- | -------- |
| Anything under `website/`                    | yes      |
| Anything under `docs/`                       | yes      |
| A crate version bump (`crates/*/Cargo.toml`) | yes      |
| A dependency change (`Cargo.lock`)           | yes      |
| Rust source, tests, benches                  | no       |
| CI workflows, hooks, `.claude/`              | no       |
| Root `README.md`, `CLAUDE.md`                | no       |

`Cargo.lock` over-triggers a little — a dependency bump redeploys an unchanged
site. That is the cheap direction to be wrong in, and it is what makes the
filter catch a release regardless of how the version bump was staged.

Each deploy re-pins the reader's outbound repository links to
`VERCEL_GIT_COMMIT_SHA`, so a redeploy is not a no-op even when no published
page changed: the permalinks move to the commit that was actually released.

The framework preset is SvelteKit; build command, output directory, and install
command are all detected — leave them on their defaults.

## Analytics

Vercel Web Analytics, wired in `src/routes/+layout.svelte`:

```ts
injectAnalytics({ mode: dev ? 'development' : 'production' });
```

Enable **Web Analytics** on the Vercel project or the beacon 404s — the script
is served by the platform, not built into the bundle.

Two properties are worth knowing, because both look surprising:

- **Nothing is added to the prerendered HTML.** `injectAnalytics` returns early
  unless `$app/environment`'s `browser` is true, so the beacon is a `<script>`
  appended to `document.head` at hydration. The build smoke test's HTML walk
  cannot see it; a separate assertion reads the JS bundle instead.
- **The beacon stays first-party.** In `production` mode the script is
  `/_vercel/insights/script.js`, which Vercel proxies from the site's own
  origin, so the site still loads no third-party subresource. Only
  `development` mode reaches off-site, for the debug script on
  `va.vercel-scripts.com` — that is what `mode` exists to prevent shipping, and
  what `tests/build-smoke.test.ts` pins.

The `mode` argument is not decoration. Left at its default `auto`, the package
infers the environment from `process.env.NODE_ENV` inside the browser bundle;
passing SvelteKit's own `dev` flag keeps the decision at build time where it is
inspectable.

### Download events

`src/lib/analytics/downloads.ts` sends the Google tag in `src/app.html` one
`tool_download` event per click on a file: a link under `/downloads/`, or an
asset attached to a release in a bobmatnyc repository. A release page, an
install page and a copied command are not downloads.

| Parameter       | Value                                        | Example                             |
| --------------- | -------------------------------------------- | ----------------------------------- |
| `tool`          | From the file name, else the release tag     | `architect-communication`           |
| `version`       | From the file name, else the release tag     | `0.1.0`                             |
| `platform`      | Target in the file name; absent when none    | `aarch64-apple-darwin`              |
| `download_file` | File name, without its URL                   | `architect-communication-0.1.0.zip` |
| `source_page`   | Path of the page clicked on, without a query | `/articles/the-architect`           |
| `cta`           | Text of the link                             | `Download`                          |

**Count `tool_download` only.** GA4 can also send its automatic `file_download`
for the same click ([enhanced measurement](https://support.google.com/analytics/answer/9216061)).
`file_download` is a [reserved name](https://support.google.com/analytics/answer/13316687),
so the two events stay apart, and their file parameters differ on purpose.
Adding both, or reading "All events", counts a click twice. An editor of the
property can turn off "File downloads" in the data stream's enhanced
measurement settings.

Each parameter needs an event-scoped custom dimension in GA4 before reports
show it.

`mayAnalyticsBeSent()` in `src/lib/analytics/consent.ts` decides whether the
event is sent. It refuses on Global Privacy Control, Do Not Track, and a stored
"denied". It does not control the page tag or the automatic events.

## Theme

`docs/design/UI/design-system/tokens.css` is the canonical Foundry v2 source.
`src/app.css` transcribes its hex values into Tailwind's space-separated
`R G B` triple convention, consumed as `rgb(var(--color-*) / <alpha-value>)`.
That form is required: a bare `var(--color-*)` silently generates no rule for
an opacity-modified utility like `bg-foundry-primary/10`.

- Light tokens: `:root` · dark tokens: `.dark`
- `src/lib/theme/index.ts` is the only writer of the `.dark` class on `<html>`,
  matching `darkMode: 'class'` in `tailwind.config.js`.
- `src/app.html` inlines a pre-paint snippet that sets the same class from the
  same `localStorage` key, so a dark-mode reader never sees a cream flash.
- `src/lib/theme/tokens.test.ts` fails on any drift from the canonical file.
  This package is not yet registered in `scripts/check_token_drift.mjs` — that
  entry lands with [#5103](https://github.com/bobmatnyc/trusty-tools/issues/5103).

### Three tokens that do not clear WCAG AA in light mode

All three are canonical values, not transcription errors, and the layout works
around them. `tokens.test.ts` pins the numbers so a future palette revision
surfaces here; `src/lib/docs/prose-contrast.test.ts` re-derives them and fails
if the documentation CSS reintroduces one.

| Pair                                           | Ratio  | Consequence                                               |
| ---------------------------------------------- | ------ | --------------------------------------------------------- |
| `--trusty-text-muted` on `--trusty-content-bg` | 3.87:1 | Small labels use `text-secondary` (5.85:1) instead        |
| `--trusty-accent` on `--trusty-surface-raised` | 4.50:1 | The raised band carries no accent-coloured body text      |
| `--trusty-warning` on `--trusty-content-bg`    | 3.18:1 | The warning token is not used for text on the page ground |

The accent one has a concrete consequence in the docs: a link on the raised
surface would be 4.50:1, so table heads use the **card** ground (5.47:1) and the
raised surface appears only under a fenced code block, which cannot contain a
link. Everything else clears AA in both themes; the accent clears the 3:1
non-text minimum, so it — never a border token (1.42:1) — carries the focus ring.

## Backdrop

`SiteBackdrop.svelte` draws the trusty robot faintly behind every page, from the
files in `static/backdrop/`: `landscape` has the robot on the left and plain sky
on the right, `portrait` is the robot's head with the sky extended upward to 1:2.
The opacity is set per theme in the component.
In light mode a mask fades it under the text column so text and links keep
4.5:1; on a phone the column is the whole screen.

## Fonts

IBM Plex Sans, Chakra Petch, and IBM Plex Mono are self-hosted from
`static/fonts/` with their OFL licences. There is no CDN reference anywhere;
the build smoke test asserts the rendered HTML contains no `fonts.googleapis.com`
or `fonts.gstatic.com`.

These files are a byte-identical **second copy** of
`crates/trusty-agents/ui/public/fonts/`. Consolidating the two is worth doing
once a third consumer appears — [#3492](https://github.com/bobmatnyc/trusty-tools/issues/3492)
tracks replacing copy-paste distribution of Foundry assets with a real package.

## The flagship tool pages

`/tools/<slug>` serves seven pages, all rendering their prose from markdown.
The home page cards six of them, the `TOOLS` records with `highlighted: true`
(`FLAGSHIPS` in `src/lib/site.ts`). trusty-analyze has `highlighted: false`:
it keeps its page, its docs and its `/whats-new` section, and has no card.
`tga` and `trusty-audit` had pages too — `trusty-audit`'s was the one still
Svelte, its copy embedding live `CopyButton` components next to the commands
an operator has to run — until both moved to their own site in #8507.

| To change                          | Edit                                 |
| ---------------------------------- | ------------------------------------ |
| What a flagship page SAYS          | `src/content/tools/<slug>.md`        |
| Its tagline, lede, or fact cards   | `src/lib/tools.ts`                   |
| The hero, install block, or footer | `src/lib/components/ToolPage.svelte` |

A crate README is not a source for any of them — nothing in the build reads one.

One route serves all seven: `src/routes/tools/[slug]/`, whose `entries` are the
markdown files themselves, so adding `src/content/tools/<slug>.md` for a slug
already in `TOOLS` is the whole of adding a page. A page whose copy needs live
Svelte can still take its own static route instead, which takes precedence
over `[slug]` — markdown cannot express an embedded component.

`src/lib/flagship/content.ts` does the rendering, through the **same**
remark/rehype pipeline as the documentation reader below — so a table, a fenced
block, and the `RAW-HTML` metavariable gate all behave identically on both
surfaces, and a broken link fails the build on both. Two deliberate
differences:

- **Root-relative links are allowed**, checked against an allowlist built from
  the routes this build knows about (nav links, every `/docs` route, every
  `/tools/<slug>`). A `docs/` page still refuses them, because that source is
  read on GitHub as often as on the site. An unknown path fails
  `UNKNOWN-SITE-ROUTE`.
- **Heading ids are unique across a page's sources**, not per file. The pieces
  are concatenated into one document, where a second `id="cost-savings"` is
  unreachable and its anchor silently lands on the first. A collision fails
  `DUP-HEADING-ID`.

### Including a `docs/` file

A line that is nothing but

```
<!-- include: docs/trusty-mpm/statusline-savings.md -->
```

renders that file at that point. It is how one source publishes on two
surfaces: `docs/trusty-mpm/statusline-savings.md` is a `/docs` page in its own
right AND the Cost savings section of `/tools/trusty-mpm`. The included file's
opening `<h1>` is dropped — that heading titles its `/docs` page, and the
flagship page already has one in its hero.

Includes are one level deep, and the path is repo-relative. A directive naming
a file that does not exist, or one escaping the repository, fails
`BAD-INCLUDE`.

## Tutorials

`/tutorials` lists the articles with `kind: tutorial`, by their `order` field;
each one renders through `/articles/[slug]` and stays off the home page. The
format the writing project follows is
[src/lib/articles/tutorial-format.md](src/lib/articles/tutorial-format.md),
an internal file that is not published.

## The documentation reader

`/docs` serves the 27 pages `docs/public-manifest.tsv` publishes. The manifest
is the whole boundary: the site enumerates it and never walks `docs/`, so an
unlisted file has no prerendered output and no URL.

Everything is built in Node at build time and prerendered to static HTML —
there is no runtime filesystem route, and the only connection a published page
opens is the analytics beacon below. Relative links are rewritten to site routes
when the target is published and to commit-pinned GitHub permalinks when it is
not; a link that resolves to nothing fails the build.

`src/lib/docs/README.md` carries the link rule, the failure-code table, and the
rendering pipeline.
