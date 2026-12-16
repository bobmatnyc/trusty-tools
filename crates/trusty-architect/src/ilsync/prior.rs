//! `find_prior` and `prior_cards` of `il_dashboard_sync.py` at 7f06bcbfe9: the earlier card
//! of the same question.
//!
//! Why: a ledger question the owner already answered on a card that was
//! later pruned must not come back as a new card, and an unanswered earlier
//! card's text is the explanation a new card reuses.
//! What: [`prior_cards`] reads the decision and action cards of the open
//! ledger ids from `<store>/../owner-queue-archive/pruned.jsonl`;
//! [`find_prior`] picks the newest one that asked the same question;
//! [`answered`] says whether that card carries an answer.
//! Test: `find_prior_matches_reworded_titles_only`,
//! `test_reads_the_pruned_archive_beside_the_store`, `an_unreadable_archive_is_no_prior`,
//! `ilsync_goldens_replay_against_the_port` (`prior-card`).

use std::collections::BTreeSet;
use std::path::Path;

use super::{Crash, sv, truthy};
use crate::il::Json;

/// Share of title words two cards must have in common to be one question (`SAME_TITLE`).
pub const SAME_TITLE: f64 = 0.5;

/// The card kinds `prior_cards` keeps.
const CARD_KINDS: [&str; 4] = ["decision", "question", "action", "blocker"];

/// `str(v or "")`: the Python text of a truthy value, else empty.
fn text_of(v: Option<&Json>) -> String {
    v.filter(|v| v.truthy())
        .map_or_else(String::new, Json::py_str)
}

/// `_words(s)`: the lower-case ASCII letter, digit and space runs of `s`, split on spaces.
fn words(v: Option<&Json>) -> BTreeSet<String> {
    let kept: String = text_of(v)
        .to_lowercase()
        .chars()
        .filter(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == ' ')
        .collect();
    kept.split(' ')
        .filter(|w| !w.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Why: ledger ids are reused (selftest canaries, later items) and the Architect rewords titles,
/// so neither the id nor the title alone names one question.
/// What: `find_prior(i, cards)`: among cards with the same `il` that are no canary, the newest
/// (`created`, compared as text) sharing at least [`SAME_TITLE`] of its title words (Jaccard)
/// with the ledger title; `None` when there is none.
/// Test: `find_prior_matches_reworded_titles_only`.
pub fn find_prior<'a>(i: &Json, cards: &'a [Json]) -> Option<&'a Json> {
    let want = words(i.get("title"));
    let mut best: Option<&Json> = None;
    for c in cards {
        let canary = truthy(c, "selftest")
            || text_of(c.get("title"))
                .to_lowercase()
                .starts_with("selftest canary");
        if !super::py_eq_opt(c.get("il"), i.get("id")) || canary {
            continue;
        }
        let have = words(c.get("title"));
        if want.is_empty() || have.is_empty() {
            continue;
        }
        let shared = want.intersection(&have).count() as f64;
        let all = want.union(&have).count() as f64;
        let created = |x: &Json| {
            x.get("created")
                .map_or_else(|| "None".to_owned(), Json::py_str)
        };
        if shared / all >= SAME_TITLE && best.is_none_or(|b| created(c) > created(b)) {
            best = Some(c);
        }
    }
    best
}

/// `(find_prior(i, cards) or {}).get("answer")` truthy: the owner already answered this question.
/// Test: `test_answered_prior_card_blocks_the_create`.
pub fn answered(i: &Json, cards: &[Json]) -> bool {
    find_prior(i, cards).is_some_and(|c| truthy(c, "answer"))
}

/// Why: the pruned archive is the only record of a card the owner answered and the store dropped.
/// What: `prior_cards(root, ids)`: the `data` of each line of
/// `<dirname(abspath(root))>/owner-queue-archive/pruned.jsonl` that names one of `ids`, parses,
/// and is a decision, question, action or blocker card whose `il` is in `ids`. A file that
/// cannot be opened is no cards; a line that is not JSON is skipped.
/// Test: `test_reads_the_pruned_archive_beside_the_store`, `an_unreadable_archive_is_no_prior`.
///
/// # Errors
/// What the script raises: text that is not UTF-8, a JSON line that is not an object, an `il`
/// that is a list or an object.
pub fn prior_cards(root: &str, ids: &BTreeSet<String>) -> Result<Vec<Json>, Crash> {
    let path = super::parent_abs(Path::new(root))
        .join("owner-queue-archive")
        .join("pruned.jsonl");
    // `except OSError: return []`.
    let Ok(bytes) = std::fs::read(&path) else {
        return Ok(Vec::new());
    };
    let text = String::from_utf8(bytes).map_err(|e| {
        let at = e.utf8_error().valid_up_to();
        let byte = e.as_bytes().get(at).copied().unwrap_or(0);
        Crash::new(
            "UnicodeDecodeError",
            format!("'utf-8' codec can't decode byte 0x{byte:02x} in position {at}"),
        )
    })?;
    // Text mode reads `\r\n` and `\r` as line ends.
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    let mut out = Vec::new();
    for line in text.split('\n') {
        if !ids.iter().any(|x| line.contains(x.as_str())) {
            continue;
        }
        let Ok(v) = Json::parse(line) else {
            continue;
        };
        if !matches!(v, Json::Obj(_)) {
            return Err(super::docs::no_get(&v));
        }
        let Some(d) = v.get("data").filter(|d| matches!(d, Json::Obj(_))) else {
            continue;
        };
        let il = match d.get("il") {
            Some(Json::Arr(_)) => return Err(unhashable("list")),
            Some(Json::Obj(_)) => return Err(unhashable("dict")),
            Some(Json::Str(s)) => s.as_str(),
            _ => continue,
        };
        if ids.contains(il) && sv(d, "kind").is_some_and(|k| CARD_KINDS.contains(&k)) {
            out.push(d.clone());
        }
    }
    Ok(out)
}

fn unhashable(ty: &str) -> Crash {
    Crash::new("TypeError", format!("unhashable type: '{ty}'"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn card(il: &str, title: &str, answer: &str, created: &str) -> Json {
        let mut c = Json::Obj(Vec::new());
        c.set("il", il);
        c.set("kind", "decision");
        c.set("title", title);
        c.set("answer", answer);
        c.set("created", created);
        c
    }

    fn ask(id: &str, title: &str) -> Json {
        let mut i = Json::Obj(Vec::new());
        i.set("id", id);
        i.set("title", title);
        i
    }

    /// A reworded title is the same question; a reused id with another title, or a canary, is not.
    #[test]
    fn find_prior_matches_reworded_titles_only() {
        let i = ask(
            "zq-D01",
            "Backup: delete the superseded and partial objects it left behind?",
        );
        let reworded = card(
            "zq-D01",
            "Backup: delete the superseded and the partial objects it left behind on the host?",
            "Delete",
            "2026-10-02T00:00:00Z",
        );
        let older = card(
            "zq-D01",
            "Backup: delete the superseded and partial objects it left behind?",
            "",
            "2026-10-01T00:00:00Z",
        );
        let other = card(
            "zq-D01",
            "Port: read time zones with our own small reader, or add a library?",
            "Own",
            "2026-10-03T00:00:00Z",
        );
        let mut canary = card("zq-D01", "selftest canary 17", "x", "2026-10-04T00:00:00Z");
        canary.set("selftest", true);
        let elsewhere = card("zq-D02", i.s("title"), "x", "2026-10-05T00:00:00Z");
        let cards = [older, reworded.clone(), other, canary, elsewhere];
        assert_eq!(
            find_prior(&i, &cards),
            Some(&reworded),
            "the newest match wins"
        );
        assert!(answered(&i, &cards));
        assert_eq!(
            find_prior(&i, &cards[2..4]),
            None,
            "same id, other question"
        );
        assert!(
            !answered(&ask("zq-D01", ""), &cards),
            "no title words, no match"
        );
    }

    /// Only decision/action cards of the asked ids come back; junk lines are skipped.
    #[test]
    fn test_reads_the_pruned_archive_beside_the_store() -> Result<(), Box<dyn std::error::Error>> {
        let t = tempfile::tempdir()?;
        std::fs::create_dir(t.path().join("owner-queue-archive"))?;
        let rec = |il: &str, kind: &str| {
            format!(
                r#"{{"id": "N1", "collection": "items", "data": {{"il": "{il}", "kind": "{kind}"}}}}"#
            )
        };
        let lines = [
            rec("zq-D01", "decision"),
            rec("zq-D07", "decision"),
            rec("zq-D01", "task"),
            "not json zq-D01".to_owned(),
            rec("zq-D01", "action"),
        ];
        std::fs::write(
            t.path().join("owner-queue-archive/pruned.jsonl"),
            lines.join("\r\n"),
        )?;
        let ids: BTreeSet<String> = ["zq-D01".to_owned()].into();
        let root = t.path().join("owner-queue").to_string_lossy().into_owned();
        let got = prior_cards(&root, &ids)?;
        let kinds: Vec<&str> = got.iter().filter_map(|c| sv(c, "kind")).collect();
        assert_eq!(kinds, ["decision", "action"]);
        Ok(())
    }

    /// Error arm: a missing archive is no prior; a non-object line or an unhashable `il` raises.
    #[test]
    fn an_unreadable_archive_is_no_prior() -> Result<(), Box<dyn std::error::Error>> {
        let ids: BTreeSet<String> = ["zq-D01".to_owned()].into();
        assert!(prior_cards("/nonexistent/owner-queue", &ids)?.is_empty());
        let t = tempfile::tempdir()?;
        let archive = t.path().join("owner-queue-archive");
        std::fs::create_dir(&archive)?;
        let root = t.path().join("owner-queue").to_string_lossy().into_owned();
        for (line, class) in [
            (r#"["zq-D01"]"#, "AttributeError"),
            (
                r#"{"data": {"il": ["zq-D01"], "kind": "decision"}}"#,
                "TypeError",
            ),
        ] {
            std::fs::write(archive.join("pruned.jsonl"), line)?;
            let e = prior_cards(&root, &ids).err().ok_or("raised")?;
            assert_eq!(e.class, class, "{line}");
        }
        std::fs::write(archive.join("pruned.jsonl"), b"zq-D01 \xff")?;
        let e = prior_cards(&root, &ids).err().ok_or("raised")?;
        assert_eq!(e.class, "UnicodeDecodeError");
        Ok(())
    }
}
