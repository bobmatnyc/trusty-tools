//! `ta tasks lists|list-new|add|show|edit|done|reopen|cancel|share` (#13437).
//!
//! Why: the owner needs one command surface over an assistant's native task
//! lists, and a test needs the real binary's exit codes.
//! What: [`run`] parses the verb's flags by hand, acts on the assistant's
//! [`TaskStore`] as `--as` (default `user:owner`), and prints text, or with
//! `--json` one JSON object. A refused request is a [`TaskError`] whose
//! [`TaskError::is_refusal`] maps to exit [`super::EXIT_REFUSED`] in
//! `cli::run_to_completion`; a store failure exits 1.
//! Test: `tests/tasks_cli.rs`.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::Result;
use chrono::Utc;
use serde_json::json;

use super::TaskError;
use super::fold::{Task, TaskFold, TaskList};
use super::principal::Principal;
use super::record::{ShareLevel, TaskStatus};
use super::store::{NewList, NewTask, TaskEdit, TaskStore};

/// The one-line usage a refused command line prints after its reason.
pub const TASKS_USAGE_SHORT: &str = "usage: ta tasks lists|list-new|add|show|edit|done|reopen|cancel|share …; `ta tasks --help` prints the details";

/// `ta tasks --help`.
pub const TASKS_USAGE: &str = concat!(
    "Usage (every verb takes --assistant <id> [--as <principal>] [--json]):\n  ",
    env!("TA_BIN_NAME"),
    " tasks lists\n  ",
    env!("TA_BIN_NAME"),
    " tasks list-new --name <name> [--target <principal>] [--source <text>]\n  ",
    env!("TA_BIN_NAME"),
    " tasks add --list <name|id> --title <text> [--description <text>] [--due <date>]\n",
    "            [--assign <principal>] [--idem <key>] [--source <text>]\n  ",
    env!("TA_BIN_NAME"),
    " tasks show --list <name|id> [--state <state>]\n  ",
    env!("TA_BIN_NAME"),
    " tasks edit <task_id> [--title <text>] [--description <text>] [--due <date>]\n",
    "            [--assign <principal>|none] [--state open|in_progress|blocked]\n  ",
    env!("TA_BIN_NAME"),
    " tasks done|reopen|cancel <task_id>\n  ",
    env!("TA_BIN_NAME"),
    " tasks share --list <name|id> --with <principal> [--edit] [--revoke]\n\n\
An assistant's native task lists, kept in <home>/stores/tasks.jsonl.\n\
A principal is user:<id> or assistant:<id>; --as defaults to user:owner.\n\
A list is private to its owner. Its target reads it, unless the owner is an\n\
assistant; a share grants read, or with --edit read and change. An assignee\n\
gets no access. A list you cannot see reads like a list that does not exist.\n\
--idem makes a retried add return the first task. A due date is YYYY-MM-DD\n\
or an RFC 3339 time. A refused request exits 2; a store failure exits 1.\n",
);

/// The verbs `ta tasks` runs.
const VERBS: &[&str] = &[
    "lists", "list-new", "add", "show", "edit", "done", "reopen", "cancel", "share",
];

/// Flags that take one value.
const ONE_VALUE: &[&str] = &[
    "--assistant",
    "--as",
    "--name",
    "--target",
    "--source",
    "--list",
    "--title",
    "--description",
    "--due",
    "--assign",
    "--idem",
    "--state",
    "--with",
];

/// Flags that take none.
const SWITCHES: &[&str] = &["--json", "--edit", "--revoke", "--help", "-h"];

/// One verb's parsed argv.
#[derive(Debug, Default)]
struct Flags {
    values: BTreeMap<String, String>,
    switches: BTreeSet<String>,
    positional: Vec<String>,
}

impl Flags {
    fn one(&self, flag: &str) -> Option<&str> {
        self.values.get(flag).map(String::as_str)
    }

    fn has(&self, flag: &str) -> bool {
        self.switches.contains(flag) || self.values.contains_key(flag)
    }

    fn need(&self, flag: &str, what: &str) -> Result<&str, TaskError> {
        self.one(flag)
            .ok_or_else(|| TaskError::Usage(format!("`{flag} <{what}>` is required")))
    }

    fn principal(&self, flag: &str) -> Result<Option<Principal>, TaskError> {
        self.one(flag).map(Principal::parse).transpose()
    }
}

/// Split argv into flag values, switches and positional words. A value is
/// the next word, taken verbatim; an unknown or repeated flag is refused.
fn scan(words: &[String]) -> Result<Flags, TaskError> {
    let mut flags = Flags::default();
    let mut rest = words;
    while let Some((word, tail)) = rest.split_first() {
        let takes_value = if ONE_VALUE.contains(&word.as_str()) {
            true
        } else if SWITCHES.contains(&word.as_str()) {
            false
        } else if word.starts_with('-') {
            return Err(TaskError::Usage(format!("unknown flag `{word}`")));
        } else {
            flags.positional.push(word.clone());
            rest = tail;
            continue;
        };
        if flags.has(word) {
            return Err(TaskError::Usage(format!("`{word}` given twice")));
        }
        if !takes_value {
            flags.switches.insert(word.clone());
            rest = tail;
            continue;
        }
        let Some((value, after)) = tail.split_first() else {
            return Err(TaskError::Usage(format!("`{word}` needs a value")));
        };
        flags.values.insert(word.clone(), value.clone());
        rest = after;
    }
    Ok(flags)
}

/// `ta tasks …`: run one verb.
///
/// What: no verb, `help`, `--help` or `-h` prints [`TASKS_USAGE`]. Otherwise
/// resolves `--assistant` to an existing home and runs the verb as `--as`.
/// Test: `tests/tasks_cli.rs` — the whole file.
pub async fn run(words: &[String]) -> Result<()> {
    let Some((verb, rest)) = words.split_first() else {
        print!("{TASKS_USAGE}");
        return Ok(());
    };
    if matches!(verb.as_str(), "help" | "--help" | "-h") {
        print!("{TASKS_USAGE}");
        return Ok(());
    }
    let flags = scan(rest)?;
    if flags.has("--help") || flags.has("-h") {
        print!("{TASKS_USAGE}");
        return Ok(());
    }
    Ok(run_verb(verb, &flags).await?)
}

async fn run_verb(verb: &str, flags: &Flags) -> Result<(), TaskError> {
    if !VERBS.contains(&verb) {
        return Err(TaskError::Usage(format!("unknown tasks verb `{verb}`")));
    }
    let id = flags.need("--assistant", "id")?;
    let home = crate::ask::daemon::resolve_home(None, id)
        .map_err(|e| TaskError::UnknownAssistant(e.to_string()))?;
    let store = TaskStore::for_home(&home);
    let who = flags.principal("--as")?.unwrap_or_else(Principal::owner);
    let json = flags.has("--json");
    let now = Utc::now();
    match verb {
        "lists" => {
            no_positional(flags)?;
            print_lists(&store.fold()?, &who, json);
        }
        "list-new" => {
            no_positional(flags)?;
            let new = NewList {
                name: flags.need("--name", "name")?.to_string(),
                owner: who.clone(),
                target: flags.principal("--target")?,
                source: flags.one("--source").map(str::to_string),
            };
            let list = store.create_list(&who, new, now).await?;
            print_list(&list, json, "created list");
        }
        "add" => {
            no_positional(flags)?;
            let new = NewTask {
                list: flags.need("--list", "name|id")?.to_string(),
                title: flags.need("--title", "text")?.to_string(),
                description: flags.one("--description").map(str::to_string),
                due: flags.one("--due").map(str::to_string),
                assignee: flags.principal("--assign")?,
                source: flags.one("--source").map(str::to_string),
                idem: flags.one("--idem").map(str::to_string),
            };
            print_task(&store.add_task(&who, new, now).await?, json, "added");
        }
        "show" => {
            no_positional(flags)?;
            let state = flags.one("--state").map(TaskStatus::parse).transpose()?;
            let fold = store.fold()?;
            let list = fold.resolve_list(&who, flags.need("--list", "name|id")?)?;
            print_show(&fold, list, state, json);
        }
        "edit" => {
            let task = edit(&store, &who, one_task(flags, verb)?, flags).await?;
            print_task(&task, json, "edited");
        }
        "done" | "reopen" | "cancel" => {
            let state = match verb {
                "done" => TaskStatus::Done,
                "reopen" => TaskStatus::Open,
                _ => TaskStatus::Cancelled,
            };
            let task = store
                .set_state(&who, one_task(flags, verb)?, state, now)
                .await?;
            print_task(&task, json, state.as_str());
        }
        "share" => {
            no_positional(flags)?;
            let list = flags.need("--list", "name|id")?;
            let with = Principal::parse(flags.need("--with", "principal")?)?;
            let changed = if flags.has("--revoke") {
                store.unshare(&who, list, with, now).await?
            } else {
                let level = match flags.has("--edit") {
                    true => ShareLevel::Edit,
                    false => ShareLevel::Read,
                };
                store.share(&who, list, with, level, now).await?
            };
            print_list(&changed, json, "shared");
        }
        other => return Err(TaskError::Usage(format!("unknown tasks verb `{other}`"))),
    }
    Ok(())
}

/// `ta tasks edit`: the text fields in one record, then the assignee, then
/// the state, each written only when given.
async fn edit(
    store: &TaskStore,
    who: &Principal,
    id: &str,
    flags: &Flags,
) -> Result<Task, TaskError> {
    let now = Utc::now();
    let text = TaskEdit {
        title: flags.one("--title").map(str::to_string),
        description: flags.one("--description").map(str::to_string),
        due: flags.one("--due").map(str::to_string),
    };
    let state = flags.one("--state").map(TaskStatus::parse).transpose()?;
    let assignee = match flags.one("--assign") {
        None => None,
        Some("none") => Some(None),
        Some(raw) => Some(Some(Principal::parse(raw)?)),
    };
    let has_text = text.title.is_some() || text.description.is_some() || text.due.is_some();
    if !has_text && state.is_none() && assignee.is_none() {
        return Err(TaskError::Usage(
            "`tasks edit` needs --title, --description, --due, --assign or --state".to_string(),
        ));
    }
    let mut task = None;
    if has_text {
        task = Some(store.edit_task(who, id, text, now).await?);
    }
    if let Some(assignee) = assignee {
        task = Some(store.assign(who, id, assignee, now).await?);
    }
    if let Some(state) = state {
        task = Some(store.set_state(who, id, state, now).await?);
    }
    task.ok_or_else(|| TaskError::NoSuchTask(id.to_string()))
}

fn one_task<'a>(flags: &'a Flags, verb: &str) -> Result<&'a str, TaskError> {
    match flags.positional.as_slice() {
        [id] => Ok(id.as_str()),
        _ => Err(TaskError::Usage(format!(
            "`tasks {verb}` takes one <task_id>"
        ))),
    }
}

fn no_positional(flags: &Flags) -> Result<(), TaskError> {
    match flags.positional.first() {
        Some(word) => Err(TaskError::Usage(format!("unexpected word `{word}`"))),
        None => Ok(()),
    }
}

fn or_dash(value: Option<&impl ToString>) -> String {
    value.map_or_else(|| "-".to_string(), ToString::to_string)
}

fn print_lists(fold: &TaskFold, who: &Principal, json: bool) {
    let lists = fold.visible_lists(who);
    if json {
        println!("{}", json!({ "lists": lists }));
    } else if lists.is_empty() {
        eprintln!("no lists you can see");
    } else {
        for list in lists {
            let open = fold
                .tasks_in(&list.id)
                .iter()
                .filter(|t| t.state.is_live())
                .count();
            println!(
                "{}  {}  {open} open  owner {}",
                list.id, list.name, list.owner
            );
        }
    }
}

fn print_list(list: &TaskList, json: bool, what: &str) {
    if json {
        println!("{}", json!(list));
    } else {
        println!("{what}: {}  {}  owner {}", list.id, list.name, list.owner);
    }
}

fn print_task(task: &Task, json: bool, what: &str) {
    if json {
        println!("{}", json!(task));
    } else {
        println!(
            "{what}: {}  {}  {}",
            task.id,
            task.state.as_str(),
            task.title
        );
    }
}

/// `ta tasks show`: the list's ownership and source, then its tasks.
fn print_show(fold: &TaskFold, list: &TaskList, state: Option<TaskStatus>, json: bool) {
    let tasks: Vec<&Task> = fold
        .tasks_in(&list.id)
        .into_iter()
        .filter(|t| state.is_none_or(|s| t.state == s))
        .collect();
    if json {
        println!("{}", json!({ "list": list, "tasks": tasks }));
        return;
    }
    println!("list {}  {}", list.id, list.name);
    println!(
        "owner {}  target {}  creator {}  via assistant:{}  source {}",
        list.owner,
        or_dash(list.target.as_ref()),
        list.creator,
        list.acting_assistant,
        or_dash(list.source.as_ref()),
    );
    let shares: Vec<String> = list
        .shares
        .iter()
        .map(|(who, level)| match level {
            ShareLevel::Read => format!("{who} (read)"),
            ShareLevel::Edit => format!("{who} (edit)"),
        })
        .collect();
    if !shares.is_empty() {
        println!("shared with {}", shares.join(", "));
    }
    for task in tasks {
        println!(
            "{}  {}  {}  due {}  assignee {}  by {}  source {}  rev {}",
            task.id,
            task.state.as_str(),
            task.title,
            or_dash(task.due.as_ref()),
            or_dash(task.assignee.as_ref()),
            task.creator,
            or_dash(task.source.as_ref()),
            task.rev,
        );
    }
}
