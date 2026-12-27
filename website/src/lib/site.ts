/**
 * Why: keeping the landing page's factual content in one typed module makes it
 * reviewable as data rather than as markup, and gives every claim a single
 * place to be checked against its source. Every string below is drawn from the
 * repository root `README.md` or `CLAUDE.md` — nothing here is a product
 * promise, benchmark, or roadmap item invented for the site.
 *
 * What: navigation, external URLs, the flagship-server summaries, the crate
 * lineup, and the install commands rendered by `src/routes/+page.svelte`.
 *
 * Deliberately omitted: the crate COUNT. Root `README.md` says "21 crates"
 * while `crates/` currently holds 27 directories, so any number printed here
 * would ship one of two wrong answers and drift again on the next crate.
 *
 * Test: `src/lib/site.test.ts` grounds each install command in the repository
 * rather than in prose docs — the bootstrap URL resolves to a tracked file,
 * `cargo install --path` names a real crate, `tctl` names real stable-set
 * members — and pins the MSRV and Tier-1 platforms against their source of
 * truth.
 */

import { TOOLS, type Tool } from './tools';

export const GITHUB_URL = 'https://github.com/bobmatnyc/trusty-tools';

/**
 * Why: the canonical link and `og:url` on every page need one origin, set
 * once, so a future domain change is a single edit rather than a grep-and-fix
 * across every route (#8203).
 * What: the production origin, owner-assigned in the Vercel project's Domains
 * setting — no `www.`, no trailing slash. `src/routes/+layout.svelte`
 * appends `$page.url.pathname` to build the per-page canonical URL.
 */
export const SITE_URL = 'https://trustytools.dev';

/**
 * Why: "MPM" is explained in one place, and prominent mentions link to it.
 * What: the "MPM — Multi-Agent Project Manager" section of
 * `src/content/tools/trusty-mpm.md`. The fragment is that heading's slug, so
 * rewording the heading breaks this link and every markdown link to it.
 * Test: `flagship/content.corpus.test.ts`, "defines MPM first on the trusty-mpm
 * page, at the anchor the site links to".
 */
export const MPM_DEFINITION_HREF = '/tools/trusty-mpm#mpm--multi-agent-project-manager';

/**
 * Rendered by both `SiteHeader.svelte` and `SiteFooter.svelte`, which is why
 * the list lives here rather than in `+layout.svelte`.
 */
export const NAV_LINKS: { href: string; label: string }[] = [
	{ href: '/', label: 'Home' },
	{ href: '/docs', label: 'Docs' },
	// Tutorial pages render at `/articles/<slug>`; this is their list. The
	// label is short because "Tutorials" overflowed the 768px header row.
	{ href: '/tutorials', label: 'Learn' },
	// The roadmap is a `/docs` page (`docs/public-manifest.tsv`, route
	// `/roadmap`); `site.corpus.test.ts` fails if that entry goes away.
	{ href: '/docs/roadmap', label: 'Roadmap' },
	{ href: '/whats-new', label: "What's new" },
	// #6268: the migration page is top-level rather than under `/tools/`
	// because its reader is choosing between two tools, not reading about one.
	{ href: '/claude-mpm-migration', label: 'From claude-mpm' }
];

/**
 * Why: a plain prefix test marks two links current on `/docs/roadmap` — both
 * `/docs` and `/docs/roadmap` match — and a page must carry one
 * `aria-current="page"`.
 * What: the `NAV_LINKS` href that owns `pathname`: an exact match, else the
 * longest href that prefixes it at a `/` boundary. `/` matches only itself.
 * Returns `undefined` when no link owns the path.
 * Test: `site.test.ts` (`marks exactly one nav link current`).
 */
export function currentNavHref(pathname: string): string | undefined {
	let best: string | undefined;
	for (const { href } of NAV_LINKS) {
		const owns =
			pathname === href || (href !== '/' && pathname.startsWith(href.replace(/\/$/, '') + '/'));
		if (owns && (best === undefined || href.length > best.length)) best = href;
	}
	return best;
}

/**
 * The crates carded on the landing page: the `TOOLS` records with
 * `highlighted` set. The records live in `./tools` because the `/tools/` pages
 * need more per-crate detail than a card does, and a second copy here would
 * drift. A record with `highlighted: false` (trusty-analyze) keeps its page.
 */
export type Flagship = Tool;
export const FLAGSHIPS: Flagship[] = TOOLS.filter((tool) => tool.highlighted);

/**
 * The flagships whose release history drives the "What's new" surfaces — the
 * strip on each landing-page card, and `/whats-new`.
 *
 * Why a subset rather than `FLAGSHIPS`: `$lib/changelog/site` fails the build
 * for a crate whose `CHANGELOG.md` parses to zero release sections, because an
 * empty section is indistinguishable from "nothing shipped" — a `publish =
 * false` crate that ships a signed binary via install script rather than
 * crates.io still joins this set (`Tool.released`) once its own CHANGELOG.md
 * carries a real release heading.
 *
 * Filtered from `TOOLS`, not `FLAGSHIPS`, so a tool off the landing page
 * (trusty-analyze) keeps its `/whats-new` section.
 */
export const RELEASED_FLAGSHIPS: Flagship[] = TOOLS.filter((f) => f.released);

export interface CrateGroup {
	group: string;
	crates: { name: string; description: string }[];
}

/**
 * Why: what a visitor wants below the flagship cards is "what else can I
 * install, and what is coming" — not an inventory of every workspace member.
 * Internal plumbing is deliberately absent: shared libraries (`trusty-common`,
 * `trusty-progress`), private launchers, release tooling, and sidecars that
 * are installed BY another crate rather than on their own (`trusty-embedderd`,
 * whose own README says it is not installed standalone) have nothing to offer
 * a reader here. The flagships are carded above and are not repeated.
 *
 * What: two groups, split on release state rather than on subject matter.
 * Placement was checked per crate against crates.io and this repository's
 * release tags on 2026-08-08, not inferred from version numbers —
 * `trusty-assistants` (formerly trusty-agents) reads 0.38.6 in its manifest while having no tag and no
 * crates.io release at all.
 *
 * Deliberately omitted here, like the crate COUNT above: any per-crate version
 * number. A number TYPED INTO THIS FILE is stale the next time that crate
 * ships. The flagship cards do now show one, and that is not a reversal of
 * the same rule — `$lib/changelog` derives it from the crate's own
 * `CHANGELOG.md` at build time, so it cannot disagree with the repository. The
 * rule is "never hand-write a version", not "never show one".
 */
export const CRATE_GROUPS: CrateGroup[] = [
	{
		group: 'Also shipped',
		crates: [
			{ name: 'trusty-installer', description: 'The tctl install and upgrade control plane' },
			{ name: 'trusty-console', description: 'Web dashboard over the trusty services you run' },
			{ name: 'trusty-analyze', description: 'Code-analysis sidecar to trusty-search' },
			{ name: 'trusty-gworkspace', description: 'Google Workspace MCP server' }
		]
	},
	{
		group: 'In development',
		crates: [
			{ name: 'trusty-channels', description: 'Chat-channel MCP servers, starting with Slack' },
			{ name: 'trusty-sld-lint', description: 'Linter for spec-linked documentation' },
			{ name: 'trusty-code-gui', description: 'Desktop shell for the tcode daemon' }
		]
	}
];

export interface InstallOption {
	id: string;
	title: string;
	note: string;
	command: string;
}

/**
 * Why: an earlier revision took these from root `README.md` and
 * `docs/installation-tiers-draft.md`. Neither is a trustworthy source — the
 * draft is self-labelled and excluded from publication, and the README
 * undercounts the tap and omits a supported platform. The verified source is
 * `docs/research/install-paths-by-audience.md` (#5109), which checked all nine
 * install paths against crates.io and the release tooling and recommends
 * centring on `tctl`. Every command below was additionally re-verified on
 * 2026-08-07; see `site.test.ts` for what is machine-checked.
 *
 * What: three paths, in the order the research recommends them.
 */
export const INSTALL_OPTIONS: InstallOption[] = [
	{
		// install.sh is tracked at the repo root and its raw URL returns 200;
		// `tctl install trusty-search --dry-run` resolves and exits 0.
		id: 'tctl',
		title: 'Bootstrap, then tctl',
		note: 'Recommended. No Rust toolchain needed on a supported platform. Resolves the runtime dependency graph, and keeps macOS signing grants stable across upgrades. Needs git, python3 3.9 or newer and tmux; running the Architect also needs Claude Code.',
		command:
			'curl -sSf https://raw.githubusercontent.com/bobmatnyc/trusty-tools/main/install.sh | sh\ntctl install'
	},
	{
		// Tap `bobmatnyc/homebrew-trusty` carries ten formulae; every
		// darwin-arm64 asset URL returned HTTP 200 on 2026-08-07. The
		// fully-qualified formula name is what the tap's own README documents.
		id: 'homebrew',
		title: 'Homebrew',
		note: 'Ten formulae in the tap. Installs one binary, without the dependency resolution tctl does.',
		command: 'brew tap bobmatnyc/trusty\nbrew install bobmatnyc/trusty/trusty-search'
	},
	{
		// `cargo install --path` — never `cargo build` plus a copy. A plain `cp`
		// over an on-PATH binary leaves a stale macOS cdhash cache and the next
		// exec is SIGKILLed (CLAUDE.md, "CRITICAL macOS note").
		id: 'cargo',
		title: 'From source',
		note: 'Requires Rust 1.94. cargo install writes atomically — never copy a built binary onto your PATH on macOS.',
		command:
			'git clone https://github.com/bobmatnyc/trusty-tools\ncd trusty-tools\ncargo install --path crates/trusty-search --locked'
	}
];

/** The twelve `stable_set.rs` members, in order. `tctl install` skips trusty-events. */
export const STABLE_SET = [
	'trusty-search',
	'trusty-memory',
	'trusty-analyze',
	'trusty-review',
	'tga',
	// #10975: the optional event-bus daemon (ADR-0065); internal, not published, so
	// `tctl install` and `tctl upgrade` skip it (#10130).
	'trusty-events',
	'trusty-console',
	// #12265: the Architect's scheduler and tools, optional and non-daemon, before trusty-mpm.
	'trusty-architect',
	// #12262: a CLI the agents call; installed before trusty-mpm.
	'trusty-summarizer',
	// #13675: the browser broker and MCP server tm sets up; installed before trusty-mpm.
	'trusty-browser',
	'trusty-mpm',
	// #5805: the control plane installs itself, and is last in the Rust order.
	'trusty-installer'
];

/**
 * MSRV is `rust-version` in the root Cargo.toml. Platforms are the three
 * Tier-1 triples in `crates/trusty-installer/src/download/platform.rs` — root
 * README.md lists only two and omits Linux arm64.
 */
export const FACTS: { label: string; value: string }[] = [
	{ label: 'License', value: 'MIT' },
	{ label: 'MSRV', value: 'Rust 1.94' },
	{ label: 'Prebuilt for', value: 'macOS arm64, Linux x86_64, Linux arm64' }
];
