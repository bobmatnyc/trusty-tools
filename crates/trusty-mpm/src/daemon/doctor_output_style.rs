//! `tm doctor` output-style verification probe (DOC-28 R4(a)).
//!
//! Why: the self-awareness incident's root failure (F4) was a stale global
//! `outputStyle` value (`"claude_mpm"`) that resolves to no bundled style
//! file, so Claude Code silently fell back to its plain default system
//! prompt — and nothing in the framework detected or reported the gap. This
//! probe closes that gap deterministically by inspecting the *configuration*
//! (the effective `outputStyle` string and whether a matching file exists on
//! disk) rather than asking the model, which is the only way to catch total
//! instruction-load omission (see `docs/specs/trusty-mpm-self-awareness.md`
//! §6, §9).
//! What: [`check_output_style`] resolves Claude Code's EFFECTIVE `outputStyle`
//! by walking the FULL settings precedence chain Claude Code itself applies —
//! `project-local` (`<project>/.claude/settings.local.json`) > `project`
//! (`<project>/.claude/settings.json`) > `user-local`
//! (`<home>/.claude/settings.local.json`) > `user`
//! (`<home>/.claude/settings.json`) — stopping at the first layer that sets
//! the key (issue #1863: a settings file that exists but is silent on
//! `outputStyle` must NOT shadow a value in a lower-precedence layer, since a
//! settings file only overrides keys it actually sets). The scope-ordering
//! (project fully outranks user) is empirically confirmed against a real
//! Claude Code build in `docs/specs/standalone-managed-trusty-mpm.md:707`
//! ("Local > Project > User"); Claude Code does not itself document a
//! user-level `.local` tier, but issue #3453 extends the same
//! local-overrides-plain rule to the user scope for consistency, since
//! trusty-mpm already models `user_local_settings` as a first-class layer
//! (`ClaudeConfigReader::paths_for_project`). The resolved value is validated
//! against [`OUTPUT_STYLES`] and the deployed style files under
//! `<home>/.claude/output-styles/`; the report names which scope the resolved
//! value came from (see [`resolution_layers`]). #12077: with a project, the
//! launch-settings record (`--settings`, above every file) is read first.
//! #12488: no style anywhere and no record is the never-launched state, `Ok`
//! with a note, by the predicate `tm validate` uses.
//! Test: `output_style_ok_when_style_resolves`,
//! `output_style_fail_when_id_unknown`, `output_style_warn_when_key_absent`,
//! `output_style_fail_when_file_missing`, `output_style_fail_on_malformed_json`,
//! `output_style_prefers_project_over_global`,
//! `output_style_falls_back_to_global_when_project_silent`,
//! `output_style_falls_back_to_global_when_project_missing`,
//! `output_style_project_local_overrides_project`,
//! `output_style_user_local_overrides_user`,
//! `output_style_project_local_wins_even_when_project_settings_correct`.
//!
//! [`check_output_style_staleness`] closes a second gap (issue #2333): even
//! when [`check_output_style`] reports `Ok` (the configured id resolves to a
//! non-empty file), that file's CONTENT can still have drifted from the
//! bundled asset — exactly what happened after PR #2328 corrected the PM
//! identity string but the deployed `~/.claude/output-styles/*.md` copies
//! were never refreshed. It adopts the same Warn-on-drift diagnostic pattern
//! `skill_staleness` (issue #2876) already uses for skills, but compares
//! deployed bytes directly rather than via a deploy-manifest checksum — output
//! styles have no per-deploy manifest, and a direct byte read also catches
//! post-deploy manual edits/corruption that a manifest-checksum comparison
//! would not see. Plus an orphan-file scan for foreign/dormant files sitting
//! in the same directory (e.g. a pre-rebrand `claude-mpm.md`).
//! Test: `staleness_ok_when_in_sync`, `staleness_warns_on_drift`,
//! `staleness_warns_on_orphan`, `staleness_ok_when_dir_missing`,
//! `staleness_ok_when_file_never_deployed`,
//! `staleness_orphan_exempts_configured_custom_id`.
//!
//! [`check_output_style_legacy_ids`] closes a third gap (issue #3453 part 2):
//! `check_output_style` only ever inspects the single EFFECTIVE layer, by
//! design — but a legacy/unresolvable id left behind in a lower-precedence,
//! currently-*shadowed* layer (e.g. a corrected `settings.json` sitting under
//! a stale `settings.local.json` that DOESN'T currently win) is invisible to
//! it, and is a landmine: tm's config-seed/repair path rewrites `settings.json`
//! but never touches `settings.local.json` (often gitignored personal
//! config), so the moment the winning layer's key is ever removed, the
//! dormant stale id silently becomes effective. This is advisory-only
//! (`Warn`, never `Fail`, and NEVER auto-migrates) — see the function doc for
//! why silently rewriting `.local` files is unsafe.
//! Test: `legacy_ids_warns_on_shadowed_layer`, `legacy_ids_ok_when_all_known`,
//! `legacy_ids_ok_when_none_configured`,
//! `legacy_ids_does_not_double_report_the_effective_layer`.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crate::core::bundle::OUTPUT_STYLES;
use crate::core::claude_config::ClaudeConfigReader;
use crate::core::deploy_validate::{OUTPUT_STYLE_AT_FIRST_LAUNCH, awaits_first_launch};
use crate::core::doctor::{CheckStatus, DoctorCheck};
use crate::core::output_style::{
    ActiveStyle, COMPOSITE_STYLE_SUFFIX, ProjectStyleError, composite_path,
    resolve_style_in_project,
};
use crate::core::output_style_tiers::output_style_tiers;
use crate::core::paths::FrameworkPaths;

/// Result of reading the `outputStyle` key out of one settings file.
///
/// Why: a settings file can be "silent" on `outputStyle` in two equivalent
/// ways — the file does not exist, or it exists but has no such key — and
/// both must fall through to the next scope in the resolution chain the same
/// way. Splitting this from a malformed/unreadable file (which must stop
/// resolution and `Fail` immediately) needs its own type rather than
/// overloading `Option`.
/// What: `Present` carries the configured id; `Silent` means "keep looking".
/// Test: exercised indirectly by every `check_output_style` test below.
enum StyleKey {
    Present(String),
    Silent,
}

/// Read the `outputStyle` key from `path`, distinguishing "absent" (fall
/// through) from "malformed" (stop and report).
///
/// Why: shared by both the project and global read attempts in
/// [`check_output_style`] so the two scopes apply identical parsing and
/// error-reporting rules.
/// What: `Ok(StyleKey::Silent)` when the file is missing or has no
/// `outputStyle` key; `Ok(StyleKey::Present(id))` when it does;
/// `Err(DoctorCheck)` (a ready-to-return `Fail`) when the file exists but is
/// unreadable or not valid JSON.
/// Test: `output_style_fail_on_malformed_json`, `output_style_warn_when_key_absent`.
fn read_style_key(path: &Path) -> Result<StyleKey, DoctorCheck> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(StyleKey::Silent),
        Err(e) => {
            return Err(DoctorCheck::new(
                "output_style",
                CheckStatus::Fail,
                format!("{} unreadable: {e}", path.display()),
            ));
        }
    };

    let value: serde_json::Value = serde_json::from_str(&text).map_err(|e| {
        DoctorCheck::new(
            "output_style",
            CheckStatus::Fail,
            format!("{} is not valid JSON: {e}", path.display()),
        )
    })?;

    match value.get("outputStyle").and_then(|v| v.as_str()) {
        Some(id) => Ok(StyleKey::Present(id.to_string())),
        None => Ok(StyleKey::Silent),
    }
}

/// Build the ordered settings-file layers Claude Code actually consults for
/// one project, highest-precedence first.
///
/// Why: [`check_output_style`], [`resolve_effective_style_id`], and
/// [`check_output_style_legacy_ids`] all need the IDENTICAL precedence chain —
/// duplicating it per caller is exactly how a check drifts from the consumer
/// it's supposed to model (the general lesson of issue #3453). Reuses
/// [`ClaudeConfigReader::paths_for_project_with_home`] (the project/user
/// four-file path model already shared with the `claude-config` analyzer and
/// checkpointer) rather than re-joining `.claude/settings*.json` a second
/// time.
/// What: `project-local > project > user-local > user`, matching Claude
/// Code's real precedence — scope (project outranks user) applied first,
/// then format (`.local.json` outranks the plain file) within each scope; see
/// the module doc for the evidence trail. The two project-scope layers are
/// omitted entirely when `project_dir` is `None` (no project to resolve).
/// Test: `output_style_project_local_overrides_project`,
/// `output_style_user_local_overrides_user`,
/// `output_style_falls_back_to_global_when_project_missing`.
fn resolution_layers(project_dir: Option<&Path>, home: &Path) -> Vec<(PathBuf, &'static str)> {
    let project = project_dir.unwrap_or(home);
    let paths = ClaudeConfigReader::paths_for_project_with_home(project, home);

    let mut layers = Vec::with_capacity(4);
    if project_dir.is_some() {
        layers.push((paths.project_local_settings, "project-local"));
        layers.push((paths.project_settings, "project"));
    }
    layers.push((paths.user_local_settings, "user-local"));
    layers.push((paths.user_settings, "user"));
    layers
}

/// Probe whether the EFFECTIVE `outputStyle` setting resolves to a real,
/// on-disk trusty-mpm style file.
///
/// Why: this is the deterministic, configuration-level check that catches the
/// exact incident condition (an `outputStyle` value that does not exist),
/// which no session-side "please confirm you loaded" instruction can ever
/// catch, because that instruction itself would be part of what failed to
/// load. It must inspect the value Claude Code will ACTUALLY resolve across
/// EVERY layer it consults — including `settings.local.json`, which Claude
/// Code applies ahead of the plain `settings.json` at the same scope — so a
/// stale value there is never masked by a correct value in a
/// lower-precedence layer (issue #1863's original project-vs-user gap;
/// issue #3453's `.local` gap).
/// What: walks [`resolution_layers`] in precedence order, returning at the
/// first layer that sets the key. `Fail`s immediately on an
/// unreadable/malformed settings file at whichever layer it was found in.
/// `Warn` when NO layer configures a value (Claude Code will use its own
/// default, a valid if unconfigured state). Otherwise validates the resolved
/// id against [`OUTPUT_STYLES`] and the deployed file under
/// `<home>/.claude/output-styles/`, reporting `Fail`/`Ok` with the resolved
/// scope (`"project-local"`/`"project"`/`"user-local"`/`"user"`) named in the
/// message.
/// #12488: the record read is the one for `project_dir`, else `home` — the
/// project the `deployment` row validates. No style in any layer and no
/// record is `Ok` with [`OUTPUT_STYLE_AT_FIRST_LAUNCH`] (see
/// [`awaits_first_launch`]); a record without the key still warns, and an
/// unreadable record still fails.
/// Test: `output_style_ok_when_style_resolves`, `output_style_fail_when_id_unknown`,
/// `output_style_warn_when_key_absent`, `output_style_fail_when_file_missing`,
/// `output_style_falls_back_to_global_when_project_silent`,
/// `output_style_project_local_wins_even_when_project_settings_correct`,
/// `output_style_is_informational_before_the_first_launch_12488`,
/// `output_style_warns_when_a_launch_record_carries_no_style_12488`,
/// `no_doctor_row_warns_on_a_never_launched_home_12488`.
pub(crate) fn check_output_style(project_dir: Option<&Path>, home: &Path) -> DoctorCheck {
    // #12077: a launch delivers `outputStyle` on the launch-settings record,
    // whose `--settings` tier outranks every file layer below.
    // #12488: with no project, the home's record, as the `deployment` row reads.
    let record_exists = match record_style(project_dir.unwrap_or(home)) {
        Ok((Some((id, record)), _)) => {
            return evaluate_style(&id, project_dir, home, &record, "launch-settings record");
        }
        Ok((None, exists)) => exists,
        Err(check) => return check,
    };
    let layers = resolution_layers(project_dir, home);

    for (path, scope) in &layers {
        match read_style_key(path) {
            Ok(StyleKey::Present(style_id)) => {
                return evaluate_style(&style_id, project_dir, home, path, scope);
            }
            Ok(StyleKey::Silent) => { /* fall through to the next layer */ }
            Err(check) => return check,
        }
    }

    let checked = layers
        .iter()
        .map(|(p, _)| p.display().to_string())
        .collect::<Vec<_>>()
        .join(", ");
    // #12488: the never-launched state is a note; the first launch writes the
    // style on the record. A record without the key falls through to `Warn`.
    if awaits_first_launch(None, record_exists) {
        return DoctorCheck::new(
            "output_style",
            CheckStatus::Ok,
            format!("{OUTPUT_STYLE_AT_FIRST_LAUNCH} (checked {checked})"),
        );
    }
    DoctorCheck::new(
        "output_style",
        CheckStatus::Warn,
        format!(
            "no outputStyle configured in any resolved scope (checked {checked}) — \
             Claude Code will use its own default"
        ),
    )
}

/// The `outputStyle` on `project`'s launch-settings record, with the record's
/// path (#12077), and whether the record exists (#12488).
///
/// What: the style is `None` when there is no record or it sets no style;
/// `Err`, a ready-to-return `Fail` naming the record, when it cannot be read
/// or parsed, so an unreadable record is never read as "no outputStyle
/// configured" nor as "never launched".
/// Test: `output_style_reads_the_launch_settings_record_12077`,
/// `output_style_fails_on_an_unreadable_launch_settings_record_12077`,
/// `output_style_warns_when_a_launch_record_carries_no_style_12488`.
fn record_style(project: &Path) -> Result<(Option<(String, PathBuf)>, bool), DoctorCheck> {
    use crate::core::session_launch::{launch_keys::OUTPUT_STYLE_KEY, launch_keys_record_path};
    let keys = crate::core::session_launch::read_launch_keys(project)
        .map_err(|e| DoctorCheck::new("output_style", CheckStatus::Fail, e.to_string()))?;
    let exists = keys.is_some();
    let style = keys
        .and_then(|keys| keys.get(OUTPUT_STYLE_KEY)?.as_str().map(str::to_owned))
        .map(|id| (id, launch_keys_record_path(project)));
    Ok((style, exists))
}

/// Validate a resolved `outputStyle` id against the known styles and the
/// deployed style files, naming which scope it was resolved from.
///
/// Why: shared by both the project-scope and global-scope resolution
/// branches in [`check_output_style`] so an unknown id or a missing deployed
/// file is reported identically regardless of which settings file supplied
/// it — only the reported scope/path differs.
/// What: `Fail` when `style_id` matches no [`OUTPUT_STYLES`] entry or no
/// [`output_style_tiers`] entry — the managed `$CLAUDE_CONFIG_DIR` first, then
/// `<home>/.claude` — holds a non-empty copy of its file (#10580); `Ok`,
/// naming the copy found, otherwise. `source` and `source_path` are folded into the message so
/// the operator knows which file the effective value came from.
/// #8533: an id that is not bundled is checked as a project style by
/// [`evaluate_project_style`] before it is reported unknown.
/// Test: `output_style_ok_when_style_resolves`, `output_style_fail_when_id_unknown`,
/// `output_style_fail_when_file_missing`,
/// `output_style_resolves_in_the_managed_config_tier`,
/// `output_style_fail_names_an_absent_managed_dir`,
/// `output_style_ok_for_a_project_style_and_its_composite`,
/// `legacy_output_style_id_is_recognised_by_doctor`.
fn evaluate_style(
    style_id: &str,
    project_dir: Option<&Path>,
    home: &Path,
    source_path: &Path,
    source: &str,
) -> DoctorCheck {
    let known_ids: Vec<&str> = OUTPUT_STYLES.iter().map(|s| s.id).collect();
    let Some(style) = OUTPUT_STYLES.iter().find(|s| s.id == style_id) else {
        if let Some(check) =
            project_dir.and_then(|p| evaluate_project_style(style_id, p, source_path, source))
        {
            return check;
        }
        return DoctorCheck::new(
            "output_style",
            CheckStatus::Fail,
            format!(
                "{source} outputStyle {style_id:?} ({}) is not a known trusty-mpm style \
                 (valid: {}) — run `tm run`/`tm load` to rewrite it correctly",
                source_path.display(),
                known_ids.join(", ")
            ),
        );
    };

    // #10580: a tm-launched session reads the managed `$CLAUDE_CONFIG_DIR` as
    // its user tier, so a style deployed only there is configured; check that
    // tier first, then the operator's `~/.claude`.
    // #11821 P3: under the configured config dir of `home`.
    let managed = crate::core::trusty_tools_config::managed_claude_config_dir_at(
        &crate::core::config_base::config_base_under(home),
    );
    let candidates: Vec<PathBuf> = output_style_tiers(home, Some(&managed))
        .into_iter()
        .rev()
        .map(|tier| tier.styles_dir().join(style.file_name))
        .collect();
    let found = candidates
        .iter()
        .find(|path| std::fs::metadata(path).is_ok_and(|meta| meta.len() > 0));
    // #9755: the pre-D07 Architect style id is ok, flagged deprecated.
    let deprecated = if style_id == crate::core::architect_compat::LEGACY_SUPERVISOR_OUTPUT_STYLE_ID
    {
        " (legacy Architect style id; deprecated by #9755)"
    } else {
        ""
    };
    // #10580: `output_style_tiers` drops an absent managed dir, but the Fail
    // must still name every path searched, so list it, marked absent.
    let managed_candidate = managed.join("output-styles").join(style.file_name);
    let mut searched = candidates
        .iter()
        .map(|p| p.display().to_string())
        .collect::<Vec<_>>();
    if !candidates.contains(&managed_candidate) {
        searched.insert(
            0,
            format!("{} (managed dir absent)", managed_candidate.display()),
        );
    }
    let searched = searched.join(", ");
    match found {
        Some(style_path) => DoctorCheck::new(
            "output_style",
            CheckStatus::Ok,
            format!(
                "{source} outputStyle {style_id:?} ({}) resolves to {}{deprecated}",
                source_path.display(),
                style_path.display()
            ),
        ),
        None => DoctorCheck::new(
            "output_style",
            CheckStatus::Fail,
            // #5866: `tm install` never wrote this file; `--fix` does.
            format!(
                "{source} outputStyle {style_id:?} ({}) is a known id but no non-empty copy \
                 exists (searched {searched}) — run `{}` to redeploy styles",
                source_path.display(),
                crate::core::doctor_repair::OUTPUT_STYLE_REMEDY
            ),
        ),
    }
}

/// Check a non-bundled `outputStyle` id as a project style (#8533).
///
/// Why: a tm launch names a project style's composite (`<id>.tm-floor`) in
/// `outputStyle`, and an operator may name the raw `<id>`. Both are valid
/// project styles, and reporting them as unknown sent operators to fix a
/// working setup.
/// What: strips [`COMPOSITE_STYLE_SUFFIX`] and resolves the rest with
/// [`resolve_style_in_project`]. A project style whose composite file is
/// present and non-empty → `Ok`, naming the style file. Composite missing →
/// `Fail` for a composite id (Claude Code finds no file) and `Warn` for a raw
/// id (a bare `claude` launch loads it without the floor). A symlinked or
/// unreadable style file → `Fail` with that error. `None` when the id names no
/// project style, so the caller reports it unknown.
/// Test: `output_style_ok_for_a_project_style_and_its_composite`,
/// `output_style_project_style_without_composite_is_reported`.
fn evaluate_project_style(
    style_id: &str,
    project_dir: &Path,
    source_path: &Path,
    source: &str,
) -> Option<DoctorCheck> {
    let base = style_id
        .strip_suffix(COMPOSITE_STYLE_SUFFIX)
        .unwrap_or(style_id);
    let check = |status, detail: String| {
        let origin = format!(
            "{source} outputStyle {style_id:?} ({})",
            source_path.display()
        );
        Some(DoctorCheck::new(
            "output_style",
            status,
            format!("{origin} {detail}"),
        ))
    };
    let path = match resolve_style_in_project(project_dir, base) {
        Ok(ActiveStyle::Project { path, .. }) => path,
        Ok(ActiveStyle::Bundled(_)) | Err(ProjectStyleError::Unknown(_)) => return None,
        Err(err) => return check(CheckStatus::Fail, format!("names a project style: {err}")),
    };
    let composite = composite_path(project_dir, base);
    if std::fs::metadata(&composite).is_ok_and(|meta| meta.len() > 0) {
        return check(
            CheckStatus::Ok,
            format!(
                "resolves to project style {} (with the trusty-mpm floor in {})",
                path.display(),
                composite.display()
            ),
        );
    }
    let status = if base == style_id {
        CheckStatus::Warn
    } else {
        CheckStatus::Fail
    };
    check(
        status,
        format!(
            "names project style {}, but its composite with the trusty-mpm floor ({}) is \
             missing or empty — run `tm run`/`tm load` to write it",
            path.display(),
            composite.display()
        ),
    )
}

/// Best-effort resolution of the effective `outputStyle` id, ignoring any
/// error/malformed states — those are already reported by
/// [`check_output_style`] itself. Used only to exempt the currently
/// configured style's file from orphan detection below.
///
/// Why: [`check_output_style_staleness`] must not flag the file backing a
/// deliberately configured custom style id (one that resolves to no
/// [`OUTPUT_STYLES`] entry — already `Fail`ed by [`evaluate_style`], but the
/// operator's own file, not a foreign leftover) as an orphan. Must walk the
/// SAME [`resolution_layers`] precedence [`check_output_style`] does — before
/// issue #3453 this only checked plain `settings.json` at each scope, so a
/// custom id configured only via `settings.local.json` was wrongly treated as
/// an orphan.
/// What: first non-silent layer in [`resolution_layers`] order; any
/// unreadable/malformed/absent file at any layer is skipped (resolves to
/// `None` if no layer sets it) rather than propagating an error, since this
/// helper only narrows an advisory scan.
/// Test: `staleness_orphan_exempts_configured_custom_id`.
fn resolve_effective_style_id(project_dir: Option<&Path>, home: &Path) -> Option<String> {
    // #12077: the record outranks every file layer, as in `check_output_style`.
    if let Some(Ok((Some((id, _)), _))) = project_dir.map(record_style) {
        return Some(id);
    }
    for (path, _) in resolution_layers(project_dir, home) {
        if let Ok(StyleKey::Present(id)) = read_style_key(&path) {
            return Some(id);
        }
    }
    None
}

/// Scan every resolution layer — not just the effective one — for a
/// legacy/unresolvable `outputStyle` id (issue #3453 part 2).
///
/// Why: [`check_output_style`] only ever inspects the single layer that WINS
/// (by design — that's the only value that affects the current session), so
/// a stale id sitting in a currently-*shadowed*, lower-precedence layer is
/// invisible to it. That is precisely how the live incident happened in
/// reverse: tm's config-seed/repair path rewrites `settings.json` but never
/// touches `settings.local.json` (frequently gitignored personal config), so
/// a legacy id left behind in a shadowed layer is a landmine — it silently
/// becomes effective the moment the winning layer's key is ever removed or
/// the winning file is deleted. This probe is Warn-only and NEVER rewrites
/// any file: `settings.local.json` in particular is often gitignored,
/// operator-owned config that may be mid-edit, and even the shared
/// `settings.json` is edited by the operator directly in many projects, so a
/// doctor probe silently mutating it without being asked would violate the
/// "no silent fallbacks/rewrites" rule — naming the exact file and offending
/// value is enough to make the fix (edit or run `tm run`/`tm load`) obvious,
/// mirroring how [`evaluate_style`] already reports the winning-layer case.
/// What: reads the `outputStyle` key out of EVERY layer in
/// [`resolution_layers`] order. The FIRST layer that sets the key is the
/// effective one — already reported by [`check_output_style`], so it is
/// intentionally excluded here to avoid double-reporting the same offender
/// under two check names. Every layer AFTER that (i.e. genuinely shadowed) is
/// checked against [`OUTPUT_STYLES`]; an id matching no entry is an offender,
/// named as `"<scope> <path> = <id>"`. Unreadable/malformed shadowed layers
/// are skipped (best-effort advisory scan, not a second `Fail` source). `Ok`
/// when no shadowed layer carries an unknown id (including when nothing is
/// configured anywhere); `Warn` naming every offender otherwise.
/// Test: `legacy_ids_warns_on_shadowed_layer`, `legacy_ids_ok_when_all_known`,
/// `legacy_ids_ok_when_none_configured`,
/// `legacy_ids_does_not_double_report_the_effective_layer`.
pub(crate) fn check_output_style_legacy_ids(
    project_dir: Option<&Path>,
    home: &Path,
) -> DoctorCheck {
    let known_ids: Vec<&str> = OUTPUT_STYLES.iter().map(|s| s.id).collect();
    let mut seen_effective_layer = false;
    let mut offenders: Vec<String> = Vec::new();

    for (path, scope) in resolution_layers(project_dir, home) {
        let Ok(StyleKey::Present(id)) = read_style_key(&path) else {
            continue;
        };
        if !seen_effective_layer {
            // This is the layer `check_output_style` itself resolves to and
            // already reports on (Fail/Ok) — don't double-report it here.
            seen_effective_layer = true;
            continue;
        }
        if !known_ids.contains(&id.as_str()) {
            offenders.push(format!("{scope} {} = {id:?}", path.display()));
        }
    }

    if offenders.is_empty() {
        return DoctorCheck::new(
            "output_style_legacy_ids",
            CheckStatus::Ok,
            "no legacy/unresolvable outputStyle ids found in any shadowed settings layer",
        );
    }

    DoctorCheck::new(
        "output_style_legacy_ids",
        CheckStatus::Warn,
        format!(
            "legacy/unresolvable outputStyle id(s) found in shadowed (currently non-effective) \
             settings layers ({}) — valid ids: {}; these are dormant until the higher-precedence \
             layer's key is ever removed. The known pre-rebrand id `claude_mpm` has no deployed \
             style and falls back to Claude Code's built-in default if it ever becomes effective \
             — edit or remove the key in the named file(s)",
            offenders.join("; "),
            known_ids.join(", ")
        ),
    )
}

/// Probe deployed output-style files for content drift against the bundled
/// catalog, and flag orphaned files under `output-styles/` (issue #2333).
///
/// Why: [`check_output_style`] only validates that the configured id
/// RESOLVES to a non-empty file — it never compares content, so a stale
/// on-disk copy reports a clean `Ok` even though the deployed text is out of
/// date (the exact gap that let the PR #2328 identity-string fix sit
/// undeployed through an install + daemon restart). A dormant foreign file
/// (e.g. a pre-rebrand `claude-mpm.md`) beside the current styles is also
/// invisible today and is a landmine if `outputStyle` is ever mis-set to it.
/// What: for every [`OUTPUT_STYLES`] entry, byte-compares the deployed
/// `<home>/.claude/output-styles/<file_name>` against the bundled `content`;
/// a mismatch is reported as drifted (a missing file is skipped here — that
/// state is already `Fail`ed by [`check_output_style`], so it is not
/// double-reported as drift). Separately scans `output-styles/` for `.md`
/// files whose name matches no bundled `file_name` and is not
/// `<configured_id>.md` (via [`resolve_effective_style_id`]) — those are
/// orphans, named but NEVER deleted (issue #2333: a foreign file may belong
/// to a separately-installed tool). `Warn` when either set is non-empty,
/// naming what was found and `tm install` as the drift remediation; `Ok`
/// when the directory is fully in sync (including when it does not exist
/// yet — nothing has been deployed there, a state [`check_output_style`]
/// already reports on).
///
/// #7423: it scans EVERY [`output_style_tiers`] entry, not just
/// `<home>/.claude`. A tm-launched session reads the managed
/// `$CLAUDE_CONFIG_DIR` as its `user` tier, so that copy is the one governing
/// the session — and it was the one going unscanned while the home copy was
/// redeployed. Each fragment names its tier, because "trusty-mpm.md drifted" is
/// not actionable when two tiers hold that file.
/// Test: `staleness_ok_when_in_sync`, `staleness_warns_on_drift`,
/// `staleness_warns_on_orphan`, `staleness_ok_when_dir_missing`,
/// `staleness_ok_when_file_never_deployed`,
/// `staleness_orphan_exempts_configured_custom_id`,
/// `staleness_warns_on_managed_config_drift`.
pub(crate) fn check_output_style_staleness(
    project_dir: Option<&Path>,
    home: &Path,
    paths: &FrameworkPaths,
) -> DoctorCheck {
    let known_names: HashSet<&str> = OUTPUT_STYLES.iter().map(|s| s.file_name).collect();
    let exempt_custom = resolve_effective_style_id(project_dir, home).map(|id| format!("{id}.md"));
    let managed = paths.managed_claude_config_dir();

    // #9012: the bundled bodies are runtime content; with none there is no
    // reference, so staleness is unknown, never clean.
    let content = // #9396: read-only; never fetches the content release.
    crate::core::content_source::framework_content_local(project_dir);
    let content = match content {
        Ok(content) => content,
        Err(err) => {
            return DoctorCheck::new(
                "output_style_staleness",
                CheckStatus::Unknown,
                format!("no bundled output styles to compare against: {err}"),
            );
        }
    };
    let mut parts: Vec<String> = Vec::new();
    for tier in output_style_tiers(home, Some(&managed)) {
        let styles_dir = tier.styles_dir();
        // #5866: the drift scan is shared with `core::doctor_repair::repair_output_style`
        // so the file list this reports is exactly the list `tm doctor --fix` acts on.
        // Missing and unreadable files are still filtered out here — a missing file is
        // already `Fail`ed by `check_output_style` and must not be double-reported as
        // drift, and an unreadable one is not evidence of staleness.
        let drifted: Vec<&str> =
            crate::core::output_style_deployer::output_style_drift(&content, &styles_dir)
                .into_iter()
                .filter(|(_, state)| {
                    *state == crate::core::output_style_deployer::StyleDrift::Drifted
                })
                .map(|(file_name, _)| file_name)
                .collect();
        if !drifted.is_empty() {
            // #5866: this named `tm install`, which has no output-style step — the
            // deployed file kept its mtime across a full install run.
            parts.push(format!(
                "{} drifted from bundled content at the {} tier ({}, under {}) — run `{}` to \
                 redeploy",
                drifted.len(),
                tier.label,
                drifted.join(", "),
                styles_dir.display(),
                crate::core::doctor_repair::OUTPUT_STYLE_REMEDY
            ));
        }

        let orphans = orphan_styles(&styles_dir, &known_names, exempt_custom.as_deref());
        if !orphans.is_empty() {
            parts.push(format!(
                "{} unrecognized file(s) present at the {} tier ({}, under {}) — not removed \
                 automatically; confirm they are not referenced by outputStyle before deleting",
                orphans.len(),
                tier.label,
                orphans.join(", "),
                styles_dir.display(),
            ));
        }
    }

    if parts.is_empty() {
        return DoctorCheck::new(
            "output_style_staleness",
            CheckStatus::Ok,
            "deployed output styles match the installed binary's bundled assets at every tier",
        );
    }

    DoctorCheck::new(
        "output_style_staleness",
        CheckStatus::Warn,
        parts.join("; "),
    )
}

/// `.md` files under one styles directory that no bundled style claims.
///
/// Why (#7423): the orphan scan used to be inline and single-tier; lifting it
/// out is what lets every tier be scanned by the same rules rather than by a
/// second copy of them. The rules themselves are unchanged from #2333 — a
/// foreign file is NAMED and never deleted, because it may belong to a
/// separately-installed tool.
/// What: sorted names of `*.md` entries that match no [`OUTPUT_STYLES`]
/// `file_name` and are not `exempt_custom` (the operator's own configured
/// custom style). An unlistable directory yields nothing — absence of evidence,
/// not evidence of an orphan.
/// Test: `staleness_warns_on_orphan`, `staleness_orphan_exempts_configured_custom_id`.
fn orphan_styles(
    styles_dir: &Path,
    known_names: &HashSet<&str>,
    exempt_custom: Option<&str>,
) -> Vec<String> {
    let mut orphans: Vec<String> = Vec::new();
    if let Ok(entries) = std::fs::read_dir(styles_dir) {
        for entry in entries.flatten() {
            let file_name = entry.file_name();
            let Some(name) = file_name.to_str() else {
                continue;
            };
            if !name.ends_with(".md") || known_names.contains(name) {
                continue;
            }
            if exempt_custom == Some(name) {
                continue;
            }
            orphans.push(name.to_string());
        }
    }
    orphans.sort_unstable();
    orphans
}

#[cfg(test)]
#[path = "doctor_output_style_tests.rs"]
mod tests;
