//! Tests of the Drive reader against a loopback server. All names are
//! invented. #14482

use chrono::TimeZone;
use serde_json::{Value, json};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::*;

const ROOT: &str = "/www.googleapis.com/drive/v3";
const ME: &str = "ada@example.com";

fn reader(server: &MockServer) -> DriveReader {
    let client = BaseClient::for_test_with_token("work")
        .with_loopback_root(&server.uri())
        .unwrap();
    let wait = Wait {
        first: Duration::from_millis(1),
        total: Duration::from_millis(5),
    };
    DriveReader::new(client, "work", wait)
}

fn at(second: i64) -> DateTime<Utc> {
    Utc.timestamp_opt(1_767_225_600 + second, 0).unwrap()
}

fn row(id: &str, mime: &str) -> Value {
    json!({
        "id": id, "name": "Plan", "mimeType": mime, "modifiedTime": "2026-01-01T00:00:01.250Z",
        "size": "12", "parents": ["folder-0001"], "trashed": false, "ownedByMe": true,
        "owners": [{"emailAddress": "Ada@Example.com"}],
        "webViewLink": "https://docs.google.com/document/d/x"
    })
}

async fn serve(server: &MockServer, at: &str, reply: ResponseTemplate) {
    Mock::given(method("GET"))
        .and(path(format!("{ROOT}{at}")))
        .respond_with(reply)
        .mount(server)
        .await;
}

async fn listed(row: Value) -> Result<DrivePage, ReadError> {
    let server = MockServer::start().await;
    let page = json!({"files": [row], "incompleteSearch": false});
    let reply = ResponseTemplate::new(200).set_body_json(page);
    serve(&server, "/files", reply).await;
    let reader = reader(&server);
    reader.list(ME, Listing::Files, at(0), at(10), None).await
}

#[tokio::test]
async fn the_drive_reader_only_gets_and_lists_only_own_items() {
    let server = MockServer::start().await;
    let ok = |v: Value| ResponseTemplate::new(200).set_body_json(v);
    let about = json!({"user": {"emailAddress": " Ada@Example.com"}});
    serve(&server, "/about", ok(about)).await;
    serve(&server, "/files/root", ok(json!({"id": "top-folder-1"}))).await;
    let mut odd = row("file-000002", "text/plain");
    odd["parents"] = json!(["folder-0001", "folder-0002"]);
    let page = json!({
        "files": [row("file-000001", "application/pdf"), odd],
        "nextPageToken": "p 2", "incompleteSearch": true
    });
    serve(&server, "/files", ok(page)).await;
    let bytes = ResponseTemplate::new(200).set_body_bytes(b"bytes".to_vec());
    serve(&server, "/files/file-000001", bytes).await;
    let text = ResponseTemplate::new(200).set_body_string("text");
    serve(&server, "/files/file-000003/export", text).await;

    let reader = reader(&server);
    assert_eq!(reader.address().await.as_deref(), Ok(ME));
    assert_eq!(reader.top().await.as_deref(), Ok("top-folder-1"));
    let page = reader.list(ME, Listing::Files, at(0), at(10), Some("p&1"));
    let page = page.await.unwrap();
    assert_eq!((page.next.as_deref(), page.incomplete), (Some("p 2"), true));
    let first = &page.items[0];
    assert_eq!((first.kind, first.size), (Some(DocKind::Pdf), Some(12)));
    assert_eq!(first.parent.as_deref(), Some("folder-0001"));
    assert_eq!(page.items[1].parent, None);
    let got = reader.content("file-000001", DocKind::Pdf).await;
    assert_eq!(got.as_deref(), Ok(b"bytes".as_slice()));
    let got = reader.content("file-000003", DocKind::GoogleDoc).await;
    assert_eq!(got.as_deref(), Ok(b"text".as_slice()));

    let calls = server.received_requests().await.unwrap();
    assert_eq!(calls.len(), 5);
    assert!(calls.iter().all(|c| c.method.as_str() == "GET"));
    let query: Vec<(String, String)> = calls[2]
        .url
        .query_pairs()
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    let value = |key: &str| &query.iter().find(|(k, _)| k == key).unwrap().1;
    let asked = value("q");
    assert!(asked.starts_with("'me' in owners and trashed = false and (mimeType = '"));
    assert!(asked.ends_with(
        ") and modifiedTime >= '2026-01-01T00:00:00Z' and modifiedTime < '2026-01-01T00:00:10Z'"
    ));
    assert_eq!(asked.matches("mimeType = ").count(), 10);
    assert_eq!(value("pageToken"), "p&1");
    assert_eq!(value("corpora"), "user");
    assert!(!query.iter().any(|(k, _)| k.contains("AllDrives")));
}

#[tokio::test]
async fn an_item_that_was_not_asked_for_is_refused() {
    let good = || row("file-000001", "text/csv");
    assert_eq!(listed(good()).await.map(|p| p.items.len()), Ok(1));
    for (key, value) in [
        ("owners", json!([{"emailAddress": "bo@example.com"}])),
        (
            "owners",
            json!([{"emailAddress": ME}, {"emailAddress": "bo@example.com"}]),
        ),
        ("owners", json!([])),
        ("ownedByMe", json!(false)),
        ("trashed", json!(true)),
        ("driveId", json!("shared-drive-1")),
        ("mimeType", json!("image/png")),
        ("mimeType", json!(DRIVE_FOLDER_MIME)),
        ("modifiedTime", json!("2026-01-01T00:00:10.000Z")),
        ("modifiedTime", json!("2025-12-31T23:59:59.999Z")),
        ("modifiedTime", json!("yesterday")),
        ("id", json!("../../../etc")),
        ("id", json!("short")),
    ] {
        let mut bad = good();
        bad[key] = value;
        let got = listed(bad.clone()).await;
        assert_eq!(got, Err(ReadError::BadReply), "{bad}");
    }
    let server = MockServer::start().await;
    let got = reader(&server).content("a/../b0000000", DocKind::Pdf).await;
    assert_eq!(got, Err(ReadError::BadReply));
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn an_answer_that_is_no_drive_page_is_refused() {
    for reply in [
        json!({}),
        json!({"files": []}),
        json!({"incompleteSearch": false}),
        json!({"files": {}, "incompleteSearch": false}),
        json!([]),
    ] {
        let server = MockServer::start().await;
        let answer = ResponseTemplate::new(200).set_body_json(&reply);
        serve(&server, "/files", answer).await;
        let reader = reader(&server);
        let got = reader.list(ME, Listing::Folders, at(0), at(9), None).await;
        assert_eq!(got, Err(ReadError::BadReply), "{reply}");
    }
}

#[tokio::test]
async fn a_content_over_the_limit_is_not_kept() {
    let server = MockServer::start().await;
    let body = |n: usize| ResponseTemplate::new(200).set_body_bytes(vec![b'x'; n]);
    serve(&server, "/files/file-000001", body(MAX_CONTENT)).await;
    serve(&server, "/files/file-000002", body(MAX_CONTENT + 1)).await;
    let refused = |reason: &str| {
        ResponseTemplate::new(403).set_body_json(json!({
            "error": {"message": "ada@example.com", "errors": [{"reason": reason}]}
        }))
    };
    let over = refused("exportSizeLimitExceeded");
    serve(&server, "/files/file-000003/export", over).await;
    let no = refused("cannotExportFile");
    serve(&server, "/files/file-000004/export", no).await;
    serve(&server, "/files/file-000005", ResponseTemplate::new(500)).await;
    let reader = reader(&server);
    let sheet = DocKind::GoogleSheet;
    let got = reader.content("file-000001", DocKind::Pdf).await;
    assert_eq!(got.map(|b| b.len()), Ok(MAX_CONTENT));
    for (id, kind, want) in [
        ("file-000002", DocKind::Pdf, ReadError::TooLarge),
        ("file-000003", sheet, ReadError::TooLarge),
        ("file-000004", sheet, ReadError::Refused),
        ("file-000005", DocKind::Text, ReadError::Limited(500)),
        ("file-000006", DocKind::Text, ReadError::Missing),
    ] {
        assert_eq!(reader.content(id, kind).await, Err(want), "{id}");
        assert!(!want.to_string().contains('@'));
    }
}

#[tokio::test]
async fn a_file_that_changed_hands_is_no_own_item() {
    let good = || row("file-000001", "text/csv");
    let asked = async |row: Value| {
        let server = MockServer::start().await;
        let reply = ResponseTemplate::new(200).set_body_json(row);
        serve(&server, "/files/file-000001", reply).await;
        let got = reader(&server).item(ME, "file-000001").await;
        let calls = server.received_requests().await.unwrap();
        let query = calls[0].url.query().unwrap().to_string();
        assert!(query.starts_with("fields=id") && !query.contains("alt="));
        got
    };
    let mut moved = good();
    moved["parents"] = json!(["folder-0002"]);
    let got = asked(moved).await.unwrap().unwrap();
    assert_eq!(got.parent.as_deref(), Some("folder-0002"));
    for (key, value) in [
        ("owners", json!([{"emailAddress": "bo@example.com"}])),
        ("ownedByMe", json!(false)),
        ("trashed", json!(true)),
        ("driveId", json!("shared-drive-1")),
    ] {
        let mut other = good();
        other[key] = value;
        assert_eq!(asked(other.clone()).await, Ok(None), "{other}");
    }
    let mut shared = good();
    shared.as_object_mut().unwrap().remove("owners");
    shared.as_object_mut().unwrap().remove("ownedByMe");
    assert_eq!(asked(shared).await, Ok(None));
    let other = asked(row("file-000002", "text/csv")).await;
    assert_eq!(other, Err(ReadError::BadReply));
    let mut unknown = good();
    unknown.as_object_mut().unwrap().remove("trashed");
    assert_eq!(asked(unknown).await, Err(ReadError::BadReply));
    let server = MockServer::start().await;
    let odd = reader(&server).item(ME, "a/../b0000000").await;
    assert_eq!(odd, Err(ReadError::BadReply));
    assert!(server.received_requests().await.unwrap().is_empty());
}
