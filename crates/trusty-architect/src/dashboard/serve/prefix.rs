//! Serving the dashboard page under a mount prefix (#12717 PR3a-1).
//!
//! Why: the page and its shim ask for absolute paths (`/api/items`,
//! `/config.json`, `/static/tokens.css`, `/live`). The console serves the
//! dashboard only under `/tools/architect/` (pages) and `/api/architect/`
//! (API), so served as is, every request would miss the mount. The page files
//! are byte-identical copies checked by a drift gate, so the adaptation
//! happens here, when the page is served.
//! What: [`Prefix`] names the two mount points. [`Prefix::adapt`] takes the
//! served HTML and (1) rewrites a literal `href`/`src`/`action` attribute
//! value that is an absolute path of the dashboard, (2) rewrites the two
//! script literals that compare or set `location` against `/live`, and (3)
//! inserts `prefix_shim.html` first in `<head>`: it patches `fetch`, XHR,
//! `EventSource`, `window.open`, `setAttribute` and the URL property setters
//! to apply the same rule at run time. The rule ([`Prefix::map_path`]):
//! `/api/x` becomes `<api>/x`; a path of the dashboard's page routes becomes
//! `<ui><path>`; a path already under a mount, a `//host` URL, a relative
//! URL, a fragment and any URL on another origin stay as they are. With no
//! prefix configured nothing here runs and the served bytes are unchanged.
//! Test: `map_path_follows_the_rule`, `adapt_rewrites_attributes_and_inserts_the_shim`,
//! `adapt_rewrites_the_live_page_script_literals`, `live_page_is_adapted_only_under_a_prefix`;
//! the console's mount test of the page lives in trusty-console.
// #12717: PR3a-1, the page works under the console prefix.

use super::page::head_open;

/// The page routes served at the dashboard root, matched whole (query and
/// fragment cut first).
const EXACT: [&str; 7] = [
    "/",
    "/index.html",
    "/live",
    "/live/kiosk",
    "/config.json",
    "/media",
    "/briefs",
];
/// The page routes served below a directory.
const DIRS: [&str; 7] = [
    "/static/",
    "/vendor/",
    "/doc/",
    "/doc-sync/",
    "/files/",
    "/usage/",
    "/media-file/",
];
/// The attribute names whose literal values are rewritten.
const ATTRS: [&str; 3] = ["href", "src", "action"];
/// The script literals `(lead, route, tail)` that name a page route outside
/// an attribute: `<lead><route><tail>` is rewritten to `<lead><ui><route><tail>`.
const SCRIPT_LITERALS: [(&str, &str, &str); 2] = [
    ("location.pathname === \"", "/live/kiosk", "\""),
    ("location.href = \"", "/live", "\""),
];
const SHIM: &str = include_str!("prefix_shim.html");

/// Why a [`Prefix`] was refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PrefixError {
    /// The mount path is not a safe absolute path.
    #[error(
        "mount prefix {0:?} must start with '/', not end with '/', use only [A-Za-z0-9._/-] and have no '..' segment"
    )]
    Invalid(String),
}

/// The two mount points the page is served under.
///
/// Why: see the module doc. The values are embedded in HTML and a script, so
/// they are validated to a character set that needs no escaping.
/// Test: `prefix_refuses_unsafe_mounts`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Prefix {
    ui: String,
    api: String,
}

fn valid(p: &str) -> bool {
    p.len() > 1
        && p.starts_with('/')
        && !p.starts_with("//")
        && !p.ends_with('/')
        && !p.split('/').any(|s| s == "..")
        && p.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '/' | '-'))
}

fn is_page_path(p: &str) -> bool {
    let head = p.split(['?', '#']).next().unwrap_or(p);
    EXACT.contains(&head) || DIRS.iter().any(|d| head.starts_with(d))
}

impl Prefix {
    /// The mount of the page routes (`ui`) and of the API (`api`).
    ///
    /// # Errors
    /// [`PrefixError::Invalid`] for a path that is not a safe absolute path
    /// without a trailing slash.
    pub fn new(ui: &str, api: &str) -> Result<Self, PrefixError> {
        for p in [ui, api] {
            if !valid(p) {
                return Err(PrefixError::Invalid(p.to_owned()));
            }
        }
        Ok(Self {
            ui: ui.to_owned(),
            api: api.to_owned(),
        })
    }

    /// The path `p` is requested at under the mount, or `None` when it stays.
    ///
    /// What: see the module doc; `p` is an absolute path with optional query
    /// and fragment.
    /// Test: `map_path_follows_the_rule`.
    pub fn map_path(&self, p: &str) -> Option<String> {
        if !p.starts_with('/') || p.starts_with("//") {
            return None;
        }
        let under = |m: &str| p == m || p.strip_prefix(m).is_some_and(|r| r.starts_with('/'));
        if under(&self.api) || under(&self.ui) {
            return None;
        }
        if let Some(rest) = p.strip_prefix("/api/") {
            return Some(format!("{}/{rest}", self.api));
        }
        is_page_path(p).then(|| format!("{}{p}", self.ui))
    }

    /// `html` as served under the mount; see the module doc.
    ///
    /// Test: `adapt_rewrites_attributes_and_inserts_the_shim`,
    /// `adapt_rewrites_the_live_page_script_literals`.
    pub fn adapt(&self, html: &str) -> String {
        let mut out = html.to_owned();
        for name in ATTRS {
            for quote in ['"', '\''] {
                out = self.rewrite_attr(&out, name, quote);
            }
        }
        for (lead, route, tail) in SCRIPT_LITERALS {
            let old = format!("{lead}{route}{tail}");
            let new = format!("{lead}{}{route}{tail}", self.ui);
            out = out.replace(&old, &new);
        }
        let shim = self.shim();
        match head_open(&out) {
            Some(end) => format!("{}\n{shim}{}", &out[..end], &out[end..]),
            None => shim + &out,
        }
    }

    /// `prefix_shim.html` with this mount and the page-route lists filled in.
    fn shim(&self) -> String {
        let list = |items: &[&str]| serde_json::to_string(items).unwrap_or_else(|_| "[]".into());
        SHIM.replace("__UI__", &self.ui)
            .replace("__API__", &self.api)
            .replace("__EXACT__", &list(&EXACT))
            .replace("__PRE__", &list(&DIRS))
    }

    /// Every `name=<quote>value<quote>` of `html` whose value maps.
    fn rewrite_attr(&self, html: &str, name: &str, quote: char) -> String {
        let needle = format!("{name}={quote}");
        let mut out = String::with_capacity(html.len() + 256);
        let mut rest = html;
        while let Some(i) = rest.find(&needle) {
            let (before, after) = rest.split_at(i + needle.len());
            out.push_str(before);
            let named = before[..i]
                .chars()
                .next_back()
                .is_none_or(|c| !(c.is_ascii_alphanumeric() || c == '_'));
            let end = after.find(quote).unwrap_or(after.len());
            let mapped = named.then(|| self.map_path(&after[..end])).flatten();
            match mapped {
                Some(m) => {
                    out.push_str(&m);
                    rest = &after[end..];
                }
                None => rest = after,
            }
        }
        out.push_str(rest);
        out
    }
}

#[cfg(test)]
#[path = "prefix_tests.rs"]
mod tests;
