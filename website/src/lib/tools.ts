/**
 * Why: the flagship crates each get a page under `src/routes/tools/`, and the
 * landing page cards link into them. Keeping the shared per-tool facts here
 * means the card and the page can never disagree about a crate's name, package
 * flag, install command, or docs link.
 *
 * What: one `Tool` record per flagship — the FACTS a page's chrome needs. The
 * PROSE lives in markdown, one file per slug under `src/content/tools/`, and is
 * rendered by `$lib/flagship/content`; nothing in this file is page copy.
 *
 * Sourcing rule: every string below was checked against the crate's own
 * source — `Cargo.toml`, the clap subcommand enums, the MCP tool descriptor
 * tables — not against a README. The crate READMEs carry several claims that
 * do not survive that check (a `TRUSTY_ALLOW_UNLISTED` bypass no production
 * code reads, a `search_code` tool that does not exist, stale tool counts),
 * so a README sentence is a draft here, never a source.
 *
 * Test: `src/lib/tools.test.ts` re-derives the crate directory, the package
 * name, the docs route, and the install target from the repository.
 */

/**
 * The workspace bootstrap, printed above every `tctl install` line.
 *
 * `$lib/site`'s `INSTALL_OPTIONS` carries the same URL for the landing page and
 * is the copy `site.test.ts` resolves against a tracked file.
 */
const TCTL_BOOTSTRAP =
	'curl -sSf https://raw.githubusercontent.com/bobmatnyc/trusty-tools/main/install.sh | sh';

/**
 * How a crate is installed, and therefore what its Install section prints.
 *
 * Why a union rather than one string: `tctl` manages the crates in
 * `STABLE_SET`, but a `publish = false` crate that ships its own bootstrap
 * script is not a `STABLE_SET` member. Flattening both into a single command
 * string would leave the tctl prose on a page whose crate tctl cannot
 * install. trusty-code uses `'script'` for its crates.io install. A crate with
 * no release has no command to print, so `'none'` carries only the note.
 */
export type ToolInstall =
	| {
			via: 'tctl';
			/** `tctl install <target>`. Must be a `STABLE_SET` member. */
			target: string;
	  }
	| {
			via: 'script';
			/** The crate's own install one-liner, printed verbatim. */
			command: string;
			/** One sentence under the Install heading, in place of the tctl prose. */
			note: string;
	  }
	| {
			via: 'none';
			/** Why there is nothing to install, shown under the Install heading. */
			note: string;
	  };

export interface Tool {
	/** Route segment: the page lives at `/tools/<slug>`. */
	slug: string;
	/** Crate DIRECTORY name under `crates/` — not always the package name. */
	name: string;
	/** `cargo … -p <package>`; `crates/trusty-git-analytics` is package `tga`. */
	cargoPackage: string;
	tagline: string;
	/** Landing-page card bullets. */
	points: string[];
	/** One-line summary for the page hero and its `<meta name="description">`. */
	lede: string;
	/** How the page's Install section reads. */
	install: ToolInstall;
	/**
	 * Short label/value pairs `ToolPage.svelte` renders under the lede.
	 *
	 * Here rather than in the page component because one shell now serves every
	 * markdown-driven flagship (`src/routes/tools/[slug]/`), so there is no
	 * per-tool `.svelte` file left to hold them.
	 */
	facts: { label: string; value: string }[];
	/**
	 * Whether this crate has a published release, and so appears on the
	 * release-driven surfaces — the card's "What's new" strip and `/whats-new`.
	 *
	 * `$lib/changelog/site` fails the build for a crate whose `CHANGELOG.md`
	 * parses to zero release sections, so a crate that has never shipped cannot
	 * be in them. Flip this to `true` in the same change that cuts a new
	 * flagship's first release, and both surfaces pick it up.
	 */
	released: boolean;
	/**
	 * Whether the landing page cards this tool (`$lib/site`'s `FLAGSHIPS`).
	 * `false` keeps the tool page, its docs and its `/whats-new` entry, and
	 * drops only the card.
	 */
	highlighted: boolean;
	/**
	 * The doc reader's page for this crate, at `/docs/tools/<crate>` — a
	 * different URL from this page by one path segment. `null` for
	 * trusty-review, which publishes no doc page.
	 */
	docsPath: string | null;
}

/**
 * The command block a tool's Install section prints.
 *
 * Why here and not in the component: `tests/build-smoke.test.ts` asserts the
 * built page contains it, and re-deriving the two-line tctl form there would be
 * a second implementation of this concatenation. `null` for a tool with no
 * release, which has nothing to install.
 */
export function installCommand(tool: Tool): string | null {
	switch (tool.install.via) {
		case 'tctl':
			return `${TCTL_BOOTSTRAP}\ntctl install ${tool.install.target}`;
		case 'script':
			return tool.install.command;
		case 'none':
			return null;
	}
}

export const TOOLS: Tool[] = [
	{
		slug: 'trusty-search',
		name: 'trusty-search',
		cargoPackage: 'trusty-search',
		tagline: 'Hybrid code search',
		points: [
			'BM25, vector, and knowledge-graph retrieval fused with Reciprocal Rank Fusion',
			'One machine-wide daemon, unlimited named project indexes',
			'Query-intent routing across definition, usage, conceptual, and bug/debt lookups',
			'Branch-aware ranking and caller/callee chain expansion'
		],
		lede: 'Three retrieval lanes over one corpus, fused into a single ranking, served by one daemon for every project on the machine.',
		facts: [
			{ label: 'Package', value: 'trusty-search' },
			{ label: 'Transport', value: 'Unix socket (HTTP optional)' },
			{ label: 'Languages parsed', value: '14 tree-sitter grammars' },
			{ label: 'MCP tools', value: '24' }
		],
		install: { via: 'tctl', target: 'trusty-search' },
		released: true,
		highlighted: true,
		docsPath: '/docs/tools/trusty-search'
	},
	{
		slug: 'trusty-memory',
		name: 'trusty-memory',
		cargoPackage: 'trusty-memory',
		tagline: 'Memory palace storage',
		points: [
			'Named palaces, one per project, with rooms and wings inside them',
			'Hybrid BM25 + vector recall over an HNSW index and a redb store',
			'A knowledge graph of subject/predicate/object triples alongside the prose',
			'A dream cycle that consolidates near-duplicates instead of hoarding them'
		],
		lede: 'Long-term memory an assistant can write to and recall from across sessions, organised per project rather than per conversation.',
		facts: [
			{ label: 'Package', value: 'trusty-memory' },
			{ label: 'Transport', value: 'Unix socket; dashboard via trusty-console' },
			{ label: 'MCP tools', value: '52' },
			{ label: 'Storage', value: 'usearch + redb, on disk' }
		],
		install: { via: 'tctl', target: 'trusty-memory' },
		released: true,
		highlighted: true,
		docsPath: '/docs/tools/trusty-memory'
	},
	{
		slug: 'trusty-mpm',
		name: 'trusty-mpm',
		cargoPackage: 'trusty-mpm',
		tagline: 'Multi-agent orchestration',
		points: [
			'One `tm` binary: daemon, CLI, TUI dashboard, and MCP server',
			'Sessions and worktrees per project, tracked across restarts',
			'Claude Code lifecycle hooks relayed into the daemon',
			'A statusline estimate of the tokens the harness kept out of the session',
			'Remote control from Telegram or Slack when you are away from the terminal'
		],
		lede: 'A project manager for coding sessions: it provisions them, watches them, and keeps the roster straight while you work in several at once.',
		facts: [
			{ label: 'Package', value: 'trusty-mpm' },
			{ label: 'Binaries', value: 'tm, trusty-mpm' },
			{ label: 'Surfaces', value: 'CLI, daemon, TUI, MCP' },
			{ label: 'Remote', value: 'Telegram, Slack' }
		],
		install: { via: 'tctl', target: 'trusty-mpm' },
		released: true,
		highlighted: true,
		docsPath: '/docs/tools/trusty-mpm'
	},
	{
		slug: 'trusty-review',
		name: 'trusty-review',
		cargoPackage: 'trusty-review',
		tagline: 'LLM code review',
		points: [
			'Reviews a GitHub PR, a git ref range, or a diff on stdin',
			'Injects code context from trusty-search and metrics from trusty-analyze',
			'A letter grade alongside an APPROVE / REQUEST_CHANGES / BLOCK verdict',
			'Skips a review it cannot ground rather than issue a confident guess'
		],
		lede: 'A reviewer that reads the rest of the repository before it reads your diff, and says so plainly when it cannot.',
		facts: [
			{ label: 'Package', value: 'trusty-review' },
			{ label: 'Transport', value: 'Unix socket + MCP stdio' },
			{ label: 'Providers', value: 'AWS Bedrock, OpenRouter' },
			{ label: 'MCP tools', value: 'review_pr, review_diff, review_health' }
		],
		install: { via: 'tctl', target: 'trusty-review' },
		released: true,
		highlighted: true,
		docsPath: null
	},
	{
		slug: 'trusty-code',
		name: 'trusty-code',
		cargoPackage: 'trusty-code',
		tagline: 'Per-project coding harness',
		points: [
			'One `tcode serve` daemon per project, bound to its configuration root',
			'Reads Claude Code agents, skills, settings and `CLAUDE.md` from `.claude/`, and writes its own configuration only under `.trusty-code/`, never into `.claude/`',
			'Runs tasks through daemon-owned sessions, from the CLI or the TUI',
			'Per-run model pins for the top-level and delegated agents, and a turn cap'
		],
		lede: 'A coding harness bound to one project: it reads that project’s Claude Code configuration and runs tasks through sessions its daemon owns.',
		facts: [
			{ label: 'Package', value: 'trusty-code' },
			{ label: 'Binary', value: 'tcode' },
			{ label: 'Transport', value: 'Unix socket or stdio JSON-RPC' },
			{ label: 'Config', value: '.trusty-code/, reads .claude/' }
		],
		install: {
			via: 'script',
			command: 'cargo install trusty-code --locked',
			note: 'tctl does not manage trusty-code. Install the released crate from crates.io with cargo, which needs Rust 1.94 or later, then check it with tcode --version. Prebuilt archives are also attached to each trusty-code-v<version> GitHub release.'
		},
		released: true,
		highlighted: true,
		docsPath: '/docs/tools/trusty-code'
	},
	{
		slug: 'trusty-assistants',
		name: 'trusty-assistants',
		cargoPackage: 'trusty-assistants',
		tagline: 'Assistant core, not yet released',
		points: [
			'Not yet released: in development in this repository',
			'Each assistant gets its own home directory and instructions',
			'`ta ask` prints the answer on stdout, so a script can call it',
			'`ta handoff` passes a task to trusty-mpm or trusty-code'
		],
		lede: 'The assistant core of the trusty-* tools, in development: per-assistant homes, channels, memory and knowledge, served over a stdio MCP server.',
		facts: [
			{ label: 'Status', value: 'Not yet released' },
			{ label: 'Package', value: 'trusty-assistants' },
			{ label: 'Binary', value: 'ta' },
			{ label: 'Serving', value: 'stdio MCP server' }
		],
		install: {
			via: 'none',
			note: 'trusty-assistants is not yet released. It has no crates.io release and no public install, and the installer does not include it.'
		},
		released: false,
		highlighted: true,
		docsPath: '/docs/tools/trusty-assistants'
	},
	{
		slug: 'trusty-analyze',
		name: 'trusty-analyze',
		cargoPackage: 'trusty-analyze',
		tagline: 'Code analysis sidecar',
		points: [
			'Cyclomatic and cognitive complexity per chunk, file, and index',
			'Code-smell detection with configurable thresholds and named categories',
			'Git-blame temporal decay, so stale complex code sorts to the top',
			'Tree-sitter adapters for 14 languages, behind a Unix socket and one MCP server'
		],
		lede: 'A second daemon that reads trusty-search’s corpus and answers the question search cannot: not where the code is, but how bad it is.',
		facts: [
			{ label: 'Package', value: 'trusty-analyze' },
			{ label: 'Transport', value: 'Unix socket; dashboard via trusty-console' },
			{ label: 'Languages', value: '14 tree-sitter adapters' },
			{ label: 'Requires', value: 'trusty-search daemon' }
		],
		install: { via: 'tctl', target: 'trusty-analyze' },
		released: true,
		highlighted: false,
		docsPath: '/docs/tools/trusty-analyze'
	}
];
