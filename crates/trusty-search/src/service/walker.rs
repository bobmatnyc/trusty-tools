//! Source file walker for `reindex`.
//!
//! Why: Reindexing a project requires enumerating all source files under a
//! root directory while skipping VCS/build/dependency dirs and binary noise.
//! What: `walk_source_files(root)` returns every source file (filtered by
//! [`SOURCE_EXTS`]) below `root`, honouring `.gitignore` (via the `ignore`
//! crate, same engine ripgrep uses) and skipping any directory whose name
//! appears in [`SKIP_DIRS`] — except a [`BUILD_OUTPUT_ONLY_DIRS`] name sitting
//! directly under a [`SOURCE_ROOT_DIRS`] segment, which is source (#7694) —
//! plus [`should_skip_path`] and [`should_skip_content`]
//! for minification / size guards applied at read time.
//! Test: see the unit tests at the bottom.

use std::path::{Path, PathBuf};

/// Source file extensions that the indexer can handle.
///
/// Source code is parsed with tree-sitter (AST-aware chunking). Structured
/// documents (md, yaml, toml, json, xml, txt, log) are handled by the
/// format-aware document chunkers in `crate::core::chunker`.
/// Java-heavy build files (`.gradle`, `.groovy`) fall back to the
/// sliding-window chunker since their tree-sitter grammars aren't compiled in.
#[rustfmt::skip]
pub const SOURCE_EXTS: &[&str] = &[
    // Source code
    "rs", "py", "ts", "tsx", "js", "jsx", "mjs", "cjs", "go", "java",
    "c", "cpp", "h", "hpp", "cs", "rb", "php", "swift", "kt", "kts",
    "scala", "groovy", "gradle", "sh",
    // Delphi / Object Pascal: read through crate::core::extract::pascal,
    // which decodes Windows-1252 and drops binary `.dfm` forms.
    "pas", "dpr", "dpk", "inc", "dfm",
    // Documentation
    "md", "mdx",
    // Structured config / data
    "yaml", "yml", "toml", "json", "xml",
    // Plaintext / logs
    "txt", "log",
    // Office documents — routed through crate::core::extract, never
    // tree-sitter (issue #2923). Subject to the larger MAX_OFFICE_FILE_BYTES
    // cap in should_skip_path, not the global MAX_FILE_BYTES cap.
    // #6938: `pptx` — an extractor without a walk entry indexes nothing.
    "pdf", "docx", "pptx", "xls", "xlsx", "xlsm",
];

/// Directory names to skip when walking. Matched on basename only.
///
/// The names in [`BUILD_OUTPUT_ONLY_DIRS`] are the one exception: they prune
/// only at a build-output location, never as a source directory under
/// [`SOURCE_ROOT_DIRS`] (#7694). Everything else here prunes at any depth.
///
/// Java/Gradle and JS/TS build outputs are aggressively pruned — these directories
/// contain machine-generated code that bloats the index without adding signal.
/// AWS CDK / SAM synth output (`cdk.out`, `.aws-sam`) is especially noisy: each
/// Lambda asset is a full copy of a Python venv with vendored dependencies.
pub const SKIP_DIRS: &[&str] = &[
    // #6570: this daemon's own colocated storage
    // (`colocated_storage::COLOCATED_DIR_NAME`). It sits INSIDE the watched
    // root, so every corpus commit writes here and the watcher then delivers
    // those writes back as file events. `.gitignore` already hides it from the
    // walker on a git root; naming it here covers `respect_gitignore: false`
    // and, more importantly, `path_in_skipped_dir`, which the watcher's
    // per-event filter uses and which never consults `.gitignore`.
    ".trusty-search",
    ".git",
    "target",
    "node_modules",
    ".venv",
    "venv",
    "__pycache__",
    "dist",
    "build",
    ".build",
    ".next",
    ".nuxt",
    ".svelte-kit",
    "vendor",
    ".cargo",
    ".npm",
    ".cache",
    ".pnpm-store",
    ".yarn",
    ".rustup",
    ".tox",
    ".bundle",
    "coverage",
    ".nyc_output",
    ".pytest_cache",
    ".mypy_cache",
    ".ruff_cache",
    // Java / Gradle / Maven build artefacts
    ".gradle",
    ".mvn",
    ".m2",
    "out",
    "bin",
    "classes",
    "generated",
    "generated-sources",
    "generated-test-sources",
    // AWS CDK / SAM synthesized deployment bundles — contain full copies of
    // Python venvs and vendored third-party packages, pure build artefacts.
    "cdk.out",
    "cdk.out2",
    ".aws-sam",
    // Monorepo task-runner caches
    ".turbo",
    // IDE / metadata
    ".idea",
    ".vscode",
    // AI tooling / agent metadata — high-density prose that outranks source code in BM25
    ".claude",
    ".claude-mpm",
    ".open-mpm",
    ".trusty-agents",
    ".cursor",
    ".aider",
    ".continue",
    ".obsidian",
    // Test fixtures / static test data — SQL dumps, sample payloads, golden
    // files. High-volume, machine-shaped data that bloats the index without
    // adding source-code signal. Matched on basename only, so `src/test/
    // resources` stays indexed (we don't skip bare `resources`).
    "fixtures",
    "__fixtures__",
    "testdata",
    "test-data",
    "test_data",
    "testresources",
    "test_resources",
];

/// Credential directories never walked or admitted, whatever the ignore files
/// say and whatever `respect_gitignore` is.
///
/// Why: #10273 stopped pruning hidden paths, so an ungitignored `.aws/` or
/// `.kube/` holding `.json` / `.yml` / `.toml` would be chunked and served by
/// search. The allowlist's `SENSITIVE_COMPONENT_NAMES` is the index-ROOT gate
/// and also names `.config`, `secrets` and `vault`, which are ordinary
/// directories inside a repo, so it is not reused here.
/// What: each entry is one or more `/`-separated directory names matched as
/// consecutive path segments at any depth, so `.config/gh` prunes
/// `a/.config/gh/hosts.yml` but not `.config/nvim/init.lua`.
/// Test: `test_walker_never_yields_credential_paths`,
/// `admission_refuses_credential_paths`, `test_rel_path_credential_rule`.
pub const CREDENTIAL_DIRS: &[&str] = &[
    ".ssh",
    ".aws",
    ".azure",
    ".gnupg",
    ".docker",
    ".kube",
    ".password-store",
    ".config/gh",
    ".config/gcloud",
];

/// Name prefixes of secrets files under a hidden directory (#10273).
///
/// Why: tools keep secrets in a hidden project directory, e.g.
/// `.streamlit/secrets.toml`, and no directory rule covers every such tool.
/// What: a segment whose lowercased name, leading dots removed, starts with an
/// entry is refused when the segment itself or any ancestor segment of the
/// root-relative path is hidden, e.g. `.streamlit/prod/secrets.toml`.
/// `.github/workflows/ci.yml`, `src/credentials.rs` and `secrets/prod.yml`
/// stay indexed.
/// Test: `test_walker_never_yields_credential_paths`,
/// `test_rel_path_credential_rule`.
pub const SECRET_FILE_PREFIXES: &[&str] = &["secrets", "credentials"];

/// Names in [`SKIP_DIRS`] that mean build output in one ecosystem and a
/// hand-written SOURCE directory in another.
///
/// Why: [`SKIP_DIRS`] is matched on basename at ANY depth, so `bin` — added
/// for Java/Gradle build output — also pruned Cargo's `src/bin/` convention.
/// Every `src/bin/**` source file in the workspace (298 tracked `.rs` files,
/// the whole `tm` CLI) was therefore absent from every index. See #7694.
/// What: a name in this set prunes only when it is NOT an immediate child of a
/// [`SOURCE_ROOT_DIRS`] segment. Every other [`SKIP_DIRS`] name (`target`,
/// `node_modules`, `.git`, …) keeps its unconditional any-depth semantics.
/// Test: `src_bin_tree_is_walked`, `root_build_output_dirs_are_still_pruned`
/// in `tests/src_bin_coverage_7694.rs`.
pub const BUILD_OUTPUT_ONLY_DIRS: &[&str] = &[
    "bin",
    "out",
    "build",
    "dist",
    "classes",
    "generated",
    "generated-sources",
    "generated-test-sources",
    // `coverage` is a report directory at a repo root and a source module at
    // `crates/trusty-review/src/coverage/`. The repo-parity pin found this
    // second cohort; it is the same defect as `bin`.
    "coverage",
];

/// Directory names that open a hand-written source tree.
///
/// Why: a build tool READS these and writes elsewhere, so a
/// [`BUILD_OUTPUT_ONLY_DIRS`] name directly beneath one is source, not output.
/// Cargo's `src/bin/<name>/main.rs` is the case that motivated this (#7694).
/// What: matched on a whole path segment. Only the IMMEDIATE parent counts, so
/// `app/build/` and `src/proj/dist/` still prune while `src/bin/` does not.
/// Test: `src_bin_tree_is_walked` in `tests/src_bin_coverage_7694.rs`.
pub const SOURCE_ROOT_DIRS: &[&str] = &["src", "tests", "benches", "examples"];

/// File names (full basename) to skip unconditionally.
///
/// Why: lock files and dependency manifests carry no semantic value for
/// code search — they list versions/hashes which bloat BM25 vocabulary
/// and produce false positives (e.g. `Cargo.lock` ranking for dependency
/// names rather than source code).
/// What: matched on full file basename only (case-sensitive on the well-
/// known names; the same as how the ecosystems themselves spell them).
/// Test: see `test_skips_lock_files` below.
pub const SKIP_FILES: &[&str] = &[
    "Cargo.lock",
    "package-lock.json",
    "yarn.lock",
    "pnpm-lock.yaml",
    "poetry.lock",
    "Pipfile.lock",
    "Gemfile.lock",
    "composer.lock",
    "go.sum",
];

/// File extensions treated as Terraform state blobs and skipped by default.
///
/// Why: #7722 — a repo-wide grep for "workflow" once returned noise
/// dominated by a large generated `.tfstate` blob rather than the relevant
/// source lines. State files serialize resource attributes (ids, IPs,
/// secrets-shaped strings) and carry no code-search signal.
/// What: matched on the file's lowercased extension only, so
/// `terraform.tfstate`, `dev.tfstate`, and `prod.tfstate` all match
/// regardless of stem, at any directory depth. [`SKIP_TFSTATE_BACKUP_SUFFIX`]
/// below covers the `.tfstate.backup` double-extension `terraform apply`
/// also writes, whose extension is `backup`, not `tfstate`.
/// Test: `test_skips_tfstate_files_at_any_depth`, `test_skips_tfstate_backup_files`,
/// `test_does_not_skip_non_tfstate_named_files`.
pub const SKIP_EXTS: &[&str] = &["tfstate"];

/// Basename suffix for Terraform's state backup files (#7722).
///
/// Why: `terraform apply` writes `<name>.tfstate.backup` alongside the state
/// file; [`SKIP_EXTS`] alone does not catch it since its extension is
/// `backup`.
/// What: matched as an exact basename suffix, so `terraform.tfstate.backup`
/// and `prod.tfstate.backup` both match.
/// Test: `test_skips_tfstate_backup_files`.
pub const SKIP_TFSTATE_BACKUP_SUFFIX: &str = ".tfstate.backup";

/// Documentation / metadata file extensions excluded by default (issue #77).
///
/// Why: prose files (Markdown, reStructuredText, AsciiDoc, plain text) contain
/// natural-language descriptions of code that score very high on BM25 — query
/// terms appear verbatim in headings and explanation paragraphs. A benchmark
/// against grep showed `CHANGELOG.md` and other docs polluted 6 of 8 queries.
/// These extensions are skipped at walk time unless the index opts in via
/// `include_docs: true`.
/// What: lowercase extensions (no leading dot) matched against the file
/// extension.
/// Test: `test_default_excludes_markdown_and_changelog` below.
pub const DOC_EXCLUDE_EXTS: &[&str] = &["md", "mdx", "rst", "adoc", "txt"];

/// Filename basename substrings (case-insensitive) excluded by default
/// (issue #77).
///
/// Why: standard metadata files (`CHANGELOG*`, `LICENSE*`, `NOTICE*`) repeat
/// human-readable summaries that outrank source code on BM25. They are
/// uninteresting for code search regardless of extension.
/// What: a lowercased substring of the file basename triggers a match. So
/// `CHANGELOG`, `CHANGELOG.md`, `CHANGELOG-old.txt` all match `"changelog"`.
/// Test: `test_default_excludes_markdown_and_changelog`.
pub const DOC_EXCLUDE_BASENAME_SUBSTRINGS: &[&str] = &["changelog", "license", "notice"];

/// Walk options controlling default-exclusion behaviour (issue #77, #100, #118).
///
/// Why: the original #77 design defaulted `include_docs: false` so prose
/// files never reached BM25 / vector lanes. That design pre-dated the
/// per-mode hard filter in [`crate::core::indexer::docs_penalty::is_allowed_for_mode`],
/// which now (per #77's final form) drops `.md` / README chunks from
/// `SearchMode::Code` results on the way out. With both layers in place,
/// keeping the walker exclusion ALSO active was symmetric only against
/// `code` mode — for `text` mode it produced empty results because there
/// was no prose content to consult. Issue #118 flips the default to
/// `include_docs: true` (Option A from the ticket) so `text` mode works
/// out of the box. Code mode remains clean because `is_allowed_for_mode`
/// continues to reject `.md` / README / LICENSE files. Indexes that
/// genuinely don't want prose chunked at all can still opt out via
/// `include_docs: false` in `trusty-search.yaml`.
///
/// Issue #100 adds `respect_gitignore`: the walker honours `.gitignore`
/// by default (matching ripgrep / fd semantics) and silent partial-index
/// failures from a gitignored subtree dominating the chunk budget are no
/// longer possible. A handful of indexes (e.g. a vendored subtree the
/// operator wants to index on purpose) need to opt out. Keeping the
/// toggle as a struct makes future additions (e.g. `include_configs`)
/// non-breaking.
/// What: a `Clone` struct passed by reference to [`walk_source_files_with_options`].
/// As of v0.8.3 / #118, the default is `include_docs: true`,
/// `respect_gitignore: true`; the legacy [`walk_source_files`] entry
/// point preserves these defaults.
/// Test: `test_default_includes_markdown_and_changelog` (replaces the
///   v0.8.2 `test_default_excludes_markdown_and_changelog`),
///   `test_include_docs_false_excludes_markdown`,
///   `test_walker_honors_gitignore`,
///   `test_walker_respects_disable_flag`,
///   `test_walker_honors_dot_ignore`.
///
/// Issue #1372 adds two hygiene knobs that the daemon resolves from per-index
/// config (`trusty-search.yaml` / `.trusty-search.yaml`) before each walk:
/// `extra_skip_dirs` (extra directory basenames pruned on top of the built-in
/// [`SKIP_DIRS`]) and `data_file_max_bytes` (a tighter size cap applied only to
/// [`DATA_EXTS`] files). Because these carry an owned `Vec<String>`, `WalkOptions`
/// is no longer `Copy`; the orchestrator clones it per subtree.
///
/// The full config stack for #1372 is complete:
///
/// - **Walker defaults** (`DEFAULT_EXTRA_SKIP_DIRS` / `DEFAULT_DATA_FILE_MAX_BYTES`) —
///   this file.
/// - **Per-index config** (`IndexConfig` / `ProjectConfig`) — `core/repo_config.rs`
///   and `core/project_config.rs`; defaults flow into `WalkOptions` at reindex time.
/// - **Runtime edit API** (`GET`/`PATCH /indexes/:id/config`) —
///   `service/server/index_config.rs`; changes persist to `indexes.toml`.
/// - **Dashboard UI** (`IndexConfig.svelte`) — the settings view reads and
///   writes the config API so operators can tune hygiene without touching config files.
///
/// Issue #1554 (walk root in skip-dir path) is addressed by stripping the
/// canonical root prefix before checking components — only segments RELATIVE
/// to the walk root are tested against the skip lists.
#[derive(Debug, Clone)]
pub struct WalkOptions {
    /// When `true` (default as of v0.8.3 / issue #118), files matching
    /// [`DOC_EXCLUDE_EXTS`] or [`DOC_EXCLUDE_BASENAME_SUBSTRINGS`] are
    /// walked normally. When `false`, they are pruned before they reach
    /// the indexer — preserving the v0.8.2 behaviour for indexes that
    /// explicitly opt out (e.g. via `include_docs: false` in
    /// `trusty-search.yaml`).
    pub include_docs: bool,
    /// When `true` (default), the walker honours `.gitignore`,
    /// `.git/info/exclude`, the global git ignore file, `.ignore`, and
    /// `.rgignore` — the same set of ignore files ripgrep respects. When
    /// `false`, none of these files are consulted and only the hardcoded
    /// [`SKIP_DIRS`] / [`should_skip_path`] filters apply. Default `true` is
    /// the fix for issue #100; the opt-out exists for callers that need to
    /// index a vendored subtree on purpose.
    pub respect_gitignore: bool,
    /// When `true`, the walker dereferences symlinks during traversal, so a
    /// symlinked subdirectory inside the tree (vendored crates, monorepo
    /// aliases) is descended into and indexed. When `false` (the
    /// [`WalkOptions::default`] value), symlinks are NOT followed — the walker
    /// sees a symlinked directory as a leaf and never traverses it.
    ///
    /// Why: following symlinks is dangerous for roots that contain links
    /// escaping the tree (e.g. a self-referential symlink or links into
    /// unrelated repos). Those escape links bloat and corrupt the index with
    /// files that don't belong to the root. Newly created indexes default to
    /// `false` (do not follow) as the safe choice; existing persisted indexes
    /// keep following links via the persistence-layer serde default
    /// (`follow_links = true`) so their behaviour is unchanged on upgrade.
    /// Set at index creation via the `POST /indexes` / `create_index`
    /// `follow_links` field.
    pub follow_links: bool,
    /// Extra directory basenames pruned on top of the built-in [`SKIP_DIRS`]
    /// (issue #1372). Matched on basename only, identical to `SKIP_DIRS`.
    /// Default [`DEFAULT_EXTRA_SKIP_DIRS`] (`data`, `exports`, `output`,
    /// `reports`, `snapshots`, `results`).
    pub extra_skip_dirs: Vec<String>,
    /// Tighter size cap (bytes) applied only to [`DATA_EXTS`] files
    /// (issue #1372). Resolved from `IndexConfig::data_file_max_bytes`
    /// (`Option<u64>`) to a concrete value at the daemon boundary; the walker
    /// always receives a concrete cap. Default [`DEFAULT_DATA_FILE_MAX_BYTES`]
    /// (64 KiB). Non-data extensions keep the global [`MAX_FILE_BYTES`] cap.
    pub data_file_max_bytes: u64,
    /// #11655: the per-index source and office/PDF caps. Default 1 MiB and
    /// 10 MiB. `data_file_max_bytes` still applies on top for [`DATA_EXTS`].
    pub size_caps: crate::service::size_caps::FileSizeCaps,
    /// #12936: extensions (no leading dot, matched without case) admitted on
    /// top of [`SOURCE_EXTS`], e.g. `["sql"]`. Default empty: no change.
    /// Name skips, doc exclusion and size caps still apply to them.
    pub extra_extensions: Vec<String>,
}

impl Default for WalkOptions {
    /// Default `include_docs: true` (issue #118), `respect_gitignore: true`
    /// (issue #100), `follow_links: false` (safe default — do not dereference
    /// symlinks), `extra_skip_dirs` = [`DEFAULT_EXTRA_SKIP_DIRS`] and
    /// `data_file_max_bytes` = [`DEFAULT_DATA_FILE_MAX_BYTES`] (issue #1372).
    /// The `code` vs `text` mode filter (`is_allowed_for_mode`) is the single
    /// source of truth for which file types appear in results, so the walker
    /// no longer has to pre-filter.
    fn default() -> Self {
        Self {
            include_docs: true,
            respect_gitignore: true,
            follow_links: false,
            extra_skip_dirs: default_extra_skip_dirs(),
            data_file_max_bytes: DEFAULT_DATA_FILE_MAX_BYTES,
            size_caps: crate::service::size_caps::FileSizeCaps::default(),
            extra_extensions: Vec::new(),
        }
    }
}

/// Return `true` when `path` matches one of the default doc-exclusion rules
/// (issue #77).
///
/// Why: a single predicate shared between the walker and the watcher so a
/// `CHANGELOG.md` write event never sneaks past `path_in_skipped_dir`.
/// What: lowercases the basename once, checks both the extension allowlist
/// and the basename substring list.
/// Test: `test_is_default_doc_excluded`.
pub fn is_default_doc_excluded(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    let name_lower = name.to_ascii_lowercase();

    if let Some(ext) = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
    {
        if DOC_EXCLUDE_EXTS.contains(&ext.as_str()) {
            return true;
        }
    }

    for needle in DOC_EXCLUDE_BASENAME_SUBSTRINGS {
        if name_lower.contains(needle) {
            return true;
        }
    }
    false
}

/// File extensions that are always binary or non-parseable. These are skipped
/// before the file is opened, so the walker never reads their bytes.
///
/// `pdf` was removed from this list by issue #2923 — PDFs are now routed
/// through `crate::core::extract` instead of being hard-skipped.
const BINARY_EXTS: &[&str] = &[
    "wasm", "so", "dylib", "dll", "exe", "png", "jpg", "jpeg", "gif", "ico", "webp", "zip", "tar",
    "gz", "bz2", "xz", "7z", "rar", "ttf", "otf", "woff", "woff2", "mp3", "mp4", "mov", "avi",
    "mkv", "db", "sqlite", "lock", "pyc", "class", "o", "a",
];

/// Files larger than this are silently skipped. 1 MiB is generous for a source
/// file; anything bigger is almost certainly generated or a data blob.
pub const MAX_FILE_BYTES: u64 = 1_048_576; // 1 MiB

/// Data-ish file extensions subject to the tighter [`WalkOptions::data_file_max_bytes`]
/// cap rather than the global [`MAX_FILE_BYTES`] (issue #1372).
///
/// Why: data-heavy repos (e.g. `cto-reports`) carry thousands of JSON/XML/TXT/log
/// exports that are well under the 1 MiB global cap, so they all pass the walk
/// filter and bloat the index with ~15k non-source files. These four extensions
/// double as legitimate config formats (`package.json`, `tsconfig.json`,
/// small logs) — almost always well under 64 KiB — so a tighter per-extension
/// cap prunes the bulk exports while keeping real config indexable. `yaml`/`yml`/
/// `toml` are deliberately NOT in this set: they are overwhelmingly config, not
/// data dumps, and keep the global 1 MiB cap.
/// What: lowercase extensions (no leading dot) matched against the file extension.
/// Test: `test_data_cap_skips_large_json` and the round-trip walker tests.
pub const DATA_EXTS: &[&str] = &["json", "xml", "txt", "log"];

/// Default tighter size cap (64 KiB) applied to [`DATA_EXTS`] files (issue #1372).
///
/// Why: 64 KiB comfortably covers real config files (a large `package.json` or
/// `tsconfig.json` is a few KiB) while pruning multi-hundred-KiB data exports
/// that the 1 MiB global cap let through. Used as the resolved default when a
/// caller leaves `IndexConfig::data_file_max_bytes` / the wire field unset.
/// What: a `u64` byte count.
/// Test: `test_data_cap_skips_large_json`, `test_data_cap_keeps_small_json`.
pub const DEFAULT_DATA_FILE_MAX_BYTES: u64 = 65_536; // 64 KiB

/// Default extra directory basenames pruned on top of the built-in [`SKIP_DIRS`]
/// (issue #1372).
///
/// Why: common data-export directory names (`data/`, `exports/`, `output/`,
/// `reports/`, `snapshots/`, `results/`) hold machine-generated blobs that bloat
/// the index without source-code signal. They are NOT in the baseline `SKIP_DIRS`
/// because a few projects legitimately keep source under e.g. `build/` — these
/// are surfaced as an editable per-index default so a project can override them.
/// What: lowercase directory basenames; matched the same way as `SKIP_DIRS`.
/// Test: `test_walker_skips_default_data_dirs`.
pub const DEFAULT_EXTRA_SKIP_DIRS: &[&str] = &[
    "data",
    "exports",
    "output",
    "reports",
    "snapshots",
    "results",
];

/// Build the default extra-skip-dir list as owned `String`s (issue #1372).
///
/// Why: serde defaults and `impl Default` for the config structs need an owned
/// `Vec<String>`; [`DEFAULT_EXTRA_SKIP_DIRS`] is a `&[&str]`. One helper keeps
/// the default in a single place so the walker, `IndexConfig`, and `ProjectConfig`
/// never drift.
/// What: maps the static slice to a `Vec<String>`.
/// Test: exercised by the config round-trip tests in `repo_config` / `project_config`.
pub fn default_extra_skip_dirs() -> Vec<String> {
    DEFAULT_EXTRA_SKIP_DIRS
        .iter()
        .map(|s| s.to_string())
        .collect()
}

/// Return `true` when `path` is a [`DATA_EXTS`] file larger than `data_file_max_bytes`
/// (issue #1372).
///
/// Why: layered on top of [`should_skip_path`] (which still enforces the global
/// 1 MiB cap for every extension), this applies the tighter data-file cap only
/// to JSON/XML/TXT/log so bulk data exports are pruned while small config files
/// of the same extension stay indexable. Non-data extensions always return
/// `false` here and keep the global cap.
/// What: lowercases the extension, checks [`DATA_EXTS`] membership, then stats the
/// file and compares its length against `data_file_max_bytes`. A stat failure
/// returns `false` (the walker's `should_skip_path` already handles unreadable
/// files defensively).
/// Test: `test_data_cap_skips_large_json`, `test_data_cap_keeps_small_json`,
/// `test_data_cap_ignores_non_data_ext`.
pub fn exceeds_data_cap(path: &Path, data_file_max_bytes: u64) -> bool {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if !DATA_EXTS.contains(&ext.as_str()) {
        return false;
    }
    match std::fs::metadata(path) {
        Ok(meta) => meta.len() > data_file_max_bytes,
        Err(_) => false,
    }
}

/// If a JS/CSS file's longest line exceeds this and the file has fewer than
/// [`MIN_LINES_FOR_READABLE_JS`] total lines, it is treated as minified.
const MAX_LINE_LEN_FOR_MINIFIED: usize = 500;
/// A readable JS file is expected to have at least this many lines when the
/// longest line is already suspiciously long.
const MIN_LINES_FOR_READABLE_JS: usize = 5;

/// Return `true` when `path` should be silently excluded from indexing based
/// solely on the file name / extension — without reading file contents.
///
/// Covers:
/// - Lock files ([`SKIP_FILES`]) and Terraform state blobs ([`SKIP_EXTS`],
///   [`SKIP_TFSTATE_BACKUP_SUFFIX`], #7722).
/// - Binary / non-text extensions ([`BINARY_EXTS`]).
/// - Minified or bundled JS/CSS (`*.min.js`, `*.min.css`, `*.bundle.js`,
///   `*.bundle.css`, `*.chunk.js`).
/// - Hashed bundle filenames like `index-ahKOasfG.js` (8+ hex/alnum chars
///   before the `.js` extension, preceded by a `-`).
/// - Files larger than [`MAX_FILE_BYTES`] (requires `fs::metadata` — only
///   called when extension checks pass).
pub fn should_skip_path(path: &Path) -> bool {
    should_skip_path_with_caps(path, crate::service::size_caps::FileSizeCaps::default())
}

/// [`should_skip_path`] against an index's own size caps (#11655).
///
/// Why: the watcher re-checks a saved file after admission; with the default
/// caps it refused a file the index's raised cap admits.
/// Test: `watcher_gate_honours_a_raised_source_cap`.
pub fn should_skip_path_with_caps(
    path: &Path,
    caps: crate::service::size_caps::FileSizeCaps,
) -> bool {
    skip_by_name(path) || !matches!(stat_admission(path, caps, u64::MAX), Admission::Admitted)
}

/// The name/extension half of [`should_skip_path`]; never touches the disk.
fn skip_by_name(path: &Path) -> bool {
    let file_name = match path.file_name().and_then(|n| n.to_str()) {
        Some(n) => n,
        None => return true, // no name → skip
    };

    // Exact-name skip list (lock files, etc.). Case-sensitive: these names
    // are spelled exactly the same way by every tool that produces them.
    if SKIP_FILES.contains(&file_name) {
        return true;
    }

    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    // Terraform state blobs (#7722): matched on extension / basename suffix
    // only, so a directory merely named "tfstate" is never affected.
    if SKIP_EXTS.contains(&ext.as_str()) || file_name.ends_with(SKIP_TFSTATE_BACKUP_SUFFIX) {
        return true;
    }

    // Binary / non-text extensions.
    if BINARY_EXTS.iter().any(|b| *b == ext) {
        return true;
    }

    // Minified / bundled filename patterns.
    // *.min.js, *.min.css
    if file_name.ends_with(".min.js")
        || file_name.ends_with(".min.css")
        // *.bundle.js, *.bundle.css
        || file_name.ends_with(".bundle.js")
        || file_name.ends_with(".bundle.css")
        // *.chunk.js
        || file_name.ends_with(".chunk.js")
    {
        return true;
    }

    // Hashed bundle: name like `<stem>-<8+ alnum chars>.<js|css>`.
    // Only applied to JS and CSS since other extensions (e.g. .ts) are never
    // emitted as hashed bundles by bundlers.
    if ext == "js" || ext == "css" {
        if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
            if is_hashed_bundle_stem(stem) {
                return true;
            }
        }
    }

    false
}

/// #11651: the verdict of the one `stat` the walker spends per file.
///
/// Why: the walker reports what the size gate refused, so the gate must say
/// how large the file was, from one `stat`. #13137: the same `stat` tells a
/// cloud-only (dataless) file, which is never opened or read.
/// What: `CloudOnly` when `st_flags` has `SF_DATALESS`; else `TooLarge(len)`
/// over the cap `caps.for_ext` (office documents get `caps.office`, #2923;
/// #11655 made both caps per-index), lowered to `data_cap` for [`DATA_EXTS`]
/// (#1372). A failed `stat` is admitted, as before.
/// Test: `oversized_file_is_recorded_with_reason_and_size`,
/// `raised_source_cap_indexes_a_file_over_the_old_default`,
/// `dataless_flag_bit_is_detected`.
fn stat_admission(
    path: &Path,
    caps: crate::service::size_caps::FileSizeCaps,
    data_cap: u64,
) -> Admission {
    let Ok(meta) = std::fs::metadata(path) else {
        return Admission::Admitted;
    };
    if crate::core::cloud_file::is_dataless(&meta) {
        return Admission::CloudOnly(meta.len());
    }
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let mut cap = caps.for_ext(&ext);
    if DATA_EXTS.contains(&ext.as_str()) {
        cap = cap.min(data_cap);
    }
    match meta.len() {
        len if len > cap => Admission::TooLarge(len),
        _ => Admission::Admitted,
    }
}

/// Whether `len` bytes of content at `path` exceed a size cap the walker
/// applies from file metadata (#8922).
///
/// Why: `index_file` receives content, not a file, so the walker's
/// metadata-based caps in [`should_skip_path`] and [`exceeds_data_cap`] see
/// nothing for it.
/// What: the index's cap for the extension (#11655), then the tighter
/// [`DATA_EXTS`] cap.
/// Test: `pushed_write_over_a_size_cap_is_refused`.
pub(crate) fn len_exceeds_caps(path: &Path, len: u64, opts: &WalkOptions) -> bool {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    len > opts.size_caps.for_ext(&ext)
        || (DATA_EXTS.contains(&ext.as_str()) && len > opts.data_file_max_bytes)
}

/// Return `true` when any path component of `path` is an excluded directory
/// name from [`SKIP_DIRS`].
///
/// Why: the recursive walker prunes excluded subtrees before descending, but
/// the [`crate::service::watch_loop`] FileWatcher receives raw per-file events
/// and never walks. Without this check a file modified inside `cdk.out/` (or
/// any other build-artefact dir) would still be indexed incrementally,
/// undoing the exclusion that the initial reindex honoured.
/// What: the [`rel_path_in_skipped_dir`] segment scan with no
/// `extra_skip_dirs` and no credential rule: `path` may be absolute, and a
/// hidden segment of the root itself (a macOS `.tmpXXXX` tempdir) must not
/// make a `secrets/` directory under it a credential path (#10273). A caller
/// holding the root checks [`rel_path_is_credential`] on the relative path.
/// Test: see `test_path_in_skipped_dir` below.
pub fn path_in_skipped_dir(path: &Path) -> bool {
    segments_in_skipped_dir(path, &[])
}

/// Return `true` when `rel` lies inside a directory the indexer excludes.
///
/// Why: the reindex walk, the watcher's per-event filter and the reconcile
/// mtime walk each decided this for themselves, so they could disagree about
/// one path — a file the walk admits but the watcher rejects silently stops
/// updating. One predicate makes that unreachable, and it is where #7694's
/// source-context carve-out lands so all three inherit it at once.
/// What: scans `rel`'s segments left to right. A segment in `extra_skip_dirs`
/// or in [`SKIP_DIRS`] prunes, with one exception — a
/// [`BUILD_OUTPUT_ONLY_DIRS`] name whose immediate parent segment is in
/// [`SOURCE_ROOT_DIRS`] is a source directory and is kept. `rel` should be
/// relative to the walk root (#1554): segments of the root path itself are
/// otherwise tested, and a repo living under `/data/` prunes itself.
/// A credential path ([`rel_path_is_credential`]) always prunes (#10273).
/// Every rule is prefix-closed: a pruned directory prunes everything below
/// it, so a directory-level prune agrees with the file test.
/// Test: `src_bin_tree_is_walked`, `root_build_output_dirs_are_still_pruned`,
/// `gitignored_dir_is_still_pruned` in `tests/src_bin_coverage_7694.rs`, plus
/// `test_path_in_skipped_dir` and `test_rel_path_credential_rule` below.
pub fn rel_path_in_skipped_dir(rel: &Path, extra_skip_dirs: &[String]) -> bool {
    // #10273: credential paths are refused whatever the ignore files say.
    rel_path_is_credential(rel) || segments_in_skipped_dir(rel, extra_skip_dirs)
}

/// The `extra_skip_dirs` / [`SKIP_DIRS`] segment scan of
/// [`rel_path_in_skipped_dir`], without the credential rule.
fn segments_in_skipped_dir(rel: &Path, extra_skip_dirs: &[String]) -> bool {
    let mut parent: Option<&str> = None;
    for seg in rel.components().filter_map(|c| c.as_os_str().to_str()) {
        if extra_skip_dirs.iter().any(|d| d == seg) {
            return true;
        }
        if SKIP_DIRS.contains(&seg) {
            // #7694: `src/bin/` is source, `bin/` at a build-output location
            // is not. Only the immediate parent decides.
            let is_source_dir = BUILD_OUTPUT_ONLY_DIRS.contains(&seg)
                && parent.is_some_and(|p| SOURCE_ROOT_DIRS.contains(&p));
            if !is_source_dir {
                return true;
            }
        }
        parent = Some(seg);
    }
    false
}

/// Whether `rel` is, or lies under, a credential path (#10273).
///
/// What: `true` when a [`CREDENTIAL_DIRS`] entry occurs as consecutive
/// segments of `rel`, or a segment matches [`SECRET_FILE_PREFIXES`] while it
/// or any earlier segment is hidden. `rel` must be root-relative: a hidden
/// segment of the root path itself would otherwise count.
/// Test: `test_rel_path_credential_rule`.
pub(crate) fn rel_path_is_credential(rel: &Path) -> bool {
    let segs: Vec<&str> = rel
        .components()
        .filter_map(|c| c.as_os_str().to_str())
        .collect();
    let in_credential_dir = CREDENTIAL_DIRS.iter().any(|dir| {
        let want: Vec<&str> = dir.split('/').collect();
        segs.windows(want.len()).any(|w| w == want.as_slice())
    });
    if in_credential_dir {
        return true;
    }
    // #10273: hiddenness is inherited from ANY ancestor segment, not only the
    // immediate parent, so `.x/a/b/credentials.yaml` is refused.
    let mut under_hidden = false;
    segs.iter().any(|seg| {
        under_hidden |= seg.starts_with('.');
        let name = seg.trim_start_matches('.').to_ascii_lowercase();
        under_hidden && SECRET_FILE_PREFIXES.iter().any(|p| name.starts_with(p))
    })
}

/// Return `true` when the *contents* of a JS file look minified even though
/// the filename didn't match a known minified pattern.
///
/// Heuristic: a `.js` (or `.mjs`/`.cjs`) file is treated as minified when it
/// has fewer than [`MIN_LINES_FOR_READABLE_JS`] lines **and** its longest line
/// exceeds [`MAX_LINE_LEN_FOR_MINIFIED`] characters. This catches minified
/// bundles that ship without a `.min.js` suffix.
pub fn should_skip_content(path: &Path, content: &str) -> bool {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    if !matches!(ext.as_str(), "js" | "mjs" | "cjs") {
        return false;
    }

    let line_count = content.lines().count();
    if line_count >= MIN_LINES_FOR_READABLE_JS {
        return false;
    }

    content.lines().any(|l| l.len() > MAX_LINE_LEN_FOR_MINIFIED)
}

/// [`should_skip_content`] with the `debug` line every content-indexing path logs.
///
/// Why (#14864): only the full reindex skipped minified content, so a restart
/// over an unchanged tree let the start-up rescan index files the reindex left out.
/// What: answers [`should_skip_content`]; on `true` logs
/// `"{op}: skipping minified content in {path}"` at `debug`. Sops-encrypted
/// content is never skipped, so each caller's own sops purge (#8922) runs
/// first and removes the file's old plaintext chunks.
/// Test: `a_rescan_after_a_full_reindex_indexes_no_minified_file`,
/// `a_dropped_event_rescan_indexes_no_minified_file`,
/// `a_watcher_save_of_minified_content_indexes_nothing`,
/// `boot_reconcile_delta_skips_minified_content`,
/// `an_index_file_push_of_minified_content_indexes_nothing_and_says_so`,
/// `a_compact_sops_save_over_plaintext_leaves_no_plaintext_chunk`.
pub(crate) fn skip_minified_content(op: &str, path: &Path, content: &str) -> bool {
    // #14864: sops content goes to the caller's sops purge, never the skip.
    if crate::core::sops::is_sops_encrypted(content) {
        return false;
    }
    let skip = should_skip_content(path, content);
    if skip {
        tracing::debug!("{op}: skipping minified content in {}", path.display());
    }
    skip
}

/// Helper: return `true` when `stem` ends with `-<8+ alnum chars>`, which is
/// the naming convention used by Vite, webpack, and Rollup for hashed bundles
/// (e.g. `index-ahKOasfG`, `vendor-1a2b3c4d5e6f7a8b`).
fn is_hashed_bundle_stem(stem: &str) -> bool {
    // Find the last '-' separator.
    let Some(dash_pos) = stem.rfind('-') else {
        return false;
    };
    let hash_part = &stem[dash_pos + 1..];
    // Must be ≥ 8 characters, all alphanumeric.
    hash_part.len() >= 8 && hash_part.chars().all(|c| c.is_ascii_alphanumeric())
}

/// Result of a walk.
pub struct WalkResult {
    pub files: Vec<PathBuf>,
    /// Entries the walk answered with an error, dangling symlinks and symlink
    /// loops included. Ignore rules and [`SKIP_DIRS`] are not counted.
    pub skipped_dirs: usize,
    /// #13768: the `skipped_dirs` errors that hide content which may still
    /// exist (no permission, I/O error); see `hides_content`.
    pub unreadable: usize,
    /// #11651: files refused only for size, with their length in bytes.
    pub oversized: Vec<(PathBuf, u64)>,
    /// #13137: cloud-only (dataless) files skipped without being read.
    /// #13170: with their logical size, so an opted-in root can download them.
    pub cloud_only: Vec<(PathBuf, u64)>,
    /// #13170: files refused by the extension allow-list (counted only).
    pub unsupported_ext: usize,
}

/// #13768: whether a walk error may hide files that still exist.
///
/// What: true for an I/O error other than "not found". A dangling symlink or an
/// entry deleted during the walk is "not found"; a symlink loop is no I/O error.
/// Test: `an_incremental_reindex_still_prunes_beside_a_dangling_symlink`.
fn hides_content(error: &ignore::Error) -> bool {
    error
        .io_error()
        .is_some_and(|e| e.kind() != std::io::ErrorKind::NotFound)
}

/// #13873: the path a walk error is about, or `None` when it names none.
fn error_path(error: &ignore::Error) -> Option<&Path> {
    match error {
        ignore::Error::WithPath { path, .. } => Some(path.as_path()),
        ignore::Error::WithDepth { err, .. } | ignore::Error::WithLineNumber { err, .. } => {
            error_path(err)
        }
        ignore::Error::Partial(errors) => errors.iter().find_map(error_path),
        _ => None,
    }
}

/// Walk `root` recursively and return every source file under it.
///
/// Why: most callers want the standard, default-excluding walk (no Markdown,
/// no `CHANGELOG`, etc.). Issue #77 added a doc-exclusion default; this entry
/// point preserves the legacy short-name signature while applying that
/// default via [`WalkOptions::default`].
/// What: thin wrapper over [`walk_source_files_with_options`] with
/// `WalkOptions::default()`.
/// Test: every existing walker test exercises this entry point.
pub fn walk_source_files(root: &Path) -> WalkResult {
    walk_source_files_with_options(root, &WalkOptions::default())
}

/// Walk `root` recursively, applying the supplied [`WalkOptions`].
///
/// Why: indexes that want documentation indexed (conceptual-search-focused
/// projects, `include_docs: true` in `trusty-search.yaml`) need to bypass the
/// issue #77 default doc exclusion without losing the rest of the walker's
/// hygiene (binary skip, minified detection, SKIP_DIRS pruning). Issue #100
/// switches the underlying engine from `walkdir` to the `ignore` crate so
/// `.gitignore` is honoured by default — previously a gitignored subtree
/// (e.g. `claude-mpm-patch/` full of minified bundles) would dominate the
/// chunk budget before the walker ever reached the actual source tree,
/// producing a "successful" index containing zero real code.
/// What:
/// - Canonicalises `root` up front (resolves symlink components) so emitted
///   file paths are stable regardless of which alias the caller passed in.
///   When canonicalization fails (e.g. the root vanished mid-call), falls back
///   to the input path so the walker still tries — the daemon's
///   `validate_root_path` is the canonical guard, this is defence in depth.
/// - Drives the walk through [`ignore::WalkBuilder`] (ripgrep's engine) with
///   the standard ignore-file set enabled when `opts.respect_gitignore` is
///   `true` (default): `.gitignore`, `.git/info/exclude`, global gitignore,
///   `.ignore`, `.rgignore`, plus parent-directory ignores. When `false`, the
///   walker behaves as it did before issue #100 — only the hardcoded
///   [`SKIP_DIRS`] / [`should_skip_path`] filters apply.
/// - Follows symlinks during traversal only when `opts.follow_links` is
///   `true`, so symlinked subdirectories inside the tree (vendored crates,
///   monorepo aliases) are indexed. When `false` (the default for newly
///   created indexes), symlinked directories are treated as leaves and never
///   traversed — this prevents links that escape the root (self-referential
///   symlinks, links into unrelated repos) from bloating / corrupting the
///   index. Existing persisted indexes keep `follow_links = true` via the
///   persistence serde default, so their behaviour is unchanged on upgrade.
/// - Filtered by [`SOURCE_EXTS`].
/// - Belt-and-suspenders skip of any directory whose basename is in
///   [`SKIP_DIRS`] or `opts.extra_skip_dirs`, matched ONLY against path
///   components RELATIVE to the walk root (issue #1554: the root prefix
///   itself is never tested so a repo stored at e.g. `/data/repos/myproject`
///   is not silently excluded because `data` appears in
///   [`DEFAULT_EXTRA_SKIP_DIRS`]).
/// - Skips files matching [`should_skip_path`] (minified/binary/large).
/// - When `opts.include_docs` is `false` (default), skips files matching
///   [`is_default_doc_excluded`] (Markdown, CHANGELOG, LICENSE, ...).
/// - Skips entries that fail to stat (does not error out the whole walk).
///
/// Test: `test_default_excludes_markdown_and_changelog`,
/// `test_include_docs_keeps_markdown`,
/// `test_canonicalizes_symlinked_root`,
/// `test_follows_symlinked_subdirectory_when_enabled`,
/// `test_does_not_follow_symlinked_subdirectory_by_default`,
/// `test_walker_honors_gitignore`,
/// `test_walker_respects_disable_flag`,
/// `test_walker_honors_dot_ignore`,
/// `test_walker_still_skips_hardcoded_dirs`.
pub fn walk_source_files_with_options(root: &Path, opts: &WalkOptions) -> WalkResult {
    walk_noting_unread(root, opts).0
}

/// #13873: [`walk_source_files_with_options`], plus where each `unreadable`
/// error was met, so a refusal can name it.
pub(crate) fn walk_noting_unread(root: &Path, opts: &WalkOptions) -> (WalkResult, Vec<PathBuf>) {
    let mut files = Vec::new();
    let (mut skipped_dirs, mut unreadable) = (0usize, 0usize);
    let mut unread_paths = Vec::new();
    let (mut oversized, mut cloud_only, mut unsupported_ext) = (Vec::new(), Vec::new(), 0usize);

    // Resolve any symlink components so emitted file paths never carry a
    // symlink alias the caller didn't intend. Falls back to the input on
    // canonicalize failure (TOCTOU race, permission error) — the daemon-side
    // `validate_root_path` already canonicalises before storing, so this is
    // belt-and-braces for callers that bypass the HTTP entry point.
    let canonical_root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());

    // Ignore sources and hidden-file handling: see `configured_builder`.
    let mut builder = configured_builder(&canonical_root, opts);
    // #10273: with hidden paths walked, stop descending into a pruned
    // directory (`.git`, `.venv`, `.ssh`, ...) instead of listing its files
    // and rejecting each one in `path_admitted`. Same predicate, so same set.
    let (prune_root, extra) = (canonical_root.clone(), opts.extra_skip_dirs.clone());
    builder.filter_entry(move |e| {
        !(e.file_type().is_some_and(|t| t.is_dir())
            && e.path()
                .strip_prefix(&prune_root)
                .is_ok_and(|rel| rel_path_in_skipped_dir(rel, &extra)))
    });

    for entry in builder.build() {
        let entry = match entry {
            Ok(e) => e,
            Err(e) => {
                skipped_dirs += 1;
                if hides_content(&e) {
                    unreadable += 1;
                    // #13873: an error with no path is charged to the root.
                    let at = error_path(&e).unwrap_or(canonical_root.as_path());
                    unread_paths.push(at.to_path_buf());
                }
                continue;
            }
        };
        // Directories aren't emitted as walker output, but `ignore` may still
        // yield them when permission errors prevent recursion — skip
        // defensively. The `file_type` is `None` for the root entry on some
        // platforms; treat that as "not a file" (the root itself never has a
        // source extension).
        let is_file = entry.file_type().is_some_and(|ft| ft.is_file());
        if !is_file {
            continue;
        }
        let path = entry.path();
        match path_admission(&canonical_root, path, opts) {
            Admission::Admitted => files.push(path.to_path_buf()),
            Admission::TooLarge(len) => oversized.push((path.to_path_buf(), len)),
            Admission::CloudOnly(len) => cloud_only.push((path.to_path_buf(), len)),
            Admission::UnsupportedExt => unsupported_ext += 1,
            Admission::Rejected => {}
        }
    }

    let result = WalkResult {
        files,
        skipped_dirs,
        unreadable,
        oversized,
        cloud_only,
        unsupported_ext,
    };
    (result, unread_paths)
}

/// Shared path checks for walker and live events (#7379).
pub(crate) fn path_admitted(root: &Path, path: &Path, opts: &WalkOptions) -> bool {
    matches!(path_admission(root, path, opts), Admission::Admitted)
}

/// #11651: why [`path_admission`] accepted or refused a path.
enum Admission {
    Admitted,
    Rejected,
    /// Refused only by a size cap; carries the file's length.
    TooLarge(u64),
    /// #13137: content not on this disk (`SF_DATALESS`); never read.
    /// #13170: carries the logical size.
    CloudOnly(u64),
    /// #13170: refused by the extension allow-list.
    UnsupportedExt,
}

/// [`path_admitted`] with the refusal reason the walk records (#11651).
fn path_admission(root: &Path, path: &Path, opts: &WalkOptions) -> Admission {
    // Belt-and-suspenders: a project without a `.gitignore` (rare but
    // real, e.g. a `target/` left over from someone else's build) still
    // needs the hardcoded skip list to keep `node_modules` etc. out of
    // the index. Match on any component's basename so a nested
    // `vendor/foo/node_modules/bar.js` is still pruned.
    //
    // Issue #1372: also prune any component whose basename is in the
    // per-index `extra_skip_dirs` set (default: data/exports/output/
    // reports/snapshots/results) so data-export trees never reach the
    // indexer. Matched on basename only, identical to SKIP_DIRS semantics.
    //
    // Fix #1554: strip the canonical root prefix BEFORE checking
    // components so that directory names in the ROOT PATH ITSELF (e.g. a
    // repo stored at `/data/repos/myproject`) never match the skip lists.
    // Only path segments that are RELATIVE to the walk root should be
    // tested — callers have no control over what parent directories their
    // root lives under. `strip_prefix` always succeeds here because
    // `WalkBuilder::new(root)` only yields entries that begin
    // with `canonical_root`; the `unwrap_or` is a belt-and-suspenders
    // fallback (e.g. a symlinked entry whose resolved path escapes the
    // root after `follow_links`) that preserves the pre-fix behaviour of
    // checking the full path.
    //
    // #7694: the segment scan itself lives in `rel_path_in_skipped_dir`, so
    // the watcher and the reconcile walk apply exactly these rules too.
    let rel = path.strip_prefix(root).unwrap_or(path);
    if rel_path_in_skipped_dir(rel, &opts.extra_skip_dirs) {
        return Admission::Rejected;
    }
    // Extension allow-list: only known source extensions enter the indexer.
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return Admission::UnsupportedExt;
    };
    // #12936: the index's opt-in `extra_extensions` widen this list. A
    // hand-edited `indexes.toml` entry may carry a leading dot.
    let listed = |e: &str| e.trim().trim_start_matches('.').eq_ignore_ascii_case(ext);
    if !SOURCE_EXTS.iter().any(|e| listed(e)) && !opts.extra_extensions.iter().any(|e| listed(e)) {
        return Admission::UnsupportedExt;
    }
    // Path-level skip: minified filenames, binaries.
    if skip_by_name(path) {
        return Admission::Rejected;
    }
    // Issue #77: default doc/changelog/license exclusion. Skipped before
    // the file is read so prose never enters BM25 / vector lanes.
    if !opts.include_docs && is_default_doc_excluded(path) {
        return Admission::Rejected;
    }
    // Size caps: global/office (#2923) and the tighter data cap (#1372).
    // #11651: checked last so the refusal is reported as a size skip only.
    // #11655: the index's own caps, not the constants.
    stat_admission(path, opts.size_caps, opts.data_file_max_bytes)
}

/// Use the same ignore sources for walking and single-file admission.
///
/// Why: the walker and `index_admission::admits` must agree on every path,
/// including hidden ones such as `.github/workflows/ci.yml`.
/// What: honours `.gitignore`, `.git/info/exclude`, the global gitignore and
/// `.ignore` when `respect_gitignore` is set, and never prunes a path for
/// being hidden. Hidden noise (`.git`, `.venv`, `.cache`, ...) is pruned by
/// [`SKIP_DIRS`] in [`path_admitted`], or by the project's ignore files.
/// Credential paths ([`CREDENTIAL_DIRS`], [`SECRET_FILE_PREFIXES`]) are
/// refused by [`path_admitted`] whatever the ignore files say.
/// Test: `test_walker_yields_hidden_dir_files_under_default_options`,
/// `test_walker_hidden_dirs_with_gitignore_disabled`,
/// `test_walker_never_yields_credential_paths`,
/// `admission_admits_a_hidden_dir_file_the_walker_yields`,
/// `admission_refuses_credential_paths`.
pub(crate) fn configured_builder(root: &Path, opts: &WalkOptions) -> ignore::WalkBuilder {
    let mut builder = ignore::WalkBuilder::new(root);
    // #10273: `standard_filters(yes)` also calls `hidden(yes)`, so it must run
    // before `hidden(false)`; the other way round, hidden paths were pruned.
    builder
        .follow_links(opts.follow_links)
        .standard_filters(opts.respect_gitignore)
        .hidden(false)
        .git_ignore(opts.respect_gitignore)
        .git_exclude(opts.respect_gitignore)
        .git_global(opts.respect_gitignore)
        .ignore(opts.respect_gitignore)
        .parents(opts.respect_gitignore)
        .require_git(false);

    builder
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn finds_source_files_and_skips_dirs() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path();
        fs::create_dir_all(root.join("src")).unwrap();
        fs::create_dir_all(root.join("target/debug")).unwrap();
        fs::create_dir_all(root.join("node_modules/foo")).unwrap();
        fs::write(root.join("src/main.rs"), "fn main() {}").unwrap();
        fs::write(root.join("src/lib.py"), "x = 1").unwrap();
        fs::write(root.join("README.md"), "# hi").unwrap();
        fs::write(root.join("target/debug/build.o"), b"\0\0").unwrap();
        fs::write(root.join("node_modules/foo/index.js"), "// no").unwrap();
        fs::write(root.join("binary.bin"), b"\0\0").unwrap();

        let result = walk_source_files(root);
        let names: Vec<String> = result
            .files
            .iter()
            .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().to_string()))
            .collect();
        assert!(names.contains(&"main.rs".to_string()));
        assert!(names.contains(&"lib.py".to_string()));
        // Issue #118: README.md is now INCLUDED by default — the per-mode
        // filter (`is_allowed_for_mode`) keeps it out of code-mode results
        // but text mode needs it to be indexed.
        assert!(
            names.contains(&"README.md".to_string()),
            "Markdown included by default (issue #118)"
        );
        assert!(!names.contains(&"build.o".to_string()));
        assert!(!names.contains(&"index.js".to_string()));
        assert!(!names.contains(&"binary.bin".to_string()));
    }

    // --- Issue #77 default doc-exclusion tests ---

    #[test]
    fn test_is_default_doc_excluded() {
        // Markdown / RST / AsciiDoc / TXT are excluded by extension.
        assert!(is_default_doc_excluded(Path::new("README.md")));
        assert!(is_default_doc_excluded(Path::new("docs/guide.mdx")));
        assert!(is_default_doc_excluded(Path::new("docs/intro.rst")));
        assert!(is_default_doc_excluded(Path::new("CONTRIBUTING.adoc")));
        assert!(is_default_doc_excluded(Path::new("notes.txt")));
        // CHANGELOG / LICENSE / NOTICE excluded by basename substring,
        // case-insensitive, regardless of extension.
        assert!(is_default_doc_excluded(Path::new("CHANGELOG")));
        assert!(is_default_doc_excluded(Path::new("CHANGELOG.md")));
        assert!(is_default_doc_excluded(Path::new("changelog.txt")));
        assert!(is_default_doc_excluded(Path::new("LICENSE")));
        assert!(is_default_doc_excluded(Path::new("License.txt")));
        assert!(is_default_doc_excluded(Path::new("NOTICE")));
        // Normal source files are not flagged.
        assert!(!is_default_doc_excluded(Path::new("src/main.rs")));
        assert!(!is_default_doc_excluded(Path::new("src/lib.py")));
        assert!(!is_default_doc_excluded(Path::new("Cargo.toml")));
    }

    #[test]
    fn test_default_includes_markdown_and_changelog() {
        // Issue #118: by default, the walker now INCLUDES Markdown docs
        // and CHANGELOG-with-extension files so `mode=text` searches have
        // content to return. The per-mode filter (`is_allowed_for_mode`)
        // keeps these chunks out of `mode=code` results, so code-search
        // ranking is unaffected.
        //
        // Note: extension-less LICENSE / NOTICE files are still skipped
        // because the walker's [`SOURCE_EXTS`] allow-list keys on
        // extension. That is a pre-existing limitation independent of
        // this ticket — `LICENSE.md` and `CHANGELOG.md` are the
        // canonical extensioned forms that v0.8.3 now indexes.
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path();
        fs::write(root.join("main.rs"), "fn main() {}").unwrap();
        fs::write(root.join("README.md"), "# project").unwrap();
        fs::write(root.join("CHANGELOG.md"), "# 1.0.0").unwrap();
        fs::write(root.join("LICENSE.md"), "MIT").unwrap();
        fs::write(root.join("NOTICE.txt"), "(c)").unwrap();
        fs::create_dir_all(root.join("docs")).unwrap();
        fs::write(root.join("docs/intro.mdx"), "# intro").unwrap();

        let names: Vec<String> = walk_source_files(root)
            .files
            .iter()
            .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().to_string()))
            .collect();
        assert!(names.contains(&"main.rs".to_string()));
        assert!(
            names.contains(&"README.md".to_string()),
            "README.md included by default (issue #118): {names:?}"
        );
        assert!(names.contains(&"CHANGELOG.md".to_string()));
        assert!(names.contains(&"LICENSE.md".to_string()));
        assert!(names.contains(&"NOTICE.txt".to_string()));
        assert!(names.contains(&"intro.mdx".to_string()));
    }

    /// Issue #118 acceptance: a fresh reindex of a tempdir with a
    /// `README.md`, `CHANGELOG.md`, and one `lib.rs` produces walk entries
    /// for BOTH the source file and the docs. Pins the contract that
    /// flipping the walker default actually feeds docs into the indexer
    /// pipeline.
    ///
    /// The mode-filter side of the acceptance (`mode=text` returns docs;
    /// `mode=code` returns only `lib.rs`) is covered end-to-end by
    /// `core::indexer::tests::test_mode_filter_code_returns_only_source`
    /// and `test_mode_filter_text_returns_only_prose_and_named_docs`,
    /// which exercise `is_allowed_for_mode` against a seeded indexer.
    #[test]
    fn test_issue_118_acceptance_walks_both_source_and_docs() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path();
        fs::write(root.join("lib.rs"), "pub fn entrypoint() {}").unwrap();
        fs::write(
            root.join("README.md"),
            "# Project\nInstall via cargo install trusty-search.",
        )
        .unwrap();
        fs::write(root.join("CHANGELOG.md"), "## 0.8.3\n- fix #118").unwrap();

        let names: Vec<String> = walk_source_files(root)
            .files
            .iter()
            .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().to_string()))
            .collect();
        assert!(
            names.contains(&"lib.rs".to_string()),
            "source must be walked: {names:?}"
        );
        assert!(
            names.contains(&"README.md".to_string()),
            "README.md must be walked under v0.8.3 default (issue #118): {names:?}"
        );
        assert!(
            names.contains(&"CHANGELOG.md".to_string()),
            "CHANGELOG.md must be walked under v0.8.3 default (issue #118): {names:?}"
        );
    }

    #[test]
    fn test_include_docs_false_excludes_markdown() {
        // Issue #118: the `include_docs: false` opt-out preserves the
        // v0.8.2 walker behaviour for indexes that genuinely don't want
        // prose chunked at all (saves chunks on docs-heavy projects, or
        // restores the legacy walk-time exclusion when the operator
        // configured it explicitly in `trusty-search.yaml`).
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path();
        fs::write(root.join("main.rs"), "fn main() {}").unwrap();
        fs::write(root.join("README.md"), "# project").unwrap();
        fs::write(root.join("CHANGELOG.md"), "# 1.0.0").unwrap();

        let names: Vec<String> = walk_source_files_with_options(
            root,
            &WalkOptions {
                include_docs: false,
                ..WalkOptions::default()
            },
        )
        .files
        .iter()
        .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().to_string()))
        .collect();
        assert!(names.contains(&"main.rs".to_string()));
        assert!(!names.contains(&"README.md".to_string()));
        assert!(!names.contains(&"CHANGELOG.md".to_string()));
    }

    // --- should_skip_path tests ---

    #[test]
    fn test_skips_min_js() {
        assert!(should_skip_path(Path::new("foo.min.js")));
        assert!(should_skip_path(Path::new("path/to/app.min.js")));
    }

    #[test]
    fn test_skips_min_css() {
        assert!(should_skip_path(Path::new("styles.min.css")));
    }

    #[test]
    fn test_skips_bundle_js() {
        assert!(should_skip_path(Path::new("app.bundle.js")));
        assert!(should_skip_path(Path::new("vendor.bundle.css")));
    }

    #[test]
    fn test_skips_chunk_js() {
        assert!(should_skip_path(Path::new("runtime.chunk.js")));
    }

    #[test]
    fn test_skips_hashed_bundle() {
        // 8+ alphanumeric characters after the last '-'
        assert!(should_skip_path(Path::new("index-ahKOasfG.js")));
        assert!(should_skip_path(Path::new("vendor-1a2b3c4d5e6f7a8b.js")));
        assert!(should_skip_path(Path::new("src/assets/main-AbCdEfGh.js")));
    }

    #[test]
    fn test_hashed_bundle_too_short_not_skipped() {
        // Only 7 chars after '-' — not long enough to be a hash.
        assert!(!should_skip_path(Path::new("foo-abcdefg.js")));
    }

    #[test]
    fn test_keeps_normal_js() {
        assert!(!should_skip_path(Path::new("utils.js")));
        assert!(!should_skip_path(Path::new("main.js")));
        assert!(!should_skip_path(Path::new("src/components/button.js")));
    }

    #[test]
    fn test_skips_node_modules_dir() {
        // Path-based dir skipping happens in the walker; should_skip_path
        // only looks at the file name, not ancestor dirs. But we verify that
        // the walker does exclude node_modules content end-to-end.
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path();
        fs::create_dir_all(root.join("node_modules/lodash")).unwrap();
        fs::write(
            root.join("node_modules/lodash/index.js"),
            "module.exports={}",
        )
        .unwrap();
        fs::write(root.join("real.js"), "export const x = 1;").unwrap();

        let result = walk_source_files(root);
        let names: Vec<String> = result
            .files
            .iter()
            .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().to_string()))
            .collect();
        assert!(
            !names.contains(&"index.js".to_string()),
            "node_modules must be excluded"
        );
        assert!(names.contains(&"real.js".to_string()));
    }

    #[test]
    fn test_skips_large_file() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let big_path = tmp.path().join("huge.js");
        // Write just over 1 MiB.
        let big_content = "x".repeat((MAX_FILE_BYTES + 1) as usize);
        fs::write(&big_path, big_content.as_bytes()).unwrap();
        assert!(should_skip_path(&big_path));
    }

    #[test]
    fn test_keeps_small_file() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let small_path = tmp.path().join("small.js");
        fs::write(&small_path, b"const x = 1;").unwrap();
        assert!(!should_skip_path(&small_path));
    }

    // --- Issue #1372: data-file cap + extra skip dirs ---

    /// A data-ish file (json/xml/txt/log) larger than the 64 KiB default cap
    /// is pruned by `exceeds_data_cap`, even though it is well under the global
    /// 1 MiB `MAX_FILE_BYTES` cap.
    #[test]
    fn test_data_cap_skips_large_json() {
        let tmp = tempfile::tempdir().expect("tempdir");
        for ext in ["json", "xml", "txt", "log"] {
            let p = tmp.path().join(format!("export.{ext}"));
            // 100 KiB — over 64 KiB cap, under 1 MiB global cap.
            fs::write(&p, "x".repeat(100 * 1024)).unwrap();
            assert!(
                exceeds_data_cap(&p, DEFAULT_DATA_FILE_MAX_BYTES),
                "{ext}: large data file must exceed the 64 KiB cap"
            );
            // The global path-skip (1 MiB) does NOT catch it — proving the
            // tighter data cap is what prunes it.
            assert!(
                !should_skip_path(&p),
                "{ext}: 100 KiB file is under the global 1 MiB cap"
            );
        }
    }

    /// A small data-ish config file (e.g. `package.json`, `tsconfig.json`) stays
    /// indexable under the 64 KiB cap.
    #[test]
    fn test_data_cap_keeps_small_json() {
        let tmp = tempfile::tempdir().expect("tempdir");
        for name in ["package.json", "config.xml", "notes.txt", "app.log"] {
            let p = tmp.path().join(name);
            fs::write(&p, "{\"a\":1}").unwrap();
            assert!(
                !exceeds_data_cap(&p, DEFAULT_DATA_FILE_MAX_BYTES),
                "{name}: small data file must stay indexable"
            );
        }
    }

    /// Non-data extensions (`.rs`, `.md`, `.toml`) are never subject to the
    /// data cap — only the global 1 MiB cap applies. A 100 KiB `.rs`/`.md`/
    /// `.toml` file (over the 64 KiB data cap, under the 1 MiB global cap)
    /// must still be indexed.
    #[test]
    fn test_data_cap_ignores_non_data_ext() {
        let tmp = tempfile::tempdir().expect("tempdir");
        for ext in ["rs", "md", "toml"] {
            let p = tmp.path().join(format!("big.{ext}"));
            fs::write(&p, "x".repeat(100 * 1024)).unwrap();
            assert!(
                !exceeds_data_cap(&p, DEFAULT_DATA_FILE_MAX_BYTES),
                "{ext}: non-data extension must ignore the data cap"
            );
            assert!(
                !should_skip_path(&p),
                "{ext}: 100 KiB file is under the global 1 MiB cap and must be kept"
            );
        }
    }

    /// End-to-end: the walker prunes large data files but keeps small config
    /// files of the same extension, and keeps large non-data source files.
    #[test]
    fn test_walker_applies_data_cap() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path();
        // Large data exports — pruned by the 64 KiB cap.
        fs::write(root.join("dump.json"), "x".repeat(100 * 1024)).unwrap();
        fs::write(root.join("feed.xml"), "x".repeat(100 * 1024)).unwrap();
        // Small config — kept.
        fs::write(root.join("package.json"), "{\"name\":\"x\"}").unwrap();
        // Large non-data source / config — kept (only the 1 MiB cap applies).
        fs::write(
            root.join("Cargo.toml"),
            format!("# {}", "x".repeat(100 * 1024)),
        )
        .unwrap();
        fs::write(
            root.join("big.rs"),
            format!("// {}\nfn x() {{}}", "y".repeat(100 * 1024)),
        )
        .unwrap();
        fs::write(root.join("main.rs"), "fn main() {}").unwrap();

        let names: Vec<String> = walk_source_files(root)
            .files
            .iter()
            .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().to_string()))
            .collect();
        assert!(
            !names.contains(&"dump.json".to_string()),
            "large json pruned: {names:?}"
        );
        assert!(
            !names.contains(&"feed.xml".to_string()),
            "large xml pruned: {names:?}"
        );
        assert!(
            names.contains(&"package.json".to_string()),
            "small json kept: {names:?}"
        );
        assert!(
            names.contains(&"Cargo.toml".to_string()),
            "large toml kept: {names:?}"
        );
        assert!(
            names.contains(&"big.rs".to_string()),
            "large rs kept: {names:?}"
        );
        assert!(
            names.contains(&"main.rs".to_string()),
            "source kept: {names:?}"
        );
    }

    /// The walker prunes files under each default extra-skip dir
    /// (`data`/`exports`/`output`/`reports`/`snapshots`/`results`) while keeping
    /// normal source elsewhere.
    #[test]
    fn test_walker_skips_default_data_dirs() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path();
        for dir in DEFAULT_EXTRA_SKIP_DIRS {
            let d = root.join(dir);
            fs::create_dir_all(&d).unwrap();
            // Use a source extension to prove the DIRECTORY is pruned, not the
            // extension.
            fs::write(d.join("trapped.rs"), "fn t() {}").unwrap();
        }
        fs::write(root.join("kept.rs"), "fn k() {}").unwrap();

        let names: Vec<String> = walk_source_files(root)
            .files
            .iter()
            .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().to_string()))
            .collect();
        assert!(
            names.contains(&"kept.rs".to_string()),
            "normal source kept: {names:?}"
        );
        assert!(
            !names.contains(&"trapped.rs".to_string()),
            "files inside default data dirs must be pruned: {names:?}"
        );
    }

    /// An empty `extra_skip_dirs` (explicit override) means the default data
    /// dirs are NOT pruned — proving the list is honoured rather than hardcoded.
    #[test]
    fn test_walker_extra_skip_dirs_overridable() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path();
        let d = root.join("reports");
        fs::create_dir_all(&d).unwrap();
        fs::write(d.join("kept.rs"), "fn k() {}").unwrap();

        let opts = WalkOptions {
            extra_skip_dirs: Vec::new(),
            ..WalkOptions::default()
        };
        let names: Vec<String> = walk_source_files_with_options(root, &opts)
            .files
            .iter()
            .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().to_string()))
            .collect();
        assert!(
            names.contains(&"kept.rs".to_string()),
            "empty extra_skip_dirs must NOT prune reports/: {names:?}"
        );
    }

    /// Regression test for issue #1554: repos stored under a root path whose
    /// absolute path CONTAINS a segment matching `extra_skip_dirs` or `SKIP_DIRS`
    /// (e.g. `/data/repos/myproject`, where `data` is in `DEFAULT_EXTRA_SKIP_DIRS`)
    /// must still have their files walked. Only path segments RELATIVE to the
    /// walk root should be tested against the skip lists; the root prefix itself
    /// must never be matched.
    ///
    /// Before the fix the component check ran over the full absolute path, so
    /// any repo stored under e.g. `/data/…` returned 0 files — all walked
    /// paths started with `/data/…` and the `data` segment hit `extra_skip_dirs`.
    #[test]
    fn test_walk_root_containing_skip_dir_name_still_indexes_files() {
        // Why: reproduces the #1554 regression. A root path whose absolute form
        // contains one of the DEFAULT_EXTRA_SKIP_DIRS names as a component
        // (here `data`) must still produce a non-empty walk.
        // What: creates a tempdir, nests it under a `data/` subdirectory (to
        // mimic e.g. `/data/repos/myproject`), then walks from that inner root.
        // Test: asserts that the walk finds source files rather than 0.
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path();

        // Simulate a tree like: <tmp>/data/repos/myproject/src/main.rs
        // `data` is in DEFAULT_EXTRA_SKIP_DIRS; it must NOT prune files when
        // it appears in the WALK ROOT PATH, only when it appears under the root.
        let project_dir = root.join("data").join("repos").join("myproject");
        fs::create_dir_all(project_dir.join("src")).unwrap();
        fs::write(project_dir.join("src").join("main.rs"), "fn main() {}").unwrap();
        fs::write(project_dir.join("src").join("lib.py"), "x = 1").unwrap();

        // Walk from the project root (which has "data" in its absolute path).
        let result = walk_source_files(&project_dir);
        assert!(
            !result.files.is_empty(),
            "walk must find files even when root path contains a skip-dir name \
             (issue #1554): got 0 files for root {:?}",
            project_dir
        );
        let names: Vec<String> = result
            .files
            .iter()
            .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().to_string()))
            .collect();
        assert!(
            names.contains(&"main.rs".to_string()),
            "main.rs must be found under a root with 'data' in the path: {names:?}"
        );
        assert!(
            names.contains(&"lib.py".to_string()),
            "lib.py must be found under a root with 'data' in the path: {names:?}"
        );

        // Sanity: a `data/` SUBDIRECTORY *under* the root is still pruned.
        let trapped_dir = project_dir.join("data");
        fs::create_dir_all(&trapped_dir).unwrap();
        fs::write(trapped_dir.join("trapped.rs"), "fn trapped() {}").unwrap();
        let result2 = walk_source_files(&project_dir);
        let names2: Vec<String> = result2
            .files
            .iter()
            .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().to_string()))
            .collect();
        assert!(
            !names2.contains(&"trapped.rs".to_string()),
            "data/ SUBDIR under root must still be pruned: {names2:?}"
        );
    }

    // --- should_skip_content tests ---

    #[test]
    fn test_skip_content_detects_minified_js() {
        // A single line longer than 500 chars with fewer than 5 total lines.
        let minified = "a".repeat(501);
        assert!(should_skip_content(Path::new("bundle.js"), &minified));
    }

    #[test]
    fn test_skip_content_allows_normal_js() {
        let normal = "const x = 1;\nconst y = 2;\nconst z = 3;\nconst w = 4;\nconst v = 5;\n";
        assert!(!should_skip_content(Path::new("app.js"), normal));
    }

    #[test]
    fn test_skip_content_ignores_non_js() {
        // Even with a very long line, non-JS files are not skipped by this check.
        let long_line = "x".repeat(1000);
        assert!(!should_skip_content(Path::new("data.rs"), &long_line));
        assert!(!should_skip_content(Path::new("query.py"), &long_line));
    }

    #[test]
    fn test_skip_content_mjs_cjs() {
        let minified = "a".repeat(501);
        assert!(should_skip_content(Path::new("mod.mjs"), &minified));
        assert!(should_skip_content(Path::new("mod.cjs"), &minified));
    }

    // --- SKIP_FILES / lock file tests ---

    #[test]
    fn test_skips_lock_files() {
        assert!(should_skip_path(Path::new("Cargo.lock")));
        assert!(should_skip_path(Path::new("project/Cargo.lock")));
        assert!(should_skip_path(Path::new("package-lock.json")));
        assert!(should_skip_path(Path::new("yarn.lock")));
        assert!(should_skip_path(Path::new("pnpm-lock.yaml")));
        assert!(should_skip_path(Path::new("poetry.lock")));
        assert!(should_skip_path(Path::new("Pipfile.lock")));
        assert!(should_skip_path(Path::new("Gemfile.lock")));
        assert!(should_skip_path(Path::new("composer.lock")));
        assert!(should_skip_path(Path::new("go.sum")));
    }

    #[test]
    fn test_does_not_skip_non_lock_named_files() {
        // Case-sensitive: "cargo.lock" (lowercase) is not Cargo.lock, but the
        // `.lock` extension is still in BINARY_EXTS so it would be skipped
        // anyway. Verify a clearly unrelated filename passes through.
        assert!(!should_skip_path(Path::new("main.rs")));
        assert!(!should_skip_path(Path::new("locked_file.rs")));
        assert!(!should_skip_path(Path::new("my-cargo-locker.py")));
    }

    #[test]
    fn test_walker_skips_lock_files_in_tree() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path();
        fs::write(root.join("Cargo.lock"), "# lock").unwrap();
        fs::write(root.join("package-lock.json"), "{}").unwrap();
        fs::write(root.join("yarn.lock"), "# lock").unwrap();
        fs::write(root.join("real.rs"), "fn main() {}").unwrap();

        let result = walk_source_files(root);
        let names: Vec<String> = result
            .files
            .iter()
            .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().to_string()))
            .collect();
        assert!(names.contains(&"real.rs".to_string()));
        assert!(!names.contains(&"Cargo.lock".to_string()));
        assert!(!names.contains(&"package-lock.json".to_string()));
        assert!(!names.contains(&"yarn.lock".to_string()));
    }

    // --- SKIP_EXTS / Terraform state blob tests (#7722) ---

    #[test]
    fn test_skips_tfstate_files_at_any_depth() {
        assert!(should_skip_path(Path::new("terraform.tfstate")));
        assert!(should_skip_path(Path::new(
            "infra/envs/prod/terraform.tfstate"
        )));
        // Named (non-"terraform"-stem) state files match on extension too.
        assert!(should_skip_path(Path::new("dev.tfstate")));
    }

    #[test]
    fn test_skips_tfstate_backup_files() {
        assert!(should_skip_path(Path::new("terraform.tfstate.backup")));
        assert!(should_skip_path(Path::new(
            "infra/prod/terraform.tfstate.backup"
        )));
    }

    #[test]
    fn test_does_not_skip_non_tfstate_named_files() {
        // A source file whose NAME merely contains "tfstate" must still be
        // indexed — only the extension/suffix match triggers a skip.
        assert!(!should_skip_path(Path::new("tfstate_manager.rs")));
        // A directory merely named "tfstate" must not cause its contents to
        // be skipped — should_skip_path only inspects the basename.
        assert!(!should_skip_path(Path::new("tfstate/notes.rs")));
    }

    #[test]
    fn test_walker_skips_tfstate_files_in_tree() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path();
        fs::write(root.join("terraform.tfstate"), "{}").unwrap();
        let nested = root.join("infra/envs/prod");
        fs::create_dir_all(&nested).unwrap();
        fs::write(nested.join("terraform.tfstate"), "{}").unwrap();
        fs::write(nested.join("terraform.tfstate.backup"), "{}").unwrap();
        fs::write(root.join("real.rs"), "fn main() {}").unwrap();
        // Negative case: a non-state file whose name merely resembles a
        // state file must still be indexed.
        fs::write(root.join("tfstate_manager.rs"), "fn manage() {}").unwrap();

        let result = walk_source_files(root);
        let names: Vec<String> = result
            .files
            .iter()
            .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().to_string()))
            .collect();
        assert!(names.contains(&"real.rs".to_string()));
        assert!(names.contains(&"tfstate_manager.rs".to_string()));
        assert!(
            result
                .files
                .iter()
                .all(|p| p.extension().and_then(|e| e.to_str()) != Some("tfstate")),
            "no .tfstate file should have been walked"
        );
        assert!(
            !names.contains(&"terraform.tfstate.backup".to_string()),
            "terraform.tfstate.backup must be excluded"
        );
    }

    // --- SKIP_DIRS new entries ---

    #[test]
    fn test_walker_skips_new_skip_dirs() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path();
        for dir in [".cache", ".npm", ".build", ".pnpm-store", ".yarn", ".tox"] {
            let d = root.join(dir);
            fs::create_dir_all(&d).unwrap();
            fs::write(d.join("trapped.rs"), "fn x() {}").unwrap();
        }
        fs::write(root.join("kept.rs"), "fn k() {}").unwrap();

        let result = walk_source_files(root);
        let names: Vec<String> = result
            .files
            .iter()
            .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().to_string()))
            .collect();
        assert!(names.contains(&"kept.rs".to_string()));
        assert!(
            !names.contains(&"trapped.rs".to_string()),
            "files inside new SKIP_DIRS must be excluded"
        );
    }

    #[test]
    fn test_walker_skips_cdk_and_sam_dirs() {
        // Issue #129: AWS CDK / SAM synth output must be pruned by default.
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path();
        for dir in ["cdk.out", "cdk.out2", ".aws-sam", ".turbo", ".mvn"] {
            // Nest a file deep inside, mimicking a synthesized Lambda venv.
            let d = root.join(dir).join("asset.abc123/python/lib");
            fs::create_dir_all(&d).unwrap();
            fs::write(d.join("vendored.py"), "import boto3").unwrap();
        }
        fs::write(root.join("handler.py"), "def handler(): pass").unwrap();

        let result = walk_source_files(root);
        let names: Vec<String> = result
            .files
            .iter()
            .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().to_string()))
            .collect();
        assert!(
            names.contains(&"handler.py".to_string()),
            "real source must be kept"
        );
        assert!(
            !names.contains(&"vendored.py".to_string()),
            "files inside cdk.out / .aws-sam / .turbo / .mvn must be excluded"
        );
    }

    #[test]
    fn test_walker_skips_fixture_and_test_data_dirs() {
        // Issue #130: test fixtures / static test data must be pruned by
        // default — SQL dumps and sample payloads bloat the index.
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path();
        for dir in [
            "fixtures",
            "__fixtures__",
            "testdata",
            "test-data",
            "test_data",
            "testresources",
            "test_resources",
        ] {
            let d = root.join(dir);
            fs::create_dir_all(&d).unwrap();
            // .sql is already excluded by the SOURCE_EXTS allowlist; use a
            // source extension to prove the directory itself is pruned.
            fs::write(d.join("sample.py"), "x = 1").unwrap();
        }
        // Basename matching keeps src/test/resources indexed (no bare
        // `resources` entry), so a file there must survive the walk.
        let kept_resources = root.join("src/test/resources");
        fs::create_dir_all(&kept_resources).unwrap();
        fs::write(kept_resources.join("config.py"), "y = 2").unwrap();
        fs::write(root.join("handler.py"), "def handler(): pass").unwrap();

        let result = walk_source_files(root);
        let names: Vec<String> = result
            .files
            .iter()
            .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().to_string()))
            .collect();
        assert!(
            names.contains(&"handler.py".to_string()),
            "real source must be kept"
        );
        assert!(
            names.contains(&"config.py".to_string()),
            "src/test/resources must stay indexed (basename `resources` not skipped)"
        );
        assert!(
            !names.contains(&"sample.py".to_string()),
            "files inside fixture / test-data dirs must be excluded"
        );
    }

    #[test]
    fn test_skip_dirs_contains_fixture_entries() {
        // Issue #130 acceptance: fixture / test-data dirs are default exclusions.
        for required in [
            "fixtures",
            "__fixtures__",
            "testdata",
            "test-data",
            "test_data",
            "testresources",
            "test_resources",
        ] {
            assert!(
                SKIP_DIRS.contains(&required),
                "SKIP_DIRS missing required fixture entry: {required}"
            );
        }
    }

    #[test]
    fn test_sql_extension_excluded_by_allowlist() {
        // Issue #130: .sql files carry no source-code signal. They are
        // excluded by the SOURCE_EXTS allowlist — `sql` is intentionally
        // absent — so no explicit SKIP_FILES / extension entry is needed.
        assert!(
            !SOURCE_EXTS.iter().any(|e| e.eq_ignore_ascii_case("sql")),
            "`sql` must not be in SOURCE_EXTS — SQL is excluded by the allowlist"
        );
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path();
        fs::write(root.join("schema.sql"), "CREATE TABLE t (id INT);").unwrap();
        fs::write(root.join("real.rs"), "fn main() {}").unwrap();

        let result = walk_source_files(root);
        let names: Vec<String> = result
            .files
            .iter()
            .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().to_string()))
            .collect();
        assert!(names.contains(&"real.rs".to_string()));
        assert!(
            !names.contains(&"schema.sql".to_string()),
            ".sql files must be excluded by the SOURCE_EXTS allowlist"
        );
    }

    #[test]
    fn test_skip_dirs_contains_build_artifact_entries() {
        // Issue #129 acceptance: AWS CDK / SAM and common build dirs must be
        // default exclusions (no per-project .trusty-search-ignore needed).
        for required in [
            "cdk.out",
            "cdk.out2",
            ".aws-sam",
            ".turbo",
            ".mvn",
            ".gradle",
            "node_modules",
            ".venv",
            "venv",
            "__pycache__",
            ".next",
            "dist",
            "build",
            "target",
            "vendor",
        ] {
            assert!(
                SKIP_DIRS.contains(&required),
                "SKIP_DIRS missing required build-artifact entry: {required}"
            );
        }
    }

    #[test]
    fn test_skip_dirs_contains_required_entries() {
        // Issue #12 acceptance: these directory names must be in the skip list.
        for required in [
            "node_modules",
            "target",
            "vendor",
            ".git",
            ".cargo",
            ".npm",
            "dist",
            "build",
            ".build",
            "__pycache__",
            ".venv",
            "venv",
            ".next",
            ".nuxt",
            "coverage",
            ".nyc_output",
        ] {
            assert!(
                SKIP_DIRS.contains(&required),
                "SKIP_DIRS missing required entry: {required}"
            );
        }
    }

    #[test]
    fn test_path_in_skipped_dir() {
        // Issue #129: per-file watcher events must respect SKIP_DIRS.
        assert!(path_in_skipped_dir(Path::new(
            "project/cdk.out/asset.abc/python/handler.py"
        )));
        assert!(path_in_skipped_dir(Path::new(".aws-sam/build/app.py")));
        assert!(path_in_skipped_dir(Path::new(
            "repo/node_modules/lodash/x.js"
        )));
        assert!(path_in_skipped_dir(Path::new("repo/.turbo/cache/x.js")));
        // Normal source paths are not flagged.
        assert!(!path_in_skipped_dir(Path::new("src/handler.py")));
        assert!(!path_in_skipped_dir(Path::new("project/src/main.rs")));
    }

    /// #10273: the credential rule on root-relative paths, at any depth.
    /// Fails against b8103ecdc2, which had no credential rule.
    #[test]
    fn test_rel_path_credential_rule() {
        for rel in [
            "repo/.config/gh/hosts.yml",
            "a/.streamlit/secrets.toml",
            ".streamlit/prod/secrets.toml",
            ".x/a/b/credentials.yaml",
            ".credentials/x.json",
            ".secrets.yml",
            ".kube",
        ] {
            assert!(rel_path_in_skipped_dir(Path::new(rel), &[]), "{rel}");
        }
        for rel in [
            ".config/nvim/init.json",
            "src/credentials.rs",
            "secrets/prod.yaml",
            "secrets/prod.yml",
            ".github/workflows/ci.yml",
        ] {
            assert!(!rel_path_in_skipped_dir(Path::new(rel), &[]), "{rel}");
        }
    }

    #[test]
    fn test_skip_content_multiline_js_not_skipped() {
        // 5+ lines, even if one line is long.
        let content = format!("line1\nline2\nline3\nline4\nline5\n{}\n", "x".repeat(600));
        assert!(!should_skip_content(Path::new("ok.js"), &content));
    }

    // --- Symlink resolution tests (issue: indexed-paths-mismatch) ---

    /// When the walk root is itself a symlink to the real directory, every
    /// emitted file path must start with the canonical (real) directory, not
    /// the symlink alias. This is the daemon-side guard against the bug where
    /// indexing `/Users/me/Projects/foo` (a symlink to `/Volumes/Disk/...`)
    /// stored paths under the symlink alias and search from the canonical
    /// mount returned zero hits.
    #[cfg(unix)]
    #[test]
    fn test_canonicalizes_symlinked_root() {
        use std::os::unix::fs::symlink;

        let tmp = tempfile::tempdir().expect("tempdir");
        // `tempfile::tempdir()` on macOS already returns a `/var/folders/...`
        // path whose `/var` is a symlink to `/private/var`. Canonicalise once
        // up front so the expected-prefix check below doesn't trip on the OS's
        // own symlink rather than ours.
        let real_root = std::fs::canonicalize(tmp.path()).expect("canonicalize real root");
        fs::write(real_root.join("main.rs"), "fn main() {}").unwrap();

        // Create a sibling symlink that points at `real_root`, then walk via
        // the symlink path. Every emitted file must live under `real_root`.
        let parent = real_root.parent().expect("tempdir has parent");
        let link_path = parent.join(format!(
            "trusty-search-symlink-{}",
            std::process::id() // unique per test run
        ));
        // Best-effort cleanup of any stale link from a previous run.
        let _ = std::fs::remove_file(&link_path);
        symlink(&real_root, &link_path).expect("create symlink");

        let result = walk_source_files(&link_path);
        // Always clean up the symlink, even on test failure.
        let _ = std::fs::remove_file(&link_path);

        assert!(!result.files.is_empty(), "walker emitted no files");
        for f in &result.files {
            assert!(
                f.starts_with(&real_root),
                "emitted file {f:?} does not start with canonical root {real_root:?}",
            );
            assert!(
                !f.starts_with(&link_path),
                "emitted file {f:?} carries the symlink alias instead of canonical path",
            );
        }
    }

    /// Build a temp root containing a plain `local.rs` plus a `vendored`
    /// symlink pointing at an external directory holding `linked.rs`. Returns
    /// `(root_tempdir, extern_tempdir, canonical_root)`; the tempdirs are
    /// returned so the caller keeps them alive for the duration of the walk.
    #[cfg(unix)]
    fn make_symlinked_subdir_root() -> (tempfile::TempDir, tempfile::TempDir, PathBuf) {
        use std::os::unix::fs::symlink;

        let tmp = tempfile::tempdir().expect("tempdir");
        let root = std::fs::canonicalize(tmp.path()).expect("canonicalize root");

        // Real source dir lives outside the walked root; we link it in.
        let extern_dir = tempfile::tempdir().expect("extern tempdir");
        let extern_root = std::fs::canonicalize(extern_dir.path()).expect("canonicalize extern");
        fs::write(extern_root.join("linked.rs"), "fn linked() {}").unwrap();

        // Plain file inside the root so we have a baseline.
        fs::write(root.join("local.rs"), "fn local() {}").unwrap();
        // Symlinked subdirectory pointing outside the walked root.
        symlink(&extern_root, root.join("vendored")).expect("symlink subdir");

        (tmp, extern_dir, root)
    }

    /// With `follow_links: true`, a symlinked subdirectory inside the tree that
    /// points at a directory of source files must be descended into and its
    /// files indexed (vendored / monorepo-aliased subtrees).
    #[cfg(unix)]
    #[test]
    fn test_follows_symlinked_subdirectory_when_enabled() {
        let (_tmp, _extern, root) = make_symlinked_subdir_root();

        let opts = WalkOptions {
            follow_links: true,
            ..WalkOptions::default()
        };
        let names: Vec<String> = walk_source_files_with_options(&root, &opts)
            .files
            .iter()
            .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().to_string()))
            .collect();
        assert!(
            names.contains(&"local.rs".to_string()),
            "baseline local file missing: {names:?}",
        );
        assert!(
            names.contains(&"linked.rs".to_string()),
            "file inside symlinked subdir was not indexed with follow_links=true: {names:?}",
        );
    }

    /// With the default `follow_links: false`, a symlinked subdirectory that
    /// escapes the walk root must NOT be traversed — its files stay out of the
    /// index. This is the safe default for newly created indexes: escape links
    /// (self-referential symlinks, links into unrelated repos) never bloat the
    /// index. The baseline non-symlinked file is still indexed.
    #[cfg(unix)]
    #[test]
    fn test_does_not_follow_symlinked_subdirectory_by_default() {
        let (_tmp, _extern, root) = make_symlinked_subdir_root();

        // `WalkOptions::default()` carries `follow_links: false`.
        assert!(
            !WalkOptions::default().follow_links,
            "default follow_links must be false (safe do-not-follow default)",
        );
        let names: Vec<String> = walk_source_files(&root)
            .files
            .iter()
            .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().to_string()))
            .collect();
        assert!(
            names.contains(&"local.rs".to_string()),
            "baseline local file missing: {names:?}",
        );
        assert!(
            !names.contains(&"linked.rs".to_string()),
            "symlinked subdir was traversed despite follow_links=false: {names:?}",
        );
    }

    // --- Issue #100: .gitignore honoured by default ----------------------

    /// The walker must honour `.gitignore`. Without this, a project that
    /// gitignores a noisy subtree (e.g. `claude-mpm-patch/` full of minified
    /// JS bundles) sees that subtree dominate the chunk budget and the real
    /// source tree is silently dropped — the failure mode described in
    /// issue #100. The fix swaps `walkdir` for the `ignore` crate
    /// (ripgrep's engine).
    #[test]
    fn test_walker_honors_gitignore() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path();
        // A `.gitignore` that excludes the `excluded/` subtree.
        fs::write(root.join(".gitignore"), "excluded/\n").unwrap();
        fs::create_dir_all(root.join("excluded")).unwrap();
        fs::create_dir_all(root.join("included")).unwrap();
        fs::write(root.join("excluded/foo.rs"), "fn foo() {}").unwrap();
        fs::write(root.join("included/bar.rs"), "fn bar() {}").unwrap();

        let names: Vec<String> = walk_source_files(root)
            .files
            .iter()
            .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().to_string()))
            .collect();
        assert!(
            names.contains(&"bar.rs".to_string()),
            "included file dropped: {names:?}"
        );
        assert!(
            !names.contains(&"foo.rs".to_string()),
            "gitignored file not pruned: {names:?}"
        );
    }

    /// `respect_gitignore: false` restores the legacy walk-everything
    /// behaviour for callers that want to index a vendored subtree
    /// intentionally.
    #[test]
    fn test_walker_respects_disable_flag() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path();
        fs::write(root.join(".gitignore"), "excluded/\n").unwrap();
        fs::create_dir_all(root.join("excluded")).unwrap();
        fs::create_dir_all(root.join("included")).unwrap();
        fs::write(root.join("excluded/foo.rs"), "fn foo() {}").unwrap();
        fs::write(root.join("included/bar.rs"), "fn bar() {}").unwrap();

        let opts = WalkOptions {
            include_docs: false,
            respect_gitignore: false,
            ..WalkOptions::default()
        };
        let names: Vec<String> = walk_source_files_with_options(root, &opts)
            .files
            .iter()
            .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().to_string()))
            .collect();
        assert!(
            names.contains(&"bar.rs".to_string()),
            "included file dropped: {names:?}"
        );
        assert!(
            names.contains(&"foo.rs".to_string()),
            "respect_gitignore=false still pruned gitignored file: {names:?}"
        );
    }

    /// `.ignore` (ripgrep's non-git ignore file) is honoured by the same
    /// machinery as `.gitignore`. Projects use it to add walker-only
    /// exclusions that they don't want committed to `.gitignore`.
    #[test]
    fn test_walker_honors_dot_ignore() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path();
        fs::write(root.join(".ignore"), "excluded/\n").unwrap();
        fs::create_dir_all(root.join("excluded")).unwrap();
        fs::create_dir_all(root.join("included")).unwrap();
        fs::write(root.join("excluded/foo.rs"), "fn foo() {}").unwrap();
        fs::write(root.join("included/bar.rs"), "fn bar() {}").unwrap();

        let names: Vec<String> = walk_source_files(root)
            .files
            .iter()
            .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().to_string()))
            .collect();
        assert!(
            names.contains(&"bar.rs".to_string()),
            "included file dropped: {names:?}"
        );
        assert!(
            !names.contains(&"foo.rs".to_string()),
            ".ignore file not honoured: {names:?}"
        );
    }

    /// The hardcoded [`SKIP_DIRS`] list remains the floor: projects without
    /// any `.gitignore` (a fresh `cargo new` that never ran git, a vendored
    /// blob the operator dropped in raw) still get `target/` and
    /// `node_modules/` pruned. This guards against regressions where
    /// flipping the ignore engine accidentally relied on the gitignore to
    /// carry those exclusions.
    #[test]
    fn test_walker_still_skips_hardcoded_dirs() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path();
        // No `.gitignore` — `ignore` has nothing to honour. The hardcoded
        // SKIP_DIRS filter must still drop these subtrees.
        fs::create_dir_all(root.join("target/debug")).unwrap();
        fs::create_dir_all(root.join("node_modules/foo")).unwrap();
        fs::create_dir_all(root.join(".git/objects")).unwrap();
        fs::write(root.join("target/debug/build.rs"), "fn b() {}").unwrap();
        fs::write(root.join("node_modules/foo/index.js"), "// pkg").unwrap();
        // `.git` doesn't contain source extensions, but planting one
        // proves the skip still applies even when extensions match.
        fs::write(root.join(".git/objects/blob.rs"), "fn g() {}").unwrap();
        fs::write(root.join("real.rs"), "fn real() {}").unwrap();

        let names: Vec<String> = walk_source_files(root)
            .files
            .iter()
            .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().to_string()))
            .collect();
        assert!(
            names.contains(&"real.rs".to_string()),
            "real source dropped: {names:?}"
        );
        assert!(
            !names.iter().any(|n| n == "build.rs"),
            "target/ leaked into walk: {names:?}"
        );
        assert!(
            !names.iter().any(|n| n == "index.js"),
            "node_modules/ leaked into walk: {names:?}"
        );
        assert!(
            !names.iter().any(|n| n == "blob.rs"),
            ".git/ leaked into walk: {names:?}"
        );
    }

    /// Fixture for #10273: a hidden source dir, two hidden `SKIP_DIRS`, and a
    /// gitignored hidden file. Returns the root-relative paths the walk yields.
    fn walk_hidden_fixture(root: &Path, opts: &WalkOptions) -> Vec<String> {
        for (rel, content) in [
            (".github/workflows/ci.yml", "on: push\n"),
            (".husky/pre-commit.sh", "echo hook\n"),
            (".git/hooks/pre-push.sh", "echo git\n"),
            (".venv/lib/x.py", "x = 1\n"),
            (".private/notes.yml", "secret: 1\n"),
            ("src/main.rs", "fn main() {}\n"),
        ] {
            let path = root.join(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, content).unwrap();
        }
        fs::write(root.join(".gitignore"), ".private/\n").unwrap();
        let root = fs::canonicalize(root).unwrap();
        walk_source_files_with_options(&root, opts)
            .files
            .iter()
            .map(|p| {
                p.strip_prefix(&root)
                    .unwrap()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect()
    }

    /// #10273: under default options a hidden source dir is walked, while
    /// `SKIP_DIRS` and `.gitignore` still prune hidden paths.
    /// Fails against `standard_filters` called after `hidden(false)`.
    #[test]
    fn test_walker_yields_hidden_dir_files_under_default_options() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let rels = walk_hidden_fixture(tmp.path(), &WalkOptions::default());
        for kept in [
            ".github/workflows/ci.yml",
            ".husky/pre-commit.sh",
            "src/main.rs",
        ] {
            assert!(
                rels.iter().any(|r| r == kept),
                "{kept} not walked: {rels:?}"
            );
        }
        for pruned in [
            ".git/hooks/pre-push.sh",
            ".venv/lib/x.py",
            ".private/notes.yml",
        ] {
            assert!(
                !rels.iter().any(|r| r == pruned),
                "{pruned} walked: {rels:?}"
            );
        }
    }

    /// #10273: `respect_gitignore: false` keeps walking hidden dirs and stops
    /// honouring `.gitignore`, as before; `SKIP_DIRS` still prune.
    #[test]
    fn test_walker_hidden_dirs_with_gitignore_disabled() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let opts = WalkOptions {
            respect_gitignore: false,
            ..WalkOptions::default()
        };
        let rels = walk_hidden_fixture(tmp.path(), &opts);
        for kept in [".github/workflows/ci.yml", ".private/notes.yml"] {
            assert!(
                rels.iter().any(|r| r == kept),
                "{kept} not walked: {rels:?}"
            );
        }
        for pruned in [".git/hooks/pre-push.sh", ".venv/lib/x.py"] {
            assert!(
                !rels.iter().any(|r| r == pruned),
                "{pruned} walked: {rels:?}"
            );
        }
    }

    /// Ungitignored credential files for #10273, as root-relative paths.
    const CREDENTIAL_FIXTURE: &[&str] = &[
        ".ssh/config.json",
        ".aws/credentials.toml",
        ".kube/config.yml",
        ".config/gh/hosts.yml",
        ".streamlit/secrets.toml",
        ".streamlit/prod/secrets.toml",
        ".x/a/b/credentials.yaml",
    ];

    /// #10273: credential directories and hidden secrets files are never
    /// walked, with or without `respect_gitignore`, while hidden config such
    /// as `.github/workflows/ci.yml` and `src/credentials.rs` still is.
    /// Fails against b8103ecdc2, which walked every credential fixture.
    #[test]
    fn test_walker_never_yields_credential_paths() {
        for respect_gitignore in [true, false] {
            let tmp = tempfile::tempdir().expect("tempdir");
            let kept = [
                ".github/workflows/ci.yml",
                "secrets/prod.yml",
                "src/credentials.rs",
            ];
            for rel in CREDENTIAL_FIXTURE.iter().chain(kept.iter()) {
                let path = tmp.path().join(rel);
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(path, "k = 1\n").unwrap();
            }
            let root = fs::canonicalize(tmp.path()).unwrap();
            let opts = WalkOptions {
                respect_gitignore,
                ..WalkOptions::default()
            };
            let mut rels: Vec<String> = walk_source_files_with_options(&root, &opts)
                .files
                .iter()
                .map(|p| {
                    p.strip_prefix(&root)
                        .unwrap()
                        .to_string_lossy()
                        .into_owned()
                })
                .collect();
            rels.sort();
            assert_eq!(rels, kept, "respect_gitignore={respect_gitignore}");
            for rel in CREDENTIAL_FIXTURE {
                assert!(
                    !path_admitted(&root, &root.join(rel), &opts),
                    "{rel} admitted, respect_gitignore={respect_gitignore}"
                );
            }
        }
    }

    // --- Issue #2923: office document (pdf/docx/pptx/xlsx) walker wiring ---

    /// PDFs are no longer hard-skipped (removed from `BINARY_EXTS`) and
    /// docx/pptx/xls/xlsx/xlsm are in `SOURCE_EXTS`, so all six enter the
    /// walk output — the extraction dispatch itself happens downstream in
    /// `service::reindex::batch` / `service::watch_loop`, not here.
    #[test]
    fn test_walker_includes_office_documents() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path();
        fs::write(root.join("report.pdf"), b"%PDF-1.4 fake").unwrap();
        fs::write(root.join("memo.docx"), b"PK fake docx").unwrap();
        // #6938: a .pptx extractor is unreachable unless the walk yields it.
        fs::write(root.join("deck.pptx"), b"PK fake pptx").unwrap();
        fs::write(root.join("budget.xlsx"), b"PK fake xlsx").unwrap();
        fs::write(root.join("legacy.xls"), b"fake xls").unwrap();
        fs::write(root.join("macro.xlsm"), b"PK fake xlsm").unwrap();
        fs::write(root.join("main.rs"), "fn main() {}").unwrap();

        let names: Vec<String> = walk_source_files(root)
            .files
            .iter()
            .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().to_string()))
            .collect();
        for expected in [
            "report.pdf",
            "memo.docx",
            "deck.pptx",
            "budget.xlsx",
            "legacy.xls",
            "macro.xlsm",
            "main.rs",
        ] {
            assert!(
                names.contains(&expected.to_string()),
                "{expected} must be walked: {names:?}"
            );
        }
    }

    /// Delphi / Object Pascal sources and forms enter the walk whatever the
    /// extension's case.
    #[test]
    fn test_walker_includes_pascal_sources_any_case() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path();
        let expected = [
            "Unit1.pas",
            "PROJECT.DPR",
            "Pkg.dpk",
            "defs.INC",
            "Main.dfm",
            "OLD.DFM",
        ];
        for name in expected {
            fs::write(root.join(name), "unit X;\n").unwrap();
        }
        let names: Vec<String> = walk_source_files(root)
            .files
            .iter()
            .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().to_string()))
            .collect();
        for name in expected {
            assert!(
                names.iter().any(|n| n == name),
                "{name} must be walked: {names:?}"
            );
        }
    }

    /// An office document over the 1 MiB global `MAX_FILE_BYTES` cap but
    /// under the 10 MiB `MAX_OFFICE_FILE_BYTES` cap stays indexable — proving
    /// the walker applies the larger office-document cap rather than the
    /// global source-file cap.
    #[test]
    fn test_walker_applies_larger_office_file_cap() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let pdf_path = tmp.path().join("big.pdf");
        // 2 MiB — over the 1 MiB global cap, under the 10 MiB office cap.
        fs::write(&pdf_path, vec![b'x'; 2 * 1024 * 1024]).unwrap();
        assert!(
            !should_skip_path(&pdf_path),
            "a 2 MiB pdf must stay under the office-document cap"
        );

        // A non-office file of the same size is still pruned by the global cap.
        let rs_path = tmp.path().join("big.rs");
        fs::write(&rs_path, vec![b'x'; 2 * 1024 * 1024]).unwrap();
        assert!(
            should_skip_path(&rs_path),
            "a 2 MiB .rs file must still hit the global 1 MiB cap"
        );
    }
}
