//! Checks 2, 5 and 6: rule conflicts, signed examples, changed results.
//!
//! Test: this file's unit tests; the proofs in `tests/rule_gate_check.rs`.

use std::collections::{BTreeMap, BTreeSet};

use super::error::{GateError, refuse, refuse_all};
use super::policy::{Input, Ruleset};
use super::policy_files::PolicyFiles;
use super::record::ResultRow;

/// One of the two commits the gate compares.
#[derive(Debug, Clone, Copy)]
pub enum Side {
    Baseline,
    Candidate,
}

/// Every input to run and every result a signed example fixes.
#[derive(Debug)]
pub struct Plan {
    /// Sorted, without repeats.
    inputs: Vec<Input>,
    /// Input to the rule that fixes it and the signed result.
    signed: BTreeMap<Input, (String, i64)>,
}

impl Plan {
    /// Check 2, then the inputs of all examples and scenarios.
    ///
    /// Test: `rules_that_contradict_each_other_are_refused`.
    pub fn build(rules: &Ruleset, files: &PolicyFiles) -> Result<Self, GateError> {
        let mut findings = Vec::new();
        let mut ids = BTreeSet::new();
        for rule in &rules.rules {
            if !ids.insert(rule.id.as_str()) {
                findings.push(format!("rule id {} is used twice", rule.id));
            }
        }
        let mut signed: BTreeMap<Input, (String, i64)> = BTreeMap::new();
        for rule in &rules.rules {
            if let Some(old) = rule.replaces.as_deref().filter(|old| ids.contains(old)) {
                findings.push(format!(
                    "rule {} replaces {old}, which is still present",
                    rule.id
                ));
            }
            for example in &rule.examples {
                match signed.get(&example.input) {
                    Some((other, result)) if *result != example.expected => {
                        findings.push(format!(
                            "rules {other} and {} give {result} and {} for input {}",
                            rule.id, example.expected, example.input
                        ));
                    }
                    Some(_) => {}
                    None => {
                        let entry = (rule.id.clone(), example.expected);
                        signed.insert(example.input.clone(), entry);
                    }
                }
            }
        }
        if !findings.is_empty() {
            return Err(refuse_all(2, findings));
        }
        let inputs: BTreeSet<&Input> = signed.keys().chain(&files.scenarios).collect();
        let inputs = inputs.into_iter().cloned().collect();
        Ok(Self { inputs, signed })
    }

    /// The inputs to run, sorted.
    pub fn inputs(&self) -> &[Input] {
        &self.inputs
    }

    /// Checks 5 and 6 over the results of both commits.
    ///
    /// What: a missing signed example is reported before a wrong `head`.
    /// Test: `each_result_check_names_its_reason`.
    pub fn judge(
        &self,
        before: &[i64],
        after: &[i64],
        candidate: &str,
        head: Option<&str>,
    ) -> Result<(), GateError> {
        let rows = || self.inputs.iter().zip(before.iter().zip(after));
        let wrong: Vec<String> = rows()
            .filter_map(|(input, (_, got))| {
                let (rule, expected) = self.signed.get(input)?;
                (expected != got)
                    .then(|| format!("rule {rule} input {input} expected {expected} got {got}"))
            })
            .collect();
        if !wrong.is_empty() {
            return Err(refuse_all(5, wrong));
        }
        let unsigned: Vec<String> = rows()
            .filter(|(input, (old, new))| old != new && !self.signed.contains_key(*input))
            .map(|(input, (old, new))| {
                format!("input {input} baseline {old} candidate {new}, no signed example")
            })
            .collect();
        if !unsigned.is_empty() {
            return Err(refuse_all(6, unsigned));
        }
        if before != after {
            match head {
                Some(head) if head == candidate => {}
                Some(_) => {
                    return Err(refuse(
                        6,
                        "results differ from baseline and head does not match",
                    ));
                }
                None => {
                    return Err(refuse(
                        6,
                        "results differ from baseline and the ruleset names no head",
                    ));
                }
            }
        }
        Ok(())
    }

    /// The second half of check 6: the exempt files must change no result.
    ///
    /// Why: rule code that loads an exempt file when it is there gives one
    /// result to the gate and another one in the real checkout. In the baseline
    /// it hides a change: the old result of the gate was never the real one.
    /// Test: `a_rule_loaded_from_an_exempt_path_is_refused`,
    /// `a_baseline_rule_loaded_from_an_exempt_path_is_refused`.
    pub fn judge_exempt(&self, side: Side, without: &[i64], with: &[i64]) -> Result<(), GateError> {
        let (side, advice) = match side {
            Side::Candidate => ("candidate", ""),
            Side::Baseline => (
                "baseline",
                " of the BASELINE; sign a ruleset with a baseline that gives \
                 the same results without its exempt paths",
            ),
        };
        let findings: Vec<String> = self
            .inputs
            .iter()
            .zip(without.iter().zip(with))
            .filter(|(_, (without, with))| without != with)
            .map(|(input, (without, with))| {
                format!(
                    "input {input} {side} {without}, but {with} with the exempt paths: \
                     an exempt path changes a rule{advice}"
                )
            })
            .collect();
        if findings.is_empty() {
            Ok(())
        } else {
            Err(refuse_all(6, findings))
        }
    }

    /// The results as record rows.
    pub fn rows(&self, before: &[i64], after: &[i64]) -> Vec<ResultRow> {
        self.inputs
            .iter()
            .zip(before.iter().zip(after))
            .map(|(input, (old, new))| ResultRow {
                input: input.clone(),
                baseline: *old,
                candidate: *new,
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::super::policy::{Scalar, parse, tests::sample};
    use super::*;

    const HEAD: &str = "c1";

    fn input(weight_kg: i64, kind: &str) -> Input {
        Input(BTreeMap::from([
            ("weight_kg".to_owned(), Scalar::Whole(weight_kg)),
            ("kind".to_owned(), Scalar::Text(kind.to_owned())),
        ]))
    }

    /// The sample rules, plus the scenario of a heavy gift parcel.
    fn build(text: &str) -> Result<Plan, GateError> {
        let rules = parse(text.as_bytes()).expect("a valid ruleset");
        let files = PolicyFiles {
            adapter: BTreeMap::new(),
            scenarios: vec![input(6, "gift"), input(6, "gift")],
        };
        Plan::build(&rules, &files)
    }

    #[test]
    fn rules_that_contradict_each_other_are_refused() {
        let good = sample();
        let second = |id: &str, extra: &str, expected: i64| {
            format!(
                "{good}\n[[rules]]\nid = \"{id}\"\nstatement = \"s\"\nscope = \"s\"\n{extra}\
                 examples = [{{ input = {{ weight_kg = 6, kind = \"standard\" }}, \
                 expected = {expected}, source = \"toy\" }}]\n"
            )
        };
        assert!(
            build(&second("R-2", "", 700)).is_ok(),
            "same result is fine"
        );
        for (text, needle) in [
            (second("R-2", "", 900), "give 700 and 900"),
            (second("R-1", "", 700), "used twice"),
            (second("R-2", "replaces = \"R-1\"\n", 700), "still present"),
        ] {
            let error = build(&text).expect_err(needle);
            assert_eq!(error.exit_code(), 1);
            let shown = error.to_string();
            assert!(shown.starts_with("REFUSE check 2"), "{shown}");
            assert!(shown.contains(needle), "{shown}");
        }
    }

    #[test]
    fn each_result_check_names_its_reason() {
        let plan = build(&sample()).expect("no conflict");
        let order = [input(5, "standard"), input(6, "gift"), input(6, "standard")];
        assert_eq!(plan.inputs().len(), 3, "a repeated scenario runs once");
        // Results are given as (5 standard, 6 gift, 6 standard).
        let results = |given: [i64; 3]| -> Vec<i64> {
            plan.inputs()
                .iter()
                .map(|i| given[order.iter().position(|o| o == i).expect("known input")])
                .collect()
        };
        let judge = |before, after, head| {
            plan.judge(&results(before), &results(after), HEAD, head)
                .map_err(|e| e.to_string())
        };
        assert_eq!(judge([0, 0, 700], [0, 0, 700], None), Ok(()));
        assert_eq!(judge([0, 0, 500], [0, 0, 700], Some(HEAD)), Ok(()));
        for (before, after, head, text) in [
            (
                [0, 0, 700],
                [0, 0, 0],
                Some(HEAD),
                r#"REFUSE check 5: rule R-1 input {kind:"standard",weight_kg:6} expected 700 got 0"#,
            ),
            (
                [0, 0, 700],
                [0, 700, 700],
                Some("c0"),
                r#"REFUSE check 6: input {kind:"gift",weight_kg:6} baseline 0 candidate 700, no signed example"#,
            ),
            (
                [0, 0, 500],
                [0, 0, 700],
                Some("c0"),
                "REFUSE check 6: results differ from baseline and head does not match",
            ),
            (
                [0, 0, 500],
                [0, 0, 700],
                None,
                "REFUSE check 6: results differ from baseline and the ruleset names no head",
            ),
        ] {
            assert_eq!(judge(before, after, head), Err(text.to_owned()));
        }
    }
}
