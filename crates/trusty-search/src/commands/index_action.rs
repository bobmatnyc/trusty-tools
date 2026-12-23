//! The `trusty-search index <action>` subcommand enum.
//!
//! Why: extracted from `main.rs` (#767) — adding `index add
//! --allow-sensitive-path` pushed that file past its frozen SLOC budget, and
//! CLAUDE.md's rule is that the split ships in the PR the cap blocks. This enum
//! is the natural extraction target: it is a leaf clap type with no dependency
//! on anything else in `main.rs`.
//! What: `IndexAction` and nothing else; `main.rs` re-imports it.
//! Test: `cargo run -p trusty-search -- index --help` lists every variant;
//! `index_remove::tests::*` cover path resolution.

use clap::Subcommand;

/// Subcommands attached to the `index` command.
///
/// Why: `trusty-search index` historically only registered + reindexed. Issue
/// #40 adds a `remove` action that deletes the daemon-side registration AND
/// drops the matching entry from `~/.config/trusty-search/config.yaml`. Using
/// an enum here keeps the default register-and-reindex flow intact (clap's
/// `args_conflicts_with_subcommands` lets the top-level args coexist with an
/// optional subcommand) while opening the door to additional actions
/// (`rename`, `move`, …) without further breaking changes.
/// What: `Remove` drops a registration; `Add` writes to the allowlist so the
/// path can later be indexed; `List` displays the current allowlist.
/// Test: `cargo run -p trusty-search -- index --help` lists every variant;
/// `index_remove::tests::*` cover path resolution.
#[derive(Subcommand)]
pub(crate) enum IndexAction {
    /// Remove an index registration AND its on-disk data (daemon + config + allowlist)
    ///
    /// Deletes the daemon-side registration matching the given (or
    /// auto-detected) path via `DELETE /indexes/:id?delete_data=true`, drops
    /// the matching entry from `~/.config/trusty-search/config.yaml`, and also
    /// removes it from the allowlist
    /// (`~/.config/trusty-search/indexes.toml`).
    ///
    /// The on-disk redb / HNSW data goes with it. Pass `--keep-data` to
    /// deregister only and leave the corpus in place — re-registering the same
    /// path then reuses it. Because the default destroys data, the command
    /// asks for confirmation first; `--yes` answers it for a script.
    ///
    /// AGENT USAGE: use this when a project has been moved or deleted so the
    /// daemon stops reporting an empty/stale entry. Auto-detect from CWD when
    /// possible; pass an explicit PATH when running from outside the project.
    /// Non-interactive callers must pass `--yes` (or `--keep-data`).
    ///
    /// Examples:
    ///   trusty-search index remove
    ///   trusty-search index remove ~/Projects/old-app --yes
    ///   trusty-search index remove --keep-data
    Remove {
        /// Directory of the index to remove (default: auto-detected from CWD)
        path: Option<std::path::PathBuf>,

        /// Deregister only — leave the on-disk index data in place (issue #6422)
        ///
        /// The opt-out from the destructive default. Without it the index's
        /// redb corpus and HNSW snapshot are deleted along with the
        /// registration.
        #[arg(long)]
        keep_data: bool,

        /// Answer the "this cannot be undone" confirmation with yes (issue #6422)
        ///
        /// Only consulted when data is about to be deleted; `--keep-data`
        /// never prompts.
        #[arg(long)]
        yes: bool,
    },

    /// Add a path to the opt-in allowlist (issue #767)
    ///
    /// Writes the path to `~/.config/trusty-search/indexes.toml` so it can
    /// subsequently be registered and indexed. This is the ONLY way to
    /// approve a new path under the default-deny model — the daemon will
    /// refuse `POST /indexes` for any path not in the allowlist.
    ///
    /// Paths matching the sensitive-path denylist (e.g. ~/.ssh, /tmp,
    /// ~/Library) are refused unless `--allow-sensitive-path` is passed.
    ///
    /// Examples:
    ///   trusty-search index add ~/Projects/my-repo
    ///   trusty-search index add .   # adds the current directory
    ///   trusty-search index add /var/folders/../scratch-repo --allow-sensitive-path
    Add {
        /// Directory to approve for indexing
        path: std::path::PathBuf,

        /// Optional human-readable name for the index
        #[arg(short, long)]
        name: Option<String>,

        /// Approve this exact folder even though it matches the sensitive-path
        /// denylist (issues #767, #13137)
        ///
        /// Overrides every denylist class for this one root: OS-temp and
        /// app-support prefixes, credential-style folder names (`.ssh`,
        /// `secrets`), the `.env` file name, and home folders such as
        /// `~/Library` or `~/Documents`. The approval is stored on the
        /// allowlist entry and applies to this exact path only; folders inside
        /// it and worktrees under it do not inherit it. A credential-style
        /// name prints a warning: search results from that folder can leave
        /// this machine through the model provider.
        #[arg(long)]
        allow_sensitive_path: bool,

        /// Download cloud-only documents in this folder, up to BYTES (#13170)
        ///
        /// For a cloud-storage folder whose files are not on this disk. A
        /// reindex then downloads readable documents (the indexed extensions)
        /// up to BYTES in total, bare flag = 4 GiB, and indexes them. Media,
        /// archives and other unsupported files are never downloaded; every
        /// skip is counted by reason in index status. BYTES is also this
        /// folder's index byte budget. Applies to this exact folder only.
        #[arg(
            long,
            value_name = "BYTES",
            num_args = 0..=1,
            require_equals = true,
            default_missing_value = "4294967296",
            value_parser = clap::value_parser!(u64).range(1..)
        )]
        download_cloud_docs: Option<u64>,
    },

    /// List all paths currently in the allowlist (issue #767)
    ///
    /// Displays the contents of `~/.config/trusty-search/indexes.toml` — the
    /// single source of truth for what may be indexed. An empty list means
    /// nothing can be indexed (default-deny).
    ///
    /// Examples:
    ///   trusty-search index list
    ///   trusty-search index list --json
    List {
        /// Emit the list as JSON instead of plain text
        #[arg(long)]
        json: bool,
    },

    /// Relocate an index to a new root directory (issue #1073)
    ///
    /// Updates the daemon registration and on-disk `indexes.toml` to point at
    /// the new root. Because all chunk/hash keys are root-relative (issue #402),
    /// the existing embedded data is reused as-is — no re-embedding occurs.
    ///
    /// The index being relocated is resolved using the same precedence as other
    /// subcommands: the `-i` / `--index` flag first, then auto-detect from CWD.
    ///
    /// AGENT USAGE: run this when a project directory has been moved on disk.
    /// Follow with `trusty-search index` (without `--force`) to incrementally
    /// re-embed only files that have genuinely changed.
    ///
    /// Examples:
    ///   trusty-search index relocate --to ~/Projects/new-location
    ///   trusty-search index relocate --to /abs/path/to/repo
    Relocate {
        /// New root directory for the index
        #[arg(long = "to")]
        to: std::path::PathBuf,
    },

    /// Embed only the chunks that have no vector (issue #10551)
    ///
    /// Recovers an index whose semantic stage failed part-way (for example
    /// `embedder stdio IPC error: child closed stdout`) and reads `degraded`
    /// with chunks missing vectors. Measures the gap by chunk id, then queues
    /// the deferred-embed pass for just those chunks; a full reindex is not
    /// needed. Idempotent: with nothing missing it is a no-op. The daemon also
    /// retries a failed stage itself, with backoff, once the embedder answers.
    ///
    /// The index is resolved with the `-i` / `--index` flag first, then
    /// auto-detected from CWD.
    ///
    /// Examples:
    ///   trusty-search index embed-missing
    ///   trusty-search -i cto index embed-missing --dry-run
    EmbedMissing {
        /// Report the gap and queue nothing
        #[arg(long)]
        dry_run: bool,
    },
}

impl IndexAction {
    /// Run the chosen `index <action>`.
    ///
    /// Why: the dispatch used to live in `main.rs`, whose frozen SLOC budget
    /// (`.line-cap-allowlist.tsv`) left no room for `embed-missing` (#10551).
    /// What: calls the handler for each variant. `cli_index` is the `-i` flag,
    /// `index_source` says where it came from (#8737), `json` is the global
    /// `--json`.
    /// Test: `embed_missing_parses_with_dry_run` pins the new variant's parse;
    /// each handler carries its own tests.
    pub(crate) async fn run(
        self,
        cli_index: Option<String>,
        index_source: Option<super::explicit_target::IndexIdSource>,
        json: bool,
    ) -> anyhow::Result<()> {
        match self {
            // #6422: the on-disk data goes by default; `--keep-data` opts out.
            Self::Remove {
                path,
                keep_data,
                yes,
            } => {
                super::index_remove::handle_index_remove(
                    path,
                    cli_index,
                    index_source,
                    keep_data,
                    yes,
                )
                .await
            }
            Self::Add {
                path,
                name,
                allow_sensitive_path,
                download_cloud_docs,
            } => {
                super::index_allowlist::handle_allowlist_add(
                    path,
                    name,
                    allow_sensitive_path,
                    download_cloud_docs,
                )
                .await
            }
            Self::List { json } => super::index_allowlist::handle_allowlist_list(json).await,
            Self::Relocate { to } => {
                super::index_relocate::handle_index_relocate(&cli_index, index_source, to).await
            }
            Self::EmbedMissing { dry_run } => {
                super::index_embed_missing::handle_embed_missing(
                    &cli_index,
                    index_source,
                    dry_run,
                    json,
                )
                .await
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::IndexAction;
    use clap::Parser;

    #[derive(Parser)]
    struct Harness {
        #[command(subcommand)]
        action: IndexAction,
    }

    /// #13170: `--download-cloud-docs` is optional; bare means 4 GiB, `=N`
    /// means N bytes, and 0 is refused.
    #[test]
    fn download_cloud_docs_parses_bare_and_with_bytes() {
        let budget = |args: &[&str]| match Harness::try_parse_from(args).map(|h| h.action) {
            Ok(IndexAction::Add {
                download_cloud_docs,
                ..
            }) => Ok(download_cloud_docs),
            Ok(_) => panic!("not an add"),
            Err(e) => Err(e),
        };
        assert_eq!(budget(&["t", "add", "/srv/x"]).expect("parse"), None);
        assert_eq!(
            budget(&["t", "add", "/srv/x", "--download-cloud-docs"]).expect("parse"),
            Some(4 * 1024 * 1024 * 1024)
        );
        assert_eq!(
            budget(&["t", "add", "--download-cloud-docs=1000", "/srv/x"]).expect("parse"),
            Some(1000)
        );
        assert!(budget(&["t", "add", "/srv/x", "--download-cloud-docs=0"]).is_err());
    }

    /// `index embed-missing [--dry-run]` parses to `EmbedMissing` (#10551).
    /// Test: this test.
    #[test]
    fn embed_missing_parses_with_dry_run() {
        let plain = Harness::try_parse_from(["t", "embed-missing"]).expect("parses");
        assert!(matches!(
            plain.action,
            IndexAction::EmbedMissing { dry_run: false }
        ));
        let dry = Harness::try_parse_from(["t", "embed-missing", "--dry-run"]).expect("parses");
        assert!(matches!(
            dry.action,
            IndexAction::EmbedMissing { dry_run: true }
        ));
    }
}
