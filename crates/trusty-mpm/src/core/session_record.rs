//! One small per-session fact, written by the statusline and read by another
//! `tm` process (#6972 for the model, #7074 for the transcript path).
//!
//! Why: Claude Code's `statusLine` payload is the only place several session
//! facts ever reach `tm` — the authoritative model id, and the path to the
//! session's own transcript. A separate `tm` process (`tm divert`, `tm
//! commit-trailers`) needs them and shares nothing with the render but the
//! filesystem. #6972 solved that for the model; #7074 needed the identical
//! store for a second fact, and two copies of "write only when it changed,
//! atomically, never failing the render" would drift. This module is the one
//! copy; [`crate::core::session_model`] is a named facade over it.
//!
//! What: `<root>/usage/<kind>/<session_id>` holds one trimmed string.
//! [`record_session_value`] writes it, [`read_session_record`] reads it back.
//!
//! Two properties every caller depends on:
//!
//! - **The write is skipped when nothing changed.** `statusLine` fires on every
//!   render cycle; the value is read and compared first, so a steady session
//!   does one small read per render and no write at all.
//! - **Every failure is silent.** A missing home directory, an unwritable root,
//!   a session id that is not a safe filename — each returns without writing.
//!   Nothing here may cost the status bar a render.
//!
//! Both halves of a transcript record are screened, because both come from the
//! same attacker-influenceable payload: [`is_safe_session_id`] the file NAME,
//! [`contained_transcript_path`] the value (#7250).
//!
//! #7278 widened that second screen past this module's own writer. Every `tm`
//! entry point that opens a `transcript_path` taken from a hook payload — the
//! statusline recorder here, the Stop-hook parking detector, and the pm-guard
//! cost evaluator — routes through [`contained_transcript_path`] /
//! [`contained_transcript_file`], and resolves the boundary it screens against
//! through [`claude_config_dir`]. One screen and one boundary resolver, because
//! a second copy of either is what drifts.
//!
//! Test: the inline suite in `session_record_tests.rs` —
//! `a_recorded_value_reads_back`, `rejects_a_path_traversal_session_id`,
//! `an_unchanged_value_leaves_the_file_untouched`,
//! `a_blank_value_is_never_recorded`, `two_kinds_do_not_collide`,
//! `rejects_a_transcript_path_outside_the_config_dir`,
//! `rejects_a_traversing_transcript_path`,
//! `rejects_a_symlink_under_the_config_dir_aimed_outside_it`,
//! `accepts_a_transcript_path_under_the_config_dir`,
//! `the_containment_screen_never_leans_on_frameworkpaths_default`,
//! `session_record_ids_lists_written_ids`,
//! `session_record_ids_of_a_missing_kind_is_empty`.

use std::path::{Component, Path, PathBuf};

/// Record kind holding the session's harness model id (#6972).
pub const KIND_MODEL: &str = "session-model";

/// Record kind holding the path to the session's Claude Code transcript
/// (#7074).
///
/// Why: the transcript is the only source of a session's output-token count —
/// the `statusLine` payload carries a dollar cost and a context-window size,
/// never tokens out — and `tm commit-trailers` runs in a different process from
/// the render that learns the path.
/// Test: `two_kinds_do_not_collide`.
pub const KIND_TRANSCRIPT: &str = "session-transcript";

/// Record kind holding the session's turn-1 startup-context reading (#7424).
///
/// Why: the startup figure is measured once, at the render that first sees an
/// assistant turn, and read back much later by `tm session ls` and `tm doctor`
/// in other processes — the same shape as the two kinds above, so it uses the
/// same store rather than a fourth one. It sits under `usage/` beside the
/// savings ledger the `💸` segment folds, because "what this session spent
/// before it started" and "what the harness avoided spending" are read
/// together.
/// What: the value is one JSON object — see
/// [`crate::core::startup_context::StartupContextRecord`] — rather than the
/// bare scalar the other two kinds hold, because a reading is only usable
/// alongside the project it belongs to and the time it was taken.
/// Test: `two_kinds_do_not_collide`, and the startup-context suite in
/// `startup_context_tests.rs`.
pub const KIND_STARTUP_CONTEXT: &str = "session-startup-context";

/// Record kind holding the session's latest context-window and plan figures
/// (#8394).
///
/// Why: same shape as the kinds above — written by the statusline, read by the
/// daemon and supervisor in other processes. The value is one JSON
/// [`crate::core::context_usage::ContextUsage`]; unlike the other kinds it is
/// rewritten on every tick, because its `updated_at` is what marks it stale.
/// Test: the store suite in `context_usage_tests.rs`.
pub const KIND_CONTEXT_USAGE: &str = "session-context-usage";

/// Is `session_id` a safe single path segment?
///
/// Why: `session_id` arrives from Claude Code's stdin JSON, so it is
/// attacker-influenceable; an unchecked value would let `../../.bashrc` name
/// the file this module writes.
/// What: non-empty, and only `[A-Za-z0-9_-]`.
/// Test: `rejects_a_path_traversal_session_id`.
fn is_safe_session_id(session_id: &str) -> bool {
    !session_id.is_empty()
        && session_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// Screen a payload's `transcript_path`, returning the file it may record.
///
/// Why (#7250): `transcript_path` reaches `tm` from Claude Code's `statusLine`
/// stdin JSON on the same footing as `session_id`, which [`is_safe_session_id`]
/// already screens — and a LATER `tm` process opens whatever this store holds.
/// Unscreened, a crafted payload aims that read at any file on the machine.
/// What: the path must be absolute, carry no `..` component, and canonicalize
/// under the canonicalized `claude_config_dir`, the directory Claude Code writes
/// transcripts beneath (`<config>/projects/<slug>/<session_id>.jsonl`).
/// Canonicalization rather than lexical resolution, on BOTH sides: the
/// transcript exists by the time a render reports its path, and resolving
/// symlinks is what stops a link planted under the config directory from
/// aiming the read outside it. A path that cannot be canonicalized is rejected,
/// which costs nothing — `statusLine` fires again seconds later and records it
/// then. The returned path is the CANONICAL one, so the reader opens the file
/// that was checked rather than re-resolving the payload's spelling.
/// Test: `rejects_a_transcript_path_outside_the_config_dir`,
/// `rejects_a_traversing_transcript_path`,
/// `rejects_a_symlink_under_the_config_dir_aimed_outside_it`,
/// `accepts_a_transcript_path_under_the_config_dir`.
pub fn contained_transcript_path(
    claude_config_dir: &Path,
    transcript_path: &str,
) -> Option<PathBuf> {
    let raw = transcript_path.trim();
    if raw.is_empty() {
        return None;
    }
    contained_transcript_file(claude_config_dir, Path::new(raw))
}

/// [`contained_transcript_path`] for a candidate already held as a [`Path`].
///
/// Why (#7278): the pm-guard cost evaluator DERIVES a subagent transcript path
/// (`<dir>/<parent-stem>/subagents/agent-<id>.jsonl`) rather than reading one
/// field verbatim, so it holds a `PathBuf` and not a `&str`. Round-tripping
/// that through `to_str()` would drop a non-UTF-8 path on the floor at the
/// screen instead of at the read — a silently different answer — and a second
/// copy of the containment rule to avoid the round trip is exactly what the
/// common-entry-point rule forbids. This is the one implementation; the `&str`
/// entry point above trims and delegates here.
/// What: the checks [`contained_transcript_path`] documents — absolute, no
/// `..` component, canonicalizes under the canonicalized `claude_config_dir` —
/// returning the CANONICAL path so the caller opens the file that was checked.
/// Test: `rejects_a_transcript_path_outside_the_config_dir`,
/// `rejects_a_traversing_transcript_path`,
/// `rejects_a_symlink_under_the_config_dir_aimed_outside_it`,
/// `accepts_a_transcript_path_under_the_config_dir`,
/// `screens_a_path_valued_candidate_the_same_way`.
pub fn contained_transcript_file(claude_config_dir: &Path, candidate: &Path) -> Option<PathBuf> {
    if !candidate.is_absolute() || candidate.components().any(|c| c == Component::ParentDir) {
        tracing::debug!(
            path = %candidate.display(),
            "transcript_path is relative or traverses; refused"
        );
        return None;
    }
    let Ok(root) = claude_config_dir.canonicalize() else {
        tracing::debug!(
            dir = %claude_config_dir.display(),
            "Claude config directory does not resolve; transcript_path refused"
        );
        return None;
    };
    let Ok(canonical) = candidate.canonicalize() else {
        tracing::debug!(
            path = %candidate.display(),
            "transcript_path does not resolve; refused"
        );
        return None;
    };
    if !canonical.starts_with(&root) {
        tracing::debug!(
            path = %canonical.display(),
            dir = %root.display(),
            "transcript_path resolves outside the Claude config directory; refused"
        );
        return None;
    }
    Some(canonical)
}

/// The Claude config directory a payload's `transcript_path` must sit under.
///
/// Why (#7250, widened #7278): the boundary every containment screen in this
/// module compares against. `CLAUDE_CONFIG_DIR` relocates it for every
/// daemon-managed `tm` session, so a resolver that only knew `~/.claude` would
/// refuse every legitimate managed transcript. Three call sites need this
/// answer — the statusline recorder, the Stop-hook parking detector, and the
/// pm-guard cost evaluator — and three copies of the fallback chain would
/// drift apart; this is the one copy.
///
/// Why not [`FrameworkPaths::default`](crate::core::paths::FrameworkPaths::default)
/// (#7290): with no home directory it resolves against `"."`, which
/// canonicalizes to the process's working directory, so containment would
/// silently re-scope to whatever `<cwd>/.claude` happens to be instead of
/// refusing. A boundary that moves with the caller's cwd is not a boundary.
/// [`FrameworkPaths::under`](crate::core::paths::FrameworkPaths::under) over an
/// explicit `dirs::home_dir()?` is what makes "no home" a `None` the caller
/// must handle.
/// What: `CLAUDE_CONFIG_DIR` when set and non-blank, else `~/.claude` from
/// [`default_claude_config_dir_under`] over `dirs::home_dir()?`. `None` when
/// neither resolves, and every caller then refuses the path outright. A
/// `~/.claude` that does not exist refuses every path too, because the screen
/// cannot canonicalize it — both are what make the screen fail closed.
/// Test: `the_containment_screen_never_leans_on_frameworkpaths_default` pins
/// the #7290 rule; `the_default_boundary_is_dot_claude_under_home` pins the
/// fallback shape; `rejects_every_transcript_path_when_the_config_dir_does_not_exist`
/// the missing-boundary arm. Both branches run end to end in
/// `tm_hook_idle_parking`: `hook_refuses_a_transcript_outside_the_config_dir`
/// points `CLAUDE_CONFIG_DIR` at a fixture, and
/// `hook_refuses_a_transcript_under_home_outside_dot_claude_when_config_dir_is_unset`
/// leaves it unset — on the child, never this process's environment.
pub fn claude_config_dir() -> Option<PathBuf> {
    match claude_config_dir_override() {
        Some(dir) => Some(dir),
        None => Some(default_claude_config_dir_under(&dirs::home_dir()?)),
    }
}

/// `~/.claude` under an explicit home — the boundary when `CLAUDE_CONFIG_DIR`
/// is unset.
///
/// Why (#9847): `claude_home_dir()` is the BASE that holds `.claude`, i.e.
/// `$HOME` itself, so using it bare made every file under `$HOME` pass the
/// containment screen. Taking `&Path` (not `Option`) keeps the no-home case in
/// [`claude_config_dir`], where it is a `None`.
/// What: `FrameworkPaths::under(home).claude_home_dir().join(".claude")`.
/// Test: `the_default_boundary_is_dot_claude_under_home`.
pub fn default_claude_config_dir_under(home: &Path) -> PathBuf {
    // #9847: claude_home_dir() is the base ($HOME), not ~/.claude.
    crate::core::paths::FrameworkPaths::under(home)
        .claude_home_dir()
        .join(".claude")
}

/// `CLAUDE_CONFIG_DIR` when set and non-blank, else `None`.
///
/// Why (#9156): `tm doctor`'s `deployment` and `auto_memory` rows read the
/// user tier from this dir when it is set, and keep their own `~/.claude`
/// fallback when it is not. [`claude_config_dir`] folds the two together, so
/// they need the env half alone.
/// What: the env branch of [`claude_config_dir`]; no fallback.
/// Test: `deployment_check_reads_settings_from_claude_config_dir`,
/// `auto_memory_reads_the_user_tier_from_claude_config_dir`.
pub fn claude_config_dir_override() -> Option<PathBuf> {
    std::env::var_os("CLAUDE_CONFIG_DIR")
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
}

/// The record's path under an explicit framework root.
///
/// Why: taking the root as an argument is what keeps the statusline writer and
/// every reader on the SAME root — each resolves `--root` / `TRUSTY_MPM_ROOT`
/// at its own call site and passes the result in, exactly as the savings ledger
/// beside it does.
/// What: `<root>/usage/<kind>/<session_id>`; `None` when the id is not a safe
/// file name.
/// Test: `a_recorded_value_reads_back`, `rejects_a_path_traversal_session_id`.
pub fn session_record_path_in(root: &Path, kind: &str, session_id: &str) -> Option<PathBuf> {
    is_safe_session_id(session_id).then(|| session_record_dir_in(root, kind).join(session_id))
}

/// The directory every record of `kind` is written into.
///
/// Why (#7424): a reader that wants EVERY session's record — the doctor
/// startup-context sample — needs the directory, and rebuilding
/// `<root>/usage/<kind>` at that call site would be a second spelling of the
/// layout this module owns.
/// What: `<root>/usage/<kind>`.
/// Test: `a_recorded_value_reads_back`, `session_record_ids_lists_written_ids`.
pub fn session_record_dir_in(root: &Path, kind: &str) -> PathBuf {
    root.join("usage").join(kind)
}

/// Every session id that has a record of `kind`.
///
/// Why (#7424): the doctor check samples recent sessions, and there is no
/// index — the ids ARE the file names. Screening each with
/// [`is_safe_session_id`] on the way out means a stray file dropped into the
/// directory by hand cannot become a session id a later read joins onto a path.
/// What: the directory's entries, unsorted, filtered to safe ids. An absent or
/// unreadable directory yields an empty vector, never an error — every reader
/// of this store fails soft.
/// Test: `session_record_ids_lists_written_ids`,
/// `session_record_ids_of_a_missing_kind_is_empty`.
pub fn session_record_ids(root: &Path, kind: &str) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(session_record_dir_in(root, kind)) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|entry| entry.file_name().to_str().map(str::to_owned))
        .filter(|name| is_safe_session_id(name))
        .collect()
}

/// Read the value recorded for `session_id` under `kind`.
///
/// What: the file's trimmed contents; `None` when the id is unsafe, the file is
/// absent or unreadable, or it holds only whitespace.
/// Test: `a_recorded_value_reads_back`, `reading_an_absent_record_is_none`.
pub fn read_session_record(root: &Path, kind: &str, session_id: &str) -> Option<String> {
    try_read_session_record(root, kind, session_id)
        .ok()
        .flatten()
}

/// [`read_session_record`] that tells an unreadable record from an absent one.
///
/// Why (#13629): a caller that must not guess refuses when a record exists and
/// cannot be read.
/// What: `Ok(None)` when the id is unsafe, the file is absent, or it holds only
/// whitespace; any other read failure is `Err`.
/// Test: `an_unreadable_record_is_an_error_and_an_absent_one_is_not`.
pub fn try_read_session_record(
    root: &Path,
    kind: &str,
    session_id: &str,
) -> std::io::Result<Option<String>> {
    let Some(path) = session_record_path_in(root, kind, session_id) else {
        return Ok(None);
    };
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err),
    };
    let trimmed = text.trim();
    Ok((!trimmed.is_empty()).then(|| trimmed.to_string()))
}

/// Remember `value` for `session_id`, writing only when it changed.
///
/// Why/What: see the module doc. No-ops on a blank value, an unsafe session id,
/// or an unchanged value; otherwise creates `<root>/usage/<kind>/` and writes
/// through a temp file renamed into place, so a reader sees either the old
/// value or the new one and never a truncated file. Every error is discarded.
/// Test: `a_recorded_value_reads_back`,
/// `an_unchanged_value_leaves_the_file_untouched`,
/// `a_blank_value_is_never_recorded`.
pub fn record_session_value(root: &Path, kind: &str, session_id: &str, value: &str) {
    use std::io::Write as _;

    let value = value.trim();
    if value.is_empty() {
        return;
    }
    let Some(path) = session_record_path_in(root, kind, session_id) else {
        return;
    };
    crate::core::home_write_fence::check(&path); // #8545
    if read_session_record(root, kind, session_id).as_deref() == Some(value) {
        return;
    }
    let _ = (|| -> Option<()> {
        let dir = path.parent()?;
        std::fs::create_dir_all(dir).ok()?;
        let mut tmp = tempfile::NamedTempFile::new_in(dir).ok()?;
        tmp.write_all(value.as_bytes()).ok()?;
        // On failure `PersistError::Drop` removes the temp file.
        let _ = tmp.persist(&path);
        Some(())
    })();
}

#[cfg(test)]
#[path = "session_record_tests.rs"]
mod tests;
