//! #12599 PR 4 (AC4): every Architect hook entry, before and after, on
//! recorded inputs.
//!
//! Why: AC4 of #12599: "Every current hook keeps its output, proved by a
//! before-and-after comparison on recorded inputs." `fixtures/hooks/
//! golden_route.json` holds what each `.claude/settings.json` entry printed
//! when run as the settings run it (the `.sh` wrapper, its session gate and
//! the frozen Python) on synthetic worlds (`fixtures/hooks/gen_route.py`).
//! What: each case rebuilds its world at the golden's path length and
//! routes its payload through `route::run_with` with a fixed clock, the
//! case's tmux answer, the knob the cutover sets
//! (`ARCHITECT_HOOKS_SOURCES=live`) and the router's default live writes
//! (#12599 PR 5), its Python children recorded by a fake. Per entry, the
//! embedded rule that replaces it, run alone, prints the entry's bytes (and
//! the datg spill), writes the files the entry wrote with the same bytes,
//! and starts the same children (`spawned`, `applied`); with every embedded
//! rule, the event prints its entries' outputs as one document
//! (`route::merge`) and writes the union of their files. Two named
//! differences: the Rust store's writer-class claim lines in
//! `owner-queue/.lock` (#12029 AC2), which the Python never writes or reads,
//! and the footer-cycle counter (`footer_cycle::STATE_REL`), which the
//! Python never keeps; the per-entry test pins the counter on its own.
//! Test: `every_hook_entry_keeps_its_output_through_its_rule`,
//! `every_event_prints_its_entries_as_one_document`,
//! `route_golden_records_its_source`, `route_golden_holds_every_settings_entry`.

mod golden_source;
mod hooks_support;

use std::collections::BTreeMap;
use std::path::Path;

use serde_json::{Map, Value};
use trusty_architect::hooks::footer_cycle::STATE_REL;
use trusty_architect::hooks::rules::load;

use golden_source::bundled_source_problems;
use hooks_support::{entries, fill, golden, routed, text, world};

const SPILL: &str = ".trusty-mpm/datg-session-start.txt";
/// The Architect checkout commit the golden was recorded from (#12599 PR 3's baseline).
const BASELINE: &str = "46b4c60a9634907b57897135798bdf241256ca70";
/// The Architect commit that added `turn_record.py`, overlaid on the baseline (#12599 AC4).
const TURN_RECORD_COMMIT: &str = "3b43ab7f1e0cfbc54e929a37c20f87e5d55f910b";

/// The golden's writes of one entry, `<W>` filled.
fn golden_writes(e: &Value, w: &Path) -> BTreeMap<String, Option<String>> {
    e["writes"]
        .as_object()
        .expect("writes")
        .iter()
        .map(|(k, v)| (k.clone(), v.as_str().map(|s| fill(s, w))))
        .collect()
}

/// The golden's `spawned` argv lists of one entry, `<W>` filled.
fn golden_spawned(e: &Value, w: &Path) -> Vec<Vec<String>> {
    e["spawned"]
        .as_array()
        .expect("spawned")
        .iter()
        .map(|argv| {
            argv.as_array()
                .expect("argv")
                .iter()
                .map(|a| fill(a.as_str().expect("arg"), w))
                .collect()
        })
        .collect()
}

/// The golden's `applied` block texts of one entry.
fn golden_applied(e: &Value, w: &Path) -> Vec<String> {
    e["applied"]
        .as_array()
        .expect("applied")
        .iter()
        .map(|t| fill(t.as_str().expect("text"), w))
        .collect()
}

/// Why: AC4, per hook: the rule that replaces a settings entry prints what
/// the entry prints today, gate and all, and (#12599 PR 5) writes and starts
/// what the entry writes and starts.
/// What: per case and entry, a fresh world and the embedded set cut to the
/// entry's rule id; stdout, the datg spill, every file written (text or
/// deletion) and the children started are the golden's.
/// Test: this test.
#[test]
fn every_hook_entry_keeps_its_output_through_its_rule() {
    let g = golden();
    let mut misses = Vec::new();
    for case in g["cases"].as_array().expect("cases") {
        let name = text(case, "name");
        for e in entries(case) {
            let id = text(e, "id");
            let (_d, w) = world(&g, case);
            let mut set = load(Some(&w)).0;
            set.rules.retain(|r| r.id == id);
            assert_eq!(set.rules.len(), 1, "{name}: no embedded rule {id}");
            let run = routed(&g, case, &w, &set);
            let want = fill(text(e, "stdout"), &w);
            if run.out.stdout != want {
                misses.push(format!(
                    "{name} {id}: stdout\n got: {:?}\nwant: {want:?}\nstderr: {}",
                    run.out.stdout, run.out.stderr
                ));
            }
            if let Some(spill) = e.get("spill") {
                let got = std::fs::read_to_string(w.join(SPILL)).ok();
                let want = spill.as_str().map(|s| fill(s, &w));
                if got != want {
                    misses.push(format!("{name} {id}: spill\n got: {got:?}\nwant: {want:?}"));
                }
            }
            // The footer-cycle counter, the second named difference: only the
            // non-owner il-block turn is counted.
            if id == "dash-footer-stop" {
                let got = std::fs::read_to_string(w.join(STATE_REL)).ok();
                let want = (name == "stop-poll-valid-block").then(|| "{\"n\": 1}\n".to_owned());
                if got != want {
                    misses.push(format!("{name} {id}: counter {got:?}, want {want:?}"));
                }
            }
            let want = golden_writes(e, &w);
            if run.writes != want {
                misses.push(format!(
                    "{name} {id}: files written\n got: {:#?}\nwant: {want:#?}\nstderr: {}",
                    run.writes, run.out.stderr
                ));
            }
            if run.seen.spawned != golden_spawned(e, &w)
                || run.seen.applied != golden_applied(e, &w)
            {
                misses.push(format!(
                    "{name} {id}: children\n got: {:?} {:?}\nwant: {} {}",
                    run.seen.spawned, run.seen.applied, e["spawned"], e["applied"]
                ));
            }
        }
    }
    assert!(misses.is_empty(), "{}", misses.join("\n"));
}

/// The router's merge contract (`route::merge`) for every key but `reason`:
/// `additionalContext`s joined by newlines, every other key first-wins. The
/// reasons are checked against the golden entries ([`keeps_every_reason`]).
fn merged(docs: &[String]) -> Value {
    let (mut top, mut inner) = (Map::new(), Map::new());
    let mut context = Vec::new();
    for doc in docs {
        let v: Value = serde_json::from_str(doc).expect("an entry prints one JSON object");
        for (k, v) in v.as_object().expect("object") {
            match (k.as_str(), v) {
                ("reason", _) => {}
                ("hookSpecificOutput", Value::Object(h)) => {
                    for (hk, hv) in h {
                        match (hk.as_str(), hv) {
                            ("additionalContext", Value::String(s)) => context.push(s.clone()),
                            _ => {
                                inner.entry(hk.clone()).or_insert_with(|| hv.clone());
                            }
                        }
                    }
                }
                _ => {
                    top.entry(k.clone()).or_insert_with(|| v.clone());
                }
            }
        }
    }
    if !context.is_empty() {
        inner.insert("additionalContext".into(), Value::from(context.join("\n")));
    }
    if !inner.is_empty() {
        top.insert("hookSpecificOutput".into(), Value::Object(inner));
    }
    Value::Object(top)
}

/// Whether the merged document `v` carries every entry's `reason` (Claude
/// Code feeds back each blocking hook's reason, #12599 PR 5 M1), and none
/// when no entry gave one.
fn keeps_every_reason(v: &Value, docs: &[String]) -> bool {
    let want: Vec<String> = docs
        .iter()
        .filter_map(|d| serde_json::from_str::<Value>(d).ok())
        .filter_map(|d| d["reason"].as_str().map(str::to_owned))
        .collect();
    match v["reason"].as_str() {
        None => want.is_empty(),
        Some(got) => !want.is_empty() && want.iter().all(|r| got.contains(r.as_str())),
    }
}

/// Why: AC1 and AC4 together: one binary per event replaces the event's
/// entries, and Claude Code reads one document per hook command.
/// What: per case, a fresh world and every embedded rule, turn-record-stop
/// included (its `turns.jsonl` line is one of the Stop writes). No entry prints:
/// nothing. One entry prints: its bytes. More: one JSON object equal to the
/// entries' outputs merged in rule order, ending in a newline.
/// Test: this test.
#[test]
fn every_event_prints_its_entries_as_one_document() {
    let g = golden();
    let mut misses = Vec::new();
    for case in g["cases"].as_array().expect("cases") {
        let name = text(case, "name");
        let (_d, w) = world(&g, case);
        // #12599 AC4: the replay keeps turn-record-stop; every Stop case must
        // still print and write exactly what the recorded entries did.
        let set = load(Some(&w)).0;
        let order: Vec<&str> = set.rules.iter().map(|r| r.id.as_str()).collect();
        assert!(order.contains(&"turn-record-stop"), "{name}: {order:?}");
        let mut printed: Vec<(usize, String)> = entries(case)
            .iter()
            .map(|e| {
                let id = text(e, "id");
                let at = order.iter().position(|o| *o == id).expect("rule");
                (at, fill(text(e, "stdout"), &w))
            })
            .filter(|(_, s)| !s.is_empty())
            .collect();
        printed.sort_by_key(|(at, _)| *at);
        let docs: Vec<String> = printed.into_iter().map(|(_, s)| s).collect();
        let run = routed(&g, case, &w, &set);
        let out = &run.out;
        let ok = match docs.as_slice() {
            [] => out.stdout.is_empty(),
            [one] => out.stdout == *one,
            many => {
                let got = serde_json::from_str::<Value>(&out.stdout).ok();
                let mut rest = got.clone().unwrap_or_default();
                if let Some(o) = rest.as_object_mut() {
                    o.remove("reason");
                }
                out.stdout.ends_with('\n')
                    && rest == merged(many)
                    && got.is_some_and(|v| keeps_every_reason(&v, many))
            }
        };
        if !ok {
            misses.push(format!(
                "{name}: got {:?}\nwant {docs:?}\nstderr: {}",
                out.stdout, out.stderr
            ));
        }
        // #12599 PR 5: the event writes the union of its entries' files.
        let mut want = BTreeMap::new();
        for e in entries(case) {
            want.extend(golden_writes(e, &w));
        }
        if run.writes != want {
            misses.push(format!(
                "{name}: files written\n got: {:#?}\nwant: {want:#?}",
                run.writes
            ));
        }
    }
    assert!(misses.is_empty(), "{}", misses.join("\n"));
}

/// Why: a golden is parity evidence only against the frozen scripts it came from.
/// What: `source` names the baseline commit and every wrapper and script
/// the entries run; `turn_record.py`, which postdates the baseline, is
/// recorded as an overlay from the commit that added it; `bundled_source`
/// names the bundled `technical_level.py` (#12291); only the two
/// wrappers that name the live checkout by path were pointed at the world,
/// once each.
/// Test: this test.
#[test]
fn route_golden_records_its_source() {
    let g = golden();
    assert_eq!(g["source"]["commit"], BASELINE);
    // #12599 AC4: the turn record entry runs the script from its own commit.
    let overlay = &g["source"]["overlay"]["turn_record.py"];
    assert_eq!(overlay["commit"], TURN_RECORD_COMMIT);
    assert!(overlay["blob"].as_str().is_some_and(|b| b.len() == 40));
    // #12291: technical_level.py ran from the bundled copy, so only `bundled_source` names it.
    assert_eq!(bundled_source_problems(&g), Vec::<String>::new());
    let bundled = g["bundled_source"]["scripts"].as_object().expect("scripts");
    assert_eq!(bundled.keys().collect::<Vec<_>>(), ["technical_level.py"]);
    assert!(g["source"]["scripts"].get("technical_level.py").is_none());
    for s in [
        "datg-hook.sh",
        "ilio-start.sh",
        "ilio-stop.sh",
        "dash-footer-stop.sh",
        "pending-answers-hook.sh",
        "secondary-guard.sh",
        "secondary-guard.py",
        "datg.py",
        "ilio-start.py",
        "ilio-stop.py",
        "dash-footer-stop.py",
        "pending_hook_dedupe.py",
        "task_tag.py",
    ] {
        assert!(g["source"]["scripts"].get(s).is_some(), "{s} has no source");
    }
    for s in ["pending-answers-hook.sh", "dash-footer-stop.sh"] {
        assert_eq!(g["repointed"][s], 1, "{s}");
    }
    let events: Vec<&str> = g["cases"]
        .as_array()
        .expect("cases")
        .iter()
        .map(|c| text(c, "event"))
        .collect();
    for e in [
        "PreToolUse",
        "PostToolUse",
        "UserPromptSubmit",
        "SessionStart",
        "Stop",
    ] {
        assert!(events.contains(&e), "no {e} case");
    }
}

/// The Architect's nine `.claude/settings.json` entries, by the rule id that
/// replaces each, per event.
const SETTINGS_ENTRIES: [(&str, &[&str]); 5] = [
    ("PreToolUse", &["secondary-guard-pre-tool"]),
    ("PostToolUse", &["pending-answers-post-tool"]),
    (
        "UserPromptSubmit",
        &["pending-answers-prompt", "secondary-guard-prompt"],
    ),
    ("SessionStart", &["datg-session-start", "ilio-start"]),
    // #12599 AC4: the turn record entry, last in settings order.
    (
        "Stop",
        &["dash-footer-stop", "ilio-stop", "turn-record-stop"],
    ),
];

/// The entries that print nothing by design (they only write).
const SILENT: [&str; 1] = ["turn-record-stop"];

/// Why: #12599 PR 4 critic MEDIUM: parity over a golden that lost an entry,
/// or recorded only empty outputs for one, proves nothing for that entry.
/// What: every case records exactly its event's settings entries, in
/// settings order; all nine entry ids appear; each prints non-empty stdout
/// in at least one case, except turn-record-stop, which prints nothing in
/// every case; ilio-stop, both pending-answers entries and turn-record-stop
/// record a file written in at least one case; and criterion 3 is pinned: in
/// stop-poll-no-block the routed Stop blocks with the IL-REJECT first and
/// every blocking entry's golden reason present (#12599 PR 5 M1).
/// Test: this test.
#[test]
fn route_golden_holds_every_settings_entry() {
    let g = golden();
    let mut printed: BTreeMap<&str, usize> = BTreeMap::new();
    let mut wrote: BTreeMap<&str, usize> = BTreeMap::new();
    for case in g["cases"].as_array().expect("cases") {
        let event = text(case, "event");
        let ids: Vec<&str> = entries(case).iter().map(|e| text(e, "id")).collect();
        let want = SETTINGS_ENTRIES
            .iter()
            .find(|(ev, _)| *ev == event)
            .map(|(_, ids)| ids.to_vec())
            .expect("a settings event");
        assert_eq!(ids, want, "{}: entries", text(case, "name"));
        for e in entries(case) {
            let id = text(e, "id");
            if !text(e, "stdout").is_empty() {
                *printed.entry(id).or_default() += 1;
            }
            if !e["writes"].as_object().expect("writes").is_empty() {
                *wrote.entry(id).or_default() += 1;
            }
        }
    }
    let all: Vec<&str> = SETTINGS_ENTRIES
        .iter()
        .flat_map(|(_, ids)| ids.iter().copied())
        .collect();
    assert_eq!(all.len(), 9);
    for id in &all {
        if SILENT.contains(id) {
            // #12599 AC4: the routed Stop's stdout is a decision; the record adds none.
            assert!(!printed.contains_key(id), "{id}: prints in some case");
        } else {
            assert!(
                printed.get(id).is_some_and(|n| *n > 0),
                "{id}: no case prints anything"
            );
        }
    }
    for id in [
        "ilio-stop",
        "pending-answers-post-tool",
        "pending-answers-prompt",
        "turn-record-stop",
    ] {
        assert!(
            wrote.get(id).is_some_and(|n| *n > 0),
            "{id}: no case writes a file"
        );
    }
    let case = g["cases"]
        .as_array()
        .expect("cases")
        .iter()
        .find(|c| text(c, "name") == "stop-poll-no-block")
        .expect("stop-poll-no-block");
    let (_d, w) = world(&g, case);
    let run = routed(&g, case, &w, &load(Some(&w)).0);
    let v: Value = serde_json::from_str(&run.out.stdout).expect("one document");
    assert_eq!(v["decision"], "block");
    let reason = v["reason"].as_str().expect("reason");
    assert!(reason.starts_with("IL-REJECT NO-BLOCK"), "{reason}");
    let blocking: Vec<&Value> = entries(case)
        .iter()
        .filter(|e| !text(e, "stdout").is_empty())
        .collect();
    assert_eq!(blocking.len(), 2, "both Stop entries block");
    for e in blocking {
        let doc: Value = serde_json::from_str(text(e, "stdout")).expect("entry json");
        let want = doc["reason"].as_str().expect("entry reason");
        assert!(
            reason.contains(want),
            "{}: {want:?} missing from {reason:?}",
            text(e, "id")
        );
    }
}
