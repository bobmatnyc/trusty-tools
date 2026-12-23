//! HTML to Markdown-ish text, following upstream `fetch.py` `render`,
//! `text_of`, `page_text` and `links`.
//!
//! Why: the bot-set score is "phrase occurs in the page text", so the spike
//! compares fairly only if the text is built the way upstream builds it,
//! including `[label](href)` links (one phrase is a link path).
//! What: drops chrome elements (nav, footer, script, hidden, ARIA landmarks),
//! breaks blocks, prefixes headings and list items, renders off-page links,
//! and prefers a single `<main>`/`<article>` that holds over half the text.
//! Not ported: React streaming-SSR placement (`$RC`/`$RS`) and charset
//! detection; the caller decodes bytes as lossy UTF-8.
//! Test: `drops_chrome_and_renders_links`, `prefers_single_main`,
//! `keeps_pre_as_code_block`, `counts_page_links_only`.

use ego_tree::NodeRef;
use scraper::{ElementRef, Html, Node};
use url::Url;

/// Links longer than this are rendered as their label only.
pub const MAX_ADDRESS: usize = 500;

const DROPPED: &[&str] = &[
    "script", "style", "noscript", "svg", "canvas", "iframe", "object", "head", "nav", "footer",
    "aside", "button", "select", "textarea",
];
const DROPPED_ROLES: &[&str] = &[
    "navigation",
    "banner",
    "contentinfo",
    "complementary",
    "search",
    "dialog",
];
const HEADINGS: &[&str] = &["h1", "h2", "h3", "h4", "h5", "h6"];
const BLOCKS: &[&str] = &[
    "address",
    "article",
    "blockquote",
    "details",
    "div",
    "dl",
    "dd",
    "dt",
    "fieldset",
    "figcaption",
    "figure",
    "form",
    "header",
    "hr",
    "main",
    "ol",
    "p",
    "section",
    "summary",
    "table",
    "ul",
];

/// Title, text and link count of one HTML page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Extracted {
    /// `<title>` text, whitespace collapsed.
    pub title: String,
    /// The rendered page text.
    pub text: String,
    /// Links to other pages, menus included (upstream `links`).
    pub links: usize,
}

/// Why: one parse serves the text, the title and the sparse-page link count.
/// What: upstream `page_text` plus `links` over a single html5ever parse.
/// Test: `drops_chrome_and_renders_links`, `prefers_single_main`.
pub fn extract(html: &str, base: &Url) -> Extracted {
    let document = Html::parse_document(html);
    let root = document.root_element();
    let elements = || root.descendants().filter_map(ElementRef::wrap);

    let title = elements()
        .find(|el| el.value().name() == "title")
        .map(|el| inline(&el.text().collect::<String>()).trim().to_owned())
        .unwrap_or_default();
    let links = elements()
        .filter(|el| el.value().name() == "a")
        .filter(|el| is_page_link(el.value().attr("href").unwrap_or("")))
        .count();

    let mut text = text_of(&[root], base);
    let mains: Vec<ElementRef<'_>> = elements()
        .filter(|el| el.value().name() == "main")
        .collect();
    let mains = if mains.is_empty() {
        elements()
            .filter(|el| el.value().name() == "article")
            .collect()
    } else {
        mains
    };
    if let [only] = mains.as_slice() {
        let main = text_of(&[*only], base);
        if main.chars().count() * 2 > text.chars().count() {
            text = main;
        }
    }
    Extracted { title, text, links }
}

fn is_page_link(href: &str) -> bool {
    let href = href.trim().to_lowercase();
    !href.is_empty()
        && !["#", "javascript:", "mailto:", "tel:"]
            .iter()
            .any(|p| href.starts_with(p))
}

/// Collapses every whitespace run to one space (Python `re.sub(r"\s+", " ")`).
fn inline(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_space = false;
    for c in text.chars() {
        if c.is_whitespace() {
            if !in_space {
                out.push(' ');
            }
            in_space = true;
        } else {
            out.push(c);
            in_space = false;
        }
    }
    out
}

fn text_of(nodes: &[ElementRef<'_>], base: &Url) -> String {
    let mut out = Vec::new();
    for node in nodes {
        render(*node, base, &mut out);
    }
    let joined = out.concat();
    let mut lines = Vec::new();
    let mut code = false;
    for line in joined.split('\n') {
        let line = if line.trim() == "```" {
            code = !code;
            "```"
        } else {
            line
        };
        lines.push(if code { line.trim_end() } else { line.trim() });
    }
    collapse_blank_lines(&lines.join("\n")).trim().to_owned()
}

/// `re.sub(r"\n{3,}", "\n\n", text)`.
fn collapse_blank_lines(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut run = 0;
    for c in text.chars() {
        if c == '\n' {
            run += 1;
            if run <= 2 {
                out.push(c);
            }
        } else {
            run = 0;
            out.push(c);
        }
    }
    out
}

fn render(node: ElementRef<'_>, base: &Url, out: &mut Vec<String>) {
    let el = node.value();
    let tag = el.name();
    if DROPPED.contains(&tag)
        || el.attr("role").is_some_and(|r| DROPPED_ROLES.contains(&r))
        || el.attr("hidden").is_some()
        || el.attr("aria-hidden") == Some("true")
    {
        return;
    }
    // A template with only text holds data, such as a site's settings as JSON.
    if tag == "template" && !has_child_nodes(*node) {
        return;
    }
    if tag == "pre" {
        let body: String = node.text().collect();
        out.push(format!("\n\n```\n{}\n```\n\n", body.trim_matches('\n')));
        return;
    }
    let heading = HEADINGS.contains(&tag);
    let block = BLOCKS.contains(&tag);
    match tag {
        "br" => out.push("\n".to_owned()),
        "li" => out.push("\n- ".to_owned()),
        "tr" => out.push("\n".to_owned()),
        "td" | "th" => out.push(" | ".to_owned()),
        _ if block => out.push("\n\n".to_owned()),
        _ if heading => {
            let level = tag[1..].parse::<usize>().unwrap_or(1);
            out.push(format!("\n\n{} ", "#".repeat(level)));
        }
        _ => {}
    }

    let start = out.len();
    render_children(*node, base, out);
    if tag == "a" {
        render_link(el.attr("href").unwrap_or(""), base, start, out);
    }
    if block || heading {
        out.push("\n\n".to_owned());
    }
}

fn render_children(node: NodeRef<'_, Node>, base: &Url, out: &mut Vec<String>) {
    for child in node.children() {
        match child.value() {
            Node::Text(text) => out.push(inline(text)),
            Node::Element(_) => {
                if let Some(el) = ElementRef::wrap(child) {
                    render(el, base, out);
                }
            }
            // html5ever puts a template's content in a fragment child.
            Node::Fragment => render_children(child, base, out),
            _ => {}
        }
    }
}

/// Whether a template holds elements or comments, not only text (lxml `len`).
fn has_child_nodes(node: NodeRef<'_, Node>) -> bool {
    node.children().any(|child| match child.value() {
        Node::Element(_) | Node::Comment(_) => true,
        Node::Fragment => has_child_nodes(child),
        _ => false,
    })
}

fn render_link(href: &str, base: &Url, start: usize, out: &mut Vec<String>) {
    let label = out[start..].concat().trim().to_owned();
    let Ok(target) = base.join(href) else {
        return;
    };
    let target = target.to_string();
    let off_page = without_fragment(&target) != without_fragment(base.as_str());
    let http = target.starts_with("http://") || target.starts_with("https://");
    if !label.is_empty() && http && off_page && target.len() <= MAX_ADDRESS {
        out.truncate(start);
        out.push(format!("[{label}]({target})"));
    }
}

fn without_fragment(address: &str) -> &str {
    address.split('#').next().unwrap_or(address)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base() -> Url {
        Url::parse("https://example.com/page").expect("constant URL parses")
    }

    #[test]
    fn drops_chrome_and_renders_links() {
        let html = r##"<html><head><title> A  page </title></head><body>
            <nav><a href="/menu">Menu</a></nav>
            <div role="dialog">Cookies?</div>
            <h2>Head</h2><p>Read <a href="/r/x/comments/1">this post</a> and
            <a href="#top">top</a>.</p><script>var x = 1;</script>
            <ul><li>one</li><li hidden>two</li></ul></body></html>"##;
        let page = extract(html, &base());
        assert_eq!(page.title, "A page");
        assert_eq!(
            page.text,
            "## Head\n\nRead [this post](https://example.com/r/x/comments/1) and top.\n\n- one"
        );
        assert_eq!(page.links, 2, "the menu link counts, #top does not");
    }

    #[test]
    fn prefers_single_main() {
        let html = "<body><div>Side text</div><main><p>Main body text here</p></main></body>";
        assert_eq!(extract(html, &base()).text, "Main body text here");
    }

    #[test]
    fn keeps_pre_as_code_block() {
        let html = "<body><p>Run</p><pre>\n  cargo test\n</pre></body>";
        assert_eq!(extract(html, &base()).text, "Run\n\n```\n  cargo test\n```");
    }

    #[test]
    fn counts_page_links_only() {
        let html = r##"<a href="/a">a</a><a href=" mailto:x@y">m</a><a href="javascript:void(0)">j</a>
            <a>none</a><a href="tel:1">t</a><a href="https://b.example/">b</a>"##;
        assert_eq!(extract(html, &base()).links, 2);
    }
}
