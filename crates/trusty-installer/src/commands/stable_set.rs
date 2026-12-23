//! The agreed STABLE trusty tool set — the coherent platform `tctl` installs and
//! upgrades as a unit (#1316).
//!
//! Why: `tctl install` / `tctl upgrade` must operate on one canonical,
//! topologically-ordered set so the whole platform moves together rather than
//! drifting member-by-member. Encoding the set (and its install order) as data
//! in one place means adding/removing a member is a data edit, never scattered
//! branching, and keeps the install/upgrade/updates handlers agreeing on exactly
//! which crates are in scope.
//!
//! What: Defines [`StableMember`] (crate name + binary name + whether it is a
//! supervised daemon) and [`stable_set`] — the ordered member list:
//! trusty-search, trusty-memory, trusty-analyze, trusty-review, tga,
//! trusty-events (#10042), trusty-console, trusty-architect (#12265),
//! trusty-summarizer (#12262), trusty-mpm, and trusty-installer itself
//! (#5805). Library
//! crates (trusty-common, trusty-embedderd, …) are pulled in automatically as
//! cargo dependencies of these binaries, so they are intentionally *not*
//! listed here. `tga` is an EXTERNAL member: it builds and releases from
//! `bobmatnyc/trusty-git-analytics`, and `crate::download::external` routes
//! its prebuilts.
//!
//! A member may ship more than one binary; [`StableMember::binary`] names the
//! one probed for health, and [`StableMember::binaries`] enumerates the full
//! set from the shared `trusty_common::bin_resolve` table so every alias
//! (`tctl`, `tm`, `trusty-embedderd`) resolves to its crate.
//!
//! Test: `tests` pins the ordered set, asserts every member's crate/binary
//! names, and asserts the daemon flags.

use serde::Serialize;

/// How a daemon member is brought up / taken down.
///
/// Why: `tctl start|stop|restart` cannot assume every daemon is launchd-managed.
/// The shared daemons (search/memory/analyze) register `~/Library/LaunchAgents`
/// plists and are controlled with `launchctl bootstrap`/`bootout`. trusty-mpm,
/// by contrast, is NOT launchd-managed — it ships its own `trusty-mpm
/// start|stop|restart` subcommands that spawn the daemon and `pkill` it
/// (verified in `crates/trusty-mpm/src/bin/tm/commands/daemon.rs`). Encoding the
/// strategy as data lets the lifecycle handler dispatch correctly per member
/// instead of forcing every daemon through a launchd path some members lack.
///
/// What: [`ManageStrategy::Launchd`] → control via the shared
/// `trusty_common::launchd::LaunchdConfig` `bootstrap`/`bootout`;
/// [`ManageStrategy::OwnVerb`] → shell out to the member's own
/// `<binary> start|stop|restart` subcommand; [`ManageStrategy::None`] →
/// non-daemon, or a member whose launchd service is RETIRED (no lifecycle
/// control either way).
///
/// Test: `tests::mpm_uses_own_verb`, `tests::daemons_use_launchd`,
/// `tests::non_daemon_has_no_strategy`,
/// `tests::a_retired_member_never_reaches_launchd_control`.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ManageStrategy {
    /// launchd-supervised: `launchctl bootstrap` / `bootout` via `LaunchdConfig`.
    Launchd,
    /// Self-managed: the binary's own `start`/`stop`/`restart` subcommand.
    OwnVerb,
    /// Not a daemon — no lifecycle control.
    None,
}

/// One member of the stable trusty tool set.
///
/// Why: `tctl` keys five things off a member — the crates.io package name (for
/// `cargo install` / `check_crates_io`), the installed binary name (for presence
/// and health probes), whether it is a supervised daemon (so upgrade can restart
/// it cleanly), HOW it is managed (launchd vs its own start/stop verb), and
/// whether the overall install run may fail/exit-nonzero when THIS member is
/// missing on the host platform. Bundling them keeps every handler consistent.
///
/// What: `crate_name` is the cargo package; `binary` is the installed binary
/// (often equal, but `tga` differs); `daemon` marks members that run as a
/// long-lived HTTP daemon and therefore need a connection-safe restart after an
/// upgrade (`upgrade_and_restart`); `manage` is the lifecycle strategy
/// (derived from `daemon` + binary by [`StableMember::new`]); `required` gates
/// the graceful-degrade policy (demo-critical fix): a REQUIRED member failing
/// to install fails the whole run (`exit 2`, `NOT VERIFIED`); an OPTIONAL
/// member failing (e.g. no prebuilt for this platform, on a host with no Rust
/// toolchain to fall back to `cargo install`) is reported as skipped and never
/// flips the overall verdict.
///
/// Test: `tests::stable_set_is_pinned`, `tests::mpm_uses_own_verb`,
/// `tests::required_vs_optional_classification`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct StableMember {
    /// The crates.io package name (`cargo install <crate_name> --locked`).
    pub crate_name: String,
    /// The installed binary name probed on PATH (`which <binary>`).
    pub binary: String,
    /// Whether this member runs as a supervised daemon (needs restart on upgrade).
    pub daemon: bool,
    /// How `tctl start|stop|restart` controls this member's lifecycle.
    pub manage: ManageStrategy,
    /// Whether this member is REQUIRED for a verified install (see the field
    /// group doc above). `false` means OPTIONAL: install/verify failures for
    /// this member degrade gracefully instead of failing the overall run.
    pub required: bool,
    /// #10042: selected only through a SOFT edge (ADR-0065 decision 4) — an
    /// event producer's bus. Such a member never gates a run, even in a
    /// selection with no REQUIRED member; see [`gating_split`].
    /// `false` for every member [`stable_set`] lists and for every member
    /// named explicitly.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub soft: bool,
    /// Why (#10130): trusty-events is internal and is not published to
    /// crates.io (owner ruling 2026-10-02). `tctl` cannot fetch it, so a soft
    /// pull-in only produced a doomed registry fetch, a misleading "skipped"
    /// line and a permanent `incomplete` status.
    /// What: a static, compile-time marker. An implicit selection drops the
    /// member ([`split_internal`]), naming it explicitly is refused, `tctl
    /// status` does not count it missing, `tctl upgrade` makes no lookup for it
    /// and the picker hides it. No probe or network result ever sets it.
    /// Removing the one `.mark_internal()` call in [`stable_set`] ships the
    /// member like any other.
    /// Test: `tests::internal_flag_is_only_trusty_events`,
    /// `tests::soft_internal_member_is_dropped_from_the_selection`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub internal: bool,
    /// Why (#12265): trusty-architect's scheduler CLI has a closed verb set
    /// and rejects `config` (exit 2), so forwarding the contract verbs to it
    /// made a bare `tctl config` fail on a healthy install.
    /// What: a static marker. `true` means `tctl` never spawns this member's
    /// binary for a contract verb; see [`StableMember::forwards_contract_verbs`].
    /// Set by the one `.without_contract_verbs()` call in [`stable_set`].
    /// Test: `tests::the_architect_forwards_no_contract_verb`
    /// (covers the architect and the summarizer).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub no_contract_verbs: bool,
}

impl StableMember {
    /// Construct a stable-set member, deriving its lifecycle strategy.
    ///
    /// Why: Terse constructor keeps the [`stable_set`] table readable while
    /// centralising the one place a member's `manage` strategy is decided, so
    /// callers (install/upgrade) that ignore lifecycle are unaffected.
    /// What: Builds a [`StableMember`]; a non-daemon gets
    /// [`ManageStrategy::None`]; trusty-mpm gets [`ManageStrategy::OwnVerb`]
    /// (it is process-managed, not launchd); every other daemon gets
    /// [`ManageStrategy::Launchd`]. `required` is passed straight through —
    /// see [`stable_set`] for the current REQUIRED/OPTIONAL assignment.
    /// Test: Exercised by [`stable_set`] and `tests::mpm_uses_own_verb`.
    ///
    /// #4246: the strategy derivation itself moved out to
    /// [`manage_strategy_for`], because `tctl up`'s `BootMember` (which carries no
    /// `manage` field) now needs the SAME rule to route through the one shared
    /// probe — two copies of "is this member launchd or self-managed?" is exactly
    /// how the two divergent probes came about.
    fn new(crate_name: &str, binary: &str, daemon: bool, required: bool) -> Self {
        Self {
            crate_name: crate_name.to_owned(),
            binary: binary.to_owned(),
            daemon,
            manage: manage_strategy_for(binary, daemon),
            required,
            soft: false,
            internal: false,
            no_contract_verbs: false,
        }
    }

    /// Mark this member internal — see [`StableMember::internal`] (#10130).
    fn mark_internal(mut self) -> Self {
        self.internal = true;
        self
    }

    /// Mark this member as not speaking the contract verbs — see
    /// [`StableMember::no_contract_verbs`] (#12265).
    fn without_contract_verbs(mut self) -> Self {
        self.no_contract_verbs = true;
        self
    }

    /// Every binary `cargo install <crate_name>` puts in the bin dir.
    ///
    /// Why (#5805): [`StableMember::binary`] holds ONE name, but three members
    /// ship more than one — trusty-installer (`trusty-installer` + `tctl`),
    /// trusty-mpm (`tm` + `trusty-mpm`), trusty-search (`trusty-search` +
    /// `trusty-embedderd`). Resolving `tctl install tctl` against the single
    /// field reported `unknown member(s): tctl` for a binary the installer
    /// itself writes. The rule already exists once, in
    /// [`trusty_common::bin_resolve::installed_binaries`] — the same table the
    /// tarball allowlist and the cargo ownership guard read — so this delegates
    /// rather than adding a second copy (CLAUDE.md, common entry point).
    ///
    /// What: the shared table's row for `crate_name`, which falls back to
    /// `[crate_name]` for the single-binary members.
    ///
    /// Test: `tests::binaries_covers_every_alias_binary`,
    /// `tests::binaries_are_unique_across_the_stable_set`.
    pub fn binaries(&self) -> Vec<String> {
        trusty_common::bin_resolve::installed_binaries(&self.crate_name)
    }

    /// Whether this member IS the running control plane — `tctl` itself.
    ///
    /// Why (#5805): membership put the installer in the same list every
    /// per-member fan-out iterates, and one of those fan-outs spawns the
    /// member's binary. `tctl config` spawned `trusty-installer config --json`,
    /// which enumerated the set and spawned it again, with
    /// [`super::probe::spawn_member_json`] blocking on each child. Any surface
    /// that runs a member's binary must ask this question first.
    ///
    /// What: `true` when the member's crate is this crate, or when it claims
    /// any binary this crate installs — so the `tctl` alias is caught even if
    /// a future row spells the crate differently. Both sides read
    /// [`trusty_common::bin_resolve::installed_binaries`], the shared table
    /// [`StableMember::binaries`] already delegates to.
    ///
    /// Test: `tests::exactly_one_member_is_the_control_plane`.
    pub fn is_control_plane(&self) -> bool {
        let me = env!("CARGO_PKG_NAME");
        self.crate_name == me || {
            let own = trusty_common::bin_resolve::installed_binaries(me);
            self.binaries().iter().any(|b| own.contains(b))
        }
    }

    /// Whether `tctl` may spawn this member's binary to forward a contract verb
    /// (`<binary> config --json`, `<binary> version --json`).
    ///
    /// Why (#5805): forwarding to itself is unbounded recursion, not a config
    /// read — see [`StableMember::is_control_plane`]. `tctl`'s own answer to
    /// `config` is the aggregate it is building, so there is nothing to fetch.
    ///
    /// What: `false` for the control plane, and for a member that declares
    /// [`StableMember::no_contract_verbs`] (#12265, trusty-architect).
    ///
    /// Test: `tests::the_control_plane_forwards_no_contract_verb`,
    /// `tests::the_architect_forwards_no_contract_verb`,
    /// `super::config::tests::fan_out_never_targets_our_own_binaries`.
    pub fn forwards_contract_verbs(&self) -> bool {
        !self.is_control_plane() && !self.no_contract_verbs
    }

    /// Whether `name` refers to this member — its crate name or any of its
    /// installed binaries.
    ///
    /// Why (#5805): the one predicate [`select_members`] and
    /// [`select_members_transitive`] share, so the two resolvers cannot drift
    /// on which spellings are accepted.
    ///
    /// What: matches `crate_name`, [`StableMember::binary`], or any name in
    /// [`StableMember::binaries`].
    ///
    /// Test: `tests::select_resolves_alias_binary_names`.
    fn matches_name(&self, name: &str) -> bool {
        name == self.crate_name || name == self.binary || self.binaries().iter().any(|b| b == name)
    }

    /// Whether `tctl` installs this member only when it is named (#13770).
    ///
    /// Why: a bare `tctl install` put trusty-review on every host, and a bare
    /// `tctl upgrade` re-added it. This is a method over [`OPT_IN_MEMBERS`],
    /// not a new pub field: the struct is not `#[non_exhaustive]`, so a field
    /// would be a semver break.
    /// What: `true` iff [`OPT_IN_MEMBERS`] lists `crate_name`. Bare-scope sites
    /// read it through [`default_scope`]; a named request ignores it.
    /// Test: `tests::review_is_the_only_opt_in_member_13770`.
    pub fn is_opt_in(&self) -> bool {
        OPT_IN_MEMBERS.contains(&self.crate_name.as_str())
    }
}

/// The members `tctl` installs only on request — see
/// [`StableMember::is_opt_in`] (#13770).
// #13842: crate-visible so a test pins `tctl uninstall`'s allow-list inside it.
pub(crate) const OPT_IN_MEMBERS: &[&str] = &["trusty-review"];

/// Whether `m`'s binary is on this host: on `PATH` or in the install directory.
///
/// Why (#13770): the one presence test every bare-scope site shares. It looks
/// for the file instead of running `--version`, and it does not require the
/// exec bit, so a present but broken binary (one that fails to run, or lost
/// its mode in an interrupted write) counts as present and a bare `tctl
/// upgrade` still repairs it. Launch sites keep
/// [`super::probe::resolve_binary_path`], which does require the exec bit.
/// What: `true` when `m.binary` resolves on `PATH`, or when any file, or a
/// symlink, sits at `<default_install_dir>/<binary>`, executable or not.
/// Test: `bare_runs_still_reach_a_non_executable_review_13770`,
/// `bare_upgrade_and_updates_skip_an_absent_review_and_reach_a_broken_one_13770`
/// (both in `review_opt_in_13770.rs`).
pub(crate) fn is_on_host(m: &StableMember) -> bool {
    which::which(&m.binary).is_ok()
        || crate::download::default_install_dir().is_some_and(|dir| present_in(&dir, &m.binary))
}

/// [`is_on_host`]'s install-directory half: any entry at `<dir>/<binary>`,
/// including a directory or a dangling symlink.
///
/// Why (#13842): `tctl uninstall`'s final check reads the same rule over an
/// injected install directory.
/// Test: `uninstall_tests::final_check_names_a_dangling_symlink_or_a_directory_13842`.
pub(crate) fn present_in(dir: &std::path::Path, binary: &str) -> bool {
    std::fs::symlink_metadata(dir.join(binary)).is_ok()
}

/// The members a bare (unnamed) run covers on this host (#13770).
///
/// Why: an opt-in member belongs to a host's stack only once it is there.
/// What: [`default_scope_with`] over [`is_on_host`].
/// Test: through `default_scope_with`.
pub(crate) fn default_scope(members: Vec<StableMember>) -> Vec<StableMember> {
    default_scope_with(members, is_on_host)
}

/// [`default_scope`] with the presence test injected.
///
/// Why (#13770): tests must pin both host states without touching `PATH`.
/// What: `members` without each opt-in member `present` rejects; order kept.
/// Every other member passes whatever `present` says.
/// Test: `tests::default_scope_drops_only_an_absent_opt_in_member_13770`.
pub(crate) fn default_scope_with(
    members: Vec<StableMember>,
    present: impl Fn(&StableMember) -> bool,
) -> Vec<StableMember> {
    members
        .into_iter()
        .filter(|m| !m.is_opt_in() || present(m))
        .collect()
}

/// Fold a per-row verdict over the REQUIRED subset, falling back to every row
/// when the selection contains none.
///
/// Why (#5806): `filter(|r| required(r)).all(ok)` over zero required rows is
/// vacuously `true`, so a selection of only OPTIONAL members reported success
/// no matter what happened. The rule was written twice — once in
/// `install::install_report::InstallReport::build` for `all_ok`, once in
/// [`super::verify_tail::VerifyTailReport::build`] for `verified` — and the
/// first was fixed while the second kept failing open. It lives here now, so a
/// third consumer inherits the fix rather than the bug.
///
/// "Degrade gracefully" only means anything relative to a required core. A
/// selection with no required core is one where the operator asked for exactly
/// these rows, so every one of them gates.
///
/// # Postconditions
/// - With any required row, only required rows gate.
/// - With no required row, every row gates.
/// - #10042: a `soft` row never gates and never counts as required.
/// - An empty `rows` returns `true`. The two callers disagree about what no
///   rows MEANS — for `install` it is "nothing was installed", for the verify
///   tail it is "this selection contains no daemon to probe" — so emptiness is
///   each caller's to judge, not this fold's.
///
/// Test: `tests::required_gate_truth_table`,
/// `tests::required_gate_over_no_rows_is_the_callers_problem`,
/// `tests::a_soft_row_never_gates`.
pub(super) fn required_gate<T>(
    rows: &[T],
    required: impl Fn(&T) -> bool,
    soft: impl Fn(&T) -> bool,
    ok: impl Fn(&T) -> bool,
) -> bool {
    gating_split(rows, required, soft)
        .gating
        .into_iter()
        .all(ok)
}

/// Which rows [`required_gate`] folds over, and which it excludes.
///
/// Why (#5806): the human summary needs that partition as a SET, not as a
/// verdict, and re-derived `required(r) || !any_required` inline to get one.
/// Expressing the rule twice is how the machine verdict and the human summary
/// came to disagree — the exact drift `required_gate` was extracted to stop.
///
/// What: `gating` decides the verdict; `non_gating` holds the rows excluded
/// from it, and is empty unless the selection has a required core or a soft
/// row (#10042);
/// `any_required` says which of the two rules applied, because a caller words
/// "required component(s)" and "selected component(s)" differently.
///
/// Test: `tests::gating_split_is_the_partition_required_gate_folds_over`.
pub(super) struct GatingSplit<'a, T> {
    /// Rows whose outcome decides the run's verdict.
    pub gating: Vec<&'a T>,
    /// Rows excluded from the verdict — an OPTIONAL row beside a required core.
    pub non_gating: Vec<&'a T>,
    /// Whether the selection contains a required row at all.
    pub any_required: bool,
}

/// Split `rows` into the gating set and the rest.
///
/// Why / What / Test: see [`GatingSplit`]. This is the single expression of the
/// gating rule; [`required_gate`] and the `tctl install` human summary both
/// read it rather than writing their own.
///
/// #10042 — `soft` rows never gate. ADR-0065 decision 4 adds trusty-events to
/// a producer's install as a soft member. Under the plain rule a selection
/// with no REQUIRED member gates on every row, so `tctl install
/// trusty-analyze` would fail when only the bus it softly pulled in failed. A
/// soft row is the producer's optional extra, never the operator's request: it
/// goes to `non_gating` and does not count towards `any_required`. A caller
/// with no soft rows passes `|_| false`.
/// Test: `tests::gating_split_is_the_partition_required_gate_folds_over`,
/// `tests::a_soft_row_never_gates`.
pub(super) fn gating_split<T>(
    rows: &[T],
    required: impl Fn(&T) -> bool,
    soft: impl Fn(&T) -> bool,
) -> GatingSplit<'_, T> {
    let any_required = rows.iter().any(|r| !soft(r) && required(r));
    let (gating, non_gating) = rows
        .iter()
        .partition(|r| !soft(r) && (required(r) || !any_required));
    GatingSplit {
        gating,
        non_gating,
        any_required,
    }
}

/// Derive a member's lifecycle [`ManageStrategy`] from its binary name and
/// daemon flag.
///
/// Why: `tctl status`/`stack`/the verify tail read `StableMember::manage`, but
/// `tctl up` works from a `BootMember`, which has no such field — so routing `up`
/// through the one shared health probe (#4246) needs the rule as a standalone
/// function rather than a `StableMember` constructor detail. Keeping it in ONE
/// place is the point: the divergent `SystemRunner::probe` this replaces existed
/// precisely because "how is this member managed?" was answered twice.
/// What: a non-daemon is [`ManageStrategy::None`]; so is a member whose launchd
/// service has been RETIRED; trusty-mpm is [`ManageStrategy::OwnVerb`]
/// (process-managed, not launchd); every other daemon is
/// [`ManageStrategy::Launchd`].
///
/// 🔴 #6350: the retired arm comes BEFORE the launchd fallthrough, and that
/// ordering is what keeps trusty-analyze off launchd. It is still
/// `daemon: true` — it IS a daemon, just an unsupervised one a client starts —
/// so it fell through to `Launchd` and `tctl start` routed it into
/// `lifecycle::launchd_control`, which `bootstrap`s the retired
/// `com.trusty.analyze` unit on an upgraded host and shells out to a `service
/// install` clap no longer defines on a fresh one. The port guard cannot catch
/// it: analyze has bound no port since #6287, so `resolve_guard_ports` is empty
/// and `guard_bootstrap_label` permits vacuously.
///
/// Test: `tests::manage_strategy_for_matches_the_stable_set`,
/// `tests::a_retired_member_never_reaches_launchd_control`.
pub fn manage_strategy_for(binary: &str, daemon: bool) -> ManageStrategy {
    if !daemon {
        ManageStrategy::None
    } else if trusty_common::launchd_labels::retired_service_for_member(binary).is_some() {
        // #6290, #6350: a member whose launchd service is RETIRED has no
        // lifecycle to
        // control — `tctl start` cannot start it and `verify_tail` must not
        // kickstart it, because there is no unit. `daemon: true` is kept in the
        // stable set so the install pass still visits the member and evicts the
        // stale unit (`service_bootstrap::member_has_retired_service`); this is
        // where the "and does nothing else with it" half lives. Keying off the
        // registry rather than a name here keeps the two halves from drifting.
        ManageStrategy::None
    } else if binary == "trusty-mpm" {
        ManageStrategy::OwnVerb
    } else {
        ManageStrategy::Launchd
    }
}

/// The release of the stable set as a whole, reported by `tctl version`.
///
/// Why: `tctl version` printed a Phase-0 placeholder, `0.0.0-scaffold`, on a
/// build bound for the 2.0.0 stack release (#12477). The set [`stable_set`]
/// lists ships as one release, so its version belongs beside the list.
///
/// What: The stack release this build of the set belongs to. It is a release
/// decision: bump it here, in the same change that cuts a new stack release.
/// trusty-mpm 2.0.0 is that release (docs/reference/semver-gate.md).
///
/// Test: `tests::stack_version_is_strict_semver_release`;
/// `version_human_line_names_tool_and_stack_version`,
/// `version_json_is_the_capability_discovery_object` (tests/version_output.rs).
// #12477: one named source; no manifest exists yet to carry the value.
pub const STACK_VERSION: &str = "2.0.0";

/// The ordered, agreed STABLE trusty tool set (#1316).
///
/// Why: This is the single source of truth for what `tctl install` brings up and
/// `tctl upgrade` moves forward. The order is the topological install order:
/// the shared daemons (search/memory/analyze) first, then the review service and
/// git-analytics it composes with, then the console (the HTTP front door that
/// proxies the others) last so it discovers already-running members.
///
/// What: Returns the member list in install/topological order — trusty-search,
/// trusty-memory, trusty-analyze, trusty-review, tga (binary `tga`,
/// non-daemon), trusty-events (the event bus daemon, #10042),
/// trusty-console (daemon), trusty-architect (non-daemon, #12265),
/// trusty-summarizer (CLI, non-daemon, #12262), trusty-browser (browser
/// broker + MCP server, non-daemon, #13675), trusty-mpm (the orchestrator,
/// process-managed via its own `start`/`stop` verbs), and trusty-installer
/// itself, LAST. Library crates resolve as cargo dependencies and are not
/// listed.
///
/// #5805 — why the installer is a member, and why it is last: the tool whose
/// job is placing trusty-* binaries could not place its own, so
/// `tctl install trusty-installer` answered `unknown member(s)`. It is a
/// non-daemon (`daemon: false`), so every daemon-shaped surface skips it by
/// the filter it already applies to `tga`: `daemon_members`, the verify tail,
/// `plans_service_bootstrap`, and `order_for` in `lifecycle`. It sorts LAST
/// because installing it REPLACES the running binary — doing that after the
/// rest of the stack has landed means a failure there costs nothing already
/// installed. The replacement itself is safe: both write paths rename
/// atomically over the destination (`download::fetch::place_binaries`, or
/// `cargo install`), so the running process keeps its open inode and the
/// macOS cdhash cache never sees a partially-overwritten file — the hazard
/// CLAUDE.md warns about is `cp`, which neither path uses.
///
/// REQUIRED vs OPTIONAL (graceful-degrade policy, demo-critical fix): REQUIRED
/// = trusty-mpm + its runtime deps trusty-search + trusty-memory +
/// trusty-review — a from-scratch install on a Tier-1 platform must always be
/// able to bring these up. OPTIONAL = trusty-analyze, trusty-events,
/// trusty-architect, trusty-console, trusty-summarizer, trusty-browser, tga,
/// trusty-installer
/// — members that may lack a prebuilt for a given platform on a host with no
/// Rust toolchain to fall back to; their absence must not fail the run or
/// print a scary FAILED/exit-2 verdict. trusty-installer is
/// OPTIONAL for a second reason: a bulk `tctl install` runs FROM a working
/// installer, so failing to refresh that copy leaves the stack usable. Naming
/// it explicitly is the different case, and `install::install_report`'s
/// `all_ok` derivation handles it — a selection with no REQUIRED member gates
/// on every member instead of vacuously passing.
///
/// #10042 — trusty-events is a SOFT member (ADR-0065 decision 4): OPTIONAL,
/// and no HARD `dependency_graph` edge names it. A SOFT edge from each event
/// producer selects it with that producer ([`select_members_transitive`]),
/// and a soft row never gates a run, so a host that cannot install the bus
/// still installs every other member. It sorts before trusty-console,
/// which reads it, so the console finds the bus already running.
///
/// #10130 — trusty-events is also INTERNAL ([`StableMember::internal`]): it
/// stays in this list so `status`, `doctor` and the lifecycle verbs still see a
/// locally built bus, but `tctl` never installs or upgrades it.
///
/// #13770 — trusty-review is ON REQUEST ([`StableMember::is_opt_in`]): a bare
/// run covers it only when its binary is on the host ([`default_scope`]).
/// Named, it stays REQUIRED, so a failed `tctl install trusty-review` fails.
///
/// NOTE for future editors: a separate lane may add `trusty-agents` to this
/// set as REQUIRED — insert it with `required: true` in topological position;
/// no other code needs to change (`install`/`verify_tail`'s all_ok/verified
/// derivations already key off the `required` field, not a hardcoded list).
///
/// Test: `tests::stable_set_is_pinned`, `tests::tga_crate_and_binary_names`,
/// `tests::daemon_flags_match_spec`, `tests::mpm_uses_own_verb`,
/// `tests::required_vs_optional_classification`,
/// `tests::the_architect_is_a_default_member_12443`,
/// `tests::internal_flag_is_only_trusty_events`,
/// `tests::summarizer_is_an_optional_cli_member_before_mpm`,
/// `tests::browser_is_an_installable_cli_member_13675`.
pub fn stable_set() -> Vec<StableMember> {
    vec![
        StableMember::new("trusty-search", "trusty-search", true, true),
        StableMember::new("trusty-memory", "trusty-memory", true, true),
        StableMember::new("trusty-analyze", "trusty-analyze", true, false),
        // #13770: on request (`is_opt_in`); REQUIRED when named.
        StableMember::new("trusty-review", "trusty-review", true, true),
        StableMember::new("tga", "tga", false, false),
        // #10042: the event bus — a launchd daemon, OPTIONAL, no hard edge.
        // #10130: internal, not published to crates.io (owner ruling
        // 2026-10-02). Drop `.mark_internal()` once it publishes.
        StableMember::new("trusty-events", "trusty-events", true, false).mark_internal(),
        StableMember::new("trusty-console", "trusty-console", true, false),
        // #12265: the Architect's scheduler and tools, placed before `tm`, which
        // runs them. Non-daemon (its launchd agent is the Architect's own).
        // #12443: a default member, set up by `tm fleet init` after the
        // install; OPTIONAL so a host with no prebuilt skips it.
        // `trusty-architect-sched` answers
        // `--version`, so it is the health-gate binary.
        // Its sched CLI rejects `config`, so no contract verb is forwarded.
        StableMember::new("trusty-architect", "trusty-architect-sched", false, false)
            .without_contract_verbs(),
        // #12262: the trusty-mpm 2.0.0 release ships the summarizer the agents
        // call (crate 0.2.0, tag `trusty-summarizer-v0.2.0`). A CLI, not a
        // daemon; OPTIONAL like tga; before trusty-mpm, whose agents use it.
        // #12262: its CLI has no `config` verb, so no contract verb is forwarded.
        StableMember::new("trusty-summarizer", "trusty-summarizer", false, false)
            .without_contract_verbs(),
        // #13675: the browser broker + MCP server tm auto-setup installs. Not a
        // daemon: its broker is Unix-socket only (an HTTP probe reads `down`)
        // and `trusty-browser install-service` owns `com.trusty.browser`, so
        // `tctl start|stop|restart` must never touch it. OPTIONAL; no `config`
        // verb, so no contract verb is forwarded.
        StableMember::new("trusty-browser", "trusty-browser", false, false)
            .without_contract_verbs(),
        StableMember::new("trusty-mpm", "trusty-mpm", true, true),
        // #5805: the control plane installs itself. Last, non-daemon, OPTIONAL
        // — see this function's doc for all three reasons.
        StableMember::new("trusty-installer", "trusty-installer", false, false),
    ]
}

/// The daemon subset of the stable set, in install order.
///
/// Why: "which members are daemons?" is read by three surfaces — `tctl stack
/// doctor`, `tctl stack health`, and `vmtest-harness`, which DERIVES its
/// daemon-liveness set from doctor's `--json` member table rather than
/// transcribing one. It had two independent copies of the same
/// `filter(|m| m.daemon)` expression, so narrowing the rule in one place was a
/// silent divergence rather than a reviewed decision. Same motivation as
/// [`manage_strategy_for`] (#4246): the rule lives once, and the pinning test
/// sits next to it.
///
/// What: [`stable_set`] filtered to `daemon == true`, preserving the
/// topological install order.
///
/// Test: `tests::daemon_members_is_pinned` pins the resulting names.
pub fn daemon_members() -> Vec<StableMember> {
    stable_set().into_iter().filter(|m| m.daemon).collect()
}

/// Filter the stable set to a caller-named subset, preserving install order.
///
/// Why: `tctl install <members…>` / `tctl upgrade <members…>` let the operator
/// name a subset; resolving names against the canonical set (rather than the raw
/// strings) validates them and keeps the topological order intact.
///
/// What: When `names` is empty, returns the full [`stable_set`]. Otherwise
/// returns the members whose `crate_name` OR `binary` matches a requested name,
/// in stable-set order, plus the list of unrecognised names.
///
/// Test: `tests::select_empty_returns_all`, `tests::select_subset_preserves_order`,
/// `tests::select_reports_unknown`.
pub fn select_members(names: &[String]) -> (Vec<StableMember>, Vec<String>) {
    let all = stable_set();
    if names.is_empty() {
        return (all, Vec::new());
    }
    let selected: Vec<StableMember> = all
        .iter()
        .filter(|m| names.iter().any(|n| m.matches_name(n)))
        .cloned()
        .collect();
    let unknown: Vec<String> = names
        .iter()
        .filter(|n| !all.iter().any(|m| m.matches_name(n)))
        .cloned()
        .collect();
    (selected, unknown)
}

/// Result of resolving a caller-named subset AND expanding it over the
/// [`super::dependency_graph`] runtime "requires" edges (#2036).
///
/// Why: Install needs three things from one resolution pass: the full,
/// topologically-ordered set to actually install; the unresolved names to
/// error out on; and which members were pulled in by dependency (so the CLI
/// and picker can tell the operator why).
///
/// What: `members` is the transitive closure of the resolved explicit names,
/// filtered from [`stable_set`] (so it is already in topological — dependency
/// before dependent — order); `unknown` mirrors [`select_members`]'s unknown
/// list; `added` describes members present in `members` that were not named
/// explicitly.
///
/// Test: `tests::select_transitive_expands_mpm`,
/// `tests::select_transitive_noop_for_leaf`,
/// `tests::select_transitive_idempotent_when_dep_named_explicitly`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TransitiveSelection {
    /// The resolved set, transitively closed, in topological install order.
    pub members: Vec<StableMember>,
    /// Names from the caller's request that matched no stable-set member.
    pub unknown: Vec<String>,
    /// Members pulled in because something explicitly requested requires them.
    pub added: Vec<super::dependency_graph::AddedMember>,
    /// #10130: internal members an implicit selection dropped (a producer's
    /// soft bus, or the full set). `tctl install` names each in one info line.
    pub internal_skipped: Vec<String>,
    /// #10130: requested names that resolve to an internal member. Like
    /// `unknown`, a non-empty list leaves `members`/`added` empty.
    pub unavailable: Vec<String>,
}

/// Split internal members out of an implicit selection.
///
/// Why (#10130): `tctl` cannot install an unpublished member, so a selection
/// that only pulled one in must drop it before any fetch. The decision reads
/// the static [`StableMember::internal`] flag and nothing else: a crates.io
/// probe fails open (`check_crates_io` answers `None` for a 404 and for a
/// network error alike), so reading a probe would skip a published member on a
/// flaky network.
/// What: partitions `members` on `internal`, keeping order; returns the kept
/// members and the crate names of the dropped ones. It takes no probe,
/// `Outcome` or I/O argument, so no error arm can reach it.
/// Test: `tests::soft_internal_member_is_dropped_from_the_selection`,
/// `install::tests::network_failure_never_skips_a_published_member`.
pub fn split_internal(members: Vec<StableMember>) -> (Vec<StableMember>, Vec<String>) {
    let (internal, kept): (Vec<_>, Vec<_>) = members.into_iter().partition(|m| m.internal);
    (kept, internal.into_iter().map(|m| m.crate_name).collect())
}

/// Resolve a caller-named subset AND expand it to the transitive closure of
/// its runtime dependencies (#2036).
///
/// Why: `tctl install trusty-mpm` must also bring up trusty-memory and
/// trusty-search — the daemons trusty-mpm actually needs at runtime — rather
/// than leaving the operator with a silently-incomplete stack. Scoped to
/// install/picker only (not `upgrade`/`config`/`lifecycle`, which use
/// [`select_members`] unchanged): those commands target already-installed,
/// independently-running daemons where auto-expanding the blast radius (e.g.
/// `tctl stop trusty-mpm` also stopping the shared trusty-search daemon) would
/// surprise the operator rather than help them.
///
/// What: Resolves `names` against [`stable_set`] exactly like [`select_members`]
/// (empty = all, matched by crate name or binary), then runs
/// [`super::dependency_graph::transitive_closure`] over the resolved crate
/// names and filters the master ordered list down to that closure — which is
/// already a valid topological order because every dependency edge points to a
/// crate earlier in [`stable_set`]'s list (see
/// `dependency_graph::tests::edges_precede_dependent_in_stable_set_order`).
/// #10042: then adds every member a closure member softly uses
/// ([`super::dependency_graph::soft_additions`]) with `soft: true` and
/// `required: false`, and reports it in `added` as soft.
/// `unknown` short-circuits: when any name is unrecognised, `members`/`added`
/// are left empty (mirrors [`select_members`]'s existing "unknown wins"
/// caller contract used by `install.rs`).
/// #10130: a name that resolves to an internal member short-circuits the same
/// way, into `unavailable`. An internal member reached implicitly (soft edge or
/// the empty-names full set) is dropped by [`split_internal`] and listed in
/// `internal_skipped`, never in `members` or `added`.
///
/// Test: `tests::select_transitive_expands_mpm`,
/// `tests::select_transitive_reports_unknown`,
/// `tests::select_transitive_preserves_order_with_explicit_deps`,
/// `tests::soft_internal_member_is_dropped_from_the_selection`,
/// `tests::explicit_internal_member_is_reported_unavailable`.
///
/// #13770: an empty `names` starts from [`default_scope`], so an absent
/// opt-in member is not selected; a named request starts from the whole set.
pub fn select_members_transitive(names: &[String]) -> TransitiveSelection {
    select_members_transitive_on(names, is_on_host)
}

/// [`select_members_transitive`] with the presence test injected (#13770).
///
/// Why: the bare set depends on the host, so tests pass the answer.
/// What: a bare request resolves over [`default_scope_with`] of
/// [`stable_set`]; a named one over the whole set, so
/// `tctl install trusty-review` still resolves with its dependencies.
/// Test: `tests::bare_selection_skips_an_absent_opt_in_member_13770`.
pub(crate) fn select_members_transitive_on(
    names: &[String],
    present: impl Fn(&StableMember) -> bool,
) -> TransitiveSelection {
    let all = if names.is_empty() {
        default_scope_with(stable_set(), present)
    } else {
        stable_set()
    };
    select_members_transitive_in(all, names)
}

/// [`select_members_transitive`] over a caller-supplied member list.
///
/// Why (#10130): the only soft target in the shipped set is internal, so no
/// test through the public entry point can observe a soft, kept member. Tests
/// pass the shipped set with the internal flag cleared.
/// What: the whole body of the public function; it takes `all` where that
/// function passes [`stable_set`].
/// Test: `tests::a_softly_pulled_member_is_soft_and_a_named_one_is_not`.
pub(crate) fn select_members_transitive_in(
    all: Vec<StableMember>,
    names: &[String],
) -> TransitiveSelection {
    if names.is_empty() {
        // #10130: the full set never fetches an internal member either.
        let (members, internal_skipped) = split_internal(all);
        return TransitiveSelection {
            members,
            unknown: Vec::new(),
            added: Vec::new(),
            internal_skipped,
            unavailable: Vec::new(),
        };
    }

    let mut explicit: Vec<String> = Vec::new();
    for n in names {
        if let Some(m) = all.iter().find(|m| m.matches_name(n)) {
            if !explicit.contains(&m.crate_name) {
                explicit.push(m.crate_name.clone());
            }
        }
    }
    let unknown: Vec<String> = names
        .iter()
        .filter(|n| !all.iter().any(|m| m.matches_name(n)))
        .cloned()
        .collect();

    // #10130: naming an internal member is refused, never silently skipped.
    let unavailable: Vec<String> = names
        .iter()
        .filter(|n| all.iter().any(|m| m.internal && m.matches_name(n)))
        .cloned()
        .collect();

    if !unknown.is_empty() || !unavailable.is_empty() {
        return TransitiveSelection {
            members: Vec::new(),
            unknown,
            added: Vec::new(),
            internal_skipped: Vec::new(),
            unavailable,
        };
    }

    let closure = super::dependency_graph::transitive_closure(&explicit);
    // #10042: a producer's bus joins as a SOFT, optional member.
    let soft = super::dependency_graph::soft_additions(&closure);
    let selected: Vec<StableMember> = all
        .into_iter()
        .filter(|m| closure.contains(&m.crate_name) || soft.contains(&m.crate_name))
        .map(|mut m| {
            if soft.contains(&m.crate_name) {
                m.soft = true;
                m.required = false;
            }
            m
        })
        .collect();
    // #10130: an internal member reached here was pulled in, not named.
    let (members, internal_skipped) = split_internal(selected);
    let mut added = super::dependency_graph::added_members(&explicit, &closure);
    added.extend(super::dependency_graph::soft_added_members(
        &explicit, &closure, &soft,
    ));
    added.retain(|a| !internal_skipped.contains(&a.crate_name));

    TransitiveSelection {
        members,
        unknown: Vec::new(),
        added,
        internal_skipped,
        unavailable: Vec::new(),
    }
}

/// The shipped set with trusty-events published (`internal` cleared).
///
/// Why (#10130): gives tests a soft member that survives [`split_internal`],
/// so the #10042 soft handling is observable again.
/// What: [`stable_set`] with the one `internal` flag cleared; nothing else.
/// Test: `tests::a_softly_pulled_member_is_soft_and_a_named_one_is_not`.
#[cfg(test)]
pub(crate) fn stable_set_with_published_bus() -> Vec<StableMember> {
    let mut set = stable_set();
    for m in set.iter_mut().filter(|m| m.internal) {
        m.internal = false;
    }
    set
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Why: #12477 — `STACK_VERSION` is hand-bumped at a stack release, so a
    /// typo or a placeholder must fail here, not reach `tctl version`.
    /// What: parses it as strict semver with no pre-release and rejects the
    /// old `0.0.0-scaffold` placeholder.
    /// Test: This is the test.
    #[test]
    fn stack_version_is_strict_semver_release() {
        assert_ne!(STACK_VERSION, "0.0.0-scaffold");
        let v = semver::Version::parse(STACK_VERSION)
            .unwrap_or_else(|e| panic!("STACK_VERSION {STACK_VERSION:?} is not semver: {e}"));
        assert!(v.pre.is_empty(), "STACK_VERSION has a pre-release: {v}");
        assert!(v.build.is_empty(), "STACK_VERSION has build metadata: {v}");
    }

    /// Why: The set + its order is the load-bearing contract for install; pin it.
    /// What: Asserts the exact ordered crate-name sequence.
    /// Test: This is the test.
    #[test]
    fn stable_set_is_pinned() {
        let names: Vec<String> = stable_set().into_iter().map(|m| m.crate_name).collect();
        assert_eq!(
            names,
            vec![
                "trusty-search",
                "trusty-memory",
                "trusty-analyze",
                "trusty-review",
                "tga",
                // #10042: the event bus, before its reader (the console).
                "trusty-events",
                "trusty-console",
                // #12265: the Architect's binaries, before the `tm` that runs them.
                "trusty-architect",
                // #12262: the summarizer CLI, before the agents that call it.
                "trusty-summarizer",
                // #13675: the browser broker + MCP server, before `tm`.
                "trusty-browser",
                "trusty-mpm",
                "trusty-installer",
            ]
        );
    }

    /// Why (#12262): a fresh trusty-mpm 2.0.0 install placed no `trusty-summarizer`,
    /// though the shipped agent instructions call it. A bare `tctl install`
    /// installs exactly [`stable_set`] minus internal members, so the
    /// summarizer must be a published, non-internal row.
    /// What: the member exists with binary `trusty-summarizer`; it is a
    /// non-daemon with no lifecycle strategy, OPTIONAL, not soft, not
    /// internal; it sorts before trusty-mpm; and the full-set selection a bare
    /// `tctl install` resolves contains it.
    /// Test: This is the test.
    #[test]
    fn summarizer_is_an_optional_cli_member_before_mpm() {
        let set = stable_set();
        let pos = |c: &str| {
            set.iter()
                .position(|m| m.crate_name == c)
                .unwrap_or_else(|| panic!("{c} must be a stable-set member"))
        };
        let summarizer = &set[pos("trusty-summarizer")];
        assert_eq!(summarizer.binary, "trusty-summarizer");
        assert!(!summarizer.daemon, "the summarizer is a CLI, not a daemon");
        assert_eq!(summarizer.manage, ManageStrategy::None);
        assert!(
            !summarizer.required,
            "OPTIONAL: its absence must not fail the run"
        );
        let StableMember { soft, internal, .. } = summarizer;
        assert!(!soft && !internal, "{summarizer:?}");
        assert!(pos("trusty-summarizer") < pos("trusty-mpm"));

        let bare = select_members_transitive(&[]);
        assert!(
            bare.members
                .iter()
                .any(|m| m.crate_name == "trusty-summarizer"),
            "a bare `tctl install` must place the summarizer: {bare:?}"
        );
    }

    /// Why (#13675, #12503): tm auto-setup installs trusty-browser, but with
    /// no stable-set row `tctl install trusty-browser` failed with `unknown
    /// member(s)` and `status`/`updates`/`upgrade` never showed it.
    /// What: both of its binary names resolve through the install selection
    /// path with no unknowns; the row is a non-daemon with no lifecycle
    /// strategy (its launchd broker belongs to `trusty-browser
    /// install-service`), OPTIONAL, not soft, not internal, forwards no
    /// contract verb, sorts before trusty-mpm, and a bare `tctl install`
    /// selects it.
    /// Test: This is the test.
    #[test]
    fn browser_is_an_installable_cli_member_13675() {
        for name in ["trusty-browser", "trusty-browser-mcp"] {
            let sel = select_members_transitive(&[name.to_owned()]);
            assert!(sel.unknown.is_empty(), "`tctl install {name}`: {sel:?}");
            let names: Vec<&str> = sel.members.iter().map(|m| m.crate_name.as_str()).collect();
            assert_eq!(names, ["trusty-browser"], "`tctl install {name}`");
        }
        let set = stable_set();
        let pos = |c: &str| {
            set.iter()
                .position(|m| m.crate_name == c)
                .unwrap_or_else(|| panic!("{c} must be a stable-set member"))
        };
        let browser = &set[pos("trusty-browser")];
        assert_eq!(browser.binary, "trusty-browser");
        assert!(
            !browser.daemon,
            "the broker is Unix-socket only, never HTTP-probed"
        );
        assert_eq!(
            browser.manage,
            ManageStrategy::None,
            "never touch com.trusty.browser"
        );
        assert!(
            !browser.required,
            "OPTIONAL: its absence must not fail the run"
        );
        let StableMember { soft, internal, .. } = browser;
        assert!(!soft && !internal, "{browser:?}");
        assert!(
            !browser.forwards_contract_verbs(),
            "it has no `config` verb"
        );
        assert!(pos("trusty-browser") < pos("trusty-mpm"));
        assert!(
            select_members_transitive(&[])
                .members
                .iter()
                .any(|m| m.crate_name == "trusty-browser"),
            "a bare `tctl install` must place trusty-browser"
        );
    }

    /// Why (#10130): a producer still softly uses trusty-events (#10042), but
    /// the bus is internal and unpublished, so `tctl` must not fetch it. It was
    /// added as a member row, fetched from the registry, and reported
    /// "skipped (optional, no prebuilt for this platform)".
    /// What: selecting a producer (trusty-mpm, trusty-analyze) puts the bus in
    /// neither `members` nor `added`, lists it once in `internal_skipped`, and
    /// leaves `unavailable` empty; a non-producer (tga) skips nothing. A soft
    /// member that is NOT internal survives [`split_internal`] unchanged.
    /// Test: This is the test.
    #[test]
    fn soft_internal_member_is_dropped_from_the_selection() {
        for producer in ["trusty-mpm", "trusty-analyze"] {
            let sel = select_members_transitive(&[producer.to_owned()]);
            assert!(
                sel.members.iter().all(|m| m.crate_name != "trusty-events"),
                "`tctl install {producer}` must not select the internal bus: {sel:?}"
            );
            assert!(
                sel.added.iter().all(|a| a.crate_name != "trusty-events"),
                "no `adding trusty-events` line: {sel:?}"
            );
            assert_eq!(sel.internal_skipped, vec!["trusty-events".to_owned()]);
            assert!(sel.unavailable.is_empty(), "{sel:?}");
        }
        let tga = select_members_transitive(&["tga".to_owned()]);
        assert!(
            tga.internal_skipped.is_empty(),
            "a non-producer pulls nothing in: {tga:?}"
        );

        let mut published_soft = StableMember::new("soft-bus", "soft-bus", true, false);
        published_soft.soft = true;
        let (kept, skipped) = split_internal(vec![published_soft.clone()]);
        assert_eq!(kept, vec![published_soft], "only `internal` drops a member");
        assert!(skipped.is_empty());
    }

    /// Why (#10042): a producer's bus is the operator's optional extra, so the
    /// resolver marks it soft and not required, while a bus the operator
    /// named is an ordinary member. The shipped bus is internal and dropped,
    /// so this runs on the set with the bus published.
    /// What: selecting trusty-mpm keeps trusty-events with `soft: true` and
    /// `required: false`; selecting trusty-events itself keeps it `soft:
    /// false`; no other member is ever soft.
    /// Test: This is the test.
    #[test]
    fn a_softly_pulled_member_is_soft_and_a_named_one_is_not() {
        let via_producer = select_members_transitive_in(
            stable_set_with_published_bus(),
            &["trusty-mpm".to_owned()],
        );
        let bus = via_producer
            .members
            .iter()
            .find(|m| m.crate_name == "trusty-events")
            .expect("a published soft bus is kept");
        assert!(bus.soft && !bus.required, "{bus:?}");
        assert!(via_producer.internal_skipped.is_empty());
        assert!(
            via_producer
                .members
                .iter()
                .filter(|m| m.crate_name != "trusty-events")
                .all(|m| !m.soft),
            "only the soft edge's target is soft: {via_producer:?}"
        );

        let named = select_members_transitive_in(
            stable_set_with_published_bus(),
            &["trusty-events".to_owned()],
        );
        let bus = named
            .members
            .iter()
            .find(|m| m.crate_name == "trusty-events")
            .expect("a named bus is selected");
        assert!(!bus.soft, "a named member is never soft: {bus:?}");
    }

    /// Why (#10130): the skip must come from the static `internal` flag and
    /// nothing else, so no input can drop a published member.
    /// What: for every subset of the stable set (2^n names; a subset naming an
    /// internal member is refused and skipped here): `internal_skipped` is a
    /// subset of the internal members, and `members` plus `internal_skipped`
    /// equals the hard closure plus the soft additions. The empty subset is
    /// the full set. #13770: every binary reads as present, so only the
    /// internal flag can drop a member.
    /// Test: This is the test.
    #[test]
    fn only_the_internal_flag_removes_a_member_from_any_selection() {
        let all = stable_set();
        let internal: Vec<String> = all
            .iter()
            .filter(|m| m.internal)
            .map(|m| m.crate_name.clone())
            .collect();
        let n = all.len();
        for mask in 0u32..(1 << n) {
            let names: Vec<String> = (0..n)
                .filter(|i| mask & (1 << i) != 0)
                .map(|i| all[i].crate_name.clone())
                .collect();
            if names.iter().any(|x| internal.contains(x)) {
                continue;
            }
            let sel = select_members_transitive_on(&names, |_| true);
            assert!(
                sel.internal_skipped.iter().all(|s| internal.contains(s)),
                "{names:?}: {sel:?}"
            );
            let mut got: Vec<String> = sel
                .members
                .iter()
                .map(|m| m.crate_name.clone())
                .chain(sel.internal_skipped.iter().cloned())
                .collect();
            got.sort();
            let want: Vec<String> = if names.is_empty() {
                all.iter().map(|m| m.crate_name.clone()).collect()
            } else {
                let closure = super::super::dependency_graph::transitive_closure(&names);
                let soft = super::super::dependency_graph::soft_additions(&closure);
                closure.union(&soft).cloned().collect()
            };
            let mut want = want;
            want.sort();
            assert_eq!(got, want, "{names:?}");
        }
    }

    /// Why (#10130): the flag is a hand-set constant. Pin which members carry
    /// it so marking a second one, or unmarking trusty-events when it
    /// publishes, is a reviewed change.
    /// What: the only internal stable-set member is trusty-events, and it is
    /// still a member of the set.
    /// Test: This is the test.
    #[test]
    fn internal_flag_is_only_trusty_events() {
        let internal: Vec<String> = stable_set()
            .into_iter()
            .filter(|m| m.internal)
            .map(|m| m.crate_name)
            .collect();
        assert_eq!(internal, vec!["trusty-events".to_owned()]);
    }

    /// Why (#10130): a typed name must not become a silent no-op under exit
    /// 0, so an explicit request for an internal member is refused.
    /// What: naming trusty-events, alone or beside a producer, lands it in
    /// `unavailable` with nothing selected; an unknown name still wins as
    /// `unknown`.
    /// Test: This is the test.
    #[test]
    fn explicit_internal_member_is_reported_unavailable() {
        for names in [vec!["trusty-events"], vec!["trusty-mpm", "trusty-events"]] {
            let names: Vec<String> = names.into_iter().map(str::to_owned).collect();
            let sel = select_members_transitive(&names);
            assert_eq!(sel.unavailable, vec!["trusty-events".to_owned()], "{sel:?}");
            assert!(sel.members.is_empty(), "{sel:?}");
            assert!(sel.added.is_empty(), "{sel:?}");
            assert!(sel.unknown.is_empty(), "{sel:?}");
        }
        let both =
            select_members_transitive(&["not-a-tool".to_owned(), "trusty-events".to_owned()]);
        assert_eq!(both.unknown, vec!["not-a-tool".to_owned()]);
        assert!(both.members.is_empty());
    }

    /// Why (#5805): the whole point — `tctl install trusty-installer` used to
    /// answer `unknown member(s): trusty-installer`, so the tool that places
    /// trusty-* binaries could not place its own. Pin membership AND the three
    /// properties that keep it from turning every daemon-shaped surface into
    /// nonsense: it is not a daemon, it has no lifecycle strategy, and it sorts
    /// last so a bulk install replaces the running binary only after
    /// everything else has landed.
    /// What: asserts the member resolves, is `daemon: false` /
    /// `ManageStrategy::None`, and is the final entry in install order.
    /// Test: This is the test.
    #[test]
    fn installer_is_a_non_daemon_member_installed_last() {
        let set = stable_set();
        let installer = set
            .iter()
            .find(|m| m.crate_name == "trusty-installer")
            .expect("trusty-installer must be a stable-set member (#5805)");
        assert!(!installer.daemon, "the installer is not a daemon");
        assert_eq!(installer.manage, ManageStrategy::None);
        assert_eq!(
            set.last().map(|m| m.crate_name.as_str()),
            Some("trusty-installer"),
            "self-replacement must come after the rest of the stack has landed"
        );
    }

    /// Why (#5805): every fan-out that SPAWNS a member's binary must be able to
    /// ask "is this me?" and get exactly one yes. Two would silently drop a
    /// real member from `tctl config`; zero is the recursion itself.
    /// What: asserts exactly one member of the shipped set is the control
    /// plane, that it is trusty-installer, and that the `tctl` alias answers
    /// the same way even though the crate name does not spell it.
    /// Test: This is the test.
    #[test]
    fn exactly_one_member_is_the_control_plane() {
        let set = stable_set();
        let selves: Vec<&str> = set
            .iter()
            .filter(|m| m.is_control_plane())
            .map(|m| m.crate_name.as_str())
            .collect();
        assert_eq!(selves, vec!["trusty-installer"]);

        let alias = StableMember::new("trusty-installer", "tctl", false, false);
        assert!(
            alias.is_control_plane(),
            "the `tctl` alias must resolve to self through the shared table too"
        );
    }

    /// Why (#5805): the predicate `config::partition_forwardable` reads. A
    /// member that forwards nothing must be the control plane and nothing else,
    /// or a daemon stops reporting its config with no error anywhere.
    /// What: asserts `forwards_contract_verbs` is the exact negation of
    /// `is_control_plane` for every shipped member.
    /// Test: This is the test.
    #[test]
    fn the_control_plane_forwards_no_contract_verb() {
        for m in stable_set() {
            assert_eq!(
                m.forwards_contract_verbs(),
                !m.is_control_plane() && !m.no_contract_verbs,
                "{} disagrees with itself about forwarding",
                m.crate_name
            );
        }
    }

    /// Why (#12265, #12262, #13675): `trusty-architect-sched`,
    /// `trusty-summarizer` and `trusty-browser` reject `config`; forwarding it
    /// made bare `tctl config` exit 2.
    /// What: asserts those three, and only those three, forward no contract
    /// verb besides the control plane.
    /// Test: This is the test.
    #[test]
    fn the_architect_forwards_no_contract_verb() {
        let non_forwarding: Vec<String> = stable_set()
            .into_iter()
            .filter(|m| !m.forwards_contract_verbs() && !m.is_control_plane())
            .map(|m| m.crate_name)
            .collect();
        // #12262: the summarizer CLI has no `config` verb either.
        // #13675: nor does trusty-browser (crates/trusty-browser/src/cli.rs).
        assert_eq!(
            non_forwarding,
            vec![
                "trusty-architect".to_owned(),
                "trusty-summarizer".to_owned(),
                "trusty-browser".to_owned()
            ]
        );
    }

    /// Why (#5806): the gating rule two reports derive their verdict from.
    /// `filter(required).all(…)` over zero required rows is vacuously true, and
    /// that shape shipped twice — fixed in `InstallReport::build`, left in
    /// `VerifyTailReport::build`. Pin the truth table where the rule now lives.
    /// What: asserts a failing OPTIONAL row gates when nothing is REQUIRED, and
    /// stops gating as soon as a REQUIRED row joins the selection.
    /// Test: This is the test.
    #[test]
    fn required_gate_truth_table() {
        // (required, ok)
        let rows = |v: &[(bool, bool)]| v.to_vec();
        let req = |r: &(bool, bool)| r.0;
        let ok = |r: &(bool, bool)| r.1;

        // No required row: every row gates, so a failed optional fails the run.
        assert!(!required_gate(&rows(&[(false, false)]), req, |_| false, ok));
        assert!(required_gate(&rows(&[(false, true)]), req, |_| false, ok));
        assert!(!required_gate(
            &rows(&[(false, true), (false, false)]),
            req,
            |_| false,
            ok
        ));

        // Any required row: only required rows gate — graceful degrade.
        assert!(required_gate(
            &rows(&[(true, true), (false, false)]),
            req,
            |_| false,
            ok
        ));
        assert!(!required_gate(
            &rows(&[(true, false), (false, true)]),
            req,
            |_| false,
            ok
        ));
    }

    /// Why (#10042): a producer's soft bus must never gate its install, even
    /// when the producer itself is OPTIONAL and the plain rule would gate on
    /// every row.
    /// What: rows are `(required, soft, ok)`; a failed soft row is excluded in
    /// both selection shapes, and a failed non-soft optional row still gates
    /// when nothing is required.
    /// Test: This is the test.
    #[test]
    fn a_soft_row_never_gates() {
        let req = |r: &(bool, bool, bool)| r.0;
        let soft = |r: &(bool, bool, bool)| r.1;
        let ok = |r: &(bool, bool, bool)| r.2;
        // trusty-mpm (required, ok) + soft bus (failed).
        assert!(required_gate(
            &[(true, false, true), (false, true, false)],
            req,
            soft,
            ok
        ));
        // trusty-analyze (optional, ok) + soft bus (failed).
        assert!(required_gate(
            &[(false, false, true), (false, true, false)],
            req,
            soft,
            ok
        ));
        // The optional producer itself failing still gates.
        assert!(!required_gate(
            &[(false, false, false), (false, true, true)],
            req,
            soft,
            ok
        ));
        let rows = [(false, false, true), (false, true, false)];
        let split = gating_split(&rows, req, soft);
        assert_eq!(split.gating.len(), 1);
        assert_eq!(split.non_gating.len(), 1);
        assert!(!split.any_required);
    }

    /// Why (#5806): the two callers disagree about what "no rows" means, so the
    /// fold must not decide for them — `install` treats it as "nothing was
    /// installed" (failure), the verify tail as "no daemon in this selection"
    /// (defer to `ensure_ok`). Pin that the fold itself stays neutral, so a
    /// future caller reads the postcondition rather than inheriting a guess.
    /// What: asserts the fold returns `true` over zero rows.
    /// Test: This is the test.
    #[test]
    fn required_gate_over_no_rows_is_the_callers_problem() {
        let empty: Vec<(bool, bool)> = Vec::new();
        assert!(required_gate(&empty, |r| r.0, |_| false, |r| r.1));
    }

    /// Why (#5806): `required_gate` returns a verdict, but the human summary
    /// needs the same partition as a set. It re-derived the rule inline, which
    /// is two expressions of one rule and the road back to the machine and
    /// human channels disagreeing. Pin that the split is that rule, so
    /// `required_gate` folding over it is provably the same selection.
    /// What: asserts the split is a partition (gating + non_gating covers every
    /// row, disjointly), that no-required puts every row in `gating`, and that
    /// one required row moves every optional row out of it.
    /// Test: This is the test.
    #[test]
    fn gating_split_is_the_partition_required_gate_folds_over() {
        let req = |r: &(bool, bool)| r.0;

        let optional_only = vec![(false, true), (false, false)];
        let split = gating_split(&optional_only, req, |_| false);
        assert!(!split.any_required);
        assert_eq!(split.gating.len(), 2, "no required core: every row gates");
        assert!(split.non_gating.is_empty());

        let mixed = vec![(true, true), (false, false), (false, true)];
        let split = gating_split(&mixed, req, |_| false);
        assert!(split.any_required);
        assert_eq!(split.gating, vec![&(true, true)]);
        assert_eq!(split.non_gating, vec![&(false, false), &(false, true)]);
        assert_eq!(
            split.gating.len() + split.non_gating.len(),
            mixed.len(),
            "the split must lose no row"
        );

        let empty: Vec<(bool, bool)> = Vec::new();
        let split = gating_split(&empty, req, |_| false);
        assert!(!split.any_required);
        assert!(split.gating.is_empty() && split.non_gating.is_empty());
    }

    /// Why (#5805): `daemon_members` is the set `tctl stack doctor`,
    /// `tctl stack health`, and vmtest-harness enumerate. Adding a member to
    /// `stable_set` must not silently enrol the installer as a daemon those
    /// surfaces then probe for an HTTP `/health` it does not serve.
    /// What: asserts the daemon set holds exactly the seven daemons (#10042
    /// added trusty-events).
    /// Test: This is the test.
    #[test]
    fn installer_is_absent_from_the_daemon_set() {
        let names: Vec<String> = daemon_members().into_iter().map(|m| m.crate_name).collect();
        assert!(
            !names.contains(&"trusty-installer".to_owned()),
            "the installer must never reach a daemon-shaped surface: {names:?}"
        );
        assert_eq!(names.len(), 7, "daemon set unchanged by #5805: {names:?}");
    }

    /// Why (#5805): the crate ships TWO binaries, and `tctl` is the one
    /// operators actually type — `tctl install tctl` answered
    /// `unknown member(s): tctl`. The alias set comes from the shared
    /// `trusty_common::bin_resolve` table, so this also covers trusty-mpm's
    /// `tm` and trusty-search's `trusty-embedderd`.
    /// What: asserts every member's `binaries()` contains its own `binary`,
    /// then pins the three multi-binary rows by name.
    /// Test: This is the test.
    #[test]
    fn binaries_covers_every_alias_binary() {
        for m in stable_set() {
            assert!(
                m.binaries().contains(&m.binary),
                "{} must list its own probe binary",
                m.crate_name
            );
        }
        let set = stable_set();
        let bins = |c: &str| {
            set.iter()
                .find(|m| m.crate_name == c)
                .expect("present")
                .binaries()
        };
        assert!(bins("trusty-installer").contains(&"tctl".to_owned()));
        assert!(bins("trusty-mpm").contains(&"tm".to_owned()));
        assert!(bins("trusty-search").contains(&"trusty-embedderd".to_owned()));
        // #12265: the scheduler and the IL command, the two the issue names.
        assert!(bins("trusty-architect").contains(&"trusty-architect-il".to_owned()));
    }

    /// Why (#5805): [`StableMember::matches_name`] resolves a caller's name
    /// against every binary a member ships. If two members claimed the same
    /// binary name, resolution would silently pick whichever sorted first in
    /// [`stable_set`] and the operator would install the wrong crate. Nothing
    /// in the shared table enforces uniqueness, so pin it here where the
    /// ambiguity would bite.
    /// What: collects every name each member answers to and asserts no
    /// duplicates across the whole set.
    /// Test: This is the test.
    #[test]
    fn binaries_are_unique_across_the_stable_set() {
        let mut seen: Vec<(String, String)> = Vec::new();
        for m in stable_set() {
            for b in m.binaries() {
                if let Some((owner, _)) = seen.iter().find(|(_, name)| *name == b) {
                    panic!(
                        "binary {b:?} is claimed by both {owner} and {}",
                        m.crate_name
                    );
                }
                seen.push((m.crate_name.clone(), b));
            }
        }
    }

    /// Why (#5805): the resolver used to match only `crate_name` and the
    /// single `binary` field, so the alias binaries a member genuinely
    /// installs were rejected as unknown.
    /// What: asserts `tctl`, `tm`, and `trusty-embedderd` each resolve to
    /// their owning crate through both resolvers, with no unknowns.
    /// Test: This is the test.
    #[test]
    fn select_resolves_alias_binary_names() {
        for (typed, expected) in [
            ("tctl", "trusty-installer"),
            ("tm", "trusty-mpm"),
            ("trusty-embedderd", "trusty-search"),
            // #12265: any Architect binary names its crate.
            ("trusty-architect-il", "trusty-architect"),
        ] {
            let (sel, unknown) = select_members(&[typed.to_owned()]);
            assert!(unknown.is_empty(), "{typed} must resolve: {unknown:?}");
            assert_eq!(sel.len(), 1, "{typed} must resolve to exactly one member");
            assert_eq!(sel[0].crate_name, expected);

            let t = select_members_transitive(&[typed.to_owned()]);
            assert!(t.unknown.is_empty(), "{typed} must resolve transitively");
            assert!(
                t.members.iter().any(|m| m.crate_name == expected),
                "{typed} must expand to include {expected}"
            );
        }
    }

    /// Why (#5805): the acceptance case. `tctl install trusty-installer`
    /// resolved to nothing; it must now resolve to exactly the installer, with
    /// no transitive expansion (it has no runtime dependencies on other
    /// members, so it must not silently drag the stack in).
    /// What: asserts the resolved set is exactly `[trusty-installer]` and
    /// `added` is empty.
    /// Test: This is the test.
    #[test]
    fn select_transitive_installer_pulls_in_nothing() {
        let sel = select_members_transitive(&["trusty-installer".to_owned()]);
        let names: Vec<String> = sel.members.iter().map(|m| m.crate_name.clone()).collect();
        assert_eq!(names, vec!["trusty-installer"]);
        assert!(sel.unknown.is_empty());
        assert!(
            sel.added.is_empty(),
            "the installer requires no other member at runtime: {:?}",
            sel.added
        );
    }

    /// Why: [`daemon_members`] is the rule three surfaces enumerate — `tctl
    /// stack doctor`, `tctl stack health`, and `vmtest-harness`, whose
    /// `_verify_daemon_set` (`vmtest-harness/lib/verify.sh:1060`) DERIVES its
    /// liveness set from doctor's `--json` member table instead of transcribing
    /// one. Narrowing the rule therefore shrinks that oracle silently: the
    /// dropped daemon stops being probed, its name lands on the already-noisy
    /// `unreported` log line, and the run still reports PASS. Pin the NAMES so
    /// a narrowing is a deliberate, reviewed decision, not accidental drift —
    /// same reasoning as `required_vs_optional_classification`. Asserting the
    /// filter expression back at itself would be a tautology and would catch
    /// nothing.
    /// What: asserts the daemon set is exactly these seven crate names, in
    /// stable-set order — the stable set minus its two non-daemons, `tga`
    /// and trusty-installer.
    /// Test: This is the test.
    #[test]
    fn daemon_members_is_pinned() {
        let names: Vec<String> = daemon_members().into_iter().map(|m| m.crate_name).collect();
        assert_eq!(
            names,
            vec![
                "trusty-search",
                "trusty-memory",
                "trusty-analyze",
                "trusty-review",
                // #10042: a supervised daemon, so every daemon surface sees it.
                "trusty-events",
                "trusty-console",
                "trusty-mpm",
            ]
        );
    }

    /// Why: trusty-mpm is a first-class managed daemon but is process-managed,
    /// NOT launchd-managed (#1332 decision 3); its lifecycle strategy must be
    /// `OwnVerb` so `tctl start|stop|restart` drives `trusty-mpm start|stop`
    /// rather than a non-existent launchd job.
    /// Why (#4246): `manage_strategy_for` is now the single rule two callers
    /// share — `StableMember::new` and `tctl up`'s `SystemRunner::probe`. If they
    /// ever disagreed, `tctl up` would probe trusty-mpm over HTTP while
    /// `tctl status` reported it `unknown`, which is the divergence this
    /// extraction exists to make impossible.
    /// What: asserts the function agrees with every `manage` field the canonical
    /// [`stable_set`] carries, plus the non-daemon case.
    /// Test: This is the test.
    #[test]
    fn manage_strategy_for_matches_the_stable_set() {
        for m in stable_set() {
            assert_eq!(
                manage_strategy_for(&m.binary, m.daemon),
                m.manage,
                "{} disagrees with its own stable-set entry",
                m.binary
            );
        }
        assert_eq!(
            manage_strategy_for("trusty-mpm", true),
            ManageStrategy::OwnVerb
        );
        assert_eq!(
            manage_strategy_for("trusty-search", true),
            ManageStrategy::Launchd
        );
        assert_eq!(manage_strategy_for("tga", false), ManageStrategy::None);
    }

    /// What: Asserts mpm is in the set, is a daemon, and uses `OwnVerb`.
    /// Test: This is the test.
    #[test]
    fn mpm_uses_own_verb() {
        let mpm = stable_set()
            .into_iter()
            .find(|m| m.binary == "trusty-mpm")
            .expect("trusty-mpm in set");
        assert!(mpm.daemon);
        assert_eq!(mpm.manage, ManageStrategy::OwnVerb);
    }

    /// Why: The launchd-supervised daemons must resolve to the `Launchd`
    /// strategy so lifecycle drives `bootstrap`/`bootout`.
    /// What: Asserts search/memory/console are `Launchd`, and that
    /// trusty-review (#6290) and trusty-analyze (#6350) — whose services are
    /// retired — are `None` despite carrying `daemon: true`.
    /// Test: This is the test.
    #[test]
    fn daemons_use_launchd() {
        let set = stable_set();
        let manage = |b: &str| set.iter().find(|m| m.binary == b).expect("present").manage;
        // #10042: trusty-events is launchd-supervised like the console.
        for b in [
            "trusty-search",
            "trusty-memory",
            "trusty-events",
            "trusty-console",
        ] {
            assert_eq!(manage(b), ManageStrategy::Launchd, "{b}");
        }
        // #6290, #6350: `daemon: true` keeps each member in the install pass
        // so the stale unit is evicted; `manage: None` is what stops
        // `tctl start` and `verify_tail` trying to control a unit that is not
        // there.
        for retired in ["trusty-review", "trusty-analyze"] {
            assert_eq!(
                manage(retired),
                ManageStrategy::None,
                "{retired}'s service is retired and has no lifecycle to drive"
            );
        }
    }

    /// Why (#6290, #6350): every `tctl` path that could touch launchd for a
    /// member reads `manage`, and a member whose service is RETIRED must reach
    /// NONE of them. With `Launchd` — which is what a `daemon: true` member
    /// falls through to — `tctl start` bootstraps the retired unit on an
    /// upgraded host and shells out to a `service install` clap no longer
    /// defines on a fresh one, exit 2. The port guard cannot catch it for
    /// analyze: it binds no port since #6287, so `resolve_guard_ports` is empty
    /// and the guard permits vacuously.
    ///
    /// What: for every retired member in the stable set — the strategy is
    /// `None`, which is the one arm `lifecycle::apply_to_member` answers
    /// without calling `launchd_control`; no `service install` is planned; and
    /// the `daemon` flag is untouched, because it IS a daemon and must stay
    /// probeable.
    /// Test: This is the test.
    #[test]
    fn a_retired_member_never_reaches_launchd_control() {
        let retired: Vec<StableMember> = stable_set()
            .into_iter()
            .filter(|m| crate::commands::service_bootstrap::member_has_retired_service(&m.binary))
            .collect();
        let names: Vec<&str> = retired.iter().map(|m| m.binary.as_str()).collect();
        assert!(
            names.contains(&"trusty-analyze"),
            "trusty-analyze is retired since #6350; its absence means the \
             registry and the stable set have drifted apart: {names:?}"
        );
        for m in &retired {
            assert_eq!(
                m.manage,
                ManageStrategy::None,
                "{} must never be launchd-managed",
                m.binary
            );
            assert_ne!(
                m.manage,
                ManageStrategy::Launchd,
                "{} would reach `lifecycle::launchd_control` and bootstrap its \
                 own retired unit",
                m.binary
            );
            assert_eq!(manage_strategy_for(&m.binary, m.daemon), m.manage);
            assert!(
                !crate::commands::service_bootstrap::member_has_service_install(&m.binary),
                "{} has no `service install` subcommand to shell out to",
                m.binary
            );
            assert!(
                m.daemon,
                "{} is still a daemon — only its supervision changed",
                m.binary
            );
        }
    }

    /// Why: A non-daemon has no lifecycle control; its strategy must be `None`.
    /// What: Asserts tga resolves to `ManageStrategy::None`.
    /// Test: This is the test.
    #[test]
    fn non_daemon_has_no_strategy() {
        let tga = stable_set()
            .into_iter()
            .find(|m| m.binary == "tga")
            .expect("tga in set");
        assert_eq!(tga.manage, ManageStrategy::None);
    }

    /// Why: The install command must use the crate name for `cargo install` and
    /// the binary name for presence/health probes — they are read from separate
    /// fields. For `tga` both fields happen to equal "tga", so this pins the
    /// field *separation* (each field is independently populated and correct),
    /// not that the two values differ.
    /// What: Asserts tga's `binary` is "tga" and it is a non-daemon.
    /// Test: This is the test.
    #[test]
    fn tga_crate_and_binary_names() {
        let tga = stable_set()
            .into_iter()
            .find(|m| m.crate_name == "tga")
            .expect("tga in set");
        assert_eq!(tga.binary, "tga");
        assert!(!tga.daemon);
    }

    /// Why: The graceful-degrade policy (demo-critical fix) reads `required`
    /// off each member; pin the exact REQUIRED/OPTIONAL split so a future
    /// edit here is a deliberate, reviewed decision, not an accidental drift.
    /// What: Asserts trusty-mpm/trusty-search/trusty-memory/trusty-review are
    /// `required: true` and trusty-analyze/trusty-console/tga are
    /// `required: false`.
    /// Test: This is the test.
    #[test]
    fn required_vs_optional_classification() {
        let set = stable_set();
        let required = |c: &str| {
            set.iter()
                .find(|m| m.crate_name == c)
                .expect("present")
                .required
        };
        for c in [
            "trusty-mpm",
            "trusty-search",
            "trusty-memory",
            "trusty-review",
        ] {
            assert!(required(c), "{c} must be REQUIRED");
        }
        for c in [
            "trusty-analyze",
            // #10042: a soft member — ADR-0065 decision 4.
            "trusty-events",
            "trusty-console",
            // #12262: a host with no prebuilt for it still installs the stack.
            "trusty-summarizer",
            // #13675: an optional browser tool; its absence fails nothing.
            "trusty-browser",
            "tga",
            // #12443: a default member, OPTIONAL so a host with no prebuilt
            // for it skips it and still installs the stack.
            "trusty-architect",
            // #5805: a bulk install runs FROM a working installer, so failing
            // to refresh that copy leaves the stack usable. Naming it
            // explicitly still exits nonzero — see
            // `install_report::InstallReport::build`.
            "trusty-installer",
        ] {
            assert!(!required(c), "{c} must be OPTIONAL");
        }
    }

    /// Why (#12443): the installer sets the Architect up by default, so a bare
    /// `tctl install` must place trusty-architect, and the picker must offer it.
    /// What: the full-set selection holds it, not internal and not required.
    /// Test: This is the test.
    #[test]
    fn the_architect_is_a_default_member_12443() {
        let full = select_members_transitive(&[]);
        let architect = full
            .members
            .iter()
            .find(|m| m.crate_name == "trusty-architect")
            .expect("a bare `tctl install` selects trusty-architect");
        let StableMember {
            internal, required, ..
        } = architect;
        assert!(!internal, "an internal member is never fetched");
        assert!(!required, "no prebuilt must skip, not fail");
        assert!(crate::commands::picker::pickable_members()
            .iter()
            .any(|m| m.crate_name == "trusty-architect"));
    }

    /// Why: Upgrade restarts only daemons; the daemon flags drive that.
    /// What: Asserts the console + the three core daemons + review are daemons
    /// and tga is not.
    /// Test: This is the test.
    #[test]
    fn daemon_flags_match_spec() {
        let set = stable_set();
        let daemon = |c: &str| {
            set.iter()
                .find(|m| m.crate_name == c)
                .expect("present")
                .daemon
        };
        assert!(daemon("trusty-search"));
        assert!(daemon("trusty-memory"));
        assert!(daemon("trusty-analyze"));
        assert!(daemon("trusty-review"));
        assert!(daemon("trusty-console"));
        assert!(daemon("trusty-events"));
        assert!(!daemon("tga"));
        // #12265: the scheduler's launchd agent is the Architect's, not tctl's.
        assert!(!daemon("trusty-architect"));
    }

    /// Why: An empty selection means "the whole platform".
    /// What: Asserts `select_members(&[])` returns the full set, no unknowns.
    /// Test: This is the test.
    #[test]
    fn select_empty_returns_all() {
        let (sel, unknown) = select_members(&[]);
        assert_eq!(sel.len(), stable_set().len());
        assert!(unknown.is_empty());
    }

    /// Why: A named subset must keep install order regardless of arg order.
    /// What: Requests console then search; asserts search comes first (set order).
    /// Test: This is the test.
    #[test]
    fn select_subset_preserves_order() {
        let (sel, unknown) =
            select_members(&["trusty-console".to_owned(), "trusty-search".to_owned()]);
        let names: Vec<String> = sel.into_iter().map(|m| m.crate_name).collect();
        assert_eq!(names, vec!["trusty-search", "trusty-console"]);
        assert!(unknown.is_empty());
    }

    /// Why: Unknown names must be surfaced, not silently dropped.
    /// What: Requests a bogus name; asserts it lands in the unknown list.
    /// Test: This is the test.
    #[test]
    fn select_reports_unknown() {
        let (sel, unknown) = select_members(&["not-a-tool".to_owned()]);
        assert!(sel.is_empty());
        assert_eq!(unknown, vec!["not-a-tool".to_owned()]);
    }

    // ── select_members_transitive (#2036) ────────────────────────────────────

    /// Why: The core #2036 contract — installing trusty-mpm must transitively
    /// pull in trusty-memory and trusty-search, in topological (deps-first) order.
    /// What: Requests only trusty-mpm; asserts the resolved set is exactly
    /// [trusty-search, trusty-memory, trusty-mpm] (stable-set order) and both
    /// pulled-in members are reported in `added`.
    /// Test: This is the test.
    #[test]
    fn select_transitive_expands_mpm() {
        let sel = select_members_transitive(&["trusty-mpm".to_owned()]);
        let names: Vec<String> = sel.members.iter().map(|m| m.crate_name.clone()).collect();
        // #10130: the soft bus is internal, so it is skipped, not selected.
        assert_eq!(names, vec!["trusty-search", "trusty-memory", "trusty-mpm"]);
        assert!(sel.unknown.is_empty());
        let mut added_names: Vec<String> = sel.added.iter().map(|a| a.crate_name.clone()).collect();
        added_names.sort();
        assert_eq!(added_names, vec!["trusty-memory", "trusty-search"]);
        for a in &sel.added {
            assert_eq!(a.required_by, vec!["trusty-mpm".to_owned()]);
        }
    }

    /// Why: The other #2036-confirmed edge — installing trusty-review alone
    /// must transitively pull in trusty-search and trusty-analyze (the #590
    /// required-context gate), in topological order.
    /// What: Requests only trusty-review; asserts the resolved set is exactly
    /// [trusty-search, trusty-analyze, trusty-review] and both pulled-in
    /// members are reported in `added`.
    /// Test: This is the test.
    #[test]
    fn select_transitive_expands_review() {
        let sel = select_members_transitive(&["trusty-review".to_owned()]);
        let names: Vec<String> = sel.members.iter().map(|m| m.crate_name.clone()).collect();
        // #10130: trusty-analyze softly uses the bus, which is internal.
        assert_eq!(
            names,
            vec!["trusty-search", "trusty-analyze", "trusty-review"]
        );
        let mut added_names: Vec<String> = sel.added.iter().map(|a| a.crate_name.clone()).collect();
        added_names.sort();
        assert_eq!(added_names, vec!["trusty-analyze", "trusty-search"]);
    }

    /// Why: A leaf crate (no dependents) must not pull in anything extra.
    /// What: Requests only tga; asserts the resolved set is exactly `[tga]` with
    /// no `added` entries.
    /// Test: This is the test.
    #[test]
    fn select_transitive_noop_for_leaf() {
        let sel = select_members_transitive(&["tga".to_owned()]);
        let names: Vec<String> = sel.members.iter().map(|m| m.crate_name.clone()).collect();
        assert_eq!(names, vec!["tga"]);
        assert!(sel.added.is_empty());
    }

    /// Why: Naming a dependency explicitly alongside its dependent must be
    /// idempotent — no duplicate, no spurious `added` entry for the
    /// explicitly-named dependency, and order is still preserved.
    /// What: Requests `["trusty-mpm", "trusty-memory"]`; asserts the resolved
    /// set is still exactly [trusty-search, trusty-memory, trusty-mpm] and only
    /// trusty-search shows up in `added`.
    /// Test: This is the test.
    #[test]
    fn select_transitive_preserves_order_with_explicit_deps() {
        let sel = select_members_transitive(&["trusty-mpm".to_owned(), "trusty-memory".to_owned()]);
        let names: Vec<String> = sel.members.iter().map(|m| m.crate_name.clone()).collect();
        // #10130: the internal bus is skipped, so only the hard addition.
        assert_eq!(names, vec!["trusty-search", "trusty-memory", "trusty-mpm"]);
        let added_names: Vec<String> = sel.added.iter().map(|a| a.crate_name.clone()).collect();
        assert_eq!(added_names, vec!["trusty-search"]);
    }

    /// Why: Unknown names must still be surfaced (not silently dropped) even
    /// though this function does dependency expansion.
    /// What: Requests a bogus name; asserts `members`/`added` are empty and the
    /// bogus name lands in `unknown`.
    /// Test: This is the test.
    #[test]
    fn select_transitive_reports_unknown() {
        let sel = select_members_transitive(&["not-a-tool".to_owned()]);
        assert!(sel.members.is_empty());
        assert!(sel.added.is_empty());
        assert_eq!(sel.unknown, vec!["not-a-tool".to_owned()]);
    }

    /// Why: An empty selection means "the whole platform" — same contract as
    /// `select_members`, minus the members `tctl` cannot install (#10130).
    /// What: Asserts a bare selection, with every binary present, returns
    /// every non-internal member, skips trusty-events, and has no unknowns or
    /// added. #13770: with trusty-review absent, it is every non-internal
    /// member but trusty-review.
    /// Test: This is the test.
    #[test]
    fn select_transitive_empty_returns_all() {
        let sel = select_members_transitive_on(&[], |_| true);
        let expected: Vec<StableMember> =
            stable_set().into_iter().filter(|m| !m.internal).collect();
        assert_eq!(sel.members, expected);
        assert_eq!(sel.internal_skipped, vec!["trusty-events".to_owned()]);
        assert!(sel.unknown.is_empty());
        assert!(sel.added.is_empty());
        let without_review: Vec<StableMember> = expected
            .into_iter()
            .filter(|m| m.crate_name != "trusty-review")
            .collect();
        let absent = select_members_transitive_on(&[], |m| m.crate_name != "trusty-review");
        assert_eq!(absent.members, without_review);
    }

    /// Why (#13770): bare `tctl install` put trusty-review on every host.
    /// What: trusty-review is on request, and nothing else is.
    /// Test: This is the test.
    #[test]
    fn review_is_the_only_opt_in_member_13770() {
        let opt_in: Vec<String> = stable_set()
            .into_iter()
            .filter(StableMember::is_opt_in)
            .map(|m| m.crate_name)
            .collect();
        assert_eq!(opt_in, vec!["trusty-review".to_owned()]);
    }

    /// Why (#13770): only an absent opt-in member may leave the bare scope; a
    /// missing required member must still show as a gap.
    /// What: with nothing present, the bare scope is the set minus each
    /// opt-in member, in order; with everything present it is the whole set.
    /// Test: This is the test.
    #[test]
    fn default_scope_drops_only_an_absent_opt_in_member_13770() {
        let names =
            |v: Vec<StableMember>| -> Vec<String> { v.into_iter().map(|m| m.crate_name).collect() };
        let all = names(stable_set());
        let expected: Vec<String> = all
            .iter()
            .filter(|c| c.as_str() != "trusty-review")
            .cloned()
            .collect();
        assert_eq!(names(default_scope_with(stable_set(), |_| false)), expected);
        assert_eq!(names(default_scope_with(stable_set(), |_| true)), all);
    }

    /// Why (#13770): bare `tctl install` must skip an absent trusty-review,
    /// and `tctl install trusty-review` must still install it, with
    /// trusty-search and trusty-analyze, as a REQUIRED member whose failure
    /// fails the run.
    /// What: the bare selection without review's binary holds no review; the
    /// named one is search, analyze, review, review REQUIRED, whatever the
    /// host holds.
    /// Test: This is the test.
    #[test]
    fn bare_selection_skips_an_absent_opt_in_member_13770() {
        let bare = select_members_transitive_on(&[], |_| false);
        assert!(
            bare.members.iter().all(|m| m.crate_name != "trusty-review"),
            "{bare:?}"
        );
        assert!(bare.internal_skipped.iter().all(|c| c != "trusty-review"));
        let named = select_members_transitive_on(&["trusty-review".to_owned()], |_| false);
        let got: Vec<&str> = named
            .members
            .iter()
            .map(|m| m.crate_name.as_str())
            .collect();
        assert_eq!(got, ["trusty-search", "trusty-analyze", "trusty-review"]);
        let review = named
            .members
            .iter()
            .find(|m| m.crate_name == "trusty-review")
            .expect("named review is selected");
        assert!(review.required && !review.soft, "{review:?}");
    }

    /// Why: trusty-audit left this workspace and install-by-name for it was
    /// dropped (ruling 2026-09-28 00:25Z), so `tctl install trusty-audit` and
    /// `tctl install taudit` must take the unknown-member error path, while
    /// `tga` still resolves from its stable-set row.
    /// What: each audit spelling lands in `unknown` with nothing selected;
    /// `tga` resolves to exactly itself.
    /// Test: This is the test.
    #[test]
    fn trusty_audit_is_unknown_by_name_while_tga_resolves() {
        for name in ["trusty-audit", "taudit"] {
            let sel = select_members_transitive(&[name.to_owned()]);
            assert!(sel.members.is_empty(), "{name} must not resolve: {sel:?}");
            assert!(sel.added.is_empty(), "{name}");
            assert_eq!(sel.unknown, vec![name.to_owned()], "{name}");
        }
        let sel = select_members_transitive(&["tga".to_owned()]);
        assert!(sel.unknown.is_empty(), "{sel:?}");
        let names: Vec<&str> = sel.members.iter().map(|m| m.crate_name.as_str()).collect();
        assert_eq!(names, ["tga"]);
    }
}
