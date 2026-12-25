//! Flags of `tm doctor`, split from `cli/mod.rs` (500-line cap).
//!
//! Why: `cli/mod.rs` holds the top-level `Command` enum and sat at the cap, so
//! a new command had no room there.
//! What: [`DoctorFlags`], re-exported as `crate::cli::DoctorFlags`. The move
//! changes no flag, help text or parse rule.
//! Test: the `cli_parses_doctor*` tests in `tests.rs`.

/// Post-report local actions for `tm doctor`.
///
/// Why: `tm doctor` grew a second and third opt-in action (#4604), and passing
/// each as its own `Command::Doctor` field made every match arm and every
/// caller signature widen in step. One flattened struct keeps the dispatch a
/// single binding and gives the actions a place to be documented together.
/// What: a clap `Args` group; every field is opt-in and defaults to off, so a
/// bare `tm doctor` is unchanged and READ-ONLY. The `repair` arg group holds
/// the two flags that select a repair (`--fix`, `--fix-skills`) so
/// `--include-frozen` can require either one without duplicating the check.
/// The `writes` group holds the flags whose destructive half DEFAULTS TO A
/// PREVIEW (`--fix`, `--fix-skills`, `--fix-agents`, `--fix-launchd-secrets`,
/// `--rotate-deps`, `--quarantine-mcp`) so `--yes` can promote any of them without naming each.
/// Test: `cli_parses_doctor`, `cli_parses_doctor_prune_stale_skills`,
/// `cli_parses_doctor_fix_skills`, `cli_parses_doctor_fix`,
/// `cli_parses_doctor_quarantine_mcp`,
/// `cli_rejects_doctor_yes_without_a_write_action`.
#[derive(clap::Args, Debug, Clone, PartialEq, Eq)]
#[command(group(
    clap::ArgGroup::new("repair")
        .args(["fix", "fix_skills"])
        .multiple(true)
        .required(false)
))]
#[command(group(
    clap::ArgGroup::new("writes")
        .args(["fix", "fix_skills", "fix_agents", "fix_launchd_secrets", "rotate_deps", "quarantine_mcp"])
        .multiple(true)
        .required(false)
))]
pub struct DoctorFlags {
    /// Hidden manual escape hatch: force-remove stale pre-rename
    /// `~/.claude/skills/mpm-*` directories.
    ///
    /// Why: the mpm-*→tm-* skill rename (#1905) left orphaned `mpm-*`
    /// skill directories deployed before the rename in place —
    /// `skill_deployer::deploy_skills` never deletes a skill's old
    /// directory when it is renamed. Normally this is cleaned up
    /// automatically and silently by the one-time
    /// [`trusty_mpm::core::stale_skills::run_stale_mpm_skills_migration_once`]
    /// migration on `tm` startup, so this flag exists only as a manual
    /// troubleshooting hatch (e.g. re-running after the migration marker
    /// was somehow cleared) — hidden from `--help` because it is not
    /// part of normal operation.
    /// What: after printing the diagnostic report, scans
    /// `~/.claude/skills/` for trusty-mpm's own frozen pre-rename skill
    /// names (never an unrelated `mpm-*` skill from another tool) and
    /// deletes each one found, printing what was removed.
    #[arg(long, hide = true)]
    pub prune_stale_skills: bool,

    /// Redeploy skills that have drifted from this binary's bundled assets,
    /// and sweep the project tier of stranded bundled copies. DRY RUN unless
    /// `--yes`.
    ///
    /// Why (#4604): detection alone leaves the operator with no remedy for
    /// the one state `tm install` structurally cannot fix — a FROZEN
    /// (hand-edited) skill, which the deployer deliberately skips and which
    /// can therefore stay stale forever with no other signal.
    /// What: audits every deploy tier, backs up each file it is about to
    /// overwrite under `~/.trusty-mpm/backup-doctor-remediation-<ts>/`,
    /// rewrites it from the bundled asset, then RE-READS it to confirm the
    /// repair took. Frozen skills are reported and left alone unless
    /// `--include-frozen` is also passed. It never touches worktrees — those
    /// checks stay report-only.
    ///
    /// Since #6586 it also sweeps the project tier of bundled skill copies an
    /// older binary stranded under `<project>/.claude/skills`. That sweep is
    /// the one thing here that DELETES, and it acts only on positive evidence:
    /// a copy the tier's own deploy ledger records and every file under which
    /// still matches the recorded checksum. Anything else is refused — a
    /// hand-edit anywhere in the subtree included — every removal is backed up
    /// whole first, and `--fix` does not run it.
    ///
    /// `--include-frozen` does not override that refusal in the SAME run, and
    /// it does not preserve it across runs either: passing it overwrites the
    /// hand-edited file from the bundled asset and re-stamps the ledger
    /// checksum, so the subtree the edit was protecting becomes removable on
    /// the next sweep. The backup of that overwrite is what the edit survives
    /// in.
    ///
    /// #6620: BOTH halves answer to `--yes`. On this flag alone the command
    /// writes NOTHING — no skill file, no ledger entry, no backup directory —
    /// and prints what each half would do; `--yes` applies both. The halves
    /// used to be gated separately, so a bare `--fix-skills` printed the
    /// sweep's "dry run" line and then rewrote files and created a backup root
    /// in the same invocation. A copy the sweep is removing is still reported
    /// skipped by the redeploy rather than refreshed, so the two halves never
    /// work against each other.
    #[arg(long)]
    pub fix_skills: bool,

    /// Sweep the project tier of stranded bundled AGENT copies, and the shared
    /// agent dir of orphans the bundle dropped. DRY RUN unless `--yes`.
    ///
    /// Why (#6649, owner ruling 2026-09-02): the `asset_tier` probe reports a
    /// tm-owned agent in a project's own `.claude/agents/` and, being
    /// read-only, leaves it there. For agents the project tier OUTRANKS the
    /// canonical one, so that copy is not merely stale — it is the copy that
    /// loads (#4408). `--fix-skills` gave the other kind an operator-driven,
    /// previewable remedy; this is the same remedy for agents.
    /// What: removes ONLY a copy this tier's own `.trusty-mpm-manifest.json`
    /// records as tm's, with a framework-owned origin, whose bytes still match
    /// the recorded checksum. Everything else is REFUSED and reported: a
    /// bundled-named DIRECTORY, an untracked file, a ledger entry the operator
    /// owns, and a copy hand-edited after deployment. Every removal is backed
    /// up first under `~/.trusty-mpm/backup-doctor-remediation-<ts>/` and
    /// confirmed by re-reading disk. It never touches the operator's
    /// `~/.claude/agents`, and `--fix` does not run it.
    /// #8992: it then sweeps the shared canonical deploy dir for ORPHANS —
    /// agent files the current bundle no longer ships — under the same
    /// ledger/origin/checksum rule (`core::agent_orphans`), refusing the whole
    /// dir on a missing or corrupt ledger. Never run at launch or deploy.
    #[arg(long)]
    pub fix_agents: bool,

    /// Run ONLY the LaunchAgent credential strip (`launchd_secrets`). DRY RUN
    /// unless `--yes`.
    ///
    /// Why (#8236): `--fix` runs every repair class machine-wide, so there was
    /// no way to fix one credential exposure without the other writes.
    /// What: migrates each registry-mapped plist credential into the store
    /// when the store holds nothing for it, confirms it by byte-equal
    /// read-back, and strips only the confirmed keys. A store that already
    /// holds the same value counts as imported with no write; a store that
    /// holds a DIFFERENT value is never overwritten, and that key stays in the
    /// plist. Then tightens every regular-file `com.trusty.*.plist` wider than
    /// `0600` to `0600`, including one that holds no credential; a symlink is
    /// never touched. Writes nothing without `--yes`. Prints key names and
    /// outcomes, never a value. No other repair runs. A running daemon keeps
    /// its old environment until `launchctl bootout` and `launchctl bootstrap`
    /// reload the unit; `launchctl kickstart -k` does not.
    #[arg(long)]
    pub fix_launchd_secrets: bool,

    /// Rotate every oversized cargo `debug/` aside. DRY RUN unless `--yes`.
    ///
    /// Why (#10212): builds outside `tm build-lease` grow the shared target's
    /// `debug/deps` with nothing to bound it, and an 844,490-entry one stalled
    /// syspolicyd on every exec. Only an explicit operator act rotates the
    /// shared dir (Architect ruling Q3a).
    /// What: for each shared target and builder slot the `deps_budget` row
    /// warns on, renames `debug/` aside while no build holds a cargo lock in
    /// that target, and waits while the old tree is deleted; a held lock is
    /// refused and named. A builder slot is also rotated only while this pass
    /// holds its `tm build-lease` lease. A shared target has no lease, so only
    /// its cargo locks guard it: run this when no unleased build is between
    /// two cargo commands there. Cargo rebuilds the profile cold. No other
    /// repair runs.
    #[arg(long)]
    pub rotate_deps: bool,

    /// Repair every finding tm can prove it owns. DRY RUN unless `--yes`.
    ///
    /// Why (#4948): doctor checks were pull-only, so findings persisted
    /// for weeks — 23 legacy skill copies, 26 project settings files
    /// carrying tm hook entries, a repairable skill drift — all `Warn`,
    /// none actionable without a separate command the operator had to know
    /// existed. This runs the repairs whose target is something tm itself
    /// wrote: the skill redeploy (`skill_staleness`), the build-tree
    /// repoint (`hooks_build_tree_binary`, #7262), the project hook
    /// cleanup (`hooks_contamination`), and the push-guard retrofit
    /// (`push_guard`).
    /// The repoint is the one repair that is MACHINE-WIDE rather than
    /// scoped to this project: the corruption is written by whichever
    /// build tree ran last, wherever that session was pointed, so a
    /// cwd-scoped pass leaves the other projects broken (#7262).
    /// What: on its own it CHANGES NOTHING — it prints, per item and with
    /// the path, exactly what it would do. `--yes` performs the writes.
    /// It never deletes: `legacy_sources` findings under `~/.claude` are
    /// reported as refused, because a copy there may be hand-edited and a
    /// directory name cannot prove otherwise. Worktree checks stay
    /// report-only.
    #[arg(long)]
    pub fix: bool,

    /// With `--fix`, `--fix-skills`, or `--quarantine-mcp`, actually perform
    /// the change instead of previewing.
    ///
    /// Why (#4948): these repairs rewrite files the operator can see and
    /// care about, so a preview is the default and writing is a second
    /// deliberate act. Every overwrite is still backed up first, and a
    /// quarantine renames aside rather than deleting. #6586 put the
    /// `--fix-skills` project-tier sweep behind the same gate, because it is
    /// the one repair that removes a directory, and #6620 put the
    /// `--fix-skills` REDEPLOY behind it too — one command previewing half of
    /// itself while writing the other half made the printed "dry run" untrue.
    /// What: promotes `--fix`, BOTH `--fix-skills` halves, `--fix-agents`
    /// (#6649), `--fix-launchd-secrets` (#8236), `--rotate-deps` (#10212) and
    /// `--quarantine-mcp` from a dry run to an applied run.
    #[arg(long, requires = "writes")]
    pub yes: bool,

    /// State the preview explicitly: run the selected repairs as a DRY RUN.
    ///
    /// Why (#10425): a preview was only the absence of `--yes`, so a script or
    /// operator could not ask for one and be refused if it would write.
    /// What: every write action stays a dry run; it conflicts with `--yes`.
    /// A repair whose effect cannot be determined prints `NOT EVALUATED`,
    /// never "no change".
    /// Test: `cli_parses_doctor_fix_dry_run_and_only`, `tm_doctor_fix_dry_run`.
    #[arg(long, requires = "writes", conflicts_with = "yes")]
    pub dry_run: bool,

    /// With `--fix`, run only the named check's repair. Repeatable.
    ///
    /// Why (#10425): `--fix --yes` applied the whole plan, so one check's
    /// repair could not be applied without every other one.
    /// What: the ids are the `[check]` tags `--fix` prints; the repairs still
    /// run in their fixed dependency order. An unknown id is an error.
    /// Test: `cli_parses_doctor_fix_dry_run_and_only`,
    /// `cli_rejects_an_unknown_doctor_only_id`.
    #[arg(
        long,
        value_name = "CHECK",
        requires = "fix",
        value_parser = clap::builder::PossibleValuesParser::new(
            crate::commands::doctor_fix_run::FIX_REPAIR_IDS
        )
    )]
    pub only: Vec<String>,

    /// Quarantine one specific stray `.mcp.json` by path. DRY RUN unless
    /// `--yes`.
    ///
    /// Why: `--fix`'s stray sweep acts only on files tm's provenance ledger
    /// proves it wrote, and that ledger only covers writes made after it
    /// shipped — so every stray already on disk is unattributable and the
    /// sweep refuses it. Rather than weaken the evidence rule that keeps the
    /// sweep off hand-written config, this takes the attribution from the
    /// operator: naming an exact path is a deliberate act tm cannot perform
    /// on its own.
    /// What: renames the named file to `.mcp.json.quarantined-<epoch>` beside
    /// itself, which is what stops Claude Code's upward walk finding it while
    /// keeping every byte recoverable. Nothing is deleted. It refuses a path
    /// that is not a `.mcp.json`, the current workspace's own `.mcp.json`, and
    /// a symlink.
    #[arg(long, value_name = "PATH")]
    pub quarantine_mcp: Option<std::path::PathBuf>,

    /// With `--fix` or `--fix-skills`, also overwrite skills that were
    /// HAND-EDITED after deployment.
    ///
    /// Why (#4604): a frozen file is deliberate user customization, not
    /// rot, so overwriting one is an explicit opt-in and never the default
    /// fix path. Every overwrite is still backed up first.
    /// What: promotes `DriftedFrozen` findings into the repair set.
    #[arg(long, requires = "repair")]
    pub include_frozen: bool,

    /// Scope the report to this project directory instead of the current one.
    ///
    /// Why (#7757): every project-scoped row (`session_scope`, `instructions`,
    /// `agents`, `skills`, ...) is read from the cwd, so an operator could not
    /// ask what a session in ANOTHER project would load without `cd`-ing there.
    /// What: the path is canonicalized and must be an existing directory; a
    /// missing or non-directory path is an error, never a silent fall back to
    /// the cwd. Report-only: it conflicts with every write flag, because the
    /// repairs act on the cwd and a scoped report beside them would mislead.
    #[arg(long, value_name = "DIR", conflicts_with = "writes")]
    pub dir: Option<std::path::PathBuf>,

    /// Also run the checks that make network calls. Off by default.
    ///
    /// Why (#8371, owner ruling 4d): `gcp-ops` could not tell "no gcloud
    /// credentials" from "every account needs an interactive reauth", and
    /// telling them apart means asking Google for a token. A bare `tm doctor`
    /// must stay offline, so that probe is opt-in.
    /// What: adds the `gcloud_auth` row: the active account (redacted to
    /// `a***@domain`) and whether `gcloud` can mint an access token for it,
    /// each call bounded at 10 s. No token value is ever printed. Without
    /// this flag the row reads `skipped (needs --network)` and `gcloud` is
    /// never spawned.
    /// Test: `cli_parses_doctor_network`; the row in `doctor_gcloud_tests.rs`.
    #[arg(long)]
    pub network: bool,

    /// Print the report as one JSON document instead of text.
    ///
    /// Why (#10973): the savings figures per tool and per subagent are asked
    /// for in a form a script can read.
    /// What: `{overall, checks, generated_at}` on stdout; a check that has
    /// figures carries them in `data`. The exit code is the text report's. It
    /// conflicts with every write flag, because an action prints its own text.
    /// Test: `cli_parses_doctor_json`.
    #[arg(long, conflicts_with_all = ["writes", "prune_stale_skills"])]
    pub json: bool,
}
