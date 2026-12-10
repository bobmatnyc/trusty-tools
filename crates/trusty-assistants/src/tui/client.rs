//! `ta tui`'s HTTP client of the chat server (#12453 I6).
//!
//! Why: the terminal is only a client of the server the web page uses
//! (ADR-0032: `ta` opens no listener); every read and write goes through the
//! same routes as the page, so both show the same threads.
//! What: one method per route the page calls: the assistant list, the thread
//! list, one thread, a new thread, the project list, a project choice, a new
//! turn, a cancel, and the turn's event stream, read with [`SseParser`] and sent to a
//! channel as [`StreamEvent`]s. Paths are built segment by segment, so an id
//! is never read as a path. Nothing is written to disk. A turn stream whose
//! server sends no response headers, or no bytes, for [`STREAM_IDLE_TIMEOUT`]
//! ends the turn with an error. Every POST carries the owner token
//! ([`owner_token`]); without a usable token file, or to a plain-http
//! non-loopback host, it is not sent. No request follows a redirect (#13159).
//! Test: `client::tests::paths_are_built_per_assistant`,
//! `client::tests::only_http_urls_are_accepted`,
//! `client::tests::a_silent_stream_ends_the_turn_but_a_slow_one_does_not`,
//! `client::tests::a_server_that_never_answers_ends_the_turn`,
//! `client::tests::a_write_carries_the_owner_token_from_the_file`,
//! `client::tests::a_write_without_a_usable_owner_token_sends_nothing`,
//! `client::tests::a_write_to_a_non_loopback_http_host_sends_nothing`,
//! `client::tests::a_redirect_is_not_followed_so_the_token_is_not_resent`.

use std::path::PathBuf;
use std::time::Duration;

use reqwest::Url;
use reqwest::header::{HeaderMap, HeaderName};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::sync::mpsc::UnboundedSender;

use super::TuiError;
use super::model::{
    AssistantList, ProjectList, StreamEvent, Thread, ThreadList, ThreadSummary, TurnStarted,
};
use super::owner_token;
use super::sse::SseParser;

/// The default chat server, the one the web page is served from.
pub const DEFAULT_URL: &str = "http://127.0.0.1:47617";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// How long a turn stream may send no bytes before `ta tui` ends the turn.
/// The live server is silent while the console answers, up to its 180 s
/// `ASK_TIMEOUT` (`prototype/chat/console_backend.py`), so this waits longer.
/// The bound is per read: a slow stream that keeps sending is never cut.
pub const STREAM_IDLE_TIMEOUT: Duration = Duration::from_secs(240); // See #12453

/// A client of one chat server.
#[derive(Debug, Clone)]
pub struct Client {
    base: Url,
    http: reqwest::Client,
    stream_http: reqwest::Client,
    /// The owner token file, read on each write; `None` when no path resolved.
    owner_token_file: Option<PathBuf>,
}

impl Client {
    /// A client of the server at `url` (`http` or `https`, no path).
    pub fn new(url: &str) -> Result<Self, TuiError> {
        let base = Url::parse(url).map_err(|e| TuiError::BadUrl(url.to_string(), e.to_string()))?;
        if !matches!(base.scheme(), "http" | "https") || base.host_str().is_none() {
            return Err(TuiError::BadUrl(
                url.to_string(),
                "expected http://host:port".into(),
            ));
        }
        let build = |total: Option<Duration>| {
            // #13159: a redirect is an error, never a second request with the token.
            let b = reqwest::Client::builder()
                .connect_timeout(CONNECT_TIMEOUT)
                .redirect(reqwest::redirect::Policy::none());
            let b = match total {
                Some(t) => b.timeout(t),
                None => b,
            };
            b.build()
                .map_err(|e| TuiError::Http("client".into(), e.to_string()))
        };
        Ok(Self {
            base,
            http: build(Some(REQUEST_TIMEOUT))?,
            stream_http: build(None)?,
            owner_token_file: owner_token::token_file_from_env(),
        })
    }

    /// The absolute URL of a server path such as a produced file's `/api/...`.
    pub fn absolute(&self, path: &str) -> Option<String> {
        self.base.join(path).ok().map(String::from)
    }

    /// `/api/<segments…>` or, with `assistant`, `/api/assistants/<id>/<segments…>`.
    pub fn url(&self, assistant: Option<&str>, segments: &[&str]) -> Url {
        let mut url = self.base.clone();
        if let Ok(mut path) = url.path_segments_mut() {
            path.clear().push("api");
            if let Some(aid) = assistant {
                path.push("assistants").push(aid);
            }
            path.extend(segments);
        }
        url
    }

    async fn get<T: DeserializeOwned>(&self, url: Url) -> Result<T, TuiError> {
        let resp = self.http.get(url.clone()).send().await;
        decode(url, resp).await
    }

    async fn post<T: DeserializeOwned>(&self, url: Url, body: Value) -> Result<T, TuiError> {
        let resp = self.post_request(url.clone(), &body)?.send().await;
        decode(url, resp).await
    }

    /// The POST of `body` to `url`, carrying the owner token.
    ///
    /// Why: ta-chat admits a POST with no `Origin` only with the owner token,
    /// and `ta tui` sends no `Origin` (#13159).
    /// What: first [`owner_token::check_target`]: plain http to a non-loopback
    /// host is [`TuiError::OwnerToken`]. Then [`owner_token::header`] from the
    /// resolved token file, as the one [`owner_token::OWNER_TOKEN_HEADER`]; an
    /// unusable file is [`TuiError::OwnerToken`]. On either error no request is
    /// built. Reads never call this. Both clients follow no redirect.
    /// Test: `client::tests::a_write_carries_the_owner_token_from_the_file`,
    /// `client::tests::a_write_without_a_usable_owner_token_sends_nothing`,
    /// `client::tests::a_write_to_a_non_loopback_http_host_sends_nothing`,
    /// `client::tests::a_redirect_is_not_followed_so_the_token_is_not_resent`.
    fn post_request(&self, url: Url, body: &Value) -> Result<reqwest::RequestBuilder, TuiError> {
        // #13159: https or loopback only, checked before the file is read.
        owner_token::check_target(&url)?;
        // #13159: no token, no write; never an empty or guessed header.
        let token = owner_token::header(self.owner_token_file.as_deref())?;
        let mut headers = HeaderMap::new();
        headers.insert(
            HeaderName::from_static(owner_token::OWNER_TOKEN_HEADER),
            token,
        );
        Ok(self.http.post(url).headers(headers).json(body))
    }

    /// `GET /api/assistants`.
    pub async fn assistants(&self) -> Result<AssistantList, TuiError> {
        self.get(self.url(None, &["assistants"])).await
    }

    /// `GET /api/threads[?assistant=<id>]`.
    pub async fn threads(&self, assistant: Option<&str>) -> Result<ThreadList, TuiError> {
        let mut url = self.url(None, &["threads"]);
        if let Some(aid) = assistant {
            url.query_pairs_mut().append_pair("assistant", aid);
        }
        self.get(url).await
    }

    /// `GET <prefix>/threads/<id>`.
    pub async fn thread(&self, assistant: &str, id: &str) -> Result<Thread, TuiError> {
        self.get(self.url(Some(assistant), &["threads", id])).await
    }

    /// `POST <prefix>/threads {}`: "New thread", no project asked.
    pub async fn new_thread(&self, assistant: &str) -> Result<ThreadSummary, TuiError> {
        self.post(self.url(Some(assistant), &["threads"]), json!({}))
            .await
    }

    /// `GET <prefix>/projects`.
    pub async fn projects(&self, assistant: &str) -> Result<ProjectList, TuiError> {
        self.get(self.url(Some(assistant), &["projects"])).await
    }

    /// `POST <prefix>/threads/<id>/project`: the owner's choice, kept as `manual`.
    pub async fn set_project(
        &self,
        assistant: &str,
        id: &str,
        project: &str,
    ) -> Result<ThreadSummary, TuiError> {
        let url = self.url(Some(assistant), &["threads", id, "project"]);
        self.post(url, json!({ "project": project })).await
    }

    /// `POST <prefix>/chat/turn`: the owner's message, in `thread` or a new thread.
    pub async fn start_turn(
        &self,
        assistant: &str,
        thread: Option<&str>,
        text: &str,
    ) -> Result<TurnStarted, TuiError> {
        let mut body = json!({ "text": text, "attachments": [] });
        if let Some(tid) = thread {
            body["thread_id"] = json!(tid);
        }
        self.post(self.url(Some(assistant), &["chat", "turn"]), body)
            .await
    }

    /// `POST <prefix>/chat/cancel/<turn id>`: stop the turn on the chat server (#12453 I7).
    ///
    /// Why: the answer says whether the turn stopped; `cancelling` means it
    /// was still open when the server stopped waiting.
    /// What: the answer's `state` (`interrupted`, `cancelling`, ...).
    /// Test: `app::tests::a_cancel_still_stopping_says_so_after_the_reread`.
    pub async fn cancel_turn(&self, assistant: &str, turn_id: &str) -> Result<String, TuiError> {
        let url = self.url(Some(assistant), &["chat", "cancel", turn_id]);
        let answer: Value = self.post(url, json!({})).await?;
        // #12453: read the state, so `cancelling` reaches the user.
        Ok(answer["state"].as_str().unwrap_or_default().to_string())
    }

    /// `GET <prefix>/chat/stream/<turn id>`: send each event to `tx` until `done`.
    ///
    /// A stream that ends before `done` sends one [`StreamEvent::Failure`]
    /// and a [`StreamEvent::Done`], as the page shows "stream closed early".
    /// No response headers within [`STREAM_IDLE_TIMEOUT`] is a
    /// [`TuiError::Stream`].
    pub async fn stream<F>(
        &self,
        assistant: &str,
        turn_id: &str,
        tx: UnboundedSender<F>,
        wrap: fn(StreamEvent) -> F,
    ) -> Result<(), TuiError> {
        let url = self.url(Some(assistant), &["chat", "stream", turn_id]);
        // See #12453: `stream_http` has no total timeout, so bound the headers.
        let sent = await_response(
            self.stream_http.get(url.clone()).send(),
            STREAM_IDLE_TIMEOUT,
        )
        .await
        .map_err(|why| TuiError::Stream(url.path().into(), why))?;
        let mut resp = sent.map_err(|e| TuiError::Http(url.path().into(), e.to_string()))?;
        if !resp.status().is_success() {
            return Err(status_error(url, resp).await);
        }
        read_stream(
            &mut resp,
            SseParser::default(),
            STREAM_IDLE_TIMEOUT,
            &tx,
            wrap,
        )
        .await
        .map_err(|why| TuiError::Stream(url.path().into(), why))
    }
}

/// Wait at most `idle` for `send`, a turn stream's response headers.
///
/// Why: the stream client has no total timeout, so a server that accepts the
/// connection and never answers left the turn waiting forever (#12453).
/// What: `send`'s output, or an `Err` saying the server sent no response.
/// Test: `client::tests::a_server_that_never_answers_ends_the_turn`.
pub(crate) async fn await_response<T>(
    send: impl Future<Output = T>,
    idle: Duration,
) -> Result<T, String> {
    tokio::time::timeout(idle, send)
        .await
        .map_err(|_| format!("the server sent no response for {} s", idle.as_secs()))
}

/// The body of a turn stream: the next bytes, or `None` at its end.
pub(crate) trait ChunkSource {
    type Chunk: AsRef<[u8]>;
    fn next_chunk(&mut self) -> impl Future<Output = Result<Option<Self::Chunk>, String>> + Send;
}

impl ChunkSource for reqwest::Response {
    type Chunk = bytes::Bytes;
    async fn next_chunk(&mut self) -> Result<Option<Self::Chunk>, String> {
        self.chunk().await.map_err(|e| e.to_string())
    }
}

/// Read a turn stream from `body`, sending each event to `tx` until `done`.
///
/// Why: a server that stopped sending mid-turn left `ta tui` waiting on the
/// turn forever, and a record that never ended grew memory (#12453).
/// What: each read waits at most `idle`; a silent stream, a read error or an
/// oversized record is an `Err` naming why, which the caller shows as the
/// turn's failure. A stream that ends before `done` sends a
/// [`StreamEvent::Failure`] and a [`StreamEvent::Done`], as the page shows
/// "stream closed early".
/// Test: `client::tests::a_silent_stream_ends_the_turn_but_a_slow_one_does_not`.
pub(crate) async fn read_stream<S: ChunkSource, F>(
    body: &mut S,
    mut parser: SseParser,
    idle: Duration,
    tx: &UnboundedSender<F>,
    wrap: fn(StreamEvent) -> F,
) -> Result<(), String> {
    loop {
        let Ok(read) = tokio::time::timeout(idle, body.next_chunk()).await else {
            return Err(format!("the server sent nothing for {} s", idle.as_secs())); // See #12453
        };
        let Some(bytes) = read? else { break };
        for (event, data) in parser.feed(bytes.as_ref()).map_err(|e| e.to_string())? {
            if let Some(ev) = StreamEvent::from_record(&event, &data) {
                let done = ev == StreamEvent::Done;
                if tx.send(wrap(ev)).is_err() || done {
                    return Ok(());
                }
            }
        }
    }
    let _ = tx.send(wrap(StreamEvent::Failure("stream closed early".into())));
    let _ = tx.send(wrap(StreamEvent::Done));
    Ok(())
}

async fn decode<T: DeserializeOwned>(
    url: Url,
    resp: reqwest::Result<reqwest::Response>,
) -> Result<T, TuiError> {
    let resp = resp.map_err(|e| TuiError::Http(url.path().into(), e.to_string()))?;
    if !resp.status().is_success() {
        return Err(status_error(url, resp).await);
    }
    resp.json::<T>()
        .await
        .map_err(|e| TuiError::Decode(url.path().into(), e.to_string()))
}

/// A non-2xx answer: its status and the server's `{"error"}` text.
async fn status_error(url: Url, resp: reqwest::Response) -> TuiError {
    let status = resp.status().as_u16();
    let message = resp
        .json::<Value>()
        .await
        .ok()
        .and_then(|v| v.get("error").and_then(Value::as_str).map(str::to_string))
        .unwrap_or_default();
    TuiError::Status {
        path: url.path().into(),
        status,
        message,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_are_built_per_assistant() {
        let c = Client::new("http://127.0.0.1:9").expect("client");
        assert_eq!(
            c.url(Some("mock-a"), &["threads", "thr_1", "project"])
                .as_str(),
            "http://127.0.0.1:9/api/assistants/mock-a/threads/thr_1/project"
        );
        // an id is one segment, never a path
        assert_eq!(
            c.url(Some("a/../b"), &["threads"]).path(),
            "/api/assistants/a%2F..%2Fb/threads"
        );
        assert_eq!(
            c.absolute("/api/x/files/board.png").as_deref(),
            Some("http://127.0.0.1:9/api/x/files/board.png")
        );
    }

    /// A body that plays `(wait, bytes)` steps, then stays silent forever.
    struct Scripted(std::collections::VecDeque<(Duration, &'static str)>);

    impl ChunkSource for Scripted {
        type Chunk = &'static [u8];
        async fn next_chunk(&mut self) -> Result<Option<Self::Chunk>, String> {
            match self.0.pop_front() {
                Some((wait, bytes)) => {
                    tokio::time::sleep(wait).await;
                    Ok(Some(bytes.as_bytes()))
                }
                None => std::future::pending().await,
            }
        }
    }

    async fn play(steps: &[(Duration, &'static str)]) -> (Result<(), String>, Vec<StreamEvent>) {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut body = Scripted(steps.iter().copied().collect());
        let wrap: fn(StreamEvent) -> StreamEvent = |e| e;
        // a guard far past the idle bound, so a missing bound fails, not hangs
        let read = read_stream(
            &mut body,
            SseParser::default(),
            STREAM_IDLE_TIMEOUT,
            &tx,
            wrap,
        );
        let result = tokio::time::timeout(STREAM_IDLE_TIMEOUT * 20, read)
            .await
            .unwrap_or_else(|_| Err("hung: no idle bound".into()));
        drop(tx);
        let mut events = Vec::new();
        while let Some(e) = rx.recv().await {
            events.push(e);
        }
        (result, events)
    }

    // See #12453: silence ends the turn; slow but steady bytes do not.
    #[tokio::test(start_paused = true)]
    async fn a_silent_stream_ends_the_turn_but_a_slow_one_does_not() {
        let gap = STREAM_IDLE_TIMEOUT * 3 / 4;
        let (silent, events) = play(&[(gap, "event: chunk\ndata: {\"text\": \"hi\"}\n\n")]).await;
        let why = silent.expect_err("a silent stream must end the turn");
        assert!(why.contains("sent nothing"), "{why}");
        assert_eq!(events, vec![StreamEvent::Chunk("hi".into())]);

        // four gaps add up to three idle bounds, each gap under one
        let (slow, events) = play(&[
            (gap, "event: chunk\ndata: {\"text\": \"a\"}\n\n"),
            (gap, "event: chunk\ndata: {\"text\": \"b\"}\n"),
            (gap, "\n"),
            (gap, "event: done\ndata: {}\n\n"),
        ])
        .await;
        assert_eq!(slow, Ok(()));
        assert_eq!(
            events,
            vec![
                StreamEvent::Chunk("a".into()),
                StreamEvent::Chunk("b".into()),
                StreamEvent::Done
            ]
        );
    }

    // See #12453: no response headers ends the turn; a prompt answer passes.
    #[tokio::test(start_paused = true)]
    async fn a_server_that_never_answers_ends_the_turn() {
        // a guard far past the bound, so a missing bound fails, not hangs
        let never = await_response(std::future::pending::<()>(), STREAM_IDLE_TIMEOUT);
        let why = tokio::time::timeout(STREAM_IDLE_TIMEOUT * 20, never)
            .await
            .expect("hung: no header bound")
            .expect_err("a server that never answers must end the turn");
        assert!(why.contains("no response"), "{why}");

        let late = async {
            tokio::time::sleep(STREAM_IDLE_TIMEOUT * 3 / 4).await;
            7
        };
        assert_eq!(await_response(late, STREAM_IDLE_TIMEOUT).await, Ok(7));
    }

    #[cfg(unix)]
    const TOKEN: &str = "owner-token-for-tests-0123456789abcdef";

    /// A token file holding [`TOKEN`] with permission bits `mode`.
    #[cfg(unix)]
    fn token_file(dir: &std::path::Path, name: &str, mode: u32) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join(name);
        std::fs::write(&path, format!("{TOKEN}\n")).expect("write token");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).expect("chmod");
        path
    }

    // #13159: a write carries the one owner token header, redacted in Debug.
    #[cfg(unix)]
    #[test]
    fn a_write_carries_the_owner_token_from_the_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let c = Client {
            owner_token_file: Some(token_file(dir.path(), "owner-token", 0o600)),
            ..Client::new("http://127.0.0.1:9").expect("client")
        };
        let url = c.url(Some("mock-a"), &["chat", "turn"]);
        let req = c
            .post_request(url, &json!({ "text": "hi" }))
            .expect("a usable token file")
            .build()
            .expect("request");
        assert_eq!(*req.method(), reqwest::Method::POST);
        let sent: Vec<_> = req
            .headers()
            .get_all(owner_token::OWNER_TOKEN_HEADER)
            .iter()
            .collect();
        assert_eq!(sent.len(), 1, "exactly one owner token header");
        assert_eq!(sent[0].as_bytes(), TOKEN.as_bytes());
        assert!(sent[0].is_sensitive());
        assert!(!format!("{:?} {c:?}", req.headers()).contains(TOKEN));
    }

    // #13159: a missing or too-open token file fails the write before it is sent.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_write_without_a_usable_owner_token_sends_nothing() {
        let dir = tempfile::tempdir().expect("tempdir");
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let base = format!("http://{}", listener.local_addr().expect("addr"));
        let cases = [
            (Some(dir.path().join("absent")), "does not exist"),
            (
                Some(token_file(dir.path(), "group", 0o640)),
                "group or other",
            ),
            (
                Some(token_file(dir.path(), "other", 0o604)),
                "group or other",
            ),
            (None, "TA_OWNER_TOKEN_FILE is unset"),
        ];
        for (path, why) in cases {
            let c = Client {
                owner_token_file: path,
                ..Client::new(&base).expect("client")
            };
            let err = c
                .start_turn("mock-a", None, "hi")
                .await
                .expect_err("an unusable token file must refuse the write");
            let text = err.to_string();
            assert!(text.starts_with("owner token unavailable: "), "{text}");
            assert!(text.contains(why), "{text}");
            assert!(!text.contains(TOKEN), "{text}");
        }
        // nothing reached the server: no request, so no header of any kind
        let accepted = tokio::time::timeout(Duration::from_millis(200), listener.accept()).await;
        assert!(accepted.is_err(), "a refused write must not connect");
    }

    // #13159: plain http to another host fails before any connection is made.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_write_to_a_non_loopback_http_host_sends_nothing() {
        let dir = tempfile::tempdir().expect("tempdir");
        // every http request of this client goes to `proxy`, so a send is seen
        let proxy = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let proxy_url = format!("http://{}", proxy.local_addr().expect("addr"));
        let c = Client {
            http: reqwest::Client::builder()
                .proxy(reqwest::Proxy::http(proxy_url.as_str()).expect("proxy"))
                .build()
                .expect("client"),
            owner_token_file: Some(token_file(dir.path(), "owner-token", 0o600)),
            ..Client::new("http://192.168.1.20:47617").expect("client")
        };
        let write =
            tokio::time::timeout(Duration::from_secs(2), c.start_turn("mock-a", None, "hi"));
        let err = write
            .await
            .expect("a refused write returns at once")
            .expect_err("plain http to another host must refuse the write");
        assert!(matches!(err, TuiError::OwnerToken(_)), "{err}");
        assert!(err.to_string().contains("plain http"), "{err}");
        let accepted = tokio::time::timeout(Duration::from_millis(200), proxy.accept()).await;
        assert!(accepted.is_err(), "a refused write must not connect");
    }

    /// Answer one request on `listener` with a 307 to `location`; its head, lower-cased.
    #[cfg(unix)]
    async fn redirect_once(listener: tokio::net::TcpListener, location: String) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let (mut sock, _) = listener.accept().await.expect("accept");
        let (mut buf, mut chunk) = (Vec::new(), [0u8; 1024]);
        let head_end = loop {
            let n = sock.read(&mut chunk).await.expect("read");
            assert!(n > 0, "closed before the head ended");
            buf.extend_from_slice(&chunk[..n]);
            if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                break i + 4;
            }
        };
        let head = String::from_utf8_lossy(&buf[..head_end]).to_ascii_lowercase();
        let length = head
            .lines()
            .find_map(|l| l.strip_prefix("content-length:"))
            .and_then(|v| v.trim().parse::<usize>().ok())
            .unwrap_or(0);
        while buf.len() < head_end + length {
            let n = sock.read(&mut chunk).await.expect("read body");
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&chunk[..n]);
        }
        let reply = format!(
            "HTTP/1.1 307 Temporary Redirect\r\nlocation: {location}\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
        );
        sock.write_all(reply.as_bytes()).await.expect("write");
        let _ = sock.shutdown().await;
        head
    }

    // #13159: loopback http carries the token; a 307 elsewhere is not followed.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_redirect_is_not_followed_so_the_token_is_not_resent() {
        let dir = tempfile::tempdir().expect("tempdir");
        let first = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let second = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let base = format!("http://{}", first.local_addr().expect("addr"));
        let location = format!(
            "http://{}/api/elsewhere",
            second.local_addr().expect("addr")
        );
        let server = tokio::spawn(redirect_once(first, location));
        let c = Client {
            owner_token_file: Some(token_file(dir.path(), "owner-token", 0o600)),
            ..Client::new(&base).expect("client")
        };
        let write =
            tokio::time::timeout(Duration::from_secs(5), c.start_turn("mock-a", None, "hi")).await;
        // the redirect target sees no connection, so never the token
        let followed = tokio::time::timeout(Duration::from_millis(200), second.accept()).await;
        assert!(followed.is_err(), "a redirect must not be followed");
        let head = server.await.expect("server");
        let sent = format!("{}: {TOKEN}", owner_token::OWNER_TOKEN_HEADER);
        assert!(head.contains(&sent), "loopback http must carry the token");
        match write {
            Ok(Err(TuiError::Status { status: 307, .. })) => {}
            other => panic!("a redirect must end the write as a 307: {other:?}"),
        }
    }

    #[test]
    fn only_http_urls_are_accepted() {
        assert!(Client::new("http://127.0.0.1:47617").is_ok());
        assert!(Client::new("file:///etc").is_err());
        assert!(Client::new("not a url").is_err());
    }
}
