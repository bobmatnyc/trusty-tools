//! `fetch(url, offset)`: the Safari attempt, the fallback agents, and paging.
//!
//! Why: the research agent reads long pages in 40,000-character parts and
//! needs the pages that only a link-preview agent is served (Anubis, some
//! AWS WAF and Akamai sites).
//! What: upstream `fetch.fetch` plus `server.page_part`. Safari first; after
//! a refusal, a bot-check marker or a sparse page, each fallback agent is
//! tried and its page kept only if its text is longer. The upstream 16-page
//! LRU is not ported: an `offset > 0` call fetches the page again.
//! Test: `pages_long_text_with_trailer`, `first_part_has_title_and_url`,
//! `reports_empty_and_past_end`; network: `fallback_bot_set`.

use tokio::time::Instant;

use crate::config::{FALLBACK_AGENTS, FETCH_TIMEOUT, PAGE_CHARACTERS};
use crate::error::FetchError;
use crate::fetch::{Identity, Page, fetch_page};

/// One part of a fetched page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PagePart {
    /// The final URL of the page.
    pub url: String,
    /// The page title, or empty.
    pub title: String,
    /// The part as upstream shows it: header on the first part, trailer when
    /// more follows.
    pub text: String,
    /// Offset of the next part, or `None` at the end.
    pub next_offset: Option<usize>,
    /// Characters in the whole page text.
    pub total_chars: usize,
}

/// Why: the crate's page reader.
/// What: [`read_page`] then [`page_part`] at `offset` (in characters).
/// Test: `fallback_bot_set` (network); paging in this module's tests.
pub async fn fetch(url: &str, offset: usize) -> Result<PagePart, FetchError> {
    let page = read_page(url).await?;
    Ok(page_part(&page, offset))
}

/// Why: upstream's fallback flow, used by `fetch` and the bot-set spike.
/// What: Safari first, then `FALLBACK_AGENTS` in order; one 30 s deadline
/// covers every attempt. Errors other than a refusal end the fetch at once.
/// Test: `fallback_bot_set` (network, ignored).
pub async fn read_page(url: &str) -> Result<Page, FetchError> {
    let deadline = Instant::now() + FETCH_TIMEOUT;
    let (page, refusal) = match fetch_page(Identity::Safari, url, deadline).await {
        Ok(page) if page.bot_check => (None, FetchError::BotCheck),
        Ok(page) if !page.sparse => return Ok(page),
        Ok(page) => (Some(page), FetchError::BotCheck),
        Err(error) if error.is_refusal() => (None, error),
        Err(error) => return Err(error),
    };
    // Some sites answer the agents they do not serve with an empty page.
    let floor = page.as_ref().map_or(0, |p| p.text.chars().count());
    for agent in FALLBACK_AGENTS {
        if let Ok(other) = fetch_page(Identity::Agent(agent), url, deadline).await
            && !other.bot_check
            && other.text.chars().count() > floor
        {
            return Ok(other);
        }
    }
    page.ok_or(refusal)
}

/// Why: a model reads a long page in parts it can hold.
/// What: upstream `page_part`: `PAGE_CHARACTERS` characters from `offset`;
/// the first part starts `# {title}\n{url}\n\n`; a part with more after it
/// ends `[Characters {start}-{end} of {len}. Use offset={end} to continue]`.
/// Test: `pages_long_text_with_trailer`, `first_part_has_title_and_url`,
/// `reports_empty_and_past_end`.
pub fn page_part(page: &Page, offset: usize) -> PagePart {
    let total = page.text.chars().count();
    let start = offset.min(total);
    let end = total.min(start + PAGE_CHARACTERS);
    let mut part: String = page.text.chars().skip(start).take(end - start).collect();
    if part.is_empty() {
        part = if start > 0 {
            "(offset is past the end of the page)".to_owned()
        } else {
            "(the page has no text)".to_owned()
        };
    }
    if start == 0 {
        let title = if page.title.is_empty() {
            String::new()
        } else {
            format!("# {}\n", page.title)
        };
        part = format!("{title}{}\n\n{part}", page.url);
    }
    let next_offset = (end < total).then_some(end);
    if next_offset.is_some() {
        part.push_str(&format!(
            "\n\n[Characters {start}-{end} of {total}. Use offset={end} to continue]"
        ));
    }
    PagePart {
        url: page.url.clone(),
        title: page.title.clone(),
        text: part,
        next_offset,
        total_chars: total,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(title: &str, text: &str) -> Page {
        Page {
            url: "https://example.com/".into(),
            title: title.into(),
            text: text.into(),
            sparse: false,
            bot_check: false,
        }
    }

    #[test]
    fn first_part_has_title_and_url() {
        let part = page_part(&page("Hi", "body"), 0);
        assert_eq!(part.text, "# Hi\nhttps://example.com/\n\nbody");
        assert_eq!(part.next_offset, None);
        assert_eq!(
            page_part(&page("", "body"), 0).text,
            "https://example.com/\n\nbody"
        );
    }

    #[test]
    fn pages_long_text_with_trailer() {
        let text = "é".repeat(PAGE_CHARACTERS + 5);
        let first = page_part(&page("", &text), 0);
        assert_eq!(first.next_offset, Some(PAGE_CHARACTERS));
        let trailer = format!(
            "\n\n[Characters 0-{PAGE_CHARACTERS} of {}. Use offset={PAGE_CHARACTERS} to continue]",
            PAGE_CHARACTERS + 5
        );
        assert!(first.text.ends_with(&trailer));
        let second = page_part(&page("", &text), PAGE_CHARACTERS);
        assert_eq!(second.text, "ééééé");
        assert_eq!(second.next_offset, None);
    }

    #[test]
    fn reports_empty_and_past_end() {
        assert_eq!(
            page_part(&page("", ""), 0).text,
            "https://example.com/\n\n(the page has no text)"
        );
        assert_eq!(
            page_part(&page("", "abc"), 10).text,
            "(offset is past the end of the page)"
        );
    }
}
