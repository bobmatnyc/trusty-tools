//! `fetch(url, offset)`: the Safari attempt, the fallback agents, and paging.
//!
//! Why: the research agent reads long pages in 40,000-character parts and
//! needs the pages that only a link-preview agent is served (Anubis, some
//! AWS WAF and Akamai sites).
//! What: upstream `fetch.fetch` plus `server.page_part`. Safari first; after
//! a refusal, a bot-check marker or a sparse page, each fallback agent is
//! tried and its page kept only if its text is longer; a Chrome profile is
//! tried last (not upstream, #12413). The upstream 16-page LRU is not ported:
//! an `offset > 0` call fetches the page again.
//! Test: `pages_long_text_with_trailer`, `first_part_has_title_and_url`,
//! `reports_empty_and_past_end`, `chrome_reads_page_the_others_are_refused`;
//! network: `fallback_bot_set`.

use tokio::time::Instant;

use crate::config::{FALLBACK_AGENTS, FETCH_TIMEOUT, PAGE_CHARACTERS};
use crate::error::FetchError;
use crate::fetch::{Identity, Page, Profile, fetch_page_with};
use crate::guard::Guard;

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
/// What: Safari first, then [`fallbacks`] in order; one 30 s deadline covers
/// every attempt. Errors other than a refusal end the fetch at once.
/// Test: `chrome_reads_page_the_others_are_refused`; network:
/// `fallback_bot_set` (ignored).
pub async fn read_page(url: &str) -> Result<Page, FetchError> {
    read_page_with(&Guard::default(), url).await
}

async fn read_page_with(guard: &Guard, url: &str) -> Result<Page, FetchError> {
    let deadline = Instant::now() + FETCH_TIMEOUT;
    let safari = Identity::Safari.into();
    let (page, refusal) = match fetch_page_with(guard, safari, url, deadline).await {
        Ok(page) if page.bot_check => (None, FetchError::BotCheck),
        Ok(page) if !page.sparse => return Ok(page),
        Ok(page) => (Some(page), FetchError::BotCheck),
        Err(error) if error.is_refusal() => (None, error),
        Err(error) => return Err(error),
    };
    // Some sites answer the agents they do not serve with an empty page.
    let floor = page.as_ref().map_or(0, |p| p.text.chars().count());
    for profile in fallbacks() {
        if let Ok(other) = fetch_page_with(guard, profile, url, deadline).await
            && !other.bot_check
            && other.text.chars().count() > floor
        {
            return Ok(other);
        }
    }
    page.ok_or(refusal)
}

/// Upstream's `FALLBACK_AGENTS`, then the Chrome profile (See #12413).
fn fallbacks() -> impl Iterator<Item = Profile> {
    let agents = FALLBACK_AGENTS
        .into_iter()
        .map(|a| Identity::Agent(a).into());
    agents.chain([Profile::Chrome])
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

    /// A loopback server that refuses every request with 403 unless its
    /// User-Agent names Chrome, like the Cloudflare sites of #12413.
    async fn serve_chrome_only() -> std::net::SocketAddr {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind loopback");
        let address = listener.local_addr().expect("local address");
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let mut request = [0u8; 4096];
                let read = socket.read(&mut request).await.unwrap_or(0);
                let head = String::from_utf8_lossy(&request[..read]).to_ascii_lowercase();
                let chrome = head
                    .lines()
                    .any(|l| l.starts_with("user-agent:") && l.contains("chrome/"));
                let reply = if chrome {
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: 38\r\nConnection: close\r\n\r\n<title>T</title><p>hello from test</p>"
                } else {
                    "HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                };
                let _ = socket.write_all(reply.as_bytes()).await;
                let _ = socket.shutdown().await;
            }
        });
        address
    }

    #[tokio::test]
    async fn chrome_reads_page_the_others_are_refused() {
        let address = serve_chrome_only().await;
        let guard = Guard::allowing(vec![address.ip()]);
        let page = read_page_with(&guard, &format!("http://{address}/"))
            .await
            .expect("the Chrome fallback reads the page");
        assert_eq!(page.text, "hello from test");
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
