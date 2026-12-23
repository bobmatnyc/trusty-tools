//! Yahoo web search results page, written from a live capture (2026-12-01).
//!
//! Why: a second keyless web back end; its results overlap DuckDuckGo's
//! enough for the merge to rank agreement first.
//! What: GET `config::YAHOO_URL?p=…`; each `div.algo` gives the
//! `.compTitle a` link, the `h3.title` title and the `.compText` snippet.
//! Links go through `r.search.yahoo.com/…/RU=<encoded url>/RK=…`; the target
//! is decoded from the `RU=` segment. Links still on a yahoo.com host (ads,
//! internal pages) are dropped.
//! Test: `parses_algo_results`, `decodes_ru_segment`.

use percent_encoding::percent_decode_str;
use scraper::Html;
use url::Url;

use super::engine::{EngineError, Hit, get_text, selector, text_of, web_url, with_query};
use crate::config::YAHOO_URL;

pub(crate) async fn search(query: &str) -> Result<Vec<Hit>, EngineError> {
    let url = with_query(YAHOO_URL, &[("p", query)])?;
    parse(&get_text(url).await?)
}

pub(crate) fn parse(html: &str) -> Result<Vec<Hit>, EngineError> {
    let document = Html::parse_document(html);
    let results = selector("div.algo")?;
    let link = selector(".compTitle a[href]")?;
    let title = selector("h3.title")?;
    let snippet = selector(".compText")?;
    let mut hits = Vec::new();
    for result in document.select(&results) {
        let Some(anchor) = result.select(&link).next() else {
            continue;
        };
        let Some(url) = anchor.value().attr("href").and_then(target) else {
            continue;
        };
        let Some(heading) = result.select(&title).next() else {
            continue;
        };
        hits.push(Hit {
            title: text_of(heading),
            url,
            snippet: result
                .select(&snippet)
                .next()
                .map(text_of)
                .unwrap_or_default(),
        });
    }
    Ok(hits)
}

/// The result URL behind Yahoo's click-tracking link.
fn target(href: &str) -> Option<String> {
    let decoded = match href.split("/RU=").nth(1) {
        Some(rest) => {
            let encoded = rest.split("/RK=").next().unwrap_or(rest);
            percent_decode_str(encoded).decode_utf8().ok()?.into_owned()
        }
        None => href.to_owned(),
    };
    let url = web_url(&decoded)?;
    let host = Url::parse(&url).ok()?.host_str()?.to_owned();
    (!host.ends_with("yahoo.com")).then_some(url)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_ru_segment() {
        let href = "https://r.search.yahoo.com/_ylt=A2R;_ylu=Y2/RV=2/RE=1797/RO=10/RU=https%3a%2f%2fdocs.rs%2ftokio%2flatest%2f/RK=2/RS=eXX-";
        assert_eq!(target(href), Some("https://docs.rs/tokio/latest/".into()));
        assert_eq!(target("https://r.search.yahoo.com/cbclk/dWU9/RS=1"), None);
    }

    #[test]
    fn parses_algo_results() {
        let page = r#"<li><div class="dd algo algo-sr Sr"><div class="compTitle options-toggle">
            <a href="https://r.search.yahoo.com/_ylt=A/RV=2/RU=https%3a%2f%2fdocs.rs%2f/RK=2/RS=x-">
            <div><span>Docs.rs</span>https://docs.rs</div>
            <h3 class="title"><span>spawn_blocking in tokio::task</span></h3></a></div>
            <div class="compText aAbs"><p> Tokio will <b>spawn</b> more threads. </p></div></div></li>"#;
        assert_eq!(
            parse(page).expect("parses"),
            vec![Hit {
                title: "spawn_blocking in tokio::task".into(),
                url: "https://docs.rs/".into(),
                snippet: "Tokio will spawn more threads.".into(),
            }]
        );
    }
}
