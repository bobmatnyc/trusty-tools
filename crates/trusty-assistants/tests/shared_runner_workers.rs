//! Runs the real runner and ledger against controlled worker sockets. The first
//! worker applies a fixture side effect and withholds its receipt across a
//! runner crash; the other assistant still answers and the write isn't retried.
mod common;

use serde_json::{Value, json};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::process::{Child, Stdio};
use std::time::{Duration, Instant};
use tempfile::TempDir;

const WAIT: Duration = Duration::from_secs(8);

struct Runner(Child);
impl Drop for Runner {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn until<T>(mut f: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + WAIT;
    loop {
        if let Some(result) = f() {
            return result;
        }
        assert!(Instant::now() < deadline, "timed out waiting for runner");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn start(home: &TempDir, data: &Path, sock: &Path) -> Runner {
    let child = common::ta(home)
        .env("TRUSTY_DATA_DIR_OVERRIDE", data)
        .env("TA_RUNNER_SOCKET", sock)
        .args(["runner", "run"])
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let runner = Runner(child);
    until(|| UnixStream::connect(sock).ok());
    runner
}

fn worker(dir: &Path, id: &str) -> UnixListener {
    let path = dir.join(format!("trusty-agents-{id}.sock"));
    let listener = UnixListener::bind(&path).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
    listener.set_nonblocking(true).unwrap();
    listener
}

fn submit(path: &Path, request: &Value) -> UnixStream {
    let mut stream = UnixStream::connect(path).unwrap();
    stream.set_read_timeout(Some(WAIT)).unwrap();
    writeln!(stream, "{request}").unwrap();
    stream
}

fn read(stream: &mut UnixStream) -> Value {
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line).unwrap();
    serde_json::from_str(&line).unwrap()
}

fn accept(listener: &UnixListener, job: &str) -> UnixStream {
    let (mut stream, _) = until(|| listener.accept().ok());
    stream.set_read_timeout(Some(WAIT)).unwrap();
    let request = read(&mut stream);
    assert_eq!(request["runner_job_id"], job);
    assert_eq!(request["origin"], "mcp");
    stream
}

fn answer(stream: &mut UnixStream) {
    writeln!(
        stream,
        "{}",
        json!({"protocol":2,"daemon_pid":123,"outcome":"answer","answer":"ok"})
    )
    .unwrap();
}

fn ask(assistant: &str, id: &str) -> Value {
    json!({"assistant":assistant,"job_id":id, "request":{
        "protocol":2,"question":"Run the fixture","origin":"mcp","runner_job_id":"forged"}})
}

#[test]
fn different_assistants_progress_and_an_interrupted_worker_write_is_never_replayed() {
    let home = tempfile::tempdir().unwrap();
    let data = tempfile::Builder::new()
        .prefix("ta-run-")
        .tempdir_in("/tmp")
        .unwrap();
    let dir = data.path().join("trusty-agents");
    fs::create_dir(&dir).unwrap();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
    for id in ["researcher", "izzie"] {
        let name = home.path().join("trusty-agents").join(id);
        fs::create_dir_all(&name).unwrap();
        fs::write(name.join("instructions.md"), "Fixture").unwrap();
    }
    let researcher = worker(&dir, "researcher");
    let izzie = worker(&dir, "izzie");
    let socket = dir.join("runner.sock");
    let runner = start(&home, data.path(), &socket);

    let original = ask("researcher", "write-1");
    let _waiting = submit(&socket, &original);
    let _unanswered = accept(&researcher, "write-1");
    let effects = data.path().join("effects");
    fs::write(&effects, "applied once\n").unwrap();
    let _queued = submit(&socket, &ask("researcher", "next-turn"));
    until(|| {
        (read(&mut submit(
            &socket,
            &json!({"op":"status","job_id":"next-turn"}),
        ))["state"]
            == "pending")
            .then_some(())
    });

    let mut chat = submit(&socket, &ask("izzie", "interactive"));
    answer(&mut accept(&izzie, "interactive"));
    assert_eq!(read(&mut chat)["answer"], "ok");
    // The Izzie job above is durable. An unkeyed chat retains cancellation on
    // client disconnect, including closure of the underlying worker connection.
    let mut ephemeral = ask("izzie", "unused");
    ephemeral.as_object_mut().unwrap().remove("job_id");
    let pending_chat = submit(&socket, &ephemeral);
    let (mut running_chat, _) = until(|| izzie.accept().ok());
    running_chat.set_read_timeout(Some(WAIT)).unwrap();
    let dispatched = read(&mut running_chat);
    let id = dispatched["runner_job_id"].as_str().unwrap();
    assert_ne!(id, "forged");
    drop(pending_chat);
    let mut eof = String::new();
    assert_eq!(BufReader::new(running_chat).read_line(&mut eof).unwrap(), 0);
    assert_eq!(
        read(&mut submit(&socket, &json!({"op":"status","job_id":id})))["state"],
        "needs_reconciliation"
    );

    drop(runner); // process kill after effect, before receipt

    let _new = start(&home, data.path(), &socket);
    answer(&mut accept(&researcher, "next-turn")); // the already dispatched write was skipped
    assert_eq!(read(&mut submit(&socket, &original))["outcome"], "error");
    assert_eq!(
        read(&mut submit(
            &socket,
            &json!({"op":"status","job_id":"write-1"})
        ))["state"],
        "needs_reconciliation"
    );
    assert_eq!(
        read(&mut submit(&socket, &ask("researcher", "next-turn")))["answer"],
        "ok"
    );
    assert!(
        researcher.accept().is_err(),
        "replayed the completed or uncertain worker turn"
    );
    assert_eq!(fs::read_to_string(effects).unwrap(), "applied once\n");
}
