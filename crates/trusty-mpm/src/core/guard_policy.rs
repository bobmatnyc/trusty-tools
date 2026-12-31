//! The guard policy table: every `tm hook --pm-guard` and `--egress-guard`
//! refusal names one entry (#10641, owner ruling D29).
//!
//! Why: the owner ruled that the Architect is the owner's proxy — a call is
//! refused only by a rule that names a written policy. Before this table the
//! rules were code with free-text audit labels, so nothing tied a refusal to
//! the policy it enforced. PR1 of #10641 adds the table and changes no verdict.
//! What: [`GuardPolicy`] is one entry: a stable id, the audit label the rule
//! already records, a one-sentence summary, the written source it enforces,
//! the roles it binds, whether it holds under the operator bypasses, the
//! output-masking flag (always `false` until #10641 PR3), and, for an entry
//! that binds the Architect, the Architect core hard limit it implements.
//! Entries are built only by the private `policy` constructor, which refuses
//! an empty `source` at compile time, so an unwritten rule cannot enter the
//! table. [`find`] looks an entry up by its audit label; [`for_rule`] never
//! fails — a miss answers [`POLICY_LOOKUP_MISS`], itself a refusal, so a
//! lookup miss can only deny. [`POLICIES`] lists every entry once, in id order.
//! Test: `guard_policy_tests.rs`.

// #12897: the PM-dispatch content entries, split to keep `entries` under cap.
#[path = "guard_policy_dispatch.rs"]
mod dispatch;
#[path = "guard_policy_egress.rs"]
mod egress;
#[path = "guard_policy_entries.rs"]
mod entries;
// #13183: the `[pm_guard.rules]` keys, derived from the entries.
#[path = "guard_policy_rule_keys.rs"]
mod rule_keys;

pub use dispatch::*;
pub use egress::*;
pub use entries::*;
pub use rule_keys::*;

/// Who a guard rule binds.
///
/// Test: `every_entry_binds_at_least_one_role`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Role {
    /// A PM session's own thread.
    Pm,
    /// The process-bound Architect's main thread.
    Architect,
    /// A dispatched agent or subagent, the Architect's included.
    Agent,
}

impl Role {
    /// The role as the policy document prints it.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Pm => "PM",
            Self::Architect => "Architect",
            Self::Agent => "Agent",
        }
    }
}

/// One guard policy entry (#10641).
///
/// Why: see the module doc — the unit a refusal names.
/// What: plain data. `#[non_exhaustive]` keeps every other crate, the `tm`
/// binary included, from writing an entry as a struct literal: an entry
/// exists only in this module's table.
/// Test: `every_entry_has_a_source_and_a_unique_id_and_rule`.
#[derive(Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct GuardPolicy {
    /// Stable id, `GP-NNN`; never reused.
    pub id: &'static str,
    /// The audit label the rule records (`check=` in the denial store).
    pub rule: &'static str,
    /// One sentence naming what the rule refuses.
    pub summary: &'static str,
    /// The written policy the rule enforces: an issue, ADR or ruling.
    pub source: &'static str,
    /// The roles the rule binds today.
    pub applies: &'static [Role],
    /// `true` when the rule holds under `TRUSTY_MPM_PM_UNRESTRICTED` and
    /// `TRUSTY_MPM_DISABLE_HOOKS` for every role it binds. #13183: a
    /// `rule_key` set to `false` by the operator still lifts it, on owner
    /// authority, as `[pm_guard] enabled = false` does.
    pub absolute: bool,
    /// Architect only: allow with output masking (#10641 PR3). `false` today.
    pub mask: bool,
    /// For an entry that binds the Architect: the name of the Architect core
    /// hard limit it implements (`architect_core::ARCHITECT_CORE`), per D29
    /// item 5. `None` for an entry that does not bind the Architect.
    pub architect_limit: Option<&'static str>,
    /// #13183: the `[pm_guard.rules]` key that switches this rule's checks
    /// off, and which checks. The only place a key is declared.
    pub rule_key: Option<RuleKey>,
}

impl GuardPolicy {
    /// The tag a refusal carries: `[policy GP-005 destructive-delete; source: #4031]`.
    ///
    /// Test: `the_tag_names_id_rule_and_source`.
    pub fn tag(&self) -> String {
        format!(
            "[policy {} {}; source: {}]",
            self.id, self.rule, self.source
        )
    }

    /// Whether the entry binds `role`.
    pub fn binds(&self, role: Role) -> bool {
        self.applies.contains(&role)
    }
}

/// Build one entry; a missing id, rule, summary, source or role is a
/// compile error, because every entry is a `static` evaluated at build time.
///
/// Why (#10641): "a rule without a `source` does not compile into the table".
/// Test: `every_entry_has_a_source_and_a_unique_id_and_rule` (the runtime
/// mirror of the compile-time asserts).
const fn policy(
    id: &'static str,
    rule: &'static str,
    summary: &'static str,
    source: &'static str,
    applies: &'static [Role],
    absolute: bool,
    architect_limit: Option<&'static str>,
) -> GuardPolicy {
    assert!(!id.is_empty(), "a guard policy needs an id");
    assert!(!rule.is_empty(), "a guard policy needs an audit rule label");
    assert!(!summary.is_empty(), "a guard policy needs a summary");
    assert!(!source.is_empty(), "a guard policy needs a written source");
    assert!(
        !applies.is_empty(),
        "a guard policy binds at least one role"
    );
    GuardPolicy {
        id,
        rule,
        summary,
        source,
        applies,
        absolute,
        mask: false,
        architect_limit,
        rule_key: None,
    }
}

impl GuardPolicy {
    /// This entry, switched off by `[pm_guard.rules] <key> = false` (#13183).
    ///
    /// What: `lifts` names the checks the key switches off; both are printed
    /// by `tm doctor` and `guard-policies.md`.
    /// Test: `the_table_declares_each_key_on_its_entries_only_13183`.
    const fn lifted_by(self, key: &'static str, lifts: &'static str) -> GuardPolicy {
        assert!(!key.is_empty(), "a rule key needs a name");
        assert!(!lifts.is_empty(), "a rule key names the checks it lifts");
        GuardPolicy {
            rule_key: Some(RuleKey { key, lifts }),
            ..self
        }
    }
}

/// The entry whose audit label is `rule`, or `None`.
///
/// Test: `find_answers_every_listed_rule_and_nothing_else`.
pub fn find(rule: &str) -> Option<&'static GuardPolicy> {
    POLICIES.iter().copied().find(|p| p.rule == rule)
}

/// The entry for `rule`; a miss answers [`POLICY_LOOKUP_MISS`].
///
/// Why (#10641): a call site holding a dynamic audit label still prints a
/// refusal on a miss — it can never turn the miss into an allow, because
/// this function has no "absent" answer to branch on.
/// What: [`find`], falling back to [`POLICY_LOOKUP_MISS`].
/// Test: `a_policy_lookup_miss_denies`.
pub fn for_rule(rule: &str) -> &'static GuardPolicy {
    find(rule).unwrap_or(&POLICY_LOOKUP_MISS)
}

/// The policy table as Markdown, the body of `docs/reference/guard-policies.md`.
///
/// Test: `policy_doc_matches_table`.
pub fn render_markdown() -> String {
    // #11821: the config path is message text only; the bytes are unchanged.
    let mut out = String::from(concat!(
        "# Guard policies\n\n\
         Generated from `crates/trusty-mpm/src/core/guard_policy_entries.rs` by the \
         `policy_doc_matches_table` test (#10641). Do not edit by hand; run \
         `TM_UPDATE_GUARD_POLICY_DOC=1 cargo test -p trusty-mpm --lib policy_doc_matches_table`.\n\n\
         Every `tm hook --pm-guard` and `tm hook --egress-guard` refusal ends with \
         `[policy <id> <rule>; source: <source>]`.\n\n\
         Which guards each session class runs (#12309): a PM session and the Architect each run \
         `tm hook --pm-guard` (the Architect's in exec form), `tm hook --egress-guard` and \
         `tm hook --pm-guard-shadow`. A subagent runs under its parent session's hooks. \
         `[pm_guard] enabled = false` removes only `--pm-guard`; the shadow guard still \
         enforces GP-006 (its rule 1) and GP-055 in every session, and the shared-temp wildcard \
         check of GP-005 in every session that sets none of `TRUSTY_MPM_DISABLE_HOOKS`, \
         `TRUSTY_MPM_DIVERT_WORKER` and `TRUSTY_MPM_PM_UNRESTRICTED=1`.\n\n\
         In a PM or agent Claude Code session a guard that fails (it panics, errors, or, in a \
         release build, has not decided 8 s after it starts) lets the call run, and the hook \
         entry sets no `onFailure`, so a hook timeout or a `tm` binary that is missing or cannot \
         start lets it run too (#12435). One timeout refuses in every session, under GP-004: the \
         8 s end during a step the guard counts as reading the text of the command, and those \
         steps took at least half of the 8 s. Every other timeout keeps the answer above, so this \
         is no promise for every input. In the Architect's session a failing guard still refuses \
         writes; read-only tools and exactly `tm doctor`, `tm install ...` and \
         `cargo install trusty-mpm --version <v> --locked` run. A debug build arms no watchdog, \
         because an unoptimized `tm` can take longer than 8 s on a megabyte command; there a \
         stall falls through to Claude Code's 10 s hook timeout. The Architect's entry keeps \
         `onFailure: \"block\"`, so there a guard hook that times out, or a `tm` binary that \
         is missing or cannot start, refuses every tool: from a terminal outside the session, \
         reinstall with \
         `cargo install trusty-mpm --version <v> --locked`, or set `[pm_guard] enabled = false` \
         in `~/.trusty-mpm/config.toml` and relaunch the session.\n\n", // path-literal: allow
        "| Id | Rule | Binds | Absolute | Architect core limit | Source | Summary |\n\
         |---|---|---|---|---|---|---|\n",
    ));
    for p in POLICIES {
        let roles: Vec<&str> = p.applies.iter().map(|r| r.label()).collect();
        // #13183: an absolute rule a rule key lifts says so; the lifted
        // checks are named under Rule keys.
        let absolute = match (p.absolute, p.rule_key) {
            (false, _) => "no".to_string(),
            (true, None) => "yes".to_string(),
            (true, Some(k)) => format!(
                "yes, bar the checks rule key `{}` lifts (see Rule keys)",
                k.key
            ),
        };
        out.push_str(&format!(
            "| {} | `{}` | {} | {} | {} | {} | {} |\n",
            p.id,
            p.rule,
            roles.join(", "),
            absolute,
            p.architect_limit.unwrap_or("-"),
            p.source,
            p.summary,
        ));
    }
    out.push_str(&render_rule_keys_in(POLICIES));
    out
}

#[cfg(test)]
#[path = "guard_policy_tests.rs"]
mod tests;
