//! Google Programmable Search (CSE) element endpoint, keyless.
//!
//! Why: adds Google's index without an API key or account.
//! What: the loader script `config::CSE_LOADER_URL?cx=<CSE_CX>` carries a
//! short-lived `cse_token` and the `cselibVersion`; both are cached for
//! `CSE_TOKEN_TTL`. The element endpoint answers JSONP whose `results` hold
//! `unescapedUrl`, `titleNoFormatting` and `contentNoFormatting`. Any error
//! drops the cached token. Request shape taken from the loader capture of
//! 2026-12-01; the results shape could not be captured from this Mac (Google
//! answered its "unusual traffic" page), so it follows Google's published
//! element format and is covered by a fixture test only.
//! Test: `reads_token_from_loader`, `parses_jsonp_results`,
//! `error_object_is_refusal`.

use std::sync::Mutex;

use tokio::time::Instant;

use super::engine::{EngineError, Hit, collapse, get_text, web_url, with_query};
use crate::config::{CSE_CX, CSE_ELEMENT_URL, CSE_LOADER_URL, CSE_PAGE_SIZE, CSE_TOKEN_TTL};

const CALLBACK: &str = "google.search.cse.api0";

#[derive(Debug, Clone, PartialEq, Eq)]
struct Token {
    token: String,
    library: String,
}

static CACHE: Mutex<Option<(Token, Instant)>> = Mutex::new(None);

pub(crate) async fn search(query: &str) -> Result<Vec<Hit>, EngineError> {
    let token = token().await?;
    let size = CSE_PAGE_SIZE.to_string();
    let url = with_query(
        CSE_ELEMENT_URL,
        &[
            ("rsz", "filtered_cse"),
            ("num", &size),
            ("hl", "en"),
            ("source", "gcsc"),
            ("cselibv", &token.library),
            ("cx", CSE_CX),
            ("q", query),
            ("safe", "off"),
            ("cse_tok", &token.token),
            ("exp", "cc"),
            ("callback", CALLBACK),
        ],
    )?;
    let reply = get_text(url).await.and_then(|body| parse(&body));
    if reply.is_err() {
        store(None);
    }
    reply
}

async fn token() -> Result<Token, EngineError> {
    let cached = CACHE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone();
    if let Some((token, fetched)) = cached
        && fetched.elapsed() < CSE_TOKEN_TTL
    {
        return Ok(token);
    }
    let loader = get_text(with_query(CSE_LOADER_URL, &[("cx", CSE_CX)])?).await?;
    let token =
        read_token(&loader).ok_or_else(|| EngineError::failed("no cse_token in the loader"))?;
    store(Some(token.clone()));
    Ok(token)
}

fn store(token: Option<Token>) {
    let mut cache = CACHE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    *cache = token.map(|t| (t, Instant::now()));
}

fn read_token(loader: &str) -> Option<Token> {
    Some(Token {
        token: quoted_value(loader, "cse_token")?,
        library: quoted_value(loader, "cselibVersion")?,
    })
}

/// The string after `"key": ` in a JavaScript object literal.
fn quoted_value(text: &str, key: &str) -> Option<String> {
    let after_key = text.split(&format!("\"{key}\"")).nth(1)?;
    let after_colon = after_key.trim_start().strip_prefix(':')?.trim_start();
    let value = after_colon.strip_prefix('"')?;
    Some(value.split('"').next()?.to_owned())
}

fn parse(body: &str) -> Result<Vec<Hit>, EngineError> {
    if body.contains("unusual traffic") || body.contains("automated queries") {
        return Err(EngineError::refused("CAPTCHA"));
    }
    let start = body
        .find('(')
        .ok_or_else(|| EngineError::failed("not a JSONP reply"))?;
    let end = body
        .rfind(')')
        .filter(|&e| e > start)
        .ok_or_else(|| EngineError::failed("not a JSONP reply"))?;
    let reply: serde_json::Value = serde_json::from_str(&body[start + 1..end])
        .map_err(|e| EngineError::failed(format!("invalid JSON: {e}")))?;
    if let Some(error) = reply.get("error") {
        let code = error
            .get("code")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0);
        let message = error
            .get("message")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("error");
        let reason = format!("HTTP {code}: {message}");
        return Err(if matches!(code, 403 | 429) {
            EngineError::refused(reason)
        } else {
            EngineError::failed(reason)
        });
    }
    let field = |item: &serde_json::Value, key: &str| {
        item.get(key)
            .and_then(serde_json::Value::as_str)
            .map(collapse)
    };
    let results = reply.get("results").and_then(serde_json::Value::as_array);
    Ok(results
        .into_iter()
        .flatten()
        .filter_map(|item| {
            let url = field(item, "unescapedUrl").or_else(|| field(item, "url"))?;
            Some(Hit {
                url: web_url(&url)?,
                title: field(item, "titleNoFormatting").unwrap_or_default(),
                snippet: field(item, "contentNoFormatting").unwrap_or_default(),
            })
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_token_from_loader() {
        let loader = r#"(function(){ var x = {"resultSetSize": "filtered_cse", "cse_token": "AHb:179", "exp": ["cc"], "cselibVersion": "dc6f"}; })"#;
        assert_eq!(
            read_token(loader),
            Some(Token {
                token: "AHb:179".into(),
                library: "dc6f".into()
            })
        );
        assert_eq!(read_token("no token here"), None);
    }

    #[test]
    fn parses_jsonp_results() {
        let body = r#"/*O_o*/
google.search.cse.api0({"cursor": {}, "results": [
  {"unescapedUrl": "https://docs.rs/tokio/", "url": "https://docs.rs/tokio/",
   "titleNoFormatting": "tokio - Rust", "contentNoFormatting": "An event-driven,\n non-blocking I/O platform."},
  {"titleNoFormatting": "no url"}]});"#;
        assert_eq!(
            parse(body).expect("parses"),
            vec![Hit {
                title: "tokio - Rust".into(),
                url: "https://docs.rs/tokio/".into(),
                snippet: "An event-driven, non-blocking I/O platform.".into(),
            }]
        );
    }

    #[test]
    fn error_object_is_refusal() {
        let body = r#"google.search.cse.api0({"error": {"code": 403, "message": "Forbidden"}});"#;
        assert_eq!(
            parse(body),
            Err(EngineError::refused("HTTP 403: Forbidden"))
        );
    }
}
