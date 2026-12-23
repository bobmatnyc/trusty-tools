//! Merging the engines' result lists into one ranking.
//!
//! Why: a URL several engines rank high is the best evidence of relevance.
//! What: the rule accepted by the Architect for #12413 (written new, from
//! the research notes): results are keyed by URL without its scheme; on a
//! duplicate the longer title and the longer snippet win, the engines are
//! unioned and https is preferred. Score = (product of the weights of the
//! engines that returned it) x (number of hits) x sum(1 / position). A result
//! any engine in `config::RANKED_FIRST` returned (Brave) sorts ahead of every
//! other; within each group, by score, ties kept in first-seen order.
//! Test: `merges_duplicates_and_ranks_agreement_first`,
//! `brave_ranks_first_and_merges_with_keyless`.

use super::engine::Hit;
use crate::config::{Engine, RANKED_FIRST};

/// One merged result.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Merged {
    pub title: String,
    pub url: String,
    pub snippet: String,
    pub engines: Vec<&'static str>,
    pub score: f64,
}

struct Entry {
    key: String,
    merged: Merged,
    weights: Vec<f64>,
    positions: Vec<usize>,
}

/// The URL without its scheme: `https://a/b` and `http://a/b` are one result.
fn key(url: &str) -> &str {
    url.split_once("://").map_or(url, |(_, rest)| rest)
}

pub(crate) fn merge(lists: &[(Engine, Vec<Hit>)]) -> Vec<Merged> {
    let mut entries: Vec<Entry> = Vec::new();
    for (engine, hits) in lists {
        for (index, hit) in hits.iter().enumerate() {
            let position = index + 1;
            match entries.iter_mut().find(|e| e.key == key(&hit.url)) {
                Some(entry) => {
                    let m = &mut entry.merged;
                    if hit.title.chars().count() > m.title.chars().count() {
                        m.title = hit.title.clone();
                    }
                    if hit.snippet.chars().count() > m.snippet.chars().count() {
                        m.snippet = hit.snippet.clone();
                    }
                    if hit.url.starts_with("https://") && !m.url.starts_with("https://") {
                        m.url = hit.url.clone();
                    }
                    if !m.engines.contains(&engine.name) {
                        m.engines.push(engine.name);
                        entry.weights.push(engine.weight);
                    }
                    entry.positions.push(position);
                }
                None => entries.push(Entry {
                    key: key(&hit.url).to_owned(),
                    merged: Merged {
                        title: hit.title.clone(),
                        url: hit.url.clone(),
                        snippet: hit.snippet.clone(),
                        engines: vec![engine.name],
                        score: 0.0,
                    },
                    weights: vec![engine.weight],
                    positions: vec![position],
                }),
            }
        }
    }
    let mut merged: Vec<Merged> = entries
        .into_iter()
        .map(|entry| {
            let weight: f64 = entry.weights.iter().product();
            let hits = entry.positions.len() as f64;
            let closeness: f64 = entry.positions.iter().map(|&p| 1.0 / p as f64).sum();
            Merged {
                score: weight * hits * closeness,
                ..entry.merged
            }
        })
        .collect();
    let first = |m: &Merged| m.engines.iter().any(|name| RANKED_FIRST.contains(name));
    merged.sort_by(|a, b| {
        first(b)
            .cmp(&first(a))
            .then_with(|| b.score.total_cmp(&a.score))
    });
    merged
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hit(title: &str, url: &str, snippet: &str) -> Hit {
        Hit {
            title: title.into(),
            url: url.into(),
            snippet: snippet.into(),
        }
    }

    #[test]
    fn merges_duplicates_and_ranks_agreement_first() {
        let a = Engine {
            name: "a",
            weight: 1.0,
        };
        let b = Engine {
            name: "b",
            weight: 2.0,
        };
        let merged = merge(&[
            (
                a,
                vec![
                    hit("Only A", "https://one.example/", "x"),
                    hit("T", "http://both.example/p", "short"),
                ],
            ),
            (
                b,
                vec![hit(
                    "Longer title",
                    "https://both.example/p",
                    "a longer snippet",
                )],
            ),
        ]);
        assert_eq!(merged[0].url, "https://both.example/p");
        assert_eq!(merged[0].title, "Longer title");
        assert_eq!(merged[0].snippet, "a longer snippet");
        assert_eq!(merged[0].engines, vec!["a", "b"]);
        // weights 1 x 2, two hits, positions 2 and 1: 2 x 2 x 1.5 = 6.
        assert!((merged[0].score - 6.0).abs() < 1e-9);
        assert_eq!(merged[1].url, "https://one.example/");
        assert!((merged[1].score - 1.0).abs() < 1e-9);
    }
}
