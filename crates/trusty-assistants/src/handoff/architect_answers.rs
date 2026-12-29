//! The Architect's answers, posted once into the chat of the request (#14492).
//!
//! Why: the owner should see the answer in the chat he asked in, without a new
//! question. An answer is the Architect's text, so no model runs over it: a
//! model turn could follow it as an instruction.
//! What: [`post_answers`] is one pass of the `ta plan run` tick over one home.
//! Under the request file's lock it reads what is new in the reply file and
//! appends one `answer` row per new reply to one of the home's own messages.
//! That row is the post: the console serves it as a turn of the chat. The read
//! position is saved after the rows, so a crash in between reads the same
//! replies again, and a reply that has its row gets no second one. The same
//! holds when the reply file was cut or replaced and is read from its start.
//! The pass holds no client: it can neither send nor call a model or a tool.
//! Test: `super::tests::architect_answers_tests` — the whole module.

use std::collections::HashSet;

use super::architect_folder::{ArchitectFolder, REPLIES_FILE};
use super::architect_requests::{
    POSITION_FILE, REQUEST_RECORD_VERSION, Request, RequestRecord, fold, position, requests_path,
};
use super::ledger::{LockedJsonl, now};
use super::notify::NotifyPass;
use crate::assistants::AssistantHome;
use crate::assistants::project::read_home_config;

/// Post the new answers to `home`'s messages; one line per answer, and one per
/// thing that could not be read.
///
/// What: nothing for a home without `[architect] messages = true`, a stopped
/// one, or one that never sent a message.
/// Test: `super::tests::architect_answers_tests::an_answer_is_posted_once`,
/// `super::tests::architect_answers_tests::a_home_that_is_off_or_never_sent_reads_nothing`.
pub fn post_answers(home: &AssistantHome, folder: &Result<ArchitectFolder, String>) -> NotifyPass {
    let mut pass = NotifyPass::default();
    let config = read_home_config(home).ok().flatten();
    let on = config.is_some_and(|c| c.architect.messages);
    if !on || !requests_path(home).exists() || crate::lifecycle::refusal(home).is_some() {
        return pass;
    }
    if let Err(why) = post(home, folder, &mut pass) {
        pass.errors
            .push(format!("{}: answers of the Architect: {why}", home.id()));
    }
    pass
}

/// [`post_answers`] over the folder this process's environment names, off the
/// async threads: the first read of the reply file is a large one.
/// Test: `super::tests::architect_answers_tests::an_answer_is_posted_once`
/// for the pass itself.
pub async fn post_live(home: &AssistantHome) -> NotifyPass {
    let of = home.clone();
    let pass = tokio::task::spawn_blocking(move || {
        let folder = ArchitectFolder::from_env(|name| std::env::var(name).ok());
        post_answers(&of, &folder)
    });
    pass.await.unwrap_or_else(|e| NotifyPass {
        posted: Vec::new(),
        errors: vec![format!("{}: answers of the Architect: {e}", home.id())],
    })
}

/// The pass itself, under the lock.
fn post(
    home: &AssistantHome,
    folder: &Result<ArchitectFolder, String>,
    pass: &mut NotifyPass,
) -> Result<(), String> {
    let mut log = LockedJsonl::<RequestRecord>::open_blocking(&requests_path(home))
        .map_err(|e| e.to_string())?;
    let mut requests = fold(log.records());
    let from = position(home);
    let new = {
        let ids: HashSet<&str> = requests.iter().filter_map(Request::id).collect();
        if ids.is_empty() {
            return Ok(());
        }
        let folder = folder.as_ref().map_err(Clone::clone)?;
        folder.replies_after(from.as_ref(), &ids)?
    };
    if new.restarted {
        tracing::warn!(assistant = %home.id(), "the Architect's reply file was cut or replaced; read from its start");
    }
    for reply in new.replies {
        let mut mine = requests.iter_mut();
        let Some(request) = mine.find(|r| r.id() == Some(reply.id.as_str())) else {
            continue;
        };
        if !request.add_answer(&reply.ts, &reply.text) {
            continue;
        }
        let line = format!("{}: answer to {}", home.id(), reply.id);
        log.append(RequestRecord::Answer {
            v: REQUEST_RECORD_VERSION,
            at: now(),
            thread: request.thread.clone(),
            id: reply.id,
            ts: reply.ts,
            text: reply.text,
        })
        .map_err(|e| e.to_string())?;
        pass.posted.push(line);
    }
    if new.bad > 0 {
        let id = home.id();
        pass.errors
            .push(format!("{id}: {REPLIES_FILE}: {} bad lines", new.bad));
    }
    // Last, so a failure above reads the same replies again.
    if from.as_ref() != Some(&new.position) {
        let body = serde_json::to_vec(&new.position).map_err(|e| e.to_string())?;
        let path = home.stores_dir().join(POSITION_FILE);
        crate::state_writer::atomic_write(&path, &body).map_err(|e| format!("{e:#}"))?;
    }
    Ok(())
}
