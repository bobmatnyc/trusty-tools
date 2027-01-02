//! `ta plan add|edit|list|pause|resume|delete` (#12835).
//!
//! Why: the owner and the console (#12865, through a `ta` subprocess) need
//! one command surface for plans with a stable `--json` contract.
//! What: [`run`] parses the verb's flags by hand, runs it against the
//! assistant's [`PlanStore`], and prints one line of text, or with `--json`
//! one JSON object: the plan's view for add/pause/resume/delete,
//! `{"plans": [...]}` for list. A refused request is a [`PlanError`] whose
//! [`PlanError::is_refusal`] maps to exit [`super::EXIT_REFUSED`] in
//! `cli::run_to_completion`.
//! Test: `tests/plan_cli.rs`; `super::tests::cli_tests`.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::Result;
use chrono::{SecondsFormat, Utc};
use serde::Serialize;

use super::PlanError;
use super::check_cli::{self, check_words};
use super::rule::{
    Rule, parse_clock, parse_every, parse_month_day, parse_once, parse_weekday, parse_zone,
    resolve_zone,
};
use super::store::{NewPlan, Plan, PlanState, PlanStore};
use crate::assistants::AssistantHome;

/// The one-line usage a refused command line prints after its reason.
pub const PLAN_USAGE_SHORT: &str = "usage: ta plan add|edit|list|pause|resume|delete|tick|run|install-agent …; `ta plan --help` prints the details";

/// `ta plan --help`.
pub const PLAN_USAGE: &str = concat!(
    "Usage:\n  ",
    env!("TA_BIN_NAME"),
    " plan add --assistant <id> --instruction <text> [--title <text>] <rule> [--tz <IANA>]\n",
    "           [--monitor] [--origin-thread <id>] [--json]\n  ",
    env!("TA_BIN_NAME"),
    " plan add … --check email --account <profile> [--select <label,…>] [<rule>]\n  ",
    env!("TA_BIN_NAME"),
    " plan add … --check slack [--exclude <channel id,…>] [<rule>]\n  ",
    env!("TA_BIN_NAME"),
    " plan edit <plan_id> [<rule>] [--select <label,…>] [--exclude <id,…>] [--json]\n  ",
    env!("TA_BIN_NAME"),
    " plan list [--assistant <id>] [--json]\n  ",
    env!("TA_BIN_NAME"),
    " plan pause|resume|delete <plan_id> [--json]\n  ",
    env!("TA_BIN_NAME"),
    " plan tick [--json]             Post every due plan once, then exit\n  ",
    env!("TA_BIN_NAME"),
    " plan run                       Tick until SIGTERM; wakes at the next run\n  ",
    env!("TA_BIN_NAME"),
    " plan install-agent [--data-dir <dir>] [--dry-run] [--load [--restart]]\n                                 Write the macOS launchd agent for `plan run`\n\n\
Schedule an instruction for an assistant. Exactly one rule:\n  \
--once YYYY-MM-DDTHH:MM   One run at that local time\n  \
--every <N>m | <N>h       Every N minutes or hours, counted from creation\n  \
--hourly                  At :00 of every local hour\n  \
--daily HH:MM             Every day\n  \
--weekly <weekday> HH:MM  mon..sun or the full name, any case\n  \
--monthly <day> HH:MM     Day 1..31; past the month's end runs on its last day\n\n\
Times are local to --tz, else the user profile's timezone; with neither the\n\
plan is refused. A time skipped by a DST change runs at the end of the gap;\n\
a repeated time runs at its first occurrence. --title defaults to the\n\
instruction's first line. With --json each verb prints one JSON object.\n\
After downtime a recurring plan runs once for the whole gap and counts the\n\
slots it stood in for as misses; with --monitor the gap is skipped instead.\n\
A --once plan more than 24 h overdue is marked missed and not run.\n\
Resumed within 24 h of its time, a --once plan runs at the next tick, at the latest within 24 h of the resume; later than that it is missed.\n\
--origin-thread records the chat thread that asked for the plan: 1 to 64 of\n\
A-Z a-z 0-9 _ -. `plan list --json` shows it as origin_thread.\n\
A repeat of an active plan returns that plan. When only a paused plan is the\n\
same, the add is refused and names it. The same means title, instruction, rule,\n\
zone, --monitor, --origin-thread and check.\n\
--check email looks for new messages first and runs the instruction only when\n\
there are some, in a turn that has no tools. --account is the one connector\n\
profile it reads: the assistant's main account, or without one an account from\n\
its config.toml list that is no other assistant's main account. All mail checks of\n\
an assistant read the same account. --select names labels, INBOX when absent.\n\
--check slack looks for new top-level messages in every channel its Slack\n\
connection has joined, never in direct or group messages; replies in threads\n\
are not read. --exclude names channels to leave out; an empty value takes all\n\
exclusions back. Only the one assistant whose config.toml has [slack_check]\n\
enabled = true and lists slack-mcp may have it. A new channel counts from the\n\
first look that reads the complete channel list and records it; older messages\n\
are not reported. If that look stops or fails before the record, or a channel is\n\
excluded and taken back while a check runs, messages up to the next look can be\n\
missed.\n\
The rule may be left out: every 15 minutes; 5 minutes is the shortest. Messages\n\
from before the plan was added, mailing lists and promotions are not reported.\n\
A failed check is tried again at the next run. `plan edit` changes the rule, the labels or the exclusions\n\
and keeps the id; a plan with a new rule runs next at that rule's first time from now.\n\
A refused request (bad rule, zone or flag, unknown assistant or plan) exits 2.\n\
A due plan posts one thread turn (origin task, key plan_<id>@<slot>) to its\n\
assistant. install-agent writes the plist with the data dir and\n\
TA_ASSISTANTS_DIR of the live ask agents (--data-dir must match them).\n\
It keeps other environment variables already in the file and names them.\n\
With --load it also loads the job: bootstrap when not loaded, nothing when\n\
loaded from the same plist, bootout then bootstrap when the plist changed\n\
or --restart is given (the install replaced ta);\n\
--dry-run --load prints those launchctl steps and runs none.\n",
);

/// Flags that take one value.
const ONE_VALUE: &[&str] = &[
    "--assistant",
    "--instruction",
    "--title",
    "--once",
    "--every",
    "--daily",
    "--tz",
    "--data-dir",
    "--origin-thread",
    // #12800: the check of a plan.
    "--check",
    "--account",
    "--select",
    "--exclude",
];

/// Flags that take two values.
const TWO_VALUES: &[&str] = &["--weekly", "--monthly"];

/// Flags that take none.
const SWITCHES: &[&str] = &[
    "--json",
    "--hourly",
    "--help",
    "-h",
    "--dry-run",
    "--monitor",
    // #13141: install-agent loads the plist it wrote; --restart restarts a
    // loaded job even when its load stamp matches.
    "--load",
    "--restart",
];

/// The rule flags; exactly one is required on `add`.
pub(crate) const RULE_FLAGS: &[&str] = &[
    "--once",
    "--every",
    "--hourly",
    "--daily",
    "--weekly",
    "--monthly",
];

/// One verb's parsed argv.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Flags {
    pub(crate) values: BTreeMap<String, Vec<String>>,
    pub(crate) switches: BTreeSet<String>,
    pub(crate) positional: Vec<String>,
}

impl Flags {
    pub(crate) fn one(&self, flag: &str) -> Option<&str> {
        self.values
            .get(flag)
            .and_then(|v| v.first())
            .map(String::as_str)
    }

    pub(crate) fn has(&self, flag: &str) -> bool {
        self.switches.contains(flag) || self.values.contains_key(flag)
    }
}

/// Split a verb's argv into flag values, switches and positional words.
///
/// What: a flag's values are the next one or two words, taken verbatim (an
/// instruction may start with `--`). An unknown flag, a repeated flag or a
/// missing value is [`PlanError::Usage`].
/// Test: `super::tests::cli_tests::flags_take_their_values_verbatim`.
pub(crate) fn scan(words: &[String]) -> Result<Flags, PlanError> {
    let mut flags = Flags::default();
    let mut rest = words;
    while let Some((word, tail)) = rest.split_first() {
        let arity = if ONE_VALUE.contains(&word.as_str()) {
            1
        } else if TWO_VALUES.contains(&word.as_str()) {
            2
        } else if SWITCHES.contains(&word.as_str()) {
            0
        } else if word.starts_with('-') {
            return Err(PlanError::Usage(format!("unknown flag `{word}`")));
        } else {
            flags.positional.push(word.clone());
            rest = tail;
            continue;
        };
        if flags.has(word) {
            return Err(PlanError::Usage(format!("`{word}` given twice")));
        }
        if tail.len() < arity {
            return Err(PlanError::Usage(format!("`{word}` needs {arity} value(s)")));
        }
        if arity == 0 {
            flags.switches.insert(word.clone());
        } else {
            flags.values.insert(word.clone(), tail[..arity].to_vec());
        }
        rest = &tail[arity..];
    }
    Ok(flags)
}

/// The one rule the flags name.
/// Test: `super::tests::cli_tests::exactly_one_rule_is_required`.
pub(crate) fn rule_from(flags: &Flags) -> Result<Rule, PlanError> {
    let given: Vec<&str> = RULE_FLAGS
        .iter()
        .copied()
        .filter(|f| flags.has(f))
        .collect();
    let [flag] = given.as_slice() else {
        return Err(PlanError::Usage(format!(
            "give exactly one rule of {}; got {}",
            RULE_FLAGS.join(", "),
            given.len()
        )));
    };
    let pair = |f: &str| -> (String, String) {
        let v = flags.values.get(f).cloned().unwrap_or_default();
        (
            v.first().cloned().unwrap_or_default(),
            v.get(1).cloned().unwrap_or_default(),
        )
    };
    Ok(match *flag {
        "--once" => Rule::Once {
            at: parse_once(flags.one(flag).unwrap_or_default())?,
        },
        "--every" => Rule::Every {
            secs: parse_every(flags.one(flag).unwrap_or_default())?,
        },
        "--hourly" => Rule::Hourly,
        "--daily" => Rule::Daily {
            at: parse_clock(flags.one(flag).unwrap_or_default())?,
        },
        "--weekly" => {
            let (day, at) = pair(flag);
            Rule::Weekly {
                weekday: parse_weekday(&day)?,
                at: parse_clock(&at)?,
            }
        }
        _ => {
            let (day, at) = pair(flag);
            Rule::Monthly {
                day: parse_month_day(&day)?,
                at: parse_clock(&at)?,
            }
        }
    })
}

/// The checked `--origin-thread` value, `None` when the flag is absent.
///
/// Why: #13112 — ta-chat shows a plan's results in the thread whose card made
/// it, so the id is stored and compared later; a bounded id keeps arbitrary
/// text out of the store.
/// What: 1 to 64 of `[A-Za-z0-9_-]`; anything else is [`PlanError::Usage`].
/// Test: `super::tests::cli_tests::origin_thread_must_be_a_short_safe_id`.
pub(crate) fn origin_thread_from(flags: &Flags) -> Result<Option<String>, PlanError> {
    let Some(raw) = flags.one("--origin-thread") else {
        return Ok(None);
    };
    let safe = (1..=64).contains(&raw.len())
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    if !safe {
        return Err(PlanError::Usage(
            "`--origin-thread` takes 1 to 64 of A-Z a-z 0-9 _ -".to_string(),
        ));
    }
    Ok(Some(raw.to_string()))
}

/// A plan as `--json` and the console see it: the folded plan plus its
/// cadence text and its next run in local time.
/// Test: `add_list_pause_resume_delete_print_one_json_object_each` (`tests/plan_cli.rs`).
#[derive(Debug, Serialize)]
pub struct PlanView<'a> {
    #[serde(flatten)]
    pub plan: &'a Plan,
    pub cadence: String,
    pub next_run_local: Option<String>,
}

impl<'a> PlanView<'a> {
    /// The view of `plan`; an unparseable zone leaves `next_run_local` unset.
    pub fn of(plan: &'a Plan) -> Self {
        let next_run_local = parse_zone(&plan.tz).ok().and_then(|tz| {
            plan.next_run.map(|t| {
                t.with_timezone(&tz)
                    .to_rfc3339_opts(SecondsFormat::Secs, false)
            })
        });
        Self {
            plan,
            cadence: match plan.monitor {
                true => format!("{} (monitor)", plan.rule.cadence()),
                false => plan.rule.cadence(),
            },
            next_run_local,
        }
    }

    /// One text line: id, assistant, state, next run, cadence, zone, title.
    /// #12800: a plan with a check adds its account and last result.
    pub(crate) fn line(&self) -> String {
        let state = serde_json::to_value(self.plan.state)
            .ok()
            .and_then(|v| v.as_str().map(str::to_string))
            .unwrap_or_default();
        format!(
            "{}  {}  {}  next {}  {}  {}  {}{}",
            self.plan.id,
            self.plan.assistant,
            state,
            self.next_run_local.as_deref().unwrap_or("-"),
            self.cadence,
            self.plan.tz,
            self.plan.title,
            check_words(self.plan)
        )
    }
}

/// `ta plan …`: run one verb.
///
/// Why: the entry `cli::run` calls for `plan`.
/// What: no verb, `help`, `--help` or `-h` prints [`PLAN_USAGE`]; so does a
/// verb with `--help`. Otherwise runs the verb and prints its result.
/// Test: `tests/plan_cli.rs` — the whole file.
pub async fn run(words: &[String]) -> Result<()> {
    let Some((verb, rest)) = words.split_first() else {
        print!("{PLAN_USAGE}");
        return Ok(());
    };
    if matches!(verb.as_str(), "help" | "--help" | "-h") {
        print!("{PLAN_USAGE}");
        return Ok(());
    }
    let flags = scan(rest)?;
    if flags.has("--help") || flags.has("-h") {
        print!("{PLAN_USAGE}");
        return Ok(());
    }
    let json = flags.has("--json");
    match verb.as_str() {
        "add" => print_one(&add(&flags).await?, json, "added"),
        // #12800: change a plan in place.
        "edit" => print_one(&check_cli::edit(&flags).await?, json, "edited"),
        "list" => list(&flags, json).await?,
        "pause" | "resume" | "delete" => {
            let plan = change(verb, &flags).await?;
            // #14119: a `once` plan past its grace is missed, not resumed.
            let what = match (verb.as_str(), plan.state) {
                ("resume", PlanState::Missed) => {
                    "not resumed, its run time passed more than 24 h ago; recorded as missed"
                        .to_string()
                }
                _ => format!("{verb}d"),
            };
            print_one(&plan, json, &what)
        }
        // #12836: the runner verbs.
        "tick" => super::cli_run::tick(&flags, json).await?,
        "run" => super::cli_run::run(&flags).await?,
        "install-agent" => super::cli_run::install_agent_unit(&flags, super::agent::Unit::Plan)?,
        other => return Err(PlanError::Usage(format!("unknown plan verb `{other}`")).into()),
    }
    Ok(())
}

/// Print one plan as JSON or as `<what> <line>`.
fn print_one(plan: &Plan, json: bool, what: &str) {
    let view = PlanView::of(plan);
    if json {
        println!("{}", serde_json::json!(view));
    } else {
        println!("{what}: {}", view.line());
    }
}

/// The home of `--assistant`, which must exist.
fn assistant_home(id: &str) -> Result<AssistantHome, PlanError> {
    crate::ask::daemon::resolve_home(None, id)
        .map_err(|e| PlanError::UnknownAssistant(e.to_string()))
}

/// `ta plan add`.
async fn add(flags: &Flags) -> Result<Plan, PlanError> {
    no_positional(flags)?;
    let assistant = flags
        .one("--assistant")
        .ok_or_else(|| PlanError::Usage("`--assistant <id>` is required".to_string()))?;
    let instruction = flags
        .one("--instruction")
        .map(str::trim)
        .ok_or_else(|| PlanError::Usage("`--instruction <text>` is required".to_string()))?;
    if instruction.is_empty() {
        return Err(PlanError::EmptyInstruction);
    }
    // #12800: a check may leave the rule out.
    let check = check_cli::check_from(flags)?;
    let rule = check_cli::rule_or_default(flags, check.as_ref())?;
    let origin_thread = origin_thread_from(flags)?;
    // #12837: a monitor is a recurring check; a `once` has no gap to skip.
    let monitor = flags.has("--monitor");
    if monitor && matches!(rule, Rule::Once { .. }) {
        return Err(PlanError::InvalidRule(
            "--monitor applies to a recurring rule, not --once".to_string(),
        ));
    }
    let profile = crate::identity::user_profile::UserProfile::load().and_then(|p| p.timezone);
    let tz = resolve_zone(flags.one("--tz"), profile.as_deref())?;
    let title = match flags.one("--title").map(str::trim) {
        Some(t) if !t.is_empty() => t.to_string(),
        _ => instruction
            .lines()
            .next()
            .unwrap_or_default()
            .trim()
            .to_string(),
    };
    let home = assistant_home(assistant)?;
    let new = NewPlan {
        assistant: home.id().to_string(),
        title,
        instruction: instruction.to_string(),
        rule,
        tz,
        monitor,
        origin_thread,
    };
    let store = PlanStore::for_home(&home);
    match check {
        Some(check) => {
            check_cli::account_allowed(&home, &check)?;
            store.add_check(new, check, Utc::now()).await
        }
        None => store.add(new, Utc::now()).await,
    }
}

/// `ta plan list`: every live plan, by next run (none last), then id.
async fn list(flags: &Flags, json: bool) -> Result<(), PlanError> {
    no_positional(flags)?;
    let homes = match flags.one("--assistant") {
        Some(id) => vec![assistant_home(id)?],
        None => all_homes()?,
    };
    let mut plans = Vec::new();
    for home in &homes {
        plans.extend(PlanStore::for_home(home).fold().await?.live().cloned());
    }
    plans.sort_by(|a, b| {
        (a.next_run.is_none(), a.next_run, &a.id).cmp(&(b.next_run.is_none(), b.next_run, &b.id))
    });
    let views: Vec<PlanView<'_>> = plans.iter().map(PlanView::of).collect();
    if json {
        println!("{}", serde_json::json!({ "plans": views }));
    } else if views.is_empty() {
        eprintln!("no plans");
    } else {
        for view in &views {
            println!("{}", view.line());
        }
    }
    Ok(())
}

/// `ta plan pause|resume|delete <plan_id>`: find the plan's store among the
/// instance homes, then change it there.
async fn change(verb: &str, flags: &Flags) -> Result<Plan, PlanError> {
    let [id] = flags.positional.as_slice() else {
        return Err(PlanError::Usage(format!(
            "`plan {verb}` takes one <plan_id>"
        )));
    };
    let store = store_of(id).await?;
    let now = Utc::now();
    match verb {
        "pause" => store.pause(id, now).await,
        "resume" => store.resume(id, now).await,
        _ => store.delete(id, now).await,
    }
}

/// The store holding live plan `id`, among the instance homes.
pub(crate) async fn store_of(id: &str) -> Result<PlanStore, PlanError> {
    for home in all_homes()? {
        let candidate = PlanStore::for_home(&home);
        if candidate.fold().await?.get(id).is_some() {
            return Ok(candidate);
        }
    }
    Err(PlanError::UnknownPlan(id.to_string()))
}

/// The assistants root.
pub(crate) fn root() -> Result<std::path::PathBuf, PlanError> {
    crate::assistants::assistants_root().map_err(|e| PlanError::Homes(e.to_string()))
}

/// Every instance home under the assistants root.
fn all_homes() -> Result<Vec<AssistantHome>, PlanError> {
    super::tick::homes_under(&root()?)
}

pub(crate) fn no_positional(flags: &Flags) -> Result<(), PlanError> {
    match flags.positional.first() {
        Some(word) => Err(PlanError::Usage(format!("unexpected word `{word}`"))),
        None => Ok(()),
    }
}
