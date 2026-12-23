//! `board_feed.py`'s GitHub reads: the GraphQL budget and the paged board query.
//!
//! Why: a factory session works a GitHub Projects v2 board; the dashboard
//! row shows where the board stands. The read must stay cheap: one REST
//! `rate_limit` call (free) per gh account and about one GraphQL point per
//! 100-item page.
//! What: [`GhRunner`] runs one read-only `gh` command under a board's gh
//! config ([`SystemGh`]: `GH_TOKEN`/`GITHUB_TOKEN` removed, `GH_CONFIG_DIR`
//! `~/.config/<gh_config>`, a 60 s bound). [`graphql_remaining`] and
//! [`fetch_items`] parse the replies as the script does; a failure the
//! script turns into a logged `RuntimeError` is [`Fail::Runtime`], an
//! exception it lets escape is [`Fail::Raise`].
//! Test: `board_matches_python_goldens` (tests/views_parity.rs) and the
//! `board_feed` replay recordings (tests/replay_feeds.rs).
// #12299: W4b slice 5, board_feed.py.

use std::path::PathBuf;
use std::time::Duration;

use super::ViewsError;
use crate::architect_config::RigBoard;
use crate::pyjson_load::{PyInt, PyValue};
use crate::pyval::{get, py_str, truthy, type_name};

/// `GH_TIMEOUT`: seconds one `gh` call may take.
const GH_TIMEOUT: u64 = 60;
/// `PAGE`: items per GraphQL page (the connection maximum).
const PAGE: u32 = 100;
/// `MAX_PAGES`: a runaway cursor stops here (5,000 items).
const MAX_PAGES: usize = 50;
/// `ITEMS_QUERY` before `%s` (the owner kind) and `%d` (the page size).
const QUERY_HEAD: &str = "query($login: String!, $number: Int!, $after: String) {\n  rateLimit { cost remaining }\n  owner: ";
const QUERY_MID: &str = "(login: $login) { projectV2(number: $number) { items(first: ";
const QUERY_TAIL: &str = ", after: $after) {\n    totalCount pageInfo { hasNextPage endCursor }\n    nodes { id\n      status: fieldValueByName(name: \"Status\") { ... on ProjectV2ItemFieldSingleSelectValue { name } }\n      content { ... on Issue { number title } ... on PullRequest { number title } ... on DraftIssue { title } } } } } }\n}";

/// What one `gh` call printed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GhReply {
    /// The exit status.
    pub code: i32,
    /// Standard output.
    pub stdout: String,
    /// Standard error.
    pub stderr: String,
}

/// How a board read failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fail {
    /// The script's `RuntimeError`: logged, the board keeps its old data.
    Runtime(String),
    /// An exception the script lets escape.
    Raise(ViewsError),
}

/// Runs one `gh` command for a board's gh config.
pub trait GhRunner {
    /// Why: tests and replays answer `gh` without the network.
    /// What: runs `argv` with the board's gh config; `Err` holds the
    /// `"<Class>: <message>"` text of a spawn failure or a timeout.
    /// Test: `board_matches_python_goldens`.
    ///
    /// # Errors
    /// [`Fail::Runtime`] for a spawn failure or a timeout; [`Fail::Raise`]
    /// for output that is not UTF-8.
    fn run(&self, argv: &[String], gh_config: &str) -> Result<GhReply, Fail>;
}

/// The real `gh`, with the board's own gh config and no token variables.
#[derive(Debug, Clone)]
pub struct SystemGh {
    /// `$HOME`, where `.config/<gh_config>` lives.
    pub home: PathBuf,
}

impl GhRunner for SystemGh {
    fn run(&self, argv: &[String], gh_config: &str) -> Result<GhReply, Fail> {
        let (prog, args) = argv
            .split_first()
            .ok_or_else(|| Fail::Runtime("empty argv".into()))?;
        let mut cmd = std::process::Command::new(prog);
        cmd.args(args)
            .env_remove("GH_TOKEN")
            .env_remove("GITHUB_TOKEN")
            .env("GH_CONFIG_DIR", self.home.join(".config").join(gh_config));
        match crate::process::run_bounded(cmd, Duration::from_secs(GH_TIMEOUT)) {
            Ok(done) => {
                let text = |b: Vec<u8>| {
                    String::from_utf8(b).map_err(|e| {
                        let bytes = e.as_bytes().to_vec();
                        let msg = crate::pyjson_file::decode_error(&bytes, &e.utf8_error());
                        Fail::Raise(ViewsError::new("UnicodeDecodeError", msg))
                    })
                };
                Ok(GhReply {
                    code: done.status.code().unwrap_or(-1),
                    stdout: crate::writers::universal_newlines(text(done.stdout)?),
                    stderr: crate::writers::universal_newlines(text(done.stderr)?),
                })
            }
            Err(crate::process::RunFailure::Timeout) => {
                let list = PyValue::List(argv.iter().map(|a| PyValue::Str(a.clone())).collect());
                Err(Fail::Runtime(format!(
                    "TimeoutExpired: Command '{}' timed out after {GH_TIMEOUT} seconds",
                    crate::pyval::repr(&list)
                )))
            }
            Err(crate::process::RunFailure::Spawn(e) | crate::process::RunFailure::Wait(e)) => {
                Err(Fail::Runtime(format!(
                    "{}: {}",
                    crate::writers::os_class(&e),
                    crate::writers::errno_text(&e, prog)
                )))
            }
        }
    }
}

/// `_gh_json(cmd, cfg, runner)`: the parsed JSON a `gh` call printed.
fn gh_json(argv: &[String], cfg: &str, gh: &dyn GhRunner) -> Result<PyValue, Fail> {
    let p = gh.run(argv, cfg)?;
    if p.code != 0 {
        let err = crate::pystr::strip(&p.stderr);
        let line = crate::pystr::splitlines(err)
            .first()
            .map_or_else(|| format!("gh exit {}", p.code), |l| (*l).to_owned());
        return Err(Fail::Runtime(line.chars().take(200).collect()));
    }
    crate::pyjson_load::loads(&p.stdout)
        .map_err(|e| Fail::Runtime(format!("bad JSON: {}", e.py_str())))
}

/// `int(v)` with Python's errors.
pub(crate) fn py_int(v: &PyValue) -> Result<i64, ViewsError> {
    let bad = |c: &str, m: String| ViewsError::new(c, m);
    match v {
        PyValue::Bool(b) => Ok(i64::from(*b)),
        PyValue::Int(PyInt::Small(n)) => Ok(*n),
        PyValue::Int(PyInt::Big(s)) => Ok(if s.starts_with('-') {
            i64::MIN
        } else {
            i64::MAX
        }),
        PyValue::Float(f) if f.is_nan() => Err(bad(
            "ValueError",
            "cannot convert float NaN to integer".into(),
        )),
        PyValue::Float(f) if f.is_infinite() => Err(bad(
            "OverflowError",
            "cannot convert float infinity to integer".into(),
        )),
        PyValue::Float(f) => Ok(f.trunc() as i64),
        PyValue::Str(s) => crate::hooks::py::py_int_text(s).map_err(|e| bad(&e.kind, e.msg)),
        other => Err(bad(
            "TypeError",
            format!(
                "int() argument must be a string, a bytes-like object or a real number, not '{}'",
                type_name(other)
            ),
        )),
    }
}

/// `d[k1][k2]...` through dicts only; `None` where Python raises `KeyError`
/// or `TypeError`.
fn path<'a>(d: &'a PyValue, keys: &[&str]) -> Option<&'a PyValue> {
    keys.iter().try_fold(d, |v, k| match v {
        PyValue::Dict(_) => get(v, k),
        _ => None,
    })
}

/// `graphql_remaining(board)`: GraphQL points left for the board's account,
/// from REST `gh api rate_limit`.
///
/// # Errors
/// [`Fail::Runtime`] for a gh failure or no number; [`Fail::Raise`] for an
/// infinite one.
pub fn graphql_remaining(board: &RigBoard, gh: &dyn GhRunner) -> Result<i64, Fail> {
    let argv: Vec<String> = ["gh", "api", "rate_limit"]
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
    let d = gh_json(&argv, &board.gh_config, gh)?;
    let missing = || Fail::Runtime("no graphql remaining in rate_limit output".into());
    let v = path(&d, &["resources", "graphql", "remaining"]).ok_or_else(missing)?;
    match py_int(v) {
        Ok(n) => Ok(n),
        Err(e) if e.class == "OverflowError" => Err(Fail::Raise(e)),
        Err(_) => Err(missing()),
    }
}

/// `items_query(board)`: `ITEMS_QUERY % (kind, PAGE)`.
pub fn items_query(board: &RigBoard) -> String {
    format!("{QUERY_HEAD}{}{QUERY_MID}{PAGE}{QUERY_TAIL}", board.kind)
}

/// `v.get(key)` with `AttributeError` for a non-dict.
fn attr<'a>(v: &'a PyValue, key: &str) -> Result<Option<&'a PyValue>, Fail> {
    super::get_attr(v, key).map_err(Fail::Raise)
}

/// The items one page lists, shaped like `gh project item-list`'s.
fn page_items(nodes: &PyValue, items: &mut Vec<PyValue>) -> Result<(), Fail> {
    let nodes = match nodes {
        PyValue::List(l) => l.as_slice(),
        PyValue::Dict(_) | PyValue::Str(_) => &[],
        other => {
            return Err(Fail::Raise(ViewsError::new(
                "TypeError",
                format!("'{}' object is not iterable", type_name(other)),
            )));
        }
    };
    let empty = PyValue::Dict(Vec::new());
    for n in nodes.iter().filter(|n| matches!(n, PyValue::Dict(_))) {
        let st = get(n, "status")
            .filter(|s| matches!(s, PyValue::Dict(_)))
            .unwrap_or(&empty);
        let c = get(n, "content")
            .filter(|s| matches!(s, PyValue::Dict(_)))
            .unwrap_or(&empty);
        let or_null = |v: Option<&PyValue>| v.cloned().unwrap_or(PyValue::Null);
        items.push(super::dict(vec![
            ("id", or_null(get(n, "id"))),
            ("status", or_null(get(st, "name"))),
            ("title", or_null(get(c, "title"))),
            ("content", c.clone()),
        ]));
    }
    Ok(())
}

/// `fetch_items(board, runner, floor)`: every item of the board, paged.
/// `last_cost` is set to the points spent so far after each page, as the
/// script sets `fetch_items.last_cost`.
///
/// # Errors
/// [`Fail::Runtime`] for a gh failure, a bad shape, the budget under
/// `floor` mid-board or the page cap; [`Fail::Raise`] for what the script
/// lets escape.
pub(crate) fn fetch_items(
    board: &RigBoard,
    gh: &dyn GhRunner,
    floor: i64,
    last_cost: &mut i64,
) -> Result<Vec<PyValue>, Fail> {
    let mut items = Vec::new();
    let mut after: Option<String> = None;
    let mut cost: i64 = 0;
    *last_cost = 0;
    for _ in 0..MAX_PAGES {
        let mut argv: Vec<String> = vec![
            "gh".into(),
            "api".into(),
            "graphql".into(),
            "-f".into(),
            format!("query={}", items_query(board)),
            "-f".into(),
            format!("login={}", board.owner),
            "-F".into(),
            format!("number={}", board.number),
        ];
        if let Some(a) = &after {
            argv.extend(["-f".to_owned(), format!("after={a}")]);
        }
        let d = gh_json(&argv, &board.gh_config, gh)?;
        if !matches!(d, PyValue::Dict(_)) {
            return Err(Fail::Runtime("bad JSON: not an object".into()));
        }
        if let Some(e) = get(&d, "errors").filter(|e| truthy(e)) {
            let s: String = py_str(e).chars().take(160).collect();
            return Err(Fail::Runtime(format!("GraphQL: {s}")));
        }
        let shape = || Fail::Runtime("no project items in GraphQL output".into());
        let rl = path(&d, &["data", "rateLimit"]).ok_or_else(shape)?;
        let conn = path(&d, &["data", "owner", "projectV2", "items"]).ok_or_else(shape)?;
        let nodes = path(conn, &["nodes"]).ok_or_else(shape)?;
        let info = path(conn, &["pageInfo"]).ok_or_else(shape)?;
        let c = attr(rl, "cost")?
            .filter(|v| truthy(v))
            .cloned()
            .unwrap_or(super::int(0));
        cost = cost.saturating_add(py_int(&c).map_err(Fail::Raise)?);
        *last_cost = cost;
        page_items(nodes, &mut items)?;
        if !attr(info, "hasNextPage")?.is_some_and(truthy) {
            return Ok(items);
        }
        let rem = attr(rl, "remaining")?;
        let r = rem.filter(|v| truthy(v)).cloned().unwrap_or(super::int(0));
        if py_int(&r).map_err(Fail::Raise)? < floor {
            let shown = rem.map_or_else(|| "None".to_owned(), py_str);
            return Err(Fail::Runtime(format!(
                "GraphQL remaining {shown} < {floor} mid-board"
            )));
        }
        after = attr(info, "endCursor")?.filter(|v| truthy(v)).map(py_str);
    }
    Err(Fail::Runtime(format!("more than {MAX_PAGES} pages")))
}
