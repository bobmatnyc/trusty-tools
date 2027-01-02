//! `tctl install` — install the agreed STABLE trusty tool set (#1316, DOC-8).
//!
//! Why: The one-time entry point that brings a machine to a fully-installed
//! stack. Installs the canonical, topologically-ordered stable set as a unit so
//! the platform comes up coherent rather than drifting member-by-member.
//! Idempotent: an already-installed member is re-run through the prebuilt-first
//! path (Phase 2 / #1760) or `cargo install` (cheap no-op when current) and reported.
//!
//! What: Rewrites any bundle keyword in the request via
//! [`super::bundles::expand_bundles`] (#4714 — `core`, `agents`), resolves the
//! result against [`super::stable_set`], installs
//! each in order via the prebuilt-first strategy: on a Tier-1 platform a prebuilt
//! tarball is downloaded, SHA-256 verified, and atomically placed into the install
//! directory (since #5777 the canonical `$CARGO_HOME/bin`, falling back to
//! `~/.cargo/bin`). On non-Tier-1 platforms (or when the
//! prebuilt download fails) the code falls back to
//! `trusty_common::update::perform_upgrade_captured` (= `cargo install <crate>
//! --locked`, stdio captured rather than inherited — #3830), verifying cargo is
//! present first. Each freshly-installed binary is
//! health-gated with `verify_installed_binary`. Progress rows are rendered via
//! `trusty-progress`. Honours `--yes` (non-interactive) and `--json` (machine
//! output). Returns a process exit code: 0 all installed, 2 one or more failed.
//!
//! `--dry-run` (#2112) previews the same blast-radius summary the confirmation
//! prompt shows — members, binaries, and planned service actions — and exits 0
//! without installing anything; it behaves identically in TTY, non-TTY, and
//! `--json` contexts. It always bypasses the interactive component picker for
//! determinism — a no-members `--dry-run` previews the FULL stable set, never
//! a TTY-driven subset (see `run`'s doc). When `--dry-run` is not passed and
//! confirmation cannot be obtained (non-TTY, no `--yes`), `run` refuses to
//! install (see [`super::install_gate::decide_install_gate`]) rather than
//! silently proceeding — the exact gap #2112 reported.
//!
//! Test: `tests` covers the JSON envelope shaping (`build_report`), the
//! unknown-member handling, and the dry-run report shaping; the network /
//! `cargo install` path and the confirmation gate's TTY plumbing are
//! side-effecting / covered by `super::install_gate::tests`.
//!
//! Report/outcome types, the `--dry-run` preview, and human-summary
//! rendering live in the sibling `install_report.rs`, and the per-member
//! install (`install_one`) in `install_member.rs` (mirrors the
//! `install.rs` / `install_tests.rs` split) to keep this file under the
//! 500-line production cap (CLAUDE.md / `scripts/check_line_cap.sh`).

use trusty_progress::{Component, ComponentState, ComponentTracker, LiveChecklist, Mode};

use super::bundles::expand_bundles;
use super::install_gate::{decide_install_gate, GateInputs, InstallGate};
use super::progress_ui::{narrator, prompt_yes_no};
use super::runtime::block_on;
use super::service_bootstrap::{bootstrap_enabled, NO_SERVICE_ENV};
use super::shadow_check;
use super::stable_set::{select_members_transitive, StableMember};
use crate::output::render_json;

#[path = "install_report.rs"]
mod install_report;
#[cfg(test)]
use install_report::plans_mpm_supervisor_bootstrap;
use install_report::{
    print_dry_run, print_human_summary, report_with_content, selection_error, selection_notes,
    short_reason, InstallOutcome, InstallReport,
};
// #11587: the member start the sign gate wraps.
#[path = "install_member.rs"]
mod install_member;
#[path = "install_start.rs"]
mod install_start;
// #14979: a current trusty-browser stays in place.
#[path = "install_keep.rs"]
mod install_keep;
// #14979: what an install ends with for the browser.
#[path = "install_browser.rs"]
mod install_browser;
// #14016: the running installer keeps itself in a bulk install.
#[path = "install_self.rs"]
mod install_self;
pub(super) use install_member::{binary_size, select_prebuilt_bin_path};
use install_member::{install_one, is_integrity_failure};

/// Handle `tctl install [<members>…]`.
///
/// Why: Phase-1 entry point for the system install flow (#1316 priority 1).
///
/// What: Expands any bundle keyword in `members` ([`super::bundles`], #4714),
/// then resolves the result against the stable set (empty = all). When no
/// members are given AND stdin is a TTY AND `--json` is not set AND not
/// `--dry-run`, presents the Phase-4 interactive component picker so the
/// operator can choose a subset without needing to know crate names.
/// `--dry-run` (#2112) ALWAYS skips the picker — even on a TTY with no
/// members named — so a no-members preview deterministically covers the FULL
/// stable set rather than a TTY-driven subset; it then prints the
/// blast-radius preview and returns 0 without installing. Otherwise, the
/// pre-install confirmation gate
/// ([`super::install_gate::decide_install_gate`]) either proceeds (`--yes`),
/// prompts (TTY available), or REFUSES to install (non-TTY, no `--yes` — the
/// #2112 default-safe fix: previously this silently proceeded). Installs each
/// member in topological order, rendering progress rows; emits either the
/// human component table + summary or the `--json` [`InstallReport`]. Returns
/// the process exit code.
///
/// `no_service` (the `--no-service` flag) — together with the [`NO_SERVICE_ENV`]
/// environment opt-out — suppresses the Phase-7b launchd service bootstrap
/// (#2556) so operators who manage launchd themselves, or CI, install binaries
/// only. #12485: the verify tail and the deployment audit then start, probe and
/// wait for no daemon; the exit code is 0 when binaries and versions pass.
///
/// `force` (#3527) overrides the trusty-mpm supervisor downgrade guard (see
/// `plist_bootstrap::decide_downgrade`) — it has no effect on any other member.
///
/// `no_verify` (#2560) skips the post-install `ensure` + health verify tail
/// (see `super::verify_tail`); the install itself (binaries + services) is
/// unaffected — only the final verification pass is skipped.
///
/// #14979: a typed `trusty-browser` ends with `trusty-browser setup` on this
/// terminal; every other run with the browser asks nothing and ends with the
/// one command that connects Chrome (`super::browser_setup::finish`).
///
/// Test: `tests::run_unknown_member_is_error`, `tests::run_dry_run_exits_zero`,
/// `tests::dry_run_full_set_when_no_members_named`. The non-TTY refusal gate
/// itself is TTY-independent and exhaustively covered by
/// `super::install_gate::tests` (see that module's doc for why a `run()`-level
/// refusal test is unsound — it would block forever on a real terminal). The
/// install path is side-effecting (`cargo install`) and validated manually.
#[allow(clippy::too_many_arguments)]
pub fn run(
    members: &[String],
    yes: bool,
    json: bool,
    no_service: bool,
    dry_run: bool,
    force: bool,
    no_verify: bool,
) -> i32 {
    // #14979: only a typed name asks for the guided setup, never the picker.
    let browser = install_browser::caller(members);
    // Phase 4: interactive component picker.
    // Only activates when: no explicit members, stdin is a TTY, not --json,
    // and not --dry-run (a preview must behave identically regardless of TTY).
    let members_override: Vec<String>;
    let members = if members.is_empty() && !json && !dry_run && super::progress_ui::is_tty() {
        // #10130: the picker offers only members tctl can install.
        let all = super::picker::pickable_members();
        match super::picker::prompt_picker(&all) {
            Ok(chosen) => {
                if chosen.is_empty() {
                    eprintln!("tctl install: no components selected — nothing to do.");
                    return 0;
                }
                members_override = super::picker::override_names(&chosen);
                &members_override
            }
            Err(e) => {
                eprintln!("tctl install: {e}");
                return 3;
            }
        }
    } else {
        members
    };

    // #4714: rewrite bundle keywords (`core`, `agents`) into explicit member
    // names before resolution, so the resolver's name contract is unchanged.
    let expanded = expand_bundles(members);
    let resolved = select_members_transitive(&expanded);

    // #10130: an unknown name, or one naming an internal (unpublished)
    // member, exits 3 here — before any prompt, fetch or dry-run preview.
    if let Some(msg) = selection_error(&resolved) {
        if json {
            if render_json(&serde_json::json!({
                "command": "install",
                "error": msg,
            }))
            .is_err()
            {
                eprintln!("tctl install: failed to write JSON output");
                return 1;
            }
        } else {
            eprintln!("tctl install: {msg}");
        }
        return 3;
    }

    // #2036: surface members pulled in transitively by a runtime dependency
    // (e.g. "adding trusty-memory, trusty-search (required by trusty-mpm)")
    // before the blast-radius confirmation, so the operator knows why the set
    // grew beyond what they typed. #10130: plus one line per internal member
    // the selection dropped.
    if !json {
        for line in selection_notes(&resolved) {
            eprintln!("tctl install: {line}");
        }
    }
    let selected = resolved.members;

    // #2556: whether to bootstrap each daemon member's launchd plist after it
    // installs. Disabled by the `--no-service` flag or the env opt-out.
    // Resolved early (pure, no side effects) so the dry-run preview below can
    // report the same planned service actions the real install would take.
    let service_enabled = bootstrap_enabled(no_service, std::env::var_os(NO_SERVICE_ENV).is_some());

    // #2112: `--dry-run` previews the blast radius and exits — before any
    // prerequisite detection, prompting, or install side effect. Behaves
    // identically in TTY, non-TTY, and `--json` contexts.
    if dry_run {
        install_browser::preview(browser, service_enabled, json);
        return print_dry_run(&selected, service_enabled, json);
    }

    // #13349: `tm fleet init` runs python3; refuse before any prereq install,
    // download or placement, so a host without it is left untouched.
    let mpm_selected = selected.iter().any(|m| m.crate_name == "trusty-mpm");
    if super::python_prereq::required(mpm_selected, service_enabled) {
        let cwd = std::env::current_dir().unwrap_or_default();
        let path_var = std::env::var_os("PATH");
        if let Err(python) = super::python_prereq::check(path_var.as_deref(), &cwd) {
            // #14038: name tmux and git too, by lookup only, in one refusal.
            let mut lines = vec![python];
            lines.extend(super::prereq_refusal::gaps_without_installing(
                path_var.as_deref(),
                &cwd,
            ));
            let msg = super::prereq_refusal::combine(&lines).unwrap_or_default();
            if json {
                let _ = render_json(&serde_json::json!({"command": "install", "error": msg}));
            } else {
                eprintln!("{msg}");
            }
            return 3;
        }
    }

    // Phase 6: detect and optionally install external prerequisites.
    // Prints ✓ lines for found tools and offers interactive install for missing ones.
    {
        use super::prereqs::phase::{run_prereq_phase, PrereqPhaseConfig};
        use super::tmux_gap::{
            decide_tmux_gap_action, fail_early_json_payload, TmuxGapAction, TmuxGapInputs,
        };
        let crate_names: Vec<String> = selected.iter().map(|m| m.crate_name.clone()).collect();
        let phase_result = run_prereq_phase(&PrereqPhaseConfig {
            selected: &crate_names,
            yes,
            json,
        });
        // If trusty-mpm is selected and tmux is still missing after the phase,
        // decide (via the pure #3821 gate) whether to prompt, warn, or abort
        // BEFORE installing anything else.
        let tmux_missing = phase_result
            .still_missing
            .iter()
            .find(|m| m.binary == "tmux");
        let action = decide_tmux_gap_action(TmuxGapInputs {
            mpm_selected,
            tmux_still_missing: tmux_missing.is_some(),
            yes,
            json,
            is_tty: super::progress_ui::is_tty(),
        });
        // #14038: collect the tmux and git refusals, then print them as one.
        let mut refusals: Vec<String> = Vec::new();
        let mut tmux_payload = None;
        match action {
            TmuxGapAction::None => {}
            TmuxGapAction::PromptContinue => {
                let q = "trusty-mpm requires tmux (still not installed). Continue install anyway?";
                if !super::progress_ui::prompt_yes_no(q) {
                    eprintln!("tctl install: aborted (tmux not installed).");
                    return 3;
                }
            }
            TmuxGapAction::WarnAndContinue => {
                eprintln!(
                    "tctl install: warning: trusty-mpm requires tmux which is not installed; \
                     managed sessions will not work until tmux is available."
                );
            }
            TmuxGapAction::FailEarly => {
                // #3821: `--yes` (piped `curl | sh -s -- -y`) with tmux still
                // unmet after Phase 6 — never continue on to install the rest
                // of the stable set only to fail later at the verify tail.
                // Fail HERE, before any install side effect, with one clear,
                // actionable message built from the platform-specific hint
                // Phase 6 already computed.
                let hint = tmux_missing
                    .map(|m| m.hint.as_str())
                    .unwrap_or("Install tmux, then re-run `tctl install`.");
                // #3821 finding 2: `detail` is the REAL captured error from a
                // failed auto-install attempt (network/disk/permissions),
                // kept distinct from the static `hint` — `None` when no
                // attempt was even possible (no package manager detected).
                let detail = tmux_missing.and_then(|m| m.detail.as_deref());
                let extra = detail
                    .map(|d| format!(" Install attempt failed: {d}."))
                    .unwrap_or_default();
                let msg = format!(
                    "tctl install: tmux is required for trusty-mpm and could not be \
                     auto-installed on this machine.{extra} {hint} Re-run `tctl install` \
                     once tmux is available, or install without trusty-mpm's session \
                     management by omitting it from the member list. Nothing has been \
                     installed."
                );
                tmux_payload = Some(fail_early_json_payload(&msg, hint, detail));
                refusals.push(msg);
            }
        }
        // #14000: `tm fleet init` runs `git init`; refuse before placement if
        // git is still missing after the phase (it has no auto-install command).
        let git_required = super::python_prereq::required(mpm_selected, service_enabled);
        refusals.extend(super::git_prereq::refusal(
            git_required,
            &phase_result.still_missing,
        ));
        if let Some(msg) = super::prereq_refusal::combine(&refusals) {
            if json {
                // A tmux refusal alone keeps its #3821 payload (`hint`, `detail`).
                let payload = match tmux_payload {
                    Some(p) if refusals.len() == 1 => p,
                    _ => serde_json::json!({"command": "install", "error": msg}),
                };
                if render_json(&payload).is_err() {
                    eprintln!("tctl install: failed to write JSON output");
                    return 1;
                }
            } else {
                eprintln!("{msg}");
            }
            return 3;
        }
    }

    // Confirm the blast radius (#1316 default-safe, hardened by #2112): probe
    // the TTY exactly once and route through the pure gate so the decision is
    // auditable and cannot silently proceed when consent is unobtainable.
    let tty = super::progress_ui::is_tty();
    match decide_install_gate(GateInputs { yes, is_tty: tty }) {
        InstallGate::Proceed => {}
        InstallGate::Refuse => {
            let msg = "refusing to install without confirmation in a non-interactive \
                       context; pass --yes to proceed non-interactively, or --dry-run \
                       to preview what would be installed.";
            if json {
                if render_json(&serde_json::json!({"command": "install", "error": msg})).is_err() {
                    eprintln!("tctl install: failed to write JSON output");
                    return 1;
                }
            } else {
                eprintln!("tctl install: {msg}");
            }
            return 3;
        }
        InstallGate::NeedsPrompt => {
            // `--json` mode never prompts (a human y/n prompt has no place in a
            // machine-readable stream); preserves the pre-#2112 behaviour for
            // the TTY + --json combination, which is unaffected by this fix.
            if !json {
                let names: Vec<&str> = selected.iter().map(|m| m.crate_name.as_str()).collect();
                let q = format!("Install {} tool(s): {}? ", selected.len(), names.join(", "));
                if !prompt_yes_no(&q) {
                    eprintln!("tctl install: aborted (no confirmation).");
                    return 3;
                }
            }
        }
    }

    let (mut report, placements) = block_on(install_all(
        &selected,
        json,
        service_enabled,
        force,
        browser,
    ));

    // #12487: hold each socket daemon's data dir at 0700 before the verify
    // tail resolves (and would create) it at the umask mode; failure fails the run.
    let binaries = selected.iter().map(|m| m.binary.as_str());
    if let Err(msg) = super::data_dirs::ensure_socket_data_dirs(binaries) {
        if json {
            let _ = render_json(&serde_json::json!({"command": "install", "error": msg}));
        } else {
            eprintln!("tctl install: {msg}");
        }
        return 1;
    }

    // #2560: post-install verify tail — ensure + health (with the #2498
    // kickstart retry), folded into the SAME report/exit-code so `--json`
    // consumers never see `all_ok: true` while the stack is actually down.
    // Skipped entirely by `--no-verify` (the install itself is unaffected).
    if !no_verify {
        // #12485: under --no-service, no daemon is probed, waited on or started.
        let verify = super::verify_tail::run_verify_tail(&selected, service_enabled);
        report = report.with_verify(verify);
    }
    // #10607: record what landed; compare the machine with it unless --no-verify.
    // #12485: the audit asks no daemon under --no-service.
    let finish = super::deployment_record::finisher_for(service_enabled);
    report = report.finish_deployment(&placements, no_verify, finish);
    // #14979: what this run may still do about Chrome.
    let chrome = install_browser::Chrome::of(&mut report, &placements, browser);

    if json {
        // A failed machine-readable write must not exit 0: automation would
        // read success from the exit code while the JSON never arrived.
        if render_json(&report).is_err() {
            eprintln!("tctl install: failed to write JSON output");
            return 1;
        }
    } else {
        print_human_summary(&report);
        // The verify tail is printed LAST — it is the final, authoritative
        // "did this actually work" signal the operator should see (#2560).
        if let Some(verify) = &report.verify {
            super::verify_tail::print_human(verify);
        }
        report
            .deployment
            .iter()
            .for_each(super::deployment_record::print_human);
    }
    chrome.finish(yes, json, service_enabled, report.exit_code())
}

/// Install every selected member in order, returning the aggregate report.
///
/// Why: The async core, separated from the sync CLI shell so the runtime is
/// owned in exactly one place (`run`).
/// What: For each member, runs `perform_upgrade` then health-gates the
/// CONCRETE installed binary (`install_one` / #3554), rendering a
/// `trusty-progress` narration line per member and a final component table of
/// the installed binaries (with on-disk sizes when resolvable). When
/// `service_enabled`, each launchd-managed daemon member also has its own
/// `<binary> service install` run after it lands (#2556, Phase 7b) so the
/// plist exists before `tctl start`. After a successful install, also checks
/// whether the just-installed binary is PATH-shadowed by a stale copy
/// (#3554) and surfaces that loudly, folding a genuine shadow into
/// `all_ok`/the exit code rather than a silent success.
///
/// Demo-critical fix: on an interactive terminal (`narr.output().mode() ==
/// Mode::Interactive`), a [`LiveChecklist`] renders one in-place row per
/// component — `pending -> downloading -> verifying -> installed / skipped /
/// failed` — instead of the old scrolling `info:` line per member. In every
/// OTHER mode (`--json`, piped/CI, `Mode::Plain`) [`LiveChecklist`] is a
/// zero-byte no-op (see its doc), so the exact narrator-line sequence this
/// function has always emitted is UNCHANGED there — the interactive checklist
/// is additive, never a substitute for the plain narration contract
/// automation depends on. Mid-loop notices that would otherwise interleave
/// with the live rows' redraw region (mpm supervisor bootstrap, service
/// bootstrap, PATH-shadow) go through [`LiveChecklist::note`] instead of the
/// narrator ONLY when interactive; codesign/FDA/App-Data-TCC guidance
/// (`macos_signing`) is collected in ALL modes and printed once, after every
/// row has reached a terminal state, so a multi-line advisory block can never
/// interrupt the per-component checklist (see `post_install_notes` below).
/// #12443: after the content step, the Architect setup
/// (`super::fleet_init_step::run_if_mpm_placed`) runs and folds into the report.
/// Test: Side-effecting; the report shaping is tested via `InstallReport` and the
/// per-member service policy is tested in `super::service_bootstrap::tests`.
async fn install_all(
    selected: &[StableMember],
    json: bool,
    service_enabled: bool,
    force: bool,
    browser: super::browser_service::Caller,
) -> (InstallReport, Vec<super::deployment_record::Placement>) {
    let narr = narrator(json);
    let _ = narr.info(&format!("installing {} component(s)", selected.len()));

    // Demo-critical fix: `live` gates every call site below between the
    // pre-existing plain narrator behaviour (unchanged, byte-for-byte, in
    // every non-interactive mode) and the new live-checklist behaviour (only
    // when stderr is an interactive terminal).
    let live = narr.output().mode() == Mode::Interactive;
    let names: Vec<String> = selected.iter().map(|m| m.crate_name.clone()).collect();
    let checklist = LiveChecklist::new(&narr.output(), &names);

    // Resolve the install directory once for post-install hooks (Phase 7 & 8).
    // #5777: `default_install_dir()` IS the shared canonical cargo bin dir,
    // so the former `.or_else(canonical_bin_dir)` leg is gone rather than
    // dead. It is `Some` whenever `CARGO_HOME` is set and non-empty (even
    // with an unresolvable home), so the `/usr/local/bin` fallback is
    // reachable only with BOTH unset — invariant pinned by
    // `download::tests::install_dir_is_some_whenever_cargo_home_is_set`.
    // #5805: via the shared `install_dir_or_fallback`, so this, `install_one`,
    // and the `--dry-run` preview cannot name three different directories.
    let install_dir = crate::download::install_dir_or_fallback();
    // #11587: the one install sign step; the identity is probed once per run.
    let mut signer = super::macos_signing::install_step::InstallSigner::probe();

    // #3554: the real $PATH, resolved once, used by every member's
    // shadow-detection check below.
    let path_env = std::env::var_os("PATH").unwrap_or_default();

    let mut outcomes = Vec::with_capacity(selected.len());
    let mut tracker = ComponentTracker::new(narr.output());
    // Demo-critical fix: codesign/FDA/App-Data-TCC guidance, deferred out of
    // the per-component loop (see this function's doc) so it never interrupts
    // the live checklist; printed once, after every row has settled.
    let mut post_install_notes: Vec<String> = Vec::new();
    // #3846: whether the shared once-per-run signing tip (Developer ID /
    // TRUSTY_SIGN_IDENTITY) should be printed — true as soon as ANY
    // component's TCC guidance (not a signed-OK note) is collected below.
    let mut show_signing_tip = false;
    // #9396: what landed, for the content step after the loop.
    let mut placed = Vec::new();
    let mut placements = Vec::new();

    for m in selected {
        checklist.set(&m.crate_name, ComponentState::Downloading);
        if !live {
            let _ = narr.info(&format!("installing {}", m.crate_name));
        }
        match install_one(m).await {
            Ok(installed) => {
                placed.push((m.crate_name.clone(), installed.path.clone()));
                placements.push(super::deployment_record::Placement::new(
                    &m.crate_name,
                    &installed.path,
                    &installed.version,
                ));
                checklist.set(&m.crate_name, ComponentState::Verifying);
                // #4964: size of the binary THIS run just placed, at its
                // concrete path — never a name re-joined onto a directory the
                // install may not have written to.
                tracker.add(Component::new(
                    m.binary.clone(),
                    binary_size(&installed.path),
                ));
                // #11587: sign every signable binary this member placed, then
                // start its supervisor or service (Phase 7 / 7b) only after a
                // sign that did not fail, so no daemon runs ad-hoc or fail-open.
                let ctx = install_start::StartCtx {
                    live,
                    narr: &narr,
                    checklist: &checklist,
                    service_enabled,
                    force,
                    browser,
                };
                // #13675: the attested gate, so the browser broker restarts
                // only over attested binaries, or unsigned ones on a host with
                // no identity; never after a failed sign.
                let (service_ok, service_detail) = signer
                    .sign_then_start_attested(&installed.path, &m.binaries(), |signing| {
                        install_start::start_member(m, &installed, signing, &ctx)
                    })
                    .unwrap_or_else(|why| {
                        // The sign failure itself gates the exit via `with_signing`.
                        if !install_start::plans_start(m, service_enabled) {
                            return InstallOutcome::service_not_attempted();
                        }
                        let msg = format!("{}: service not started: {why}", m.crate_name);
                        ctx.say(true, &msg);
                        (false, msg)
                    });
                // Phase 8: the no-certificate FDA (trusty-search) / App-Data
                // TCC (trusty-mpm) guidance, deferred like every note above.
                // #3846 code-critic MEDIUM fix: `existed_before` and the path
                // come from `installed`, the CONCRETE outcome branch taken.
                if let Some((note, needs_tip)) = super::macos_signing::post_install_guidance(
                    &m.crate_name,
                    json,
                    installed.existed_before,
                    &installed.path,
                ) {
                    post_install_notes.push(note);
                    show_signing_tip |= needs_tip;
                }
                // Phase 9 (#3554): after a successful, health-gated install,
                // check whether a plain shell invocation of `m.binary` would
                // actually run the binary we just installed, or a stale copy
                // shadowing it earlier on $PATH. A genuine shadow is reported
                // LOUDLY and folds into `shadow_ok`/`all_ok`/the exit code —
                // the install succeeded on disk, but the operator's shell
                // would not see it, which is exactly the #3554 "looks
                // installed, actually isn't live" failure class.
                //
                // #5805: EVERY binary the member places, not just the
                // health-probe name. `tctl` is the name operators type and the
                // one `--dry-run` advertises; probing only `trusty-installer`
                // left a stale `tctl` winning every shell invocation while the
                // install reported clear.
                let reports = shadow_check::detect_all(
                    &m.binaries(),
                    &installed.path,
                    Some(&installed.version),
                    &path_env,
                )
                .await;
                let (shadow_ok, shadow_detail) = if reports.is_empty() {
                    (true, String::new())
                } else {
                    let msg = reports
                        .iter()
                        .map(|r| r.message())
                        .collect::<Vec<_>>()
                        .join(" | ");
                    let full = format!("{}: {msg}", m.crate_name);
                    if live {
                        checklist.note(&format!("error: {full}"));
                    } else {
                        let _ = narr.error(&full);
                    }
                    (false, msg)
                };
                checklist.set(&m.crate_name, ComponentState::Installed);
                outcomes.push(InstallOutcome {
                    member: m.crate_name.clone(),
                    ok: true,
                    detail: "installed".to_owned(),
                    service_ok,
                    service_detail,
                    shadow_ok,
                    shadow_detail,
                    required: m.required,
                    soft: m.soft,
                    // This member installed and health-gated, so its artifact
                    // passed verification by construction.
                    integrity_ok: true,
                    release_ok: true,
                });
            }
            Err(e) => {
                // #5518: a checksum mismatch is never an optional skip, and
                // #12278: nor is a resolved release missing its archive. Any
                // other OPTIONAL failure (no release, no prebuilt for this
                // platform, no cargo to fall back to) degrades softly, naming
                // its real cause, so a from-scratch install never prints a
                // FAILED line for a component the run does not need.
                let failed = InstallOutcome::failed(&m.crate_name, m.required, m.soft, &e);
                if failed.is_hard_failure() {
                    checklist.set(&m.crate_name, ComponentState::Failed(short_reason(&e)));
                    if !live {
                        let _ = narr.error(&format!("{}: {e:#}", m.crate_name));
                    }
                } else {
                    checklist.set(&m.crate_name, ComponentState::Skipped(short_reason(&e)));
                    if !live {
                        let _ = narr.info(&format!("{}: skipped (optional): {e:#}", m.crate_name));
                    }
                }
                outcomes.push(failed);
            }
        }
    }

    // #11587: then every other installed trusty binary (trusty-secrets,
    // trusty-browser, …) another install placed in the same directory.
    signer.sweep(&install_dir);
    let signing = signer.into_outcomes();
    if !json {
        let (lines, no_identity) = super::macos_signing::install_step::report_lines(&signing);
        post_install_notes.extend(lines);
        show_signing_tip |= no_identity;
    }
    // The component table (rustup-style) summarising what landed.
    if !json {
        let _ = tracker.print();
    }
    // Demo-critical fix: print any deferred codesign/FDA/App-Data-TCC
    // guidance now that every checklist row has reached a terminal state —
    // see this function's doc for why this is deferred rather than inline.
    for note in &post_install_notes {
        eprintln!("{note}");
    }
    // #3846: the Developer ID / TRUSTY_SIGN_IDENTITY signing tip prints
    // ONCE per run, after every per-component guidance block, instead of once
    // per component (a search+mpm install used to print it twice).
    if show_signing_tip {
        eprintln!("{}", super::macos_signing::signing_persistence_tip());
    }
    let runner = super::content_step::ProcessRunner::fetch();
    // #12893: tm's deployment check, and the repair it may run, act on the
    // directory tctl runs in, the one a following `tm doctor` checks.
    let cwd = std::env::current_dir().ok();
    let report = report_with_content(outcomes, &placed, &runner, json, cwd.as_deref());
    // #12443: then `tm install` and `tm fleet init --no-launch`, never a launch.
    let setup_runner =
        super::content_step::ProcessRunner::with_deadline(super::fleet_init_step::SETUP_DEADLINE);
    let setup = super::fleet_init_step::run_if_mpm_placed(
        &placed,
        report.content.as_ref(),
        &setup_runner,
        service_enabled,
        json,
    );
    (
        report.with_architect_setup(setup).with_signing(signing),
        placements,
    )
}

// ── Unit tests ───────────────────────────────────────────────────────────────
// Tests are in a sibling file to keep this definition file under the 500-line
// production cap (CLAUDE.md / scripts/check_line_cap.sh) — mirrors the
// `cli.rs` / `cli_tests.rs` split. Report/outcome types, `--dry-run`, and
// human-summary rendering live in the sibling `install_report.rs` (also
// exercised by this same `tests` module via `use super::*;`).
#[cfg(test)]
#[path = "install_tests.rs"]
mod tests;

// #13727: install runs outside a project folder.
#[cfg(test)]
#[path = "install_no_project_tests.rs"]
mod no_project_tests;
