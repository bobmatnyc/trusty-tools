//! Checks `tokens_est` against measured token counts (#13630).
//!
//! Why: the issue's acceptance is that the estimate lands within 25% of the
//! measured count for every format on the 2026-12-16 benchmark documents.
//! The documents are third-party and git-ignored, so this runs locally
//! against a benchmark checkout, not in CI.
//!
//! What: `cargo run -p trusty-summarizer --example estimate_check -- <bench>`
//! where `<bench>` is trusty-summarizer's
//! `docs/bench/2026-12-16-summarizer`. Measured tokens of a document: the
//! mean over its questions of arm A's provider-counted prompt tokens minus
//! arm N's (the same question with no document), from
//! `data/qa-rows.jsonl`. The estimate runs over the converted text arm A
//! sent, `downloads/text/<doc>.<ext>.txt`. Prints one row per document and
//! one per format; exits 1 when any document or format is off by more than
//! 25%.

use std::collections::BTreeMap;
use std::path::Path;
use std::process::ExitCode;

use trusty_summarizer::tokens::estimate_tokens;

const BOUND: f64 = 0.25;

fn main() -> ExitCode {
    let Some(bench) = std::env::args().nth(1) else {
        eprintln!("usage: estimate_check <bench dir>");
        return ExitCode::from(2);
    };
    match run(Path::new(&bench)) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(1),
        Err(e) => {
            eprintln!("estimate_check: {e}");
            ExitCode::from(2)
        }
    }
}

fn run(bench: &Path) -> Result<bool, Box<dyn std::error::Error>> {
    let rows = std::fs::read_to_string(bench.join("data/qa-rows.jsonl"))?;
    let rows: Vec<serde_json::Value> = rows
        .lines()
        .map(serde_json::from_str)
        .collect::<Result<_, _>>()?;
    let ok = |r: &&serde_json::Value| r["status"] == "ok";
    let none: BTreeMap<&str, f64> = rows
        .iter()
        .filter(ok)
        .filter(|r| r["arm"] == "N")
        .filter_map(|r| Some((r["qid"].as_str()?, r["tokens_in"].as_f64()?)))
        .collect();
    // doc -> (format, prompt tokens of the document per question)
    let mut measured: BTreeMap<&str, (&str, Vec<f64>)> = BTreeMap::new();
    for r in rows.iter().filter(ok).filter(|r| r["arm"] == "A") {
        let (Some(doc), Some(fmt), Some(qid), Some(t)) = (
            r["doc"].as_str(),
            r["format"].as_str(),
            r["qid"].as_str(),
            r["tokens_in"].as_f64(),
        ) else {
            continue;
        };
        let Some(q) = none.get(qid) else { continue };
        measured
            .entry(doc)
            .or_insert((fmt, Vec::new()))
            .1
            .push(t - q);
    }
    let texts = bench.join("downloads/text");
    let mut by_format: BTreeMap<&str, (f64, f64, f64)> = BTreeMap::new();
    let mut pass = true;
    println!("| doc | format | chars/4 | tokens_est | measured | error |");
    println!("|---|---|---|---|---|---|");
    for (doc, (fmt, v)) in &measured {
        let file = std::fs::read_dir(&texts)?
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .find(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .and_then(|n| n.split('.').next())
                    == Some(doc)
            })
            .ok_or_else(|| format!("no converted text for {doc} in {}", texts.display()))?;
        let text = std::fs::read_to_string(&file)?;
        let est = estimate_tokens(&text) as f64;
        let old = text.chars().count().div_ceil(4) as f64;
        let m = v.iter().sum::<f64>() / v.len() as f64;
        let err = (est - m) / m;
        pass &= err.abs() <= BOUND;
        let f = by_format.entry(fmt).or_default();
        *f = (f.0 + old, f.1 + est, f.2 + m);
        println!(
            "| {doc} | {fmt} | {old:.0} | {est:.0} | {m:.0} | {:+.1}% |",
            err * 100.0
        );
    }
    println!();
    println!("| format | chars/4 error | tokens_est error |");
    println!("|---|---|---|");
    for (fmt, (old, est, m)) in &by_format {
        let err = (est - m) / m;
        pass &= err.abs() <= BOUND;
        println!(
            "| {fmt} | {:+.1}% | {:+.1}% |",
            (old - m) / m * 100.0,
            err * 100.0
        );
    }
    println!(
        "\n{}: every document and format within {:.0}%",
        if pass { "PASS" } else { "FAIL" },
        BOUND * 100.0
    );
    Ok(pass)
}
