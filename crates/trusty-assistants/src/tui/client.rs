//! `ta tui`'s HTTP client of the chat server (#12453 I6).
//!
//! Why: the terminal is only a client of the server the web page uses
//! (ADR-0032: `ta` opens no listener); every read and write goes through the
//! same routes as the page, so both show the same threads.
//! What: one method per route the page calls: the assistant list, the thread
//! list, one thread, a new thread, the project list, a project choice, a new
//! turn, and the turn's event stream, read with [`SseParser`] and sent to a
//! channel as [`StreamEvent`]s. Paths are built segment by segment, so an id
//! is never read as a path. Nothing is written to disk. A turn stream whose
//! server sends no response headers, or no bytes, for [`STREAM_IDLE_TIMEOUT`]
//! ends the turn with an error.
//! Test: `client::tests::paths_are_built_per_assistant`,
//! `client::tests::only_http_urls_are_accepted`,
//! `client::tests::a_silent_stream_ends_the_turn_but_a_slow_one_does_not`,
//! `client::tests::a_server_that_never_answers_ends_the_turn`.

use std::time::Duration;

use reqwest::Url;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::sync::mpsc::UnboundedSender;

use super::TuiError;
use super::model::{
    AssistantList, ProjectList, StreamEvent, Thread, ThreadList, ThreadSummary, TurnStarted,
};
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
            let b = reqwest::Client::builder().connect_timeout(CONNECT_TIMEOUT);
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
        let resp = self.http.post(url.clone()).json(&body).send().await;
        decode(url, resp).await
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

    #[test]
    fn only_http_urls_are_accepted() {
        assert!(Client::new("http://127.0.0.1:47617").is_ok());
        assert!(Client::new("file:///etc").is_err());
        assert!(Client::new("not a url").is_err());
    }
}
