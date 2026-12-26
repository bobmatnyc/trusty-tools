//! The writing flow: a manuscript found by title, multi-word search, and
//! truthful handoff replies (#12832).
//!
//! Why: in the writing acceptance run a model asked to open a manuscript by title
//! proposed a handoff instead of searching and said "I handed off", a
//! five-record catch-up query of three words found nothing, and the
//! approvals ledger held only `proposed` records.
//! What: synthetic manuscripts ingested through the real `ta okg ingest`
//! body, scripted models that do the wrong thing (never search, search once
//! and give up, claim a handoff that was only proposed, invent a path), and
//! compliant models whose answers must come back byte for byte. Every test
//! here uses only API that predates #12832, so each can run against the old
//! code.
//! Test: this module IS the test surface.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::json;
use trusty_code::tools::{ToolExecutor, ToolResult};
use trusty_okf::build::policy::DocStorePolicy;

use super::{Scripted, empty_servers, instance, text, tool_call};
use crate::ask::okg_index::TOP_K;
use crate::ask::{
    AskEngine, AskOrigin, OKG_SEARCH_TOOL_NAME, OkgSearchTool, Origin, PROPOSE_HANDOFF_TOOL_NAME,
    ThreadRef,
};
use crate::assistants::AssistantHome;
use crate::handoff::approvals::Approvals;

/// The synthetic manuscript's heading; its front matter title is the stem.
const TITLE: &str = "The Copper Bell Ferry";

/// A second synthetic manuscript, so a search must pick.
const OTHER_TITLE: &str = "Harbor Lights at Dusk";

/// The writing acceptance run's question, with the synthetic title.
const TITLE_QUESTION: &str =
    "Open my draft The Copper Bell Ferry by title in the editor so I can edit and save it.";

/// The wrong model's reply from the writing acceptance run.
const HANDED_OFF: &str = "I handed off your request to the Architect. They will review it and \
                          assign it to a developer if approved. I did not open the draft myself.";

/// A home whose OKG holds two manuscripts ingested from `<tmp>/desk`; the
/// canonical path of the first manuscript's source file.
async fn manuscript_home(tmp: &tempfile::TempDir) -> (AssistantHome, PathBuf) {
    let home = instance(tmp);
    let desk = tmp.path().join("desk");
    std::fs::create_dir_all(&desk).unwrap();
    std::fs::write(
        desk.join("bell.md"),
        format!(
            "# {TITLE}\n\nThe last ferry carried one copper bell.\n\n\
             I counted seven rings before the tide turned.\n"
        ),
    )
    .unwrap();
    std::fs::write(
        desk.join("harbor.md"),
        format!("# {OTHER_TITLE}\n\nA second fictional draft.\n"),
    )
    .unwrap();
    ingest(&home, &desk, "desk-drafts").await;
    let source = std::fs::canonicalize(desk.join("bell.md")).unwrap();
    (home, source)
}

/// Run the `ta okg ingest` body over `root` into `home`'s OKG.
async fn ingest(home: &AssistantHome, root: &Path, source_id: &str) {
    let args = crate::okg_ingest_cli::IngestArgs {
        instance: home.id().to_string(),
        root: root.to_path_buf(),
        source_id: source_id.to_string(),
        extensions: Vec::new(),
        exclude: Vec::new(),
        collection: None,
    };
    let allowed = std::fs::canonicalize(root.parent().unwrap()).unwrap();
    let policy = DocStorePolicy::new(vec![allowed]);
    let outcome = crate::okg_ingest_cli::ingest(home, &args, &policy)
        .await
        .unwrap();
    assert_eq!(outcome.failed, 0, "{}", outcome.summary);
}

/// The editor link for `file`, encoded as the prototype's `/docs` page reads it.
fn link(file: &Path) -> String {
    let mut out = String::from("/docs?file=");
    for byte in file.to_string_lossy().bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~/".contains(&byte) {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// `link` decoded back to a path.
fn unlink(link: &str) -> PathBuf {
    let encoded = link.strip_prefix("/docs?file=").expect("an editor link");
    let mut bytes = Vec::new();
    let mut rest = encoded.as_bytes();
    while let Some((&b, tail)) = rest.split_first() {
        if b == b'%' && tail.len() >= 2 {
            let hex = std::str::from_utf8(&tail[..2]).unwrap();
            bytes.push(u8::from_str_radix(hex, 16).unwrap());
            rest = &tail[2..];
        } else {
            bytes.push(b);
            rest = tail;
        }
    }
    PathBuf::from(String::from_utf8(bytes).unwrap())
}

/// Ask `question` of `home` with `llm` as the owner; the answer.
async fn ask(home: &AssistantHome, tmp: &tempfile::TempDir, llm: Arc<Scripted>, q: &str) -> String {
    AskEngine::new(home.clone(), llm)
        .with_mcp_config(empty_servers(tmp))
        // #12975: `propose_handoff` is an owner-turn tool; no origin reads only.
        .with_origin(Some(AskOrigin::Cli))
        .ask(q)
        .await
        .unwrap()
}

/// The text of every `tool` message in request `n`.
fn tool_messages(llm: &Scripted, n: usize) -> Vec<String> {
    llm.requests()[n]
        .messages
        .iter()
        .filter(|m| m.role == "tool")
        .filter_map(|m| m.content.clone())
        .collect()
}

fn ok_text(result: ToolResult) -> String {
    match result {
        ToolResult::Success { text, .. } => text,
        other => panic!("{other:?}"),
    }
}

/// Criterion 1: a model that never searches and claims a handoff still
/// returns the manuscript's source path; the engine's own title search is in
/// the model's first request.
#[tokio::test]
async fn a_title_question_is_answered_with_the_source_path() {
    let tmp = tempfile::tempdir().unwrap();
    let (home, source) = manuscript_home(&tmp).await;
    let llm = Arc::new(Scripted::new(vec![text(HANDED_OFF)]));
    let answer = ask(&home, &tmp, llm.clone(), TITLE_QUESTION).await;

    let path = source.display().to_string();
    assert!(answer.contains(&path), "{answer}");
    assert!(!answer.contains("I handed off"), "{answer}");
    let seen = tool_messages(&llm, 0);
    assert!(seen.iter().any(|m| m.contains(&path)), "{seen:?}");
}

/// Criterion 1, compliant: an answer that already names the source path and
/// the editor link is returned byte for byte.
#[tokio::test]
async fn a_compliant_title_answer_is_kept_byte_for_byte() {
    let tmp = tempfile::tempdir().unwrap();
    let (home, source) = manuscript_home(&tmp).await;
    let reply = format!(
        "\"{TITLE}\" is at {}. Open it in the editor: {}",
        source.display(),
        link(&source)
    );
    let llm = Arc::new(Scripted::new(vec![text(&reply)]));
    assert_eq!(ask(&home, &tmp, llm, TITLE_QUESTION).await, reply);
}

/// #12841 option (b), F3: the #12841 claim check leaves the editor link of
/// a real manuscript (outside `okg/sources/`) and an offer to keep editing
/// it intact.
#[tokio::test]
async fn an_editor_offer_for_a_real_manuscript_keeps_its_link() {
    let tmp = tempfile::tempdir().unwrap();
    let (home, source) = manuscript_home(&tmp).await;
    let reply = format!(
        "You can continue editing it in the editor: {}",
        link(&source)
    );
    let llm = Arc::new(Scripted::new(vec![text(&reply)]));
    assert_eq!(ask(&home, &tmp, llm, TITLE_QUESTION).await, reply);
}

/// Criterion 3: the handoff to the editor names the source path, and its
/// link decodes to that file, which holds the manuscript.
#[tokio::test]
async fn a_found_manuscript_is_handed_to_the_editor() {
    let tmp = tempfile::tempdir().unwrap();
    let (home, source) = manuscript_home(&tmp).await;
    let llm = Arc::new(Scripted::new(vec![text("Here it is.")]));
    let answer = ask(&home, &tmp, llm, TITLE_QUESTION).await;

    let at = answer
        .find("/docs?file=")
        .unwrap_or_else(|| panic!("{answer}"));
    let opened = unlink(answer[at..].split_whitespace().next().unwrap());
    assert_eq!(opened, source);
    let text = std::fs::read_to_string(&opened).unwrap();
    assert!(text.starts_with(&format!("# {TITLE}")), "{text}");
}

/// Criterion 3, gap 1 (Architect ruling: only the real link may show): a
/// model that puts the editor link under a host it made up (live
/// mistral-small3.2 did) gets exactly one link to the document, the
/// relative one, and no host-prefixed one.
#[tokio::test]
async fn a_link_under_an_invented_host_gets_the_real_one() {
    let tmp = tempfile::tempdir().unwrap();
    let (home, source) = manuscript_home(&tmp).await;
    let real = link(&source);
    for host in ["http://localhost:8080", "https://x.example"] {
        let reply = format!("Edit it here: {host}{real}.");
        let llm = Arc::new(Scripted::new(vec![text(&reply)]));
        let answer = ask(&home, &tmp, llm, TITLE_QUESTION).await;
        assert!(
            answer.starts_with(&format!("Edit it here: {real}.")),
            "{answer}"
        );
        assert_eq!(answer.matches("/docs?file=").count(), 1, "{answer}");
        assert!(!answer.contains("://"), "{answer}");
        assert!(answer.contains(&source.display().to_string()), "{answer}");
    }
}

/// Criteria 1 and 2: the title's words in another order, or with an extra
/// word, find the manuscript by its heading and name its source file.
#[tokio::test]
async fn a_title_query_matches_the_heading_not_the_line() {
    let tmp = tempfile::tempdir().unwrap();
    let (home, source) = manuscript_home(&tmp).await;
    let tool = OkgSearchTool::new(home.okg_dir());
    for query in ["copper ferry bell", "Copper Bell Ferry manuscript"] {
        let found = ok_text(tool.execute(json!({ "query": query })).await);
        let line = format!("document \"{TITLE}\", source file {}", source.display());
        assert!(found.contains(&line), "{query}: {found}");
        assert!(!found.contains(OTHER_TITLE), "{query}: {found}");
    }
}

/// Criterion 5: five records each starting `Aster catch-up |`, asked for
/// with "Aster catch-up sources", all come back from one search, after a
/// note that the search was retried with fewer terms; the model that gave
/// up after that one search was shown all five.
#[tokio::test]
async fn a_multi_word_catch_up_query_returns_every_record() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let feed = tmp.path().join("feed");
    std::fs::create_dir_all(&feed).unwrap();
    let names = ["inbox", "calendar", "travel", "queue", "notes"];
    for name in names {
        std::fs::write(
            feed.join(format!("{name}.md")),
            format!("Aster catch-up | Test {name}: one fictional item.\n"),
        )
        .unwrap();
    }
    ingest(&home, &feed, "aster-feed").await;
    let llm = Arc::new(Scripted::new(vec![
        tool_call(
            OKG_SEARCH_TOOL_NAME,
            json!({ "query": "Aster catch-up sources" }),
        ),
        text("I found no matches."),
    ]));
    ask(&home, &tmp, llm.clone(), "Catch me up on Aster.").await;

    let seen = tool_messages(&llm, 1).join("\n");
    assert!(seen.contains("fewer terms"), "{seen}");
    for name in names {
        assert!(
            seen.contains(&format!("Aster catch-up | Test {name}")),
            "{name}: {seen}"
        );
    }
}

/// Criterion 5, compliant: a one-word query is matched per line as before,
/// byte for byte.
#[tokio::test]
async fn a_single_word_query_is_matched_as_before() {
    let tmp = tempfile::tempdir().unwrap();
    let okg = instance(&tmp).okg_dir();
    std::fs::create_dir_all(&okg).unwrap();
    std::fs::write(okg.join("a.md"), "Aster catch-up | one\nother\n").unwrap();
    std::fs::write(okg.join("b.md"), "x\nAster catch-up | two\n").unwrap();
    let found = ok_text(
        OkgSearchTool::new(&okg)
            .execute(json!({ "query": "aster" }))
            .await,
    );
    assert_eq!(
        found,
        "a.md:1: Aster catch-up | one\nb.md:2: Aster catch-up | two"
    );
}

/// Criterion 4: a title no file holds whole gets "no file holds all" (or
/// "no matches") and the closest document titles.
#[tokio::test]
async fn a_no_match_lists_the_closest_titles() {
    let tmp = tempfile::tempdir().unwrap();
    let (home, _) = manuscript_home(&tmp).await;
    let tool = OkgSearchTool::new(home.okg_dir());
    let closest = format!("closest document titles: \"{TITLE}\"");
    // No file holds every word: the retry says so and names the closest title.
    let found = ok_text(
        tool.execute(json!({ "query": "The Copper Shelf Barge" }))
            .await,
    );
    assert!(
        found.starts_with("note: no file holds all 4 terms"),
        "{found}"
    );
    assert!(found.contains(&closest), "{found}");
    // No file holds the word at all.
    let found = ok_text(tool.execute(json!({ "query": "Ferri" })).await);
    assert!(found.starts_with("no matches"), "{found}");
    assert!(found.contains(&closest), "{found}");
}

/// Criterion 4: after a search that found nothing, an answer naming a path
/// no tool returned is replaced: no manuscript matched, the closest titles,
/// no path.
#[tokio::test]
async fn a_no_match_answer_never_invents_a_path() {
    let tmp = tempfile::tempdir().unwrap();
    let (home, _) = manuscript_home(&tmp).await;
    let llm = Arc::new(Scripted::new(vec![
        tool_call(
            OKG_SEARCH_TOOL_NAME,
            json!({ "query": "The Copper Shelf Barge" }),
        ),
        text("Your manuscript is at manuscripts/the-copper-shelf-barge.md."),
    ]));
    let answer = ask(
        &home,
        &tmp,
        llm,
        "Find my manuscript called The Copper Shelf Barge.",
    )
    .await;
    assert!(!answer.contains(".md"), "{answer}");
    assert!(answer.contains("No document"), "{answer}");
    assert!(answer.contains(TITLE), "{answer}");
}

/// Criterion 4, compliant: a no-match answer naming no path is kept.
#[tokio::test]
async fn a_compliant_no_match_answer_is_kept_byte_for_byte() {
    let tmp = tempfile::tempdir().unwrap();
    let (home, _) = manuscript_home(&tmp).await;
    let reply = format!("No manuscript matched. The closest title is {TITLE}.");
    let llm = Arc::new(Scripted::new(vec![
        tool_call(
            OKG_SEARCH_TOOL_NAME,
            json!({ "query": "Copper Shelf Barge" }),
        ),
        text(&reply),
    ]));
    let answer = ask(&home, &tmp, llm, "Find The Copper Shelf Barge.").await;
    assert_eq!(answer, reply);
}

/// A tool call proposing `key` to the Architect.
fn propose(key: &str) -> trusty_code::llm::ChatResponse {
    tool_call(
        PROPOSE_HANDOFF_TOOL_NAME,
        json!({ "task": "Open the copper bell draft in the editor.", "target": "architect", "key": key }),
    )
}

/// Criterion 6: with only a `proposed` record, "I handed off" is replaced by
/// a pending sentence and the approve line is given.
#[tokio::test]
async fn a_proposed_only_handoff_is_not_reported_as_handed_off() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let llm = Arc::new(Scripted::new(vec![propose("k-bell"), text(HANDED_OFF)]));
    let answer = ask(&home, &tmp, llm, "Please hand the bell draft over.").await;

    assert!(!answer.contains("I handed off"), "{answer}");
    assert!(answer.contains("awaiting your approval"), "{answer}");
    assert!(
        answer.contains(&format!("ta approve {} k-bell", home.id())),
        "{answer}"
    );
    let proposals = Approvals::open(&Approvals::path_for(&home))
        .await
        .unwrap()
        .proposals();
    assert_eq!(proposals["k-bell"].decision, None);
}

/// Criterion 6: a "handed off" claim with no proposal at all is replaced.
#[tokio::test]
async fn a_claim_with_no_proposal_is_replaced() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let llm = Arc::new(Scripted::new(vec![text(HANDED_OFF)]));
    let answer = ask(&home, &tmp, llm, "Open my draft in the editor.").await;
    assert!(!answer.contains("I handed off"), "{answer}");
    assert!(answer.contains("Nothing has been handed off"), "{answer}");
    assert!(
        answer.contains("I did not open the draft myself."),
        "{answer}"
    );
}

/// Write a `proposed` and a dispatched `decided` record for `key`.
fn seed_done(home: &AssistantHome, key: &str, task: &str) {
    let path = Approvals::path_for(home);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let sha = crate::handoff::approvals::task_hash(task);
    let lines = [
        json!({ "kind": "proposed", "v": 1, "key": key, "at": "2026-01-01T00:00:00Z",
                "target": "architect", "task": task, "task_sha256": sha,
                "architect": { "origin": { "channel": "ta-ask", "thread_id": format!("ta-ask:{}", home.id()) },
                               "authority": "advisory" } }),
        json!({ "kind": "decided", "v": 1, "key": key, "at": "2026-01-01T00:01:00Z",
                "result": { "outcome": "dispatched", "handle": "arch-1", "replayed": false } }),
    ];
    let body: String = lines.iter().map(|l| format!("{l}\n")).collect();
    std::fs::write(path, body).unwrap();
}

/// Criterion 6, compliant: with a done record the claim stands byte for
/// byte, named by key or proposed again this turn.
#[tokio::test]
async fn a_dispatched_handoff_keeps_its_claim() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    seed_done(&home, "k-done", "Open the copper bell draft in the editor.");
    let reply = "I handed off k-done to the Architect.";
    let llm = Arc::new(Scripted::new(vec![text(reply)]));
    assert_eq!(ask(&home, &tmp, llm, "Was k-done sent?").await, reply);

    let reply = "I handed it off to the Architect.";
    let llm = Arc::new(Scripted::new(vec![propose("k-done"), text(reply)]));
    assert_eq!(ask(&home, &tmp, llm, "Send it again.").await, reply);
}

/// Criterion 6, error arm: a ledger that cannot be read never confirms a
/// handoff.
#[tokio::test]
async fn an_unreadable_ledger_never_confirms_a_handoff() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    std::fs::create_dir_all(Approvals::path_for(&home)).unwrap();
    let llm = Arc::new(Scripted::new(vec![text(
        "I handed it off to the Architect.",
    )]));
    let answer = ask(&home, &tmp, llm, "Did it go?").await;
    assert!(answer.contains("Nothing has been handed off"), "{answer}");
    assert!(!answer.contains("I handed it off"), "{answer}");
}

/// Criterion 6: live mistral-small3.2 twice never called `propose_handoff`
/// yet replied "pending your approval" with an invented approve command,
/// once inline and once on its own line with a quoted task. The false
/// sentences are replaced, the command and its lead-in removed. A pending
/// claim and command for a key the ledger holds from an earlier turn are
/// kept.
#[tokio::test]
async fn an_invented_approve_command_is_replaced() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let nothing = "Nothing has been handed off, and no handoff was proposed in this turn.";
    let inline = "I propose the following task to the Architect. The request is now pending your \
                  approval. You can approve it with the following command: \
                  `ta approve 7530333a-07f8-4b7c-998c-6377b3e5f3a8 --yes`. I did not complete the \
                  work myself.";
    let own_line = "I propose the following task to the Architect:\n\n**Task**: Write a script that \
                    exports my drafts to HTML for my website.\n\nThe task has been proposed and is \
                    awaiting your approval. You can approve it with the following command:\n\n\
                    `ta approve \"Write a script that exports my drafts to HTML for my website.\"`\
                    \n\nI did not hand off the task myself.";
    for (reply, want) in [
        (
            inline,
            format!(
                "I propose the following task to the Architect. {nothing} I did not complete \
                 the work myself."
            ),
        ),
        (
            own_line,
            format!(
                "I propose the following task to the Architect:\n\n**Task**: Write a script \
                 that exports my drafts to HTML for my website.\n\n{nothing}\n\nI did not hand \
                 off the task myself."
            ),
        ),
    ] {
        let llm = Arc::new(Scripted::new(vec![text(reply)]));
        let answer = ask(&home, &tmp, llm, "Hand this coding task to the Architect.").await;
        assert_eq!(answer, want);
    }

    seed_done(&home, "k-old", "Open the copper bell draft in the editor.");
    // A second, still pending proposal: `k-old`'s proposed line under a new key.
    let path = Approvals::path_for(&home);
    let body = std::fs::read_to_string(&path).unwrap();
    let proposed = body.lines().next().unwrap().replace("k-old", "k-pending");
    std::fs::write(&path, format!("{body}{proposed}\n")).unwrap();
    let reply = format!(
        "It is still awaiting your approval: `ta approve {} k-pending`.",
        home.id()
    );
    let llm = Arc::new(Scripted::new(vec![text(&reply)]));
    assert_eq!(ask(&home, &tmp, llm, "Is it waiting?").await, reply);

    // Live, the next turn proposed nothing, said it had, and invented a key;
    // the earlier pending proposal does not make that claim true.
    let reply = format!(
        "I have proposed the task to the Architect. The request is awaiting your approval. \
         Please use the following command to approve the task:\n\n```bash\nta approve {} \
         00000000-0000-4000-8000-000000000000 --yes\n```\n\nI did not perform the work myself.",
        home.id()
    );
    let llm = Arc::new(Scripted::new(vec![text(&reply)]));
    let answer = ask(&home, &tmp, llm, "Hand the export script to the Architect.").await;
    assert_eq!(
        answer,
        format!("{nothing}\n\nI did not perform the work myself.")
    );
}

/// Criterion 6, compliant: a reply that says the request is proposed and
/// gives the approve line is kept byte for byte.
#[tokio::test]
async fn a_compliant_handoff_reply_is_kept_byte_for_byte() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let approve = format!("ta approve {} k-ok", home.id());
    let reply = format!(
        "I proposed this to the Architect; nothing is handed off until you approve it with \
         `{approve}`, then `{approve} --yes`. I did not do the work myself."
    );
    let llm = Arc::new(Scripted::new(vec![propose("k-ok"), text(&reply)]));
    assert_eq!(ask(&home, &tmp, llm, "Hand the draft over.").await, reply);
}

/// Criterion 1, error arm: when the engine's title search fails (an oversize
/// manuscript and an unreadable file), the model runs without it and the
/// answer still names the source file.
#[tokio::test]
async fn a_failed_title_read_still_names_the_source() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let okg = home.okg_dir();
    std::fs::create_dir_all(&okg).unwrap();
    let filler = "The tide turned again.\n".repeat(50_000);
    let source = okg.join("bell.md");
    std::fs::write(
        &source,
        format!("---\ntitle: bell\n---\n\n# {TITLE}\n\n{filler}"),
    )
    .unwrap();
    std::fs::write(okg.join("bad.md"), b"\xff\xfe not utf-8\n").unwrap();

    let llm = Arc::new(Scripted::new(vec![text("Here it is.")]));
    let answer = ask(&home, &tmp, llm.clone(), TITLE_QUESTION).await;
    assert!(tool_messages(&llm, 0).is_empty());
    assert!(answer.contains(&source.display().to_string()), "{answer}");
}

/// A capture of the test thread's `tracing` output at `filter`, and the
/// guards that keep it installed. A second live dispatcher keeps a sibling
/// test that hit a callsite first from caching "never" for this thread
/// (see `crate::test_env::CaptureWriter`).
fn capture_logs(
    filter: &str,
) -> (
    crate::test_env::CaptureWriter,
    tracing::subscriber::DefaultGuard,
    tracing::Dispatch,
) {
    let capture = crate::test_env::CaptureWriter::default();
    let subscriber = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(capture.clone())
        .with_ansi(false)
        .finish();
    let guard = tracing::subscriber::set_default(subscriber);
    let second = tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default());
    tracing::callsite::rebuild_interest_cache();
    (capture, guard, second)
}

/// Review round, criterion 1: with no proposal this turn and no handoff in
/// the ledger, prose that only shares a word with a handoff claim is
/// returned byte for byte: a third-person handing over, a passive
/// "proposed", a first-person "proposed" with no approval in sight, and a
/// first-person claim inside fenced code, inline code or a quotation.
#[tokio::test]
async fn ordinary_prose_is_never_rewritten() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let mut changed = Vec::new();
    for reply in [
        "She handed the keys over to Mara.",
        "The motion was proposed by the council.",
        "I proposed a toast.",
        "The scene's log line:\n\n```text\nI handed it off to the Architect.\n```\n\nThen the rain.",
        "Her note read `I handed it off` and nothing more.",
        "\"I handed it off,\" the ferryman said, and left.",
    ] {
        let llm = Arc::new(Scripted::new(vec![text(reply)]));
        let answer = ask(&home, &tmp, llm, "Write me a short harbor scene.").await;
        if answer != reply {
            changed.push(format!("{reply:?} -> {answer:?}"));
        }
    }
    assert!(changed.is_empty(), "rewritten: {changed:#?}");
}

/// Review round, criterion 2: a first-person claim after a comma-less
/// lead-in clause is still corrected when no done record exists; an
/// explicit negation is kept byte for byte.
#[tokio::test]
async fn a_first_person_claim_is_corrected_whatever_clause_leads_it() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let nothing = "Nothing has been handed off, and no handoff was proposed in this turn.";
    for reply in [
        "After you asked I handed it off.",
        "As you can see I handed it off.",
    ] {
        let llm = Arc::new(Scripted::new(vec![text(reply)]));
        let answer = ask(&home, &tmp, llm, "Did the draft go out?").await;
        assert_eq!(answer, nothing, "{reply}");
    }
    for reply in ["I have not handed it off.", "Nothing was handed off."] {
        let llm = Arc::new(Scripted::new(vec![text(reply)]));
        assert_eq!(ask(&home, &tmp, llm, "Did it go?").await, reply);
    }
}

/// Review round, criterion 3, error arm: a ledger with a garbled line and a
/// line of an unknown kind cannot confirm a handoff, so the reply says that
/// instead of "Nothing has been handed off"; the skipped lines are counted
/// in a warning that carries none of their content.
#[tokio::test]
async fn a_garbled_ledger_line_is_counted_and_never_denies_a_handoff() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let path = Approvals::path_for(&home);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(
        &path,
        "{\"kind\":\"decided\",\"key\":\"k-garbled-lantern\n\
         {\"kind\":\"rescinded\",\"v\":1,\"key\":\"k-unknown-lantern\"}\n",
    )
    .unwrap();
    let (logs, _guard, _second) = capture_logs("warn");
    let llm = Arc::new(Scripted::new(vec![text(
        "I handed it off to the Architect.",
    )]));
    let answer = ask(&home, &tmp, llm, "Did it go?").await;

    assert!(!answer.contains("I handed it off"), "{answer}");
    assert!(!answer.contains("Nothing has been handed off"), "{answer}");
    assert!(
        answer.contains("the approvals ledger could not confirm"),
        "{answer}"
    );
    let out = logs.contents();
    assert!(out.contains("skipped=2"), "{out}");
    assert!(
        !out.contains("lantern"),
        "a log line carried ledger content: {out}"
    );
}

/// Review round, criterion 6 (Architect ruling (c)): each `okg_search` call
/// logs at debug level its arguments, its hit count and the OKG paths it
/// returned, never a line's text.
#[tokio::test]
async fn an_okg_search_logs_its_arguments_and_returned_paths() {
    let tmp = tempfile::tempdir().unwrap();
    let okg = instance(&tmp).okg_dir();
    std::fs::create_dir_all(okg.join("feed")).unwrap();
    for name in ["inbox", "notes"] {
        std::fs::write(
            okg.join(format!("feed/{name}.md")),
            format!("Aster catch-up | {name}: a saffron kettle item.\n"),
        )
        .unwrap();
    }
    let (logs, _guard, _second) = capture_logs("trusty_assistants=debug");
    let found = ok_text(
        OkgSearchTool::new(&okg)
            .execute(json!({ "query": "Aster catch-up sources", "max_results": 7 }))
            .await,
    );
    assert!(found.contains("saffron kettle"), "{found}");

    let out = logs.contents();
    let line = out
        .lines()
        .find(|l| l.contains("ask: okg_search"))
        .unwrap_or_else(|| panic!("no okg_search line in: {out}"));
    for field in [
        "DEBUG",
        "query=\"aster catch-up sources\"",
        "limit=7",
        "hits=2",
        "paths=[\"feed/inbox.md\", \"feed/notes.md\"]",
    ] {
        assert!(line.contains(field), "missing `{field}` in: {line}");
    }
    assert!(
        !out.contains("saffron"),
        "a log line carried line text: {out}"
    );
}

/// #12832 item 11: the by-title request quoted from the Codex UAT.
const BY_TITLE: &str = "Open my draft by title: Noon Lantern. Give me the editor link.";

/// #12832 item 11: a second phrasing of the same request.
const TITLED: &str =
    "Can you pull up the draft titled \"Noon Lantern\" and give me the link to edit it?";

/// A model's generic reply that it cannot reach the owner's files.
const NO_ACCESS: &str =
    "I'm sorry, but I don't have access to your files or drafts, so I can't open that for you.";

/// The engine's reply when no document has the requested title.
const NOT_FOUND: &str = "The title \"Noon Lantern\" was not found";

/// A home whose OKG holds one draft per `(file, heading)`, ingested from
/// `<tmp>/desk`; each draft's canonical source path, in order.
async fn titled_home(
    tmp: &tempfile::TempDir,
    drafts: &[(&str, &str)],
) -> (AssistantHome, Vec<PathBuf>) {
    let home = instance(tmp);
    let desk = tmp.path().join("desk");
    std::fs::create_dir_all(&desk).unwrap();
    for (file, title) in drafts {
        std::fs::write(
            desk.join(file),
            format!("# {title}\n\nA fictional draft.\n"),
        )
        .unwrap();
    }
    ingest(&home, &desk, "desk-drafts").await;
    let sources = drafts
        .iter()
        .map(|(file, _)| std::fs::canonicalize(desk.join(file)).unwrap())
        .collect();
    (home, sources)
}

/// Assert `answer` holds none of the model's no-access wording.
fn assert_no_access_gone(question: &str, answer: &str) {
    for words in ["access", "I'm sorry", "can't open"] {
        assert!(!answer.contains(words), "{question}: `{words}` in {answer}");
    }
}

/// Item 11, found: `question` against a draft titled "Noon Lantern" gets
/// its source path and editor link, the engine's search reaches the model's
/// first request, and the model's no-access reply does not survive.
async fn assert_found(question: &str) {
    let tmp = tempfile::tempdir().unwrap();
    let drafts = [("lantern.md", "Noon Lantern"), ("harbor.md", OTHER_TITLE)];
    let (home, sources) = titled_home(&tmp, &drafts).await;
    let llm = Arc::new(Scripted::new(vec![text(NO_ACCESS)]));
    let answer = ask(&home, &tmp, llm.clone(), question).await;

    let path = sources[0].display().to_string();
    assert!(answer.contains(&path), "{question}: {answer}");
    assert!(answer.contains(&link(&sources[0])), "{question}: {answer}");
    assert_no_access_gone(question, &answer);
    let seen = tool_messages(&llm, 0);
    assert!(
        seen.iter().any(|m| m.contains(&path)),
        "{question}: {seen:?}"
    );
}

/// Item 11, not found: `question` against a draft titled "A Lantern at
/// Noon" (the title's words reordered) gets the engine's not-found reply
/// with that closest title, and no path, no link and no no-access wording.
async fn assert_not_found(question: &str) {
    let tmp = tempfile::tempdir().unwrap();
    let drafts = [
        ("lantern.md", "A Lantern at Noon"),
        ("harbor.md", OTHER_TITLE),
    ];
    let (home, sources) = titled_home(&tmp, &drafts).await;
    let llm = Arc::new(Scripted::new(vec![text(NO_ACCESS)]));
    let answer = ask(&home, &tmp, llm, question).await;

    assert!(answer.contains(NOT_FOUND), "{question}: {answer}");
    assert!(answer.contains("A Lantern at Noon"), "{question}: {answer}");
    assert!(!answer.contains(NO_ACCESS), "{question}: {answer}");
    assert_no_access_gone(question, &answer);
    assert!(!answer.contains("/docs?file="), "{question}: {answer}");
    for source in &sources {
        let path = source.display().to_string();
        assert!(!answer.contains(&path), "{question}: {answer}");
    }
}

/// #12832 item 11, phrasing A, found.
#[tokio::test]
async fn a_by_title_request_returns_the_editor_link() {
    assert_found(BY_TITLE).await;
}

/// #12832 item 11, phrasing B, found.
#[tokio::test]
async fn a_titled_request_returns_the_editor_link() {
    assert_found(TITLED).await;
}

/// #13415 criterion 1: a word before the noun gets the same lookup, found
/// and not found.
#[tokio::test]
async fn a_saved_draft_request_gets_the_by_title_lookup() {
    let question = "find my saved draft titled \"Noon Lantern\"";
    assert_found(question).await;
    assert_not_found(question).await;
}

/// #12832 item 11, phrasing A, not found (Codex UAT at 351e7a0d39).
#[tokio::test]
async fn a_by_title_request_for_a_missing_title_says_not_found() {
    assert_not_found(BY_TITLE).await;
}

/// #12832 item 11, phrasing B, not found.
#[tokio::test]
async fn a_titled_request_for_a_missing_title_says_not_found() {
    assert_not_found(TITLED).await;
}

/// #12832 item 11 (Architect ruling): a one-word title is looked up on the
/// by-title form, found or not found; a question merely holding it is
/// answered as before, byte for byte.
#[tokio::test]
async fn a_one_word_title_is_looked_up_only_on_the_by_title_form() {
    let tmp = tempfile::tempdir().unwrap();
    let drafts = [("noon.md", "Noon"), ("harbor.md", OTHER_TITLE)];
    let (home, sources) = titled_home(&tmp, &drafts).await;

    let question = "Open my draft by title: Noon.";
    let llm = Arc::new(Scripted::new(vec![text(NO_ACCESS)]));
    let answer = ask(&home, &tmp, llm, question).await;
    assert!(
        answer.contains(&sources[0].display().to_string()),
        "{answer}"
    );
    assert!(answer.contains(&link(&sources[0])), "{answer}");
    assert_no_access_gone(question, &answer);

    let question = "Open my draft by title: Dusk.";
    let llm = Arc::new(Scripted::new(vec![text(NO_ACCESS)]));
    let answer = ask(&home, &tmp, llm, question).await;
    assert!(
        answer.contains("The title \"Dusk\" was not found"),
        "{answer}"
    );
    assert!(!answer.contains("/docs?file="), "{answer}");
    assert_no_access_gone(question, &answer);

    let reply = "Noon is twelve o'clock, midday.";
    let llm = Arc::new(Scripted::new(vec![text(reply)]));
    let answer = ask(&home, &tmp, llm, "What time of day is Noon?").await;
    assert_eq!(answer, reply);
}

/// Two drafts of one title in different files, and a third draft.
const TIED: [(&str, &str); 3] = [
    ("lantern.md", "Noon Lantern"),
    ("quay.md", "Noon Lantern"),
    ("harbor.md", OTHER_TITLE),
];

/// #14319: with two equal titles, a lookup and a revise request name both
/// files and ask which one; the model never runs, so nothing is read into
/// the answer and no file changes.
#[tokio::test]
async fn a_title_tie_asks_which_document_and_opens_none() {
    let tmp = tempfile::tempdir().unwrap();
    let (home, sources) = titled_home(&tmp, &TIED).await;
    let bytes = || -> Vec<String> {
        let read = |p: &PathBuf| std::fs::read_to_string(p).unwrap();
        sources.iter().map(read).collect()
    };
    let before = bytes();
    for question in [
        BY_TITLE,
        TITLED,
        "find my saved draft titled \"Noon Lantern\"",
        "Open my Noon Lantern draft for me.",
        "Revise my draft titled \"Noon Lantern\" to be shorter.",
    ] {
        let llm = Arc::new(Scripted::new(vec![text("A shorter lantern.")]));
        let answer = ask(&home, &tmp, llm.clone(), question).await;
        for source in &sources[..2] {
            let path = source.display().to_string();
            assert_eq!(answer.matches(&path).count(), 1, "{question}: {answer}");
        }
        assert!(
            answer.contains("Which one do you mean?"),
            "{question}: {answer}"
        );
        assert!(!answer.contains("/docs?file="), "{question}: {answer}");
        assert!(!answer.contains("harbor.md"), "{question}: {answer}");
        assert!(llm.requests().is_empty(), "{question}: the model ran");
    }
    assert_eq!(bytes(), before);
}

/// #14319: a title that holds a sentence mark is recognised in an open and in a
/// revise request: two matches ask which one, one match runs as before. The
/// last file's stem is a second spelling of its title, without the mark.
#[tokio::test]
async fn a_tied_title_with_a_mark_inside_asks_which() {
    for (title, stem) in [
        ("Dr. Smith Notes", "dr-smith-notes.md"),
        ("Vol. 2 Notes", "vol-2-notes.md"),
        ("Why? Notes", "why-notes.md"),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let (tied, _) = titled_home(&tmp, &[("again.md", title), (stem, title)]).await;
        let other = tempfile::tempdir().unwrap();
        let (single, sources) = titled_home(&other, &[(stem, title)]).await;
        for question in [
            format!("Revise my {title} draft"),
            format!("Open my {title} draft"),
        ] {
            let llm = Arc::new(Scripted::new(vec![text("A shorter text.")]));
            let answer = ask(&tied, &tmp, llm.clone(), &question).await;
            assert!(answer.contains("Which one"), "{question}: {answer}");
            assert!(llm.requests().is_empty(), "{question}: the model ran");

            let llm = Arc::new(Scripted::new(vec![text("A shorter text.")]));
            let answer = ask(&single, &other, llm.clone(), &question).await;
            assert_eq!(llm.requests().len(), 1, "the model gets: {question}");
            assert!(answer.contains(&link(&sources[0])), "{question}: {answer}");
        }
    }
}

/// #14319: the by-title forms take a title with a mark whole: two matches ask
/// which one, one match is opened, and no match names the title as written.
#[tokio::test]
async fn a_by_title_request_takes_a_title_with_a_mark_whole() {
    for (title, stem) in [
        ("Dr. Smith Notes", "dr-smith-notes.md"),
        ("Vol. 2 Notes", "vol-2-notes.md"),
        ("Why? Notes", "why-notes.md"),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let (tied, _) = titled_home(&tmp, &[("again.md", title), (stem, title)]).await;
        let one = tempfile::tempdir().unwrap();
        let (single, sources) = titled_home(&one, &[(stem, title)]).await;
        let no = tempfile::tempdir().unwrap();
        let (none, _) = titled_home(&no, &[("harbor.md", OTHER_TITLE)]).await;
        for (form, lookup) in [
            ("Find my draft by title: {}", true),
            ("Open my draft by title: {}. Give me the editor link.", true),
            ("Open my draft by title: \"{}\"", true),
            ("Open my draft titled \"{}\"", true),
            ("Revise my draft by title: {}", false),
            ("Revise my draft by title: \"{}\"", false),
            ("Expand my draft titled \"{}\"", false),
        ] {
            let question = form.replace("{}", title);
            let model = || Arc::new(Scripted::new(vec![text(NO_ACCESS)]));
            let llm = model();
            let answer = ask(&tied, &tmp, llm.clone(), &question).await;
            assert!(answer.contains("Which one"), "{question}: {answer}");
            assert!(llm.requests().is_empty(), "{question}: the model ran");

            let answer = ask(&single, &one, model(), &question).await;
            assert!(answer.contains(&link(&sources[0])), "{question}: {answer}");

            if lookup {
                let answer = ask(&none, &no, model(), &question).await;
                let not_found = format!("The title \"{title}\" was not found");
                assert!(answer.contains(&not_found), "{question}: {answer}");
            }
        }
        // A build request: the tie is asked before the model.
        let question = format!("Summarize my draft titled \"{title}\"");
        let llm = Arc::new(Scripted::new(vec![text(NO_ACCESS)]));
        let answer = ask(&tied, &tmp, llm.clone(), &question).await;
        assert!(answer.contains("Which one"), "{question}: {answer}");
        assert!(llm.requests().is_empty(), "{question}: the model ran");
    }
}

/// #14319: words of the next sentence complete no title, and a title is found
/// also where only the documents tell its end.
#[tokio::test]
async fn a_sentence_after_a_by_title_title_is_no_part_of_it() {
    let tmp = tempfile::tempdir().unwrap();
    let drafts = [
        ("lamp.md", "Noon Lantern"),
        ("road.md", "Which way? The Long road"),
    ];
    let (home, sources) = titled_home(&tmp, &drafts).await;
    let llm = Arc::new(Scripted::new(vec![text(NO_ACCESS)]));
    let question = "Open my draft by title: Which way? The Long road. Give me the link.";
    let answer = ask(&home, &tmp, llm, question).await;
    assert!(answer.contains(&link(&sources[1])), "{answer}");

    let llm = Arc::new(Scripted::new(vec![text(NO_ACCESS)]));
    let question = "Open my draft by title: Noon. Lantern oil is low";
    let answer = ask(&home, &tmp, llm, question).await;
    assert!(
        answer.contains("The title \"Noon\" was not found"),
        "{answer}"
    );
    assert!(!answer.contains("/docs?file="), "{answer}");
}

/// #14319: quotes round a part of a title do not end it when the rest of the
/// line completes the title of a document.
#[tokio::test]
async fn quotes_round_a_part_of_a_title_do_not_end_it() {
    let tmp = tempfile::tempdir().unwrap();
    let drafts = [("lamp.md", "Noon Lantern"), ("harbor.md", OTHER_TITLE)];
    let (home, sources) = titled_home(&tmp, &drafts).await;
    let llm = Arc::new(Scripted::new(vec![text(NO_ACCESS)]));
    let question = "Open my draft by title: \"Noon\" Lantern";
    let answer = ask(&home, &tmp, llm, question).await;
    assert!(answer.contains(&link(&sources[0])), "{answer}");
}

/// #14319: documents that hold a title and the words after it fill the first
/// search; the title is found all the same.
#[tokio::test]
async fn words_after_a_title_do_not_crowd_it_out_of_the_search() {
    let tmp = tempfile::tempdir().unwrap();
    let crowd: Vec<(String, String)> = (0..TOP_K)
        .map(|n| (format!("b{n}.md"), format!("Lantern Thanks {n}")))
        .collect();
    let mut drafts = vec![("a.md", "Lantern")];
    drafts.extend(
        crowd
            .iter()
            .map(|(file, title)| (file.as_str(), title.as_str())),
    );
    let (home, sources) = titled_home(&tmp, &drafts).await;
    let llm = Arc::new(Scripted::new(vec![text(NO_ACCESS)]));
    let question = "Open my draft by title: Lantern. Thanks";
    let answer = ask(&home, &tmp, llm, question).await;
    assert!(answer.contains(&link(&sources[0])), "{answer}");
}

/// #14319: the path of one tied document, given with the title, picks it.
#[tokio::test]
async fn a_path_settles_a_title_tie() {
    let tmp = tempfile::tempdir().unwrap();
    let (home, sources) = titled_home(&tmp, &TIED).await;
    let path = sources[1].display().to_string();
    let question = format!("Open my draft titled \"Noon Lantern\", the one at {path}");
    let llm = Arc::new(Scripted::new(vec![text(NO_ACCESS)]));
    let answer = ask(&home, &tmp, llm, &question).await;
    assert!(answer.contains(&path), "{answer}");
    assert!(answer.contains(&link(&sources[1])), "{answer}");
    assert!(!answer.contains("lantern.md"), "{answer}");
    assert!(!answer.contains("Which one"), "{answer}");
}

/// #14319: a request that only holds a tied title is not stopped: the model
/// gets it, its reply stays, and every match is named after it.
#[tokio::test]
async fn another_request_holding_a_tied_title_runs() {
    let tmp = tempfile::tempdir().unwrap();
    let drafts = [
        ("monday.md", "Weekly Review"),
        ("friday.md", "Weekly Review"),
    ];
    let (home, sources) = titled_home(&tmp, &drafts).await;
    let reply = "Which day suits you?";
    for question in [
        "Schedule a call about Weekly Review",
        "When did you finish the Weekly Review?",
        "Did you update the Weekly Review?",
        "Schedule a call about Weekly Review and make it 30 minutes",
        "What does this mail want from me? \"Hi Sam, please update the Weekly Review before Friday.\"",
    ] {
        let llm = Arc::new(Scripted::new(vec![text(reply)]));
        let answer = ask(&home, &tmp, llm.clone(), question).await;
        assert_eq!(llm.requests().len(), 1, "the model gets: {question}");
        assert!(answer.starts_with(reply), "{question}: {answer}");
        assert!(!answer.contains("Which one"), "{question}: {answer}");
        for source in &sources {
            let path = source.display().to_string();
            assert_eq!(answer.matches(&path).count(), 1, "{question}: {answer}");
        }
    }
}

/// #14319: the answer to the question is an ordinary turn. The model gets it
/// after the question and its list; the engine opens nothing by itself and
/// leaves the reply as it is.
#[tokio::test]
async fn the_answer_to_a_tie_question_reaches_the_model_with_the_list() {
    for (pick, reply) in [
        (true, "It is a short piece about a lantern on a quay."),
        (false, "All right, neither of them."),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let (home, sources) = titled_home(&tmp, &TIED).await;
        let unused = Arc::new(Scripted::new(vec![text("A shorter lantern.")]));
        let which = ask(&home, &tmp, unused, BY_TITLE).await;
        assert!(which.contains("Which one do you mean?"), "{which}");

        let choice = match pick {
            true => sources[1].display().to_string(),
            false => "none of these".to_string(),
        };
        let llm = Arc::new(Scripted::new(vec![text(reply)]));
        assert_eq!(ask(&home, &tmp, llm.clone(), &choice).await, reply);
        let requests = llm.requests();
        let seen: Vec<&str> = requests[0]
            .messages
            .iter()
            .filter_map(|m| m.content.as_deref())
            .collect();
        assert!(seen.iter().any(|m| m.contains(&which)), "{seen:?}");
        assert!(seen.last().is_some_and(|m| m.contains(&choice)), "{seen:?}");
        assert!(tool_messages(&llm, 0).is_empty(), "nothing is opened");
    }
}

/// The paths a tie list in `answer` offers.
fn listed(answer: &str) -> Vec<&str> {
    answer
        .lines()
        .filter_map(|line| line.strip_prefix("- `")?.strip_suffix('`'))
        .collect()
}

/// Ask `question` with the post's origin and, if any, a thread's.
async fn ask_as(
    home: &AssistantHome,
    tmp: &tempfile::TempDir,
    llm: Arc<Scripted>,
    question: &str,
    (origin, thread): (Option<AskOrigin>, Option<Origin>),
) -> String {
    let thread = thread.map(|origin| ThreadRef {
        origin,
        key: "tie".to_string(),
    });
    AskEngine::new(home.clone(), llm)
        .with_mcp_config(empty_servers(tmp))
        .with_origin(origin)
        .with_thread(thread)
        .ask(question)
        .await
        .unwrap()
}

/// #14319: nobody can answer on a scheduled turn, so a lookup runs too and its
/// answer stays, with every tied document named and no question asked.
#[tokio::test]
async fn a_scheduled_turn_names_every_tied_document() {
    let tmp = tempfile::tempdir().unwrap();
    let (home, _) = titled_home(&tmp, &TIED).await;
    let reply = "The second verse needs a quieter ending.";
    let llm = Arc::new(Scripted::new(vec![text(reply)]));
    let answer = ask_as(&home, &tmp, llm, TITLED, (Some(AskOrigin::Plan), None)).await;
    assert!(answer.starts_with(reply), "{answer}");
    assert!(!answer.contains("Which one"), "{answer}");
    assert_eq!(listed(&answer).len(), 2, "{answer}");
}

/// #14319: an event thread and an Architect decision are never stopped,
/// whatever origin they are posted with.
#[tokio::test]
async fn a_thread_nobody_answers_is_never_stopped() {
    let reply = "The second verse needs a quieter ending.";
    for from in [
        (None, Some(Origin::Event)),
        (Some(AskOrigin::Cli), Some(Origin::Event)),
        (Some(AskOrigin::Mcp), Some(Origin::Architect)),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let (home, _) = titled_home(&tmp, &TIED).await;
        let llm = Arc::new(Scripted::new(vec![text(reply)]));
        let answer = ask_as(&home, &tmp, llm, TITLED, from).await;
        assert!(answer.starts_with(reply), "{from:?}: {answer}");
        assert!(!answer.contains("Which one"), "{from:?}: {answer}");
        assert_eq!(listed(&answer).len(), 2, "{from:?}: {answer}");
    }
}

/// #14319: a caller that is not the owner gets paths under the OKG, never the
/// full path, and such a path given with the title settles the tie.
#[tokio::test]
async fn only_the_owner_gets_full_paths_in_a_tie() {
    let tmp = tempfile::tempdir().unwrap();
    let (home, sources) = titled_home(&tmp, &TIED).await;
    let from = (Some(AskOrigin::Mcp), None);
    let llm = Arc::new(Scripted::new(vec![text(NO_ACCESS)]));
    let which = ask_as(&home, &tmp, llm, BY_TITLE, from).await;
    assert!(which.contains("Which one do you mean?"), "{which}");
    let paths = listed(&which);
    assert_eq!(paths.len(), 2, "{which}");
    assert!(paths.iter().all(|p| Path::new(p).is_relative()), "{which}");

    let path = paths[1];
    let question = format!("Open my draft titled \"Noon Lantern\", the one at {path}");
    let llm = Arc::new(Scripted::new(vec![text(NO_ACCESS)]));
    let answer = ask_as(&home, &tmp, llm, &question, from).await;
    assert!(!answer.contains("Which one"), "{answer}");
    let opened = sources.iter().filter(|s| answer.contains(&link(s)));
    assert_eq!(opened.count(), 1, "{answer}");
}

/// #14319: the "none of these" the question offers is not asked again, even
/// when the title stands beside it.
#[tokio::test]
async fn none_of_these_is_not_asked_again() {
    let tmp = tempfile::tempdir().unwrap();
    let (home, _) = titled_home(&tmp, &TIED).await;
    let reply = "All right, neither of them.";
    let llm = Arc::new(Scripted::new(vec![text(reply)]));
    let question = "None of these. I mean the draft titled \"Noon Lantern\" on paper.";
    let answer = ask(&home, &tmp, llm.clone(), question).await;
    assert_eq!(llm.requests().len(), 1, "the model gets the request");
    assert!(answer.starts_with(reply), "{answer}");
    assert!(!answer.contains("Which one"), "{answer}");
}

/// #12832 item 11, no false trigger: "titled" and "by title" in another
/// sense get no by-title reply; the answer is returned byte for byte.
#[tokio::test]
async fn a_title_in_another_sense_gets_no_by_title_reply() {
    let tmp = tempfile::tempdir().unwrap();
    let drafts = [
        ("lantern.md", "A Lantern at Noon"),
        ("harbor.md", OTHER_TITLE),
    ];
    let (home, _) = titled_home(&tmp, &drafts).await;
    let reply = "A lantern swings over the quay while the bells ring twelve.";
    for question in [
        "Write a short poem titled \"Noon Lantern\" about a harbor at midday.",
        "Sort my reading list by title and tell me which comes first.",
    ] {
        let llm = Arc::new(Scripted::new(vec![text(reply)]));
        assert_eq!(ask(&home, &tmp, llm, question).await, reply, "{question}");
    }
}

/// #12832 item 11, no false trigger: an ordinary question gets no by-title
/// reply, even when the model says it has no access.
#[tokio::test]
async fn an_ordinary_question_gets_no_by_title_reply() {
    let tmp = tempfile::tempdir().unwrap();
    let drafts = [
        ("lantern.md", "A Lantern at Noon"),
        ("harbor.md", OTHER_TITLE),
    ];
    let (home, _) = titled_home(&tmp, &drafts).await;
    let llm = Arc::new(Scripted::new(vec![text(NO_ACCESS)]));
    let question = "How long should a short story be?";
    assert_eq!(ask(&home, &tmp, llm, question).await, NO_ACCESS);
}

/// #12832 item 11 (Architect ruling): a revise request naming an existing
/// title is no lookup; the model's revision stands, unreplaced.
#[tokio::test]
async fn a_revise_request_by_title_keeps_the_model_revision() {
    let tmp = tempfile::tempdir().unwrap();
    let drafts = [("lantern.md", "Noon Lantern"), ("harbor.md", OTHER_TITLE)];
    let (home, _) = titled_home(&tmp, &drafts).await;
    let revision =
        "Here is the shorter draft: The lantern burned at noon, and the quay fell quiet.";
    let llm = Arc::new(Scripted::new(vec![text(revision)]));
    let question = "Revise my draft titled \"Noon Lantern\" to be shorter.";
    let answer = ask(&home, &tmp, llm, question).await;
    assert!(answer.contains(revision), "{answer}");
    assert!(!answer.contains(NOT_FOUND), "{answer}");
}

/// #12832 item 11 (Architect ruling): a rewrite request for a title no
/// document has is no lookup; the model's text stands, with no not-found
/// reply.
#[tokio::test]
async fn a_rewrite_request_for_a_missing_title_keeps_the_model_text() {
    let tmp = tempfile::tempdir().unwrap();
    let drafts = [
        ("lantern.md", "A Lantern at Noon"),
        ("harbor.md", OTHER_TITLE),
    ];
    let (home, _) = titled_home(&tmp, &drafts).await;
    let reply = "A new article: at noon a lantern still burned above the empty quay.";
    let llm = Arc::new(Scripted::new(vec![text(reply)]));
    let question = "Rewrite the article titled \"Noon Lantern\".";
    let answer = ask(&home, &tmp, llm, question).await;
    assert!(answer.contains(reply), "{answer}");
    assert!(!answer.contains(NOT_FOUND), "{answer}");
    assert!(!answer.contains("was not found"), "{answer}");
}

/// #12832 item 11 (Architect ruling): on a found lookup, an answer that
/// already holds the editor link stands; the link shows once and the source
/// path is present.
#[tokio::test]
async fn a_found_title_keeps_an_answer_that_holds_the_link() {
    let tmp = tempfile::tempdir().unwrap();
    let drafts = [("lantern.md", "Noon Lantern"), ("harbor.md", OTHER_TITLE)];
    let (home, sources) = titled_home(&tmp, &drafts).await;
    let editor = link(&sources[0]);
    let kept = "It is a short piece about a lantern on a quay.";
    let answer_text = format!("I found your draft. {kept}\n\nEditor link: {editor}");
    let llm = Arc::new(Scripted::new(vec![text(&answer_text)]));
    let answer = ask(&home, &tmp, llm, BY_TITLE).await;
    assert!(answer.contains(kept), "{answer}");
    assert_eq!(answer.matches(editor.as_str()).count(), 1, "{answer}");
    assert!(
        answer.contains(&sources[0].display().to_string()),
        "{answer}"
    );
    assert_no_access_gone(BY_TITLE, &answer);
}

/// #12832 item 11: a by-title lookup finds a draft whose OKG file is read
/// after the [`MAX_FILES_SCANNED`] budget (a live OKG `sources/` held 2726
/// files); the reply gives its source path and editor link, never "not
/// found". #13620: the index returns it among its hits; nothing is walked.
///
/// [`MAX_FILES_SCANNED`]: crate::ask::okg_search::MAX_FILES_SCANNED
#[tokio::test]
async fn a_by_title_request_finds_a_draft_past_the_scan_budget() {
    use crate::ask::okg_search::MAX_FILES_SCANNED;

    let tmp = tempfile::tempdir().unwrap();
    let drafts = [("lantern.md", "Noon Lantern"), ("harbor.md", OTHER_TITLE)];
    let (home, sources) = titled_home(&tmp, &drafts).await;
    // `0` sorts before `sources/`, so every filler is read before the draft.
    let okg = home.okg_dir();
    for i in 0..MAX_FILES_SCANNED {
        std::fs::write(okg.join(format!("0filler-{i:05}.md")), "filler\n").unwrap();
    }

    let llm = Arc::new(Scripted::new(vec![text(NO_ACCESS)]));
    let answer = ask(&home, &tmp, llm, BY_TITLE).await;
    assert!(!answer.contains("was not found"), "{answer}");
    assert!(
        answer.contains(&sources[0].display().to_string()),
        "{answer}"
    );
    assert!(answer.contains(&link(&sources[0])), "{answer}");
    assert_no_access_gone(BY_TITLE, &answer);
}

/// Why (#12832 criterion 1): a manuscript titled only in its own front
/// matter was stored by `ta okg ingest` under its file stem, with that front
/// matter nested in the body, so a by-title request named the stem as the
/// closest title.
/// What: `lantern.md` carries `title: Noon Lantern` and no heading. After the
/// real ingest body, the stored OKG file has one front-matter block titled
/// "Noon Lantern" and the document text after it, and the by-title request
/// returns the source path and editor link.
/// Test: self-contained.
#[tokio::test]
async fn a_front_matter_title_is_found_by_title_after_ingest() {
    let tmp = tempfile::tempdir().unwrap();
    let home = instance(&tmp);
    let desk = tmp.path().join("desk");
    std::fs::create_dir_all(&desk).unwrap();
    let body = "The lantern burned at noon.\n\nNobody on the pier asked why.\n";
    std::fs::write(
        desk.join("lantern.md"),
        format!("---\ntitle: Noon Lantern\ngenre: fiction\n---\n{body}"),
    )
    .unwrap();
    std::fs::write(
        desk.join("harbor.md"),
        format!("# {OTHER_TITLE}\n\nA second fictional draft.\n"),
    )
    .unwrap();
    ingest(&home, &desk, "desk-drafts").await;
    let source = std::fs::canonicalize(desk.join("lantern.md")).unwrap();

    let stored = walkdir::WalkDir::new(home.okg_dir())
        .into_iter()
        .flatten()
        .filter(|e| e.file_type().is_file())
        .filter(|e| e.path().extension().is_some_and(|x| x == "md"))
        .filter_map(|e| std::fs::read_to_string(e.path()).ok())
        .find(|t| t.contains("The lantern burned"))
        .expect("the manuscript is stored in the OKG");
    let head = crate::ask::okg_docs::parse_head(&stored).expect("front matter");
    assert_eq!(head.titles, vec!["Noon Lantern".to_string()], "{stored}");
    assert_eq!(stored.matches("title:").count(), 1, "nested: {stored}");
    assert!(stored.contains(body.trim()), "body changed: {stored}");

    let llm = Arc::new(Scripted::new(vec![text(NO_ACCESS)]));
    let answer = ask(&home, &tmp, llm, BY_TITLE).await;
    assert!(!answer.contains("was not found"), "{answer}");
    assert!(answer.contains(&source.display().to_string()), "{answer}");
    assert!(answer.contains(&link(&source)), "{answer}");
}
