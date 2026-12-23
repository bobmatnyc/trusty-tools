//! The `ilio` verbs of `trusty-architect-il`.
//!
//! Why: `ilio.py` is what a session calls each turn (`apply`) and each resume
//! (`table`); the verbs, stdin, stdout, stderr and exit codes are kept so a caller
//! swaps the program name only.
//! What: [`run_ilio`] runs `table`, `parse`, `check`, `expand`, `relay`, `apply`
//! and `collapse` against `$ILIO_PROJECT` (the ledger project directory) and
//! `$ILIO_DIR` (R library, `epoch.json`). `check` and `apply` exit 1 with
//! every `IL-REJECT ...` line on stdout for a grammar, planning or dry-run refusal,
//! and log one `reject` metrics row per line (#12294, #13005); a write the ledger
//! refuses past the dry run exits 2 as `ilio: <msg>`. `record`
//! is not ported. `apply` writes the ledger (see `apply.rs`), then closes each `ar-T`
//! task it closed on the dashboard, bounded (#12294, `close_from_env`). #12502: an
//! accepted `check` or `apply` prints its `IL-WARN LONG` lines on stderr.
//! Test: `tests/il_ilio.rs`.

use super::apply::apply_block;
use super::collapse::collapse;
use super::dry::check_all;
use super::warn::{log_rejects, log_warnings, warn_all};
use super::{Lib, expand, fit_rows, parse_block, relay_text, table_rows};
use crate::il::args::Spec;
use crate::il::cli::{Cx, parse_args};
use crate::il::error::{IlError, IlResult, invalid};
use crate::il::json::Json;
use crate::il::store::{Where, load_state};
use std::path::PathBuf;

/// Runs one `ilio` verb; returns its exit code.
pub fn run_ilio(cx: &mut Cx, rest: &[String]) -> IlResult<i32> {
    let Some((verb, args)) = rest.split_first() else {
        return invalid("a verb is required (table, parse, check, expand, relay, apply, collapse)");
    };
    let ilio_dir = cx.env.get("ILIO_DIR").map(PathBuf::from);
    let lib = Lib::load(ilio_dir.as_deref());
    if verb == "relay" {
        let p = parse_args(args, &Spec::default())?;
        let Some(reference) = p.pos.first() else {
            return invalid("the following arguments are required: ref");
        };
        let slots: Vec<(String, String)> = p.pos[1..]
            .iter()
            .filter_map(|s| s.split_once('='))
            .map(|(k, v)| (k.to_owned(), v.to_owned()))
            .collect();
        return Ok(match relay_text(reference, &slots, &lib) {
            Some(t) if !t.is_empty() => {
                cx.out.println(&t);
                0
            }
            Some(t) => {
                cx.out.eprintln(&t);
                0
            }
            None => {
                cx.out.eprintln(&format!("unknown R reference {reference}"));
                1
            }
        });
    }
    let Some(project) = cx.env.get("ILIO_PROJECT") else {
        return invalid("ILIO_PROJECT is not set (the ledger project directory)");
    };
    let w = Where {
        project: PathBuf::from(project),
        env_session: cx.env.get("DATG_SESSION").map(str::to_owned),
        tmux_pane: cx.env.get("TMUX_PANE").map(str::to_owned),
        state_dir: cx.env.get("DATG_STATE_DIR").map(PathBuf::from),
        ..Where::default()
    };
    let ledger = cx.ledger(&w)?;
    if verb == "collapse" {
        let p = parse_args(
            args,
            &Spec {
                values: &[],
                flags: &["dry-run"],
                repeat: &[],
            },
        )?;
        let (ok, msg) = collapse(&ledger, &cx.ctx(), ilio_dir.as_deref(), p.flag("dry-run"))?;
        cx.out.println(&msg);
        return Ok(i32::from(!ok));
    }
    let st = load_state(&ledger.paths)?;
    match verb.as_str() {
        "table" => {
            let p = parse_args(
                args,
                &Spec {
                    values: &["max-tokens"],
                    flags: &[],
                    repeat: &[],
                },
            )?;
            let max = p
                .int("max-tokens")
                .map_err(IlError::Invalid)?
                .unwrap_or(3000);
            let budget = usize::try_from(max.saturating_mul(4)).unwrap_or(0);
            cx.out
                .println(&fit_rows(&table_rows(&st, &lib), budget).join("\n"));
            Ok(0)
        }
        "parse" | "check" | "expand" | "apply" => {
            let p = parse_args(
                args,
                &Spec {
                    values: &[],
                    flags: &["no-dashboard"],
                    repeat: &[],
                },
            )?;
            let text = (cx.stdin)();
            stdin_verb(cx, verb, &text, &st, &lib, &ledger, p.flag("no-dashboard"))
        }
        "record" => {
            invalid("record is not ported to trusty-architect-il; keep calling ilio.py record")
        }
        other => invalid(format!("argument verb: invalid choice: {other:?}")),
    }
}

fn stdin_verb(
    cx: &mut Cx,
    verb: &str,
    text: &str,
    st: &Json,
    lib: &Lib,
    ledger: &crate::il::Ledger,
    no_dash: bool,
) -> IlResult<i32> {
    match verb {
        "parse" => {
            let Some(rows) = parse_block(text) else {
                cx.out.eprintln("no il block");
                return Ok(1);
            };
            let doc = Json::Arr(
                rows.iter()
                    .map(|(k, v)| Json::Arr(vec![k.as_str().into(), v.as_str().into()]))
                    .collect(),
            );
            cx.out.println(&doc.dump_spaced());
            Ok(0)
        }
        "check" => {
            let errs = refusal(cx, text, st, lib, ledger)?;
            if errs.is_empty() {
                warn(cx, "check", text);
            }
            cx.out.println(&if errs.is_empty() {
                "OK".to_owned()
            } else {
                errs.join("\n")
            });
            rejects(cx, "check", &errs, text);
            Ok(i32::from(!errs.is_empty()))
        }
        "expand" => {
            cx.out.println(&expand(text, st, lib));
            Ok(0)
        }
        _ => {
            let errs = refusal(cx, text, st, lib, ledger)?;
            if !errs.is_empty() {
                cx.out.println(&errs.join("\n"));
                rejects(cx, "apply", &errs, text);
                return Ok(1);
            }
            let who = cx.env.get("ILIO_WHO").unwrap_or("tm-architect").to_owned();
            let mut ctx = cx.ctx();
            let (msg, evs) = apply_block(ledger, &mut ctx, text, &who, no_dash)?;
            // #12294: an `ar-T` close reaches the dashboard now; the sync lock is tried once and
            // every call is bounded, as `ilio.apply_block` passes `wait_s=0` (ilio.py 596-605).
            let env = |k: &str| cx.env.get(k).map(str::to_owned);
            let lines = crate::ilsync::close::close_from_env(
                &env,
                cx.clock,
                &ledger.paths,
                &evs,
                Some(std::time::Duration::ZERO),
            );
            for line in &lines {
                cx.out.eprintln(line);
            }
            cx.out.println(&msg);
            warn(cx, "apply", text);
            cx.flush_warnings(&ctx, "datg");
            Ok(0)
        }
    }
}

/// Why: `check` and `apply` print every line `apply` would refuse as
/// `IL-REJECT <code> <field>: <detail>` on stdout and exit 1 (`check_all`, #12294, #13005).
/// What: [`check_all`] on the read snapshot, the dry run's commit on a copy of `ledger`.
/// Test: `check_prints_every_grammar_reject_and_the_planning_lines`,
/// `dry_run_refusals_report_through_the_reject_path`, `check_matches_python_on_more_blocks`.
fn refusal(
    cx: &Cx,
    text: &str,
    st: &Json,
    lib: &Lib,
    ledger: &crate::il::Ledger,
) -> IlResult<Vec<String>> {
    let who = cx.env.get("ILIO_WHO").unwrap_or("tm-architect");
    let mut ctx = cx.ctx();
    check_all(text, st, lib, who, &mut ctx, Some(ledger))
}

/// Why: rejects per day are counted from the metrics file (#13005).
/// What: ilio `log_rejects(verb, lines, text)`: one `reject` row per line in
/// `$ILIO_DIR/metrics.jsonl` (`ILIO_SESSION`, default `tm-architect`); the file is
/// opened even for no lines, as the script's append does; a failed write prints
/// `ilio: reject not logged: <e>`. With no `$ILIO_DIR` nothing is written.
/// Test: `rejects_are_logged_to_metrics`.
fn rejects(cx: &mut Cx, verb: &str, lines: &[String], text: &str) {
    let Some(dir) = cx.env.get("ILIO_DIR").map(PathBuf::from) else {
        return;
    };
    let session = cx
        .env
        .get("ILIO_SESSION")
        .unwrap_or("tm-architect")
        .to_owned();
    let now = cx.clock.now_unix();
    if let Err(e) = log_rejects(&dir, verb, &session, lines, text, now) {
        cx.out.eprintln(&format!("ilio: reject not logged: {e}"));
    }
}

/// Why: an accepted 241-400 character line warns, never refuses (#12502).
/// What: ilio `warn(verb, text)`: each `IL-WARN LONG` line on stderr, and one
/// `warn` row per block in `$ILIO_DIR/metrics.jsonl` (#12294: none when another verb warned it) (`ILIO_SESSION`, default
/// `tm-architect`); a failed write prints `ilio: warning not logged: <e>`.
/// With no `$ILIO_DIR` no row is written.
/// Test: `ilio_check_warns_on_a_long_line_and_refuses_over_400`.
fn warn(cx: &mut Cx, verb: &str, text: &str) {
    let lines = warn_all(text);
    for ln in &lines {
        cx.out.eprintln(ln);
    }
    let Some(dir) = cx.env.get("ILIO_DIR").map(PathBuf::from) else {
        return;
    };
    let session = cx
        .env
        .get("ILIO_SESSION")
        .unwrap_or("tm-architect")
        .to_owned();
    let now = cx.clock.now_unix();
    if let Err(e) = log_warnings(&dir, verb, &session, &lines, text, now) {
        cx.out.eprintln(&format!("ilio: warning not logged: {e}"));
    }
}
