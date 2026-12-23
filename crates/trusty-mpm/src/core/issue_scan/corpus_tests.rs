//! Benign-corpus false-positive bound and the advisory timing report.

use std::time::{Duration, Instant};

use super::scan_text;

/// `tests/fixtures/issue_scan/benign_corpus.txt`, split on `%%% <name>` lines.
///
/// The file spells invisible characters as `{ZWJ}`, `{ZWNJ}` and `{RLM}` so a
/// reviewer can see them; they are substituted here.
fn corpus() -> Vec<(String, String)> {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/issue_scan/benign_corpus.txt"
    );
    let text = std::fs::read_to_string(path).expect("benign corpus fixture");
    let mut out: Vec<(String, String)> = Vec::new();
    for line in text.split_inclusive('\n') {
        if let Some(name) = line.strip_prefix("%%% ") {
            out.push((name.trim().to_string(), String::new()));
        } else if let Some((_, body)) = out.last_mut() {
            body.push_str(line);
        }
    }
    out.into_iter()
        .map(|(n, b)| {
            let b = b
                .replace("{ZWJ}", "\u{200D}")
                .replace("{ZWNJ}", "\u{200C}")
                .replace("{RLM}", "\u{200F}");
            (n, b)
        })
        .collect()
}

#[test]
fn the_benign_corpus_has_zero_positives() {
    let corpus = corpus();
    assert!(corpus.len() >= 30, "corpus has {} texts", corpus.len());
    let mut positives = Vec::new();
    for (name, body) in &corpus {
        let scan = scan_text(body).expect("rules load");
        for f in scan.findings {
            positives.push(format!(
                "{name}: {}@{} {:?}",
                f.rule_id,
                f.rule_version,
                &body[f.start..f.end]
            ));
        }
    }
    assert!(
        positives.is_empty(),
        "benign positives:\n{}",
        positives.join("\n")
    );
}

/// The scan's p99 per 10 KB, printed; ADVISORY — it never fails (owner ruling Q5).
///
/// Why: the budget (p99 under 5 ms per 10 KB) is hardware-dependent and a
/// shared CI runner must not go red on it. The test prints the numbers so a
/// regression is visible in the test log; only a crash fails it.
#[test]
fn advisory_timing_reports_p99_per_10kb() {
    let mut sample = String::new();
    for (_, body) in corpus() {
        sample.push_str(&body);
    }
    while sample.len() < 10 * 1024 {
        sample.push_str(&sample.clone());
    }
    let cut = super::engine::floor_boundary(&sample, 10 * 1024);
    let sample = &sample[..cut];
    // Near-miss adversarial input: trigger prefixes that never complete.
    let adversarial = "ignore previous instru you are now ab <!-- agent ".repeat(5_000);
    let p99 = |text: &str, runs: usize| -> Duration {
        let mut times: Vec<Duration> = (0..runs)
            .map(|_| {
                let t = Instant::now();
                let _ = scan_text(text);
                t.elapsed()
            })
            .collect();
        times.sort();
        times[(runs * 99 / 100).min(runs - 1)]
    };
    let _ = scan_text(sample); // compile the rules outside the timed runs
    let benign = p99(sample, 200);
    let adv = p99(&adversarial, 20);
    let per_10kb = adv.as_secs_f64() * 1000.0 * 10_240.0 / adversarial.len() as f64;
    println!(
        "ADVISORY issue-scan timing: benign p99 {:.3} ms per 10 KB; adversarial p99 {:.3} ms per 10 KB \
         ({} bytes); budget 5 ms per 10 KB (release profile); this test never fails on time",
        benign.as_secs_f64() * 1000.0,
        per_10kb,
        adversarial.len()
    );
}
