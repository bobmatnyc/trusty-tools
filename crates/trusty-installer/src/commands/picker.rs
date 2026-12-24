//! Interactive numbered-list component picker for `tctl install`.
//!
//! Why: When the user runs `tctl install` with no arguments in a TTY, presenting
//! a numbered menu lets them opt into a subset of the stable set rather than
//! blindly installing everything. The confirmation-first design (Phase 4,
//! SPEC-INSTALLER-01) keeps the default safe while making selective installs
//! discoverable without needing to know crate names in advance.
//!
//! What: Renders a numbered table of selectable components (index, crate name,
//! short description) to stderr, reads a line from stdin, and returns the chosen
//! [`crate::commands::stable_set::StableMember`] slice. The parsing logic
//! [`parse_selection`] is pure and unit-testable without touching stdin.
//!
//! Test: `tests` exercises `parse_selection` for all input variants (numeric
//! indices, `all`, `none`/empty, out-of-range, non-numeric, whitespace). The
//! interactive I/O surface (`prompt_picker`) is side-effect-only and validated
//! manually.

use crate::commands::dependency_graph::describe_added;
use crate::commands::stable_set::{select_members_transitive, stable_set, StableMember};

/// A short human-readable description for each stable-set member.
///
/// Why: The picker table needs a "what does this do?" column so the operator can
/// make an informed choice without looking up documentation. The descriptions are
/// static and co-located with the picker so they evolve together with the set.
///
/// What: Returns the description string for `crate_name`, falling back to
/// `"trusty-* component"` when no entry is found (forward-compat for future
/// members).
///
/// Test: `tests::description_for_known_and_unknown`.
pub fn member_description(crate_name: &str) -> &'static str {
    match crate_name {
        "trusty-search" => "hybrid semantic+lexical code-search daemon + MCP server",
        "trusty-memory" => "persistent memory palace MCP server",
        "trusty-analyze" => "code quality and complexity analysis daemon",
        "trusty-review" => "automated code-review MCP server",
        "tga" => "git analytics CLI (blame, churn, contributor heatmaps)",
        "trusty-events" => "event bus daemon the trusty-* tools publish to",
        "trusty-console" => "web console proxying the trusty-* daemon suite",
        // #12265
        "trusty-architect" => "the Architect's job scheduler and Intent Ledger tools",
        // #12262: the summarizer CLI joined the stable set.
        "trusty-summarizer" => "file summaries, outlines and line-range reads for agents",
        // #13675: the browser broker + MCP server joined the stable set.
        "trusty-browser" => "lets local agents drive your own Chrome through paired grants",
        "trusty-mpm" => "multi-session process manager and agent orchestrator",
        "trusty-installer" => "the tctl control plane itself (installs/upgrades the stack)",
        _ => "trusty-* component",
    }
}

/// Parse a selection string into zero-based component indices.
///
/// Why: Separating parsing from I/O makes the selection logic fully unit-testable
/// without spawning a real terminal, enabling exhaustive edge-case coverage before
/// the function is wired into interactive flow.
///
/// What: Accepts `"all"` (returns `0..n`), `"none"` or empty string (returns
/// `[]`), or a comma-and/or-whitespace-separated list of 1-based integers (e.g.
/// `"1, 3"` → `[0, 2]`). Returns an error string describing the first problem on
/// invalid input (non-numeric token, index out of range 1..=n).
///
/// The returned indices are **0-based** (ready to index into the components
/// slice) and deduplicated, preserving the order of first appearance.
///
/// Test: `tests::parse_*` covers all variants.
pub fn parse_selection(input: &str, n: usize) -> Result<Vec<usize>, String> {
    let trimmed = input.trim();

    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("none") {
        return Ok(Vec::new());
    }

    if trimmed.eq_ignore_ascii_case("all") {
        return Ok((0..n).collect());
    }

    // Split on commas and/or whitespace.
    let tokens: Vec<&str> = trimmed
        .split(|c: char| c == ',' || c.is_ascii_whitespace())
        .filter(|t| !t.is_empty())
        .collect();

    let mut indices = Vec::with_capacity(tokens.len());
    for token in &tokens {
        let one_based: usize = token
            .parse::<usize>()
            .map_err(|_| format!("not a number: {token:?}"))?;
        if one_based == 0 || one_based > n {
            return Err(format!(
                "index {one_based} is out of range (valid: 1..={n})"
            ));
        }
        let zero_based = one_based - 1;
        if !indices.contains(&zero_based) {
            indices.push(zero_based);
        }
    }

    Ok(indices)
}

/// [`parse_selection`] over the menu's own rows, where `all` skips an
/// on-request member (#13770).
///
/// Why: `all` installed trusty-review, which `tctl` now installs only when it
/// is asked for by name or by its own number.
/// What: `all` returns the index of every member that is not
/// [`StableMember::is_opt_in`]; every other input is [`parse_selection`] over
/// `components.len()`, so a picked number still selects an opt-in member.
/// Test: `tests::all_leaves_out_an_on_request_member_13770`.
pub fn parse_menu_selection(
    input: &str,
    components: &[StableMember],
) -> Result<Vec<usize>, String> {
    if input.trim().eq_ignore_ascii_case("all") {
        return Ok((0..components.len())
            .filter(|&i| !components[i].is_opt_in())
            .collect());
    }
    parse_selection(input, components.len())
}

/// One menu row: `  [N]  <crate_name>  —  <desc>`, with `(on request)` after
/// the description of an opt-in member (#13770).
///
/// Why: the operator must see why `all` leaves that row out.
/// What: the row [`print_menu`] prints for `m` at zero-based index `i`.
/// Test: `tests::menu_labels_review_on_request_13770`.
pub fn menu_row(i: usize, m: &StableMember) -> String {
    let desc = member_description(&m.crate_name);
    let label = if m.is_opt_in() { " (on request)" } else { "" };
    format!("  [{:>2}]  {:<20}  —  {desc}{label}", i + 1, m.crate_name)
}

/// Display the picker menu and return the chosen components.
///
/// Why: The interactive entry point: renders the numbered table to stderr (so
/// stdout stays clean for data), reads one line from stdin, and re-prompts once
/// on invalid input before aborting. Callers must have confirmed that
/// `progress_ui::is_tty()` is true before calling this.
///
/// What: Prints a numbered list of `components` (index, crate name, description)
/// and a selection prompt. Accepts `all`, `none`/empty, or comma/space-separated
/// 1-based indices. On invalid input: re-prompts once with an error note, then
/// returns an error if the second attempt also fails. On success, expands the
/// chosen components over the runtime dependency graph (#2036) — auto-selecting
/// (and announcing to stderr) any member required by a chosen one that the
/// operator didn't pick themselves — and returns the resulting
/// [`StableMember`] list in stable-set order. An empty choice (`none`/empty
/// input) is returned as-is (never expanded to "everything").
///
/// Test: Side-effect-only (stderr + stdin); `parse_selection` and the
/// dependency expansion (`dependency_graph::tests`) are unit-tested.
pub fn prompt_picker(components: &[StableMember]) -> anyhow::Result<Vec<StableMember>> {
    use std::io::Write;

    print_menu(components);

    let first = read_line()?;
    let chosen = match parse_menu_selection(&first, components) {
        Ok(indices) => indices.into_iter().map(|i| components[i].clone()).collect(),
        Err(e) => {
            // Re-prompt once with the error note.
            eprintln!("  (invalid: {e} — try again or type 'all'/'none')");
            eprint!("  Selection: ");
            let _ = std::io::stderr().flush();
            let second = read_line()?;
            let indices = parse_menu_selection(&second, components).map_err(|e2| {
                anyhow::anyhow!("invalid selection: {e2} (aborting — re-run tctl install)")
            })?;
            indices.into_iter().map(|i| components[i].clone()).collect()
        }
    };
    Ok(expand_with_dependencies(chosen))
}

/// The members the picker offers, in install order.
///
/// Why (#10130): `tctl install` refuses an internal member with exit 3, so
/// offering one in the menu would hand the operator a choice that fails.
/// What: [`stable_set`] without its [`StableMember::internal`] members.
/// Test: `tests::picker_hides_internal_members`.
pub fn pickable_members() -> Vec<StableMember> {
    stable_set().into_iter().filter(|m| !m.internal).collect()
}

/// Expand a picker choice to include its runtime dependencies (#2036).
///
/// Why: A picker that lets the operator select `trusty-mpm` alone but not its
/// runtime deps would recreate the exact gap #2036 fixes for the non-picker
/// (`tctl install <names>`) path. Separated from `prompt_picker` so the
/// dependency-expansion logic is reachable without stdin/stderr in tests.
///
/// What: An empty `chosen` is returned unchanged (no picker selection means
/// "install nothing", not "install everything"). Otherwise resolves `chosen`'s
/// crate names through [`select_members_transitive`] (against the full
/// [`crate::commands::stable_set::stable_set`], independent of what subset
/// `components` showed), prints one "adding …" line per distinct requester
/// group via [`describe_added`], and returns the expanded, topologically
/// ordered member list.
///
/// Test: `tests::expand_with_dependencies_pulls_in_mpm_deps`,
/// `tests::expand_with_dependencies_noop_for_empty`.
fn expand_with_dependencies(chosen: Vec<StableMember>) -> Vec<StableMember> {
    if chosen.is_empty() {
        return chosen;
    }
    let names: Vec<String> = chosen.iter().map(|m| m.crate_name.clone()).collect();
    let resolved = select_members_transitive(&names);
    for line in describe_added(&resolved.added) {
        eprintln!("  {line}");
    }
    resolved.members
}

/// The names `tctl install` re-resolves from a picker selection.
///
/// Why: `install::run` hands the picker's expanded list back to
/// [`select_members_transitive`] as names, so this list decides which members
/// the resolver treats as explicitly asked for.
/// What: the crate name of every member in `chosen` except a SOFT one.
/// #10042: a soft member (a producer's bus) was added by the resolver, not
/// picked; passing it back by name made it explicit and `soft: false`, so a
/// failed bus gated an optional producer's run. Left out, the resolver adds it
/// again, softly. A bus the operator picked is `soft: false` and stays.
/// #10130: the bus is now internal, so the resolver drops it instead; a
/// round trip must still never name it, or the re-resolution exits 3.
/// Test: `install::tests::the_picker_round_trip_never_names_the_internal_bus`,
/// `install::tests::the_picker_round_trip_keeps_a_soft_member_soft`.
pub fn override_names(chosen: &[StableMember]) -> Vec<String> {
    chosen
        .iter()
        .filter(|m| !m.soft)
        .map(|m| m.crate_name.clone())
        .collect()
}

/// Print the numbered component menu to stderr.
///
/// Why: Separated from the readline loop so the table format can be reviewed and
/// adjusted without touching the I/O control flow.
///
/// What: Emits a header, one [`menu_row`] per component, and a prompt line to
/// stderr.
///
/// Test: Side-effect-only; the row text is `tests::menu_labels_review_on_request_13770`.
fn print_menu(components: &[StableMember]) {
    eprintln!();
    eprintln!("  Select components to install:");
    eprintln!("  ─────────────────────────────────────────────────────────────────────");
    for (i, m) in components.iter().enumerate() {
        eprintln!("{}", menu_row(i, m));
    }
    eprintln!("  ─────────────────────────────────────────────────────────────────────");
    // #13770: `all` skips the rows marked "(on request)".
    eprintln!(
        "  Enter numbers (e.g. 1,3), 'all' (skips on-request rows), or 'none'/empty to skip."
    );
    eprint!("  Selection: ");
    let _ = std::io::Write::flush(&mut std::io::stderr());
}

/// Read one line from stdin, trimming the trailing newline.
///
/// Why: Centralises the stdin read so `prompt_picker` is not littered with
/// identical `BufRead` boilerplate.
///
/// What: Returns the trimmed line, or an `anyhow::Error` on I/O failure.
///
/// Test: Side-effect-only.
fn read_line() -> anyhow::Result<String> {
    let mut line = String::new();
    std::io::stdin()
        .read_line(&mut line)
        .map_err(|e| anyhow::anyhow!("failed to read selection: {e}"))?;
    Ok(line.trim_end_matches(['\n', '\r']).to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    // ── parse_selection ──────────────────────────────────────────────────────

    /// Why: `"all"` is the quick-select shortcut; it must return every index.
    /// What: Asserts `parse_selection("all", 4)` returns `[0, 1, 2, 3]`.
    /// Test: This is the test.
    #[test]
    fn parse_all_returns_every_index() {
        assert_eq!(parse_selection("all", 4).unwrap(), vec![0, 1, 2, 3]);
    }

    /// Why: Case-insensitivity avoids frustrating rejections for `ALL` / `All`.
    /// What: Asserts `"ALL"` and `"All"` both succeed.
    /// Test: This is the test.
    #[test]
    fn parse_all_case_insensitive() {
        assert_eq!(parse_selection("ALL", 3).unwrap(), vec![0, 1, 2]);
        assert_eq!(parse_selection("All", 3).unwrap(), vec![0, 1, 2]);
    }

    /// Why: `"none"` and empty string both mean "install nothing" — an opt-out.
    /// What: Asserts both return an empty index list.
    /// Test: This is the test.
    #[test]
    fn parse_none_and_empty_return_empty() {
        assert!(parse_selection("none", 4).unwrap().is_empty());
        assert!(parse_selection("", 4).unwrap().is_empty());
        assert!(parse_selection("   ", 4).unwrap().is_empty());
        assert!(parse_selection("NONE", 4).unwrap().is_empty());
    }

    /// Why: The picker displays 1-based indices; the function must convert to 0-based.
    /// What: `"1,3"` on n=4 returns `[0, 2]`.
    /// Test: This is the test.
    #[test]
    fn parse_comma_separated_indices_converts_to_zero_based() {
        assert_eq!(parse_selection("1,3", 4).unwrap(), vec![0, 2]);
    }

    /// Why: Space-separated input is a natural alternative to comma-separated.
    /// What: `"2 4"` on n=4 returns `[1, 3]`.
    /// Test: This is the test.
    #[test]
    fn parse_space_separated_indices() {
        assert_eq!(parse_selection("2 4", 4).unwrap(), vec![1, 3]);
    }

    /// Why: Mixed comma+space is a common real-world input form.
    /// What: `"1, 3"` (comma then space) on n=4 returns `[0, 2]`.
    /// Test: This is the test.
    #[test]
    fn parse_mixed_separator() {
        assert_eq!(parse_selection("1, 3", 4).unwrap(), vec![0, 2]);
    }

    /// Why: Duplicate indices from the user should not install a member twice.
    /// What: `"1,1,2"` on n=3 deduplicates to `[0, 1]`.
    /// Test: This is the test.
    #[test]
    fn parse_deduplicates_indices() {
        assert_eq!(parse_selection("1,1,2", 3).unwrap(), vec![0, 1]);
    }

    /// Why: A non-numeric token must produce a clear error, not a panic.
    /// What: `"foo"` returns `Err` containing "not a number".
    /// Test: This is the test.
    #[test]
    fn parse_non_numeric_is_error() {
        let err = parse_selection("foo", 4).unwrap_err();
        assert!(err.contains("not a number"), "got: {err}");
    }

    /// Why: Index 0 is invalid (menu is 1-based); it must be rejected.
    /// What: `"0"` on n=4 returns an out-of-range error.
    /// Test: This is the test.
    #[test]
    fn parse_zero_index_is_out_of_range() {
        let err = parse_selection("0", 4).unwrap_err();
        assert!(err.contains("out of range"), "got: {err}");
    }

    /// Why: An index exceeding n must be rejected with a clear message.
    /// What: `"5"` on n=4 returns an out-of-range error.
    /// Test: This is the test.
    #[test]
    fn parse_index_exceeding_n_is_error() {
        let err = parse_selection("5", 4).unwrap_err();
        assert!(err.contains("out of range"), "got: {err}");
    }

    /// Why: Surrounding whitespace should not cause parse failures.
    /// What: `"  1 , 2  "` on n=4 returns `[0, 1]`.
    /// Test: This is the test.
    #[test]
    fn parse_tolerates_surrounding_whitespace() {
        assert_eq!(parse_selection("  1 , 2  ", 4).unwrap(), vec![0, 1]);
    }

    // ── index → crate name resolution ────────────────────────────────────────

    /// Why: The caller resolves indices back to StableMember via slice indexing;
    /// confirm the round-trip yields the expected crate names.
    /// What: Selects indices [0, 2] from the real stable_set, asserts names.
    /// Test: This is the test.
    #[test]
    fn indices_resolve_to_correct_crate_names() {
        let components = stable_set();
        let indices = parse_selection("1,3", components.len()).unwrap();
        let names: Vec<&str> = indices
            .iter()
            .map(|&i| components[i].crate_name.as_str())
            .collect();
        assert_eq!(names, vec!["trusty-search", "trusty-analyze"]);
    }

    // ── member_description ───────────────────────────────────────────────────

    /// Why: Every member of the stable set must have a non-fallback description.
    /// What: Asserts none of the known crate names return the fallback string.
    /// Test: This is the test.
    #[test]
    fn description_for_known_and_unknown() {
        for m in stable_set() {
            let d = member_description(&m.crate_name);
            assert_ne!(
                d, "trusty-* component",
                "{} has no custom description",
                m.crate_name
            );
        }
        // Unknown name gets the fallback.
        assert_eq!(
            member_description("nonexistent-crate"),
            "trusty-* component"
        );
    }

    // ── expand_with_dependencies (#2036) ─────────────────────────────────────

    /// Why: Picking trusty-mpm alone in the picker must pull in its runtime
    /// deps, same as the non-interactive `tctl install trusty-mpm` path.
    /// What: Chooses only the trusty-mpm `StableMember`; asserts the expanded
    /// result also contains trusty-memory and trusty-search, in stable-set order,
    /// and not the internal bus it softly uses (#10130).
    /// Test: This is the test.
    #[test]
    fn expand_with_dependencies_pulls_in_mpm_deps() {
        let mpm = stable_set()
            .into_iter()
            .find(|m| m.crate_name == "trusty-mpm")
            .expect("trusty-mpm in stable set");
        let expanded = expand_with_dependencies(vec![mpm]);
        let names: Vec<String> = expanded.into_iter().map(|m| m.crate_name).collect();
        assert_eq!(names, vec!["trusty-search", "trusty-memory", "trusty-mpm"]);
    }

    /// Why (#10130): picking an internal member would hand `tctl install` a
    /// name it refuses with exit 3.
    /// What: the menu is the stable set minus trusty-events, in order, and
    /// every other member is still offered.
    /// Test: This is the test.
    #[test]
    fn picker_hides_internal_members() {
        let offered: Vec<String> = pickable_members()
            .into_iter()
            .map(|m| m.crate_name)
            .collect();
        let expected: Vec<String> = stable_set()
            .into_iter()
            .map(|m| m.crate_name)
            .filter(|c| c != "trusty-events")
            .collect();
        assert_eq!(offered, expected);
    }

    /// Why (#13770): the picker must offer trusty-review, mark it on request,
    /// and mark nothing else.
    /// What: the offered rows hold trusty-review; its row ends in
    /// `(on request)` and no other row carries the label.
    /// Test: This is the test.
    #[test]
    fn menu_labels_review_on_request_13770() {
        let offered = pickable_members();
        let rows: Vec<(String, String)> = offered
            .iter()
            .enumerate()
            .map(|(i, m)| (m.crate_name.clone(), menu_row(i, m)))
            .collect();
        let review = rows
            .iter()
            .find(|(name, _)| name == "trusty-review")
            .expect("the picker offers trusty-review");
        assert!(review.1.ends_with("(on request)"), "{}", review.1);
        for (name, row) in rows.iter().filter(|(n, _)| n != "trusty-review") {
            assert!(!row.contains("on request"), "{name}: {row}");
        }
    }

    /// Why (#13770): `all` installed trusty-review with everything else.
    /// What: `all` over the offered rows selects every row but trusty-review;
    /// review's own number still selects it.
    /// Test: This is the test.
    #[test]
    fn all_leaves_out_an_on_request_member_13770() {
        let offered = pickable_members();
        let names = |idx: Vec<usize>| -> Vec<String> {
            idx.into_iter()
                .map(|i| offered[i].crate_name.clone())
                .collect()
        };
        let all = names(parse_menu_selection("all", &offered).expect("all parses"));
        let expected: Vec<String> = offered
            .iter()
            .map(|m| m.crate_name.clone())
            .filter(|c| c != "trusty-review")
            .collect();
        assert_eq!(all, expected);
        let pos = offered
            .iter()
            .position(|m| m.crate_name == "trusty-review")
            .expect("offered");
        let by_number = parse_menu_selection(&(pos + 1).to_string(), &offered).expect("parses");
        assert_eq!(names(by_number), vec!["trusty-review".to_owned()]);
        assert!(parse_menu_selection("none", &offered)
            .expect("parses")
            .is_empty());
    }

    /// Why: An empty picker choice ("none"/empty input) means "install
    /// nothing" and must NOT be expanded to the whole stable set (which is
    /// what `select_members_transitive(&[])` would otherwise return).
    /// What: Passes an empty `Vec`; asserts the result is still empty.
    /// Test: This is the test.
    #[test]
    fn expand_with_dependencies_noop_for_empty() {
        assert!(expand_with_dependencies(Vec::new()).is_empty());
    }

    /// Why: A leaf choice (no dependents) must pass through unchanged.
    /// What: Chooses only tga; asserts the expanded result is still `[tga]`.
    /// Test: This is the test.
    #[test]
    fn expand_with_dependencies_noop_for_leaf() {
        let tga = stable_set()
            .into_iter()
            .find(|m| m.crate_name == "tga")
            .expect("tga in stable set");
        let expanded = expand_with_dependencies(vec![tga]);
        let names: Vec<String> = expanded.into_iter().map(|m| m.crate_name).collect();
        assert_eq!(names, vec!["tga"]);
    }
}
