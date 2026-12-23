//! DuckDuckGo's HTML results page, written from a live capture (2026-12-01).
//!
//! Why: a keyless web back end with fresh results.
//! What: GET `config::DUCKDUCKGO_URL?q=…`; each `div.result` that is not an
//! ad gives `a.result__a` (title, link) and `.result__snippet`. A link of the
//! form `//duckduckgo.com/l/?uddg=<url>` is unwrapped. A 202 or a page with
//! the anomaly challenge is a refusal.
//! Test: `parses_results_and_skips_ads`, `unwraps_redirect_links`,
//! `challenge_page_is_refusal`.

use scraper::Html;
use url::Url;

use super::engine::{EngineError, Hit, get_text, selector, text_of, web_url, with_query};
use crate::config::DUCKDUCKGO_URL;

pub(crate) async fn search(query: &str) -> Result<Vec<Hit>, EngineError> {
    let url = with_query(DUCKDUCKGO_URL, &[("q", query)])?;
    parse(&get_text(url).await?)
}

pub(crate) fn parse(html: &str) -> Result<Vec<Hit>, EngineError> {
    let document = Html::parse_document(html);
    let results = selector("div.result")?;
    let link = selector("a.result__a")?;
    let snippet = selector(".result__snippet")?;
    let mut hits = Vec::new();
    for result in document.select(&results) {
        if result.value().classes().any(|c| c == "result--ad") {
            continue;
        }
        let Some(anchor) = result.select(&link).next() else {
            continue;
        };
        let Some(url) = anchor.value().attr("href").and_then(unwrap_link) else {
            continue;
        };
        hits.push(Hit {
            title: text_of(anchor),
            url,
            snippet: result
                .select(&snippet)
                .next()
                .map(text_of)
                .unwrap_or_default(),
        });
    }
    if hits.is_empty() && (html.contains("anomaly-modal") || html.contains("challenge-form")) {
        return Err(EngineError::refused("CAPTCHA"));
    }
    Ok(hits)
}

/// The result URL, unwrapping DuckDuckGo's `/l/?uddg=` redirect.
fn unwrap_link(href: &str) -> Option<String> {
    let absolute = if href.starts_with("//") {
        format!("https:{href}")
    } else {
        href.to_owned()
    };
    let url = Url::parse(&absolute).ok()?;
    if url
        .host_str()
        .is_some_and(|h| h.ends_with("duckduckgo.com"))
        && url.path() == "/l/"
    {
        let target = url.query_pairs().find(|(k, _)| k == "uddg")?.1.into_owned();
        return web_url(&target);
    }
    web_url(&absolute)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: &str = r#"<div class="results">
      <div class="result results_links web-result result--ad"><h2 class="result__title">
        <a class="result__a" href="https://ads.example/">Ad</a></h2></div>
      <div class="result results_links web-result"><h2 class="result__title">
        <a rel="nofollow" class="result__a" href="https://docs.rs/tokio/latest/">spawn_blocking in
        tokio::task</a></h2>
        <a class="result__snippet" href="https://docs.rs/tokio/latest/">Use <b>spawn_blocking</b> for
        short-lived blocking operations</a></div></div>"#;

    #[test]
    fn parses_results_and_skips_ads() {
        let hits = parse(PAGE).expect("parses");
        assert_eq!(
            hits,
            vec![Hit {
                title: "spawn_blocking in tokio::task".into(),
                url: "https://docs.rs/tokio/latest/".into(),
                snippet: "Use spawn_blocking for short-lived blocking operations".into(),
            }]
        );
    }

    #[test]
    fn unwraps_redirect_links() {
        assert_eq!(
            unwrap_link("//duckduckgo.com/l/?uddg=https%3A%2F%2Fexample.com%2Fa%3Fb%3D1&rut=x"),
            Some("https://example.com/a?b=1".into())
        );
        assert_eq!(unwrap_link("javascript:void(0)"), None);
    }

    #[test]
    fn challenge_page_is_refusal() {
        let refused = parse(r#"<div class="anomaly-modal__title">Unfortunately, bots</div>"#);
        assert_eq!(refused, Err(EngineError::refused("CAPTCHA")));
    }
}
