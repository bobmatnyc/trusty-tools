//! Seeded recall corpus with gold answers, from public repo text (#14208).
//!
//! Why: bare identifiers and issue numbers need a corpus of real prose, large
//! enough that the 60 vector candidates of one recall cover a small part of it.
//! What: drawers of merged `crates/*/CHANGELOG.md` bullets up to [`CUTOFF`],
//! then, when more are asked for, commit messages up to [`HISTORY`] and the
//! repository's other `*.md` files. Lengths
//! follow a real palace ([`MEDIAN_BYTES`], [`P95_BYTES`]). The current drawers
//! of the synthetic `testdata/recall_eval` corpus join them, and its questions
//! are the semantic controls. Every gold answer is fixed here, before any
//! recall runs, by text alone.
//! Test: `tests/recall_lexical_harness.rs`.
#![allow(dead_code)] // each including binary uses a different subset

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, ensure};
use chrono::{DateTime, NaiveDate, Utc};
use regex::Regex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Newest release date used: a later release does not change the corpus.
pub const CUTOFF: &str = "2026-12-07";
/// Newest commit whose message is used, for the same reason.
pub const HISTORY: &str = "bf8499e4c65aa9aa1b14aa29ce360f155b9b6d37";
/// Drawer length of the largest live palace, counted for #14206 on 2026-12-24.
pub const MEDIAN_BYTES: f64 = 840.0;
pub const P95_BYTES: f64 = 3_600.0;
/// Shortest text that becomes a drawer, in bytes.
const MIN_BYTES: usize = 60;
/// Farthest apart two issue numbers may be and still be a near-match pair.
const NEAR_DISTANCE: u32 = 9;
/// A late mention starts after this many bytes of its drawer.
const LATE_BYTES: usize = 1_000;
/// Commits and documents often end before a drawn length is reached, which
/// makes their drawers too short; longer draws bring the measured points back.
const ENDS_EARLY: f64 = 1.9;
/// Queries in the common-number group, at most.
const COMMON_QUERIES: usize = 10;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Group {
    /// A code identifier one drawer holds.
    Identifier,
    /// `#N` that one drawer holds.
    IssueNumber,
    /// `#N` held once by one long drawer, late in its text.
    LateMention,
    /// `#N` with a close neighbour `#M` in another drawer.
    NearMatch,
    /// `#N` that many drawers hold.
    CommonNumber,
    /// `#N` that no drawer holds.
    AbsentNumber,
    /// A question in prose, from `recall_eval`.
    Semantic,
}

pub const GROUPS: [Group; 7] = [
    Group::Identifier,
    Group::IssueNumber,
    Group::LateMention,
    Group::NearMatch,
    Group::CommonNumber,
    Group::AbsentNumber,
    Group::Semantic,
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Doc {
    pub text: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Query {
    pub group: Group,
    pub text: String,
    /// [`text_key`] of every drawer that answers the query; empty when none does.
    pub gold: Vec<String>,
    /// [`text_key`] of the neighbouring number's drawer (near matches only).
    pub distractor: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Corpus {
    pub seed: u64,
    pub docs: Vec<Doc>,
    pub queries: Vec<Query>,
}

pub fn hex_sha(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// Stable name of a drawer: the hash of its text (drawer ids are random).
pub fn text_key(text: &str) -> String {
    hex_sha(text.as_bytes())
}

/// Order-independent hash of a drawer set, so the parent (from the corpus)
/// and an arm (from the opened palace) can compare what they hold.
pub fn docs_hash<'a>(docs: impl Iterator<Item = (&'a str, DateTime<Utc>)>) -> String {
    let rows: BTreeSet<String> = docs
        .map(|(t, at)| format!("{} {}", text_key(t), at.timestamp()))
        .collect();
    hex_sha(rows.into_iter().collect::<Vec<_>>().join("\n").as_bytes())
}

pub fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// A drawer length from the log-normal that has the two measured points.
///
/// What: Box-Muller over two uniforms taken from the hash of `salt`.
fn target_bytes(seed: u64, salt: &str) -> usize {
    let digest = Sha256::digest(format!("{seed}:length:{salt}").as_bytes());
    let unit = |at: usize| {
        let mut b = [0u8; 4];
        b.copy_from_slice(&digest[at..at + 4]);
        (f64::from(u32::from_be_bytes(b)) + 1.0) / (f64::from(u32::MAX) + 2.0)
    };
    let normal = (-2.0 * unit(0).ln()).sqrt() * (2.0 * std::f64::consts::PI * unit(4)).cos();
    let sigma = (P95_BYTES / MEDIAN_BYTES).ln() / 1.645;
    (MEDIAN_BYTES * (sigma * normal).exp()) as usize
}

/// Join consecutive `pieces` of one source into drawers of drawn lengths,
/// each `stretch` times as long.
pub fn merge_pieces(
    pieces: &[String],
    created_at: DateTime<Utc>,
    seed: u64,
    stretch: f64,
) -> Vec<Doc> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < pieces.len() {
        let mut text = pieces[i].clone();
        let target = (target_bytes(seed, &text) as f64 * stretch) as usize;
        i += 1;
        // The next piece may overshoot, so stop a little short of the target.
        while i < pieces.len() && text.len() * 5 < target * 4 {
            text.push('\n');
            text.push_str(&pieces[i]);
            i += 1;
        }
        if text.len() >= MIN_BYTES {
            out.push(Doc { text, created_at });
        }
    }
    out
}

/// One drawer list per dated release of a changelog, bullets merged.
pub fn changelog_docs(raw: &str, cutoff: NaiveDate, seed: u64) -> Vec<Doc> {
    let mut out = Vec::new();
    let mut date: Option<NaiveDate> = None;
    let mut pieces: Vec<String> = Vec::new();
    let mut in_bullet = false;
    let mut flush = |pieces: &mut Vec<String>, date: Option<NaiveDate>| {
        if let Some(noon) = date
            .filter(|d| *d <= cutoff)
            .and_then(|d| d.and_hms_opt(12, 0, 0))
        {
            out.extend(merge_pieces(pieces, noon.and_utc(), seed, 1.0));
        }
        pieces.clear();
    };
    for line in raw.lines() {
        if line.starts_with("## ") {
            flush(&mut pieces, date);
            date = line
                .split_whitespace()
                .find_map(|w| w.parse::<NaiveDate>().ok());
            in_bullet = false;
        } else if let Some(first) = line.strip_prefix("- ") {
            pieces.push(first.trim().to_string());
            in_bullet = true;
        } else if !line.starts_with(' ') {
            in_bullet = in_bullet && line.trim().is_empty();
        } else if in_bullet
            && !line.trim().is_empty()
            && let Some(text) = pieces.last_mut()
        {
            text.push(' ');
            text.push_str(line.trim());
        }
    }
    flush(&mut pieces, date);
    out
}

/// Paragraphs of a commit message without trailers, footers or addresses.
pub fn commit_pieces(message: &str) -> Vec<String> {
    let kept: Vec<&str> = message
        .lines()
        .filter(|l| {
            let lower = l.to_ascii_lowercase();
            !(l.contains('@')
                || lower.contains("-by:")
                || lower.contains("generated with")
                || lower.starts_with("claude-session"))
        })
        .collect();
    kept.join("\n")
        .split("\n\n")
        .map(|p| p.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|p| !p.is_empty())
        .collect()
}

fn commit_docs(seed: u64) -> Result<Vec<Doc>> {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo_root())
        .args(["log", "--no-merges", "--format=%at%x1f%B%x1e", HISTORY])
        .output()
        .context("run git log for the commit-message drawers")?;
    ensure!(
        out.status.success(),
        "git log {HISTORY} failed (a full clone is needed): {}",
        String::from_utf8_lossy(&out.stderr).trim()
    );
    let text = String::from_utf8(out.stdout).context("git log output is not UTF-8")?;
    let mut docs = Vec::new();
    for entry in text.split('\u{1e}') {
        let Some((at, message)) = entry.trim().split_once('\u{1f}') else {
            continue;
        };
        let at = DateTime::from_timestamp(at.parse()?, 0).context("commit time")?;
        docs.extend(merge_pieces(&commit_pieces(message), at, seed, ENDS_EARLY));
    }
    Ok(docs)
}

/// Seeded order: smallest hash of `(seed, salt, item)` first.
pub fn shuffled<T>(mut items: Vec<T>, seed: u64, salt: &str, key: impl Fn(&T) -> String) -> Vec<T> {
    items.sort_by_cached_key(|i| hex_sha(format!("{seed}:{salt}:{}", key(i)).as_bytes()));
    items
}

#[derive(Deserialize)]
struct EvalDrawer {
    id: String,
    text: String,
}
#[derive(Deserialize)]
struct EvalQuery {
    text: String,
    expected: String,
}
#[derive(Deserialize)]
struct EvalCorpus {
    drawers: Vec<EvalDrawer>,
    queries: Vec<EvalQuery>,
}

/// The `recall_eval` drawers its queries expect, and those queries. The
/// superseded drawers are left out: staleness is not under test here.
pub fn semantic_controls(at: DateTime<Utc>) -> Result<(Vec<Doc>, Vec<Query>)> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata/recall_eval/corpus.json");
    let raw = std::fs::read_to_string(&path).with_context(|| path.display().to_string())?;
    let eval: EvalCorpus = serde_json::from_str(&raw).context("parse the recall_eval corpus")?;
    let by_id: HashMap<&str, &str> = eval
        .drawers
        .iter()
        .map(|d| (d.id.as_str(), d.text.as_str()))
        .collect();
    let mut docs = BTreeMap::new();
    let mut queries = Vec::new();
    for q in &eval.queries {
        let text = by_id
            .get(q.expected.as_str())
            .with_context(|| format!("recall_eval names unknown drawer {}", q.expected))?;
        docs.insert(text.to_string(), at);
        queries.push(Query {
            group: Group::Semantic,
            text: q.text.clone(),
            gold: vec![text_key(text)],
            distractor: None,
        });
    }
    let docs = docs
        .into_iter()
        .map(|(text, created_at)| Doc { text, created_at })
        .collect();
    Ok((docs, queries))
}

/// The drawers (by index) that hold each term.
fn holders(docs: &[Doc], terms: impl Fn(&str) -> HashSet<String>) -> BTreeMap<String, Vec<usize>> {
    let mut held: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for (i, d) in docs.iter().enumerate() {
        for t in terms(&d.text) {
            held.entry(t).or_default().push(i);
        }
    }
    held
}

/// Words of `text` that keep `_`, so `a_b` is one word.
fn words(text: &str) -> HashSet<String> {
    text.split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .filter(|w| !w.is_empty())
        .map(str::to_string)
        .collect()
}

/// A code identifier: 8+ ASCII characters with an inner `_` or a camel hump.
pub fn is_identifier(word: &str) -> bool {
    let b = word.as_bytes();
    b.len() >= 8
        && word.is_ascii()
        && b[0].is_ascii_alphabetic()
        && (word.trim_matches('_').contains('_')
            || b.windows(2)
                .any(|w| w[0].is_ascii_lowercase() && w[1].is_ascii_uppercase()))
}

fn cutoff_noon() -> Result<DateTime<Utc>> {
    let day: NaiveDate = CUTOFF.parse().context("parse CUTOFF")?;
    Ok(day.and_hms_opt(12, 0, 0).context("cutoff noon")?.and_utc())
}

/// Prose and lists of every other `*.md` file at [`HISTORY`], the last source.
fn document_docs(seed: u64) -> Result<Vec<Doc>> {
    let git = |args: &[&str]| -> Result<Vec<u8>> {
        let out = Command::new("git")
            .arg("-C")
            .arg(repo_root())
            .args(args)
            .output()
            .context("run git for the document drawers")?;
        ensure!(out.status.success(), "git {args:?} failed");
        Ok(out.stdout)
    };
    let dated = Regex::new(r"\d{4}-\d{2}-\d{2}").context("date pattern")?;
    let listed = String::from_utf8(git(&[
        "ls-tree",
        "-r",
        "--name-only",
        "--full-tree",
        HISTORY,
    ])?)?;
    let mut out = Vec::new();
    for path in listed
        .lines()
        .filter(|p| p.ends_with(".md") && !p.to_lowercase().contains("changelog"))
    {
        let raw = git(&["show", &format!("{HISTORY}:{path}")])?;
        let Ok(text) = String::from_utf8(raw) else {
            continue;
        };
        let day = dated
            .find(path)
            .and_then(|m| m.as_str().parse::<NaiveDate>().ok())
            .and_then(|d| d.and_hms_opt(12, 0, 0));
        let at = day.map_or_else(cutoff_noon, |d| Ok(d.and_utc()))?;
        let pieces: Vec<String> = commit_pieces(&text)
            .into_iter()
            .filter(|p| !p.starts_with(['#', '|', '`', '<']))
            .collect();
        out.extend(merge_pieces(&pieces, at, seed, ENDS_EARLY));
    }
    Ok(out)
}

/// `drawers` drawers of public text, for one checkout and seed.
///
/// What: with `mixed`, changelogs and commit messages are drawn together.
/// Without it the changelogs come first and git history only when they run
/// out, so a small corpus needs no history. Documents come last either way.
pub fn source_docs(drawers: usize, seed: u64, mixed: bool) -> Result<Vec<Doc>> {
    let cutoff: NaiveDate = CUTOFF.parse().context("parse CUTOFF")?;
    let mut files: Vec<PathBuf> = std::fs::read_dir(repo_root().join("crates"))
        .context("list crates/")?
        .filter_map(|e| Some(e.ok()?.path().join("CHANGELOG.md")))
        .filter(|p| p.is_file())
        .collect();
    files.sort();
    let mut changelog = Vec::new();
    for f in &files {
        let raw = std::fs::read_to_string(f).with_context(|| f.display().to_string())?;
        changelog.extend(changelog_docs(&raw, cutoff, seed));
    }
    let (mut docs, _) = semantic_controls(cutoff_noon()?)?;
    let mut seen: HashSet<String> = docs.iter().map(|d| d.text.clone()).collect();
    let mut add = |source: Vec<Doc>, salt: &str, docs: &mut Vec<Doc>| {
        for d in shuffled(source, seed, salt, |d| d.text.clone()) {
            if docs.len() < drawers && seen.insert(d.text.clone()) {
                docs.push(d);
            }
        }
    };
    if mixed {
        changelog.extend(commit_docs(seed)?);
    }
    add(changelog, "changelog", &mut docs);
    if !mixed && docs.len() < drawers {
        add(commit_docs(seed)?, "commit", &mut docs);
    }
    if docs.len() < drawers {
        add(document_docs(seed)?, "document", &mut docs);
    }
    ensure!(
        docs.len() == drawers,
        "the public text gives {} drawers; {drawers} were asked for",
        docs.len()
    );
    Ok(docs)
}

impl Corpus {
    /// Build `drawers` drawers and `per_group` queries per main lexical group.
    ///
    /// Why/What: deterministic for one checkout and seed. Errors when a group cannot be filled: a thin corpus
    /// must not report a thin result.
    pub fn build(drawers: usize, per_group: usize, seed: u64) -> Result<Self> {
        let docs = source_docs(drawers, seed, false)?;
        let (_, semantic) = semantic_controls(cutoff_noon()?)?;
        let mut queries = lexical_queries(&docs, per_group, seed)?;
        queries.extend(semantic);
        Ok(Self {
            seed,
            docs,
            queries,
        })
    }

    pub fn docs_hash(&self) -> String {
        docs_hash(self.docs.iter().map(|d| (d.text.as_str(), d.created_at)))
    }

    pub fn queries_of(&self, group: Group) -> impl Iterator<Item = &Query> {
        self.queries.iter().filter(move |q| q.group == group)
    }

    pub fn text_of(&self, key: &str) -> Option<&str> {
        self.docs
            .iter()
            .map(|d| d.text.as_str())
            .find(|t| text_key(t) == key)
    }

    /// `(median, 95th percentile, total)` of the drawer lengths, in bytes.
    pub fn lengths(&self) -> (usize, usize, usize) {
        let mut l: Vec<usize> = self.docs.iter().map(|d| d.text.len()).collect();
        l.sort_unstable();
        let at = |p: usize| l.get(l.len() * p / 100).copied().unwrap_or(0);
        (at(50), at(95), l.iter().sum())
    }
}

/// Hash of the query set with its gold answers.
pub fn queries_hash(queries: &[Query]) -> Result<String> {
    Ok(hex_sha(&serde_json::to_vec(queries)?))
}

/// The six lexical groups. No number is asked twice.
fn lexical_queries(docs: &[Doc], per_group: usize, seed: u64) -> Result<Vec<Query>> {
    let issue = Regex::new(r"#(\d{4,5})\b").context("issue pattern")?;
    // Unique as a bare word too: `5290` written without `#` is also a holder.
    let by_word = holders(docs, words);
    let by_issue = holders(docs, |t| {
        issue.captures_iter(t).map(|c| c[1].to_string()).collect()
    });
    let mut single: Vec<(u32, usize)> = Vec::new();
    for (n, held) in &by_issue {
        if held.len() == 1 && by_word.get(n) == Some(held) {
            single.push((n.parse()?, held[0]));
        }
    }
    single.sort_unstable();
    let query = |group, n: u32, gold: &[usize], distractor: Option<usize>| Query {
        group,
        text: format!("#{n}"),
        gold: gold.iter().map(|i| text_key(&docs[*i].text)).collect(),
        distractor: distractor.map(|i| text_key(&docs[i].text)),
    };
    let mut used: HashSet<u32> = HashSet::new();

    // Closest pairs first; both directions of a pair are asked.
    let mut pairs: Vec<_> = single
        .windows(2)
        .filter(|w| w[1].0 - w[0].0 <= NEAR_DISTANCE && w[0].1 != w[1].1)
        .map(|w| (w[0], w[1]))
        .collect();
    pairs = shuffled(pairs, seed, "near", |p| p.0.0.to_string());
    pairs.sort_by_key(|(a, b)| b.0 - a.0);
    let mut near = Vec::new();
    for (a, b) in pairs {
        if near.len() + 2 > per_group {
            break;
        }
        if used.contains(&a.0) || used.contains(&b.0) {
            continue;
        }
        used.extend([a.0, b.0]);
        near.push(query(Group::NearMatch, a.0, &[a.1], Some(b.1)));
        near.push(query(Group::NearMatch, b.0, &[b.1], Some(a.1)));
    }

    let mentions = |n: u32, i: usize| {
        let term = format!("#{n}");
        let at: Vec<usize> = docs[i]
            .text
            .match_indices(&term)
            .map(|(at, _)| at)
            .collect();
        at
    };
    let late: Vec<Query> = shuffled(single.clone(), seed, "late", |(n, _)| n.to_string())
        .into_iter()
        .filter(|(n, i)| {
            !used.contains(n) && matches!(mentions(*n, *i)[..], [at] if at >= LATE_BYTES)
        })
        .take(per_group / 2)
        .map(|(n, i)| query(Group::LateMention, n, &[i], None))
        .collect();
    used.extend(late.iter().filter_map(|q| q.text[1..].parse::<u32>().ok()));

    let issues: Vec<Query> = shuffled(single, seed, "issue", |(n, _)| n.to_string())
        .into_iter()
        .filter(|(n, _)| !used.contains(n))
        .take(per_group)
        .map(|(n, i)| query(Group::IssueNumber, n, &[i], None))
        .collect();

    let mut ranked: Vec<(&String, &Vec<usize>)> =
        by_issue.iter().filter(|(_, h)| h.len() > 1).collect();
    ranked.sort_by_key(|(n, h)| (std::cmp::Reverse(h.len()), n.as_str()));
    let mut common = Vec::new();
    for (n, held) in ranked.into_iter().take(COMMON_QUERIES.min(per_group)) {
        common.push(query(Group::CommonNumber, n.parse()?, held, None));
    }

    let known: Vec<u32> = by_issue.keys().filter_map(|n| n.parse().ok()).collect();
    let (low, high) = (
        known.iter().copied().min().unwrap_or(0),
        known.iter().copied().max().unwrap_or(0),
    );
    let free: Vec<u32> = (low..high)
        .filter(|n| !by_word.contains_key(&n.to_string()))
        .collect();
    let absent: Vec<Query> = shuffled(free, seed, "absent", u32::to_string)
        .into_iter()
        .take(per_group / 2)
        .map(|n| query(Group::AbsentNumber, n, &[], None))
        .collect();

    let ids: Vec<(String, usize)> = by_word
        .iter()
        .filter(|(w, h)| h.len() == 1 && is_identifier(w))
        .map(|(w, h)| (w.clone(), h[0]))
        .collect();
    let identifiers: Vec<Query> = shuffled(ids, seed, "identifier", |(w, _)| w.clone())
        .into_iter()
        .take(per_group)
        .map(|(w, i)| Query {
            group: Group::Identifier,
            text: w,
            gold: vec![text_key(&docs[i].text)],
            distractor: None,
        })
        .collect();

    ensure!(
        identifiers.len() == per_group
            && issues.len() == per_group
            && late.len() == per_group / 2
            && near.len() == per_group / 2 * 2
            && common.len() == COMMON_QUERIES.min(per_group)
            && absent.len() == per_group / 2,
        "corpus too small for {per_group} queries per group: identifiers {}, issues {}, \
         late {}, near {}, common {}, absent {}",
        identifiers.len(),
        issues.len(),
        late.len(),
        near.len(),
        common.len(),
        absent.len()
    );
    Ok([identifiers, issues, late, near, common, absent].concat())
}
