//! `render(data, max_lines)`: the report's markdown (#12290 W3b-1).
//!
//! Why: the Architect reads about 80 lines, not the full structure.
//! What: [`render`] prints the header, the Architect's acts (newest 12), each
//! changed PM (tasks, newest 3 acts, next / waiting_on / owed), the quiet and
//! flagged PMs, the open D/B rows and the unread MCP ids, cut at `max_lines`.
//! #12290: a report with a failed read (`note`, `fresh` unknown) gets a `!!`
//! line; the script shows neither.
//! Test: `hydrate_goldens_replay_against_the_port`, `hydrate_shows_a_failed_acts_read`.

use crate::ctxwatch::py_str;
use crate::il::Json;
use crate::pystr::collapse_space;

/// `_cut(s, n)`: whitespace collapsed, cut to `n` characters with `…`.
fn cut(v: Option<&Json>, n: usize) -> String {
    let s = match v.filter(|x| x.truthy()) {
        None => String::new(),
        Some(x) => collapse_space(&py_str(Some(x))),
    };
    if s.chars().count() <= n {
        s
    } else {
        let mut t: String = s.chars().take(n.saturating_sub(1)).collect();
        t.push('…');
        t
    }
}

/// `_cut` of plain text.
fn cut_str(s: &str, n: usize) -> String {
    cut(Some(&Json::Str(s.to_owned())), n)
}

/// `_hhmm(ts)`: `HH:MMZ` from an ISO stamp, the stamp itself when short.
fn hhmm(v: Option<&Json>) -> String {
    let ts = v.and_then(Json::as_str).unwrap_or("");
    let c: Vec<char> = ts.chars().collect();
    if c.len() >= 16 {
        format!("{}Z", c[11..16].iter().collect::<String>())
    } else {
        ts.to_owned()
    }
}

fn len_of(v: Option<&Json>) -> usize {
    v.and_then(Json::as_arr).map_or(0, <[Json]>::len)
}

fn is(p: &Json, key: &str, want: &str) -> bool {
    p.get(key).and_then(Json::as_str) == Some(want)
}

/// The `!!` texts for one report: its `note`, and a freshness check with no answer.
fn notes(p: &Json) -> Vec<String> {
    let mut out = Vec::new();
    if is(p, "fresh", "unknown") {
        out.push("IL fresh check failed (datg fresh gave no answer)".to_owned());
    }
    if let Some(n) = p.get("note") {
        out.push(py_str(Some(n)));
    }
    out
}

fn pm_lines(p: &Json, l: &mut Vec<String>) {
    let flag = if is(p, "fresh", "stale") {
        " IL STALE"
    } else {
        ""
    };
    l.push(format!("### {}{flag}", p.s("name")));
    let pairs = |key: &str, k: usize| -> String {
        p.arr(key)
            .iter()
            .take(k)
            .map(|x| {
                let a = x.as_arr().unwrap_or(&[]);
                format!("{} {}", py_str(a.first()), cut(a.get(1), 50))
            })
            .collect::<Vec<_>>()
            .join("; ")
    };
    let mut bits = Vec::new();
    if !p.arr("opened").is_empty() {
        bits.push(format!("opened {}", pairs("opened", 3)));
    }
    if !p.arr("closed").is_empty() {
        bits.push(format!("closed {}", pairs("closed", 3)));
    }
    if !p.arr("pct").is_empty() {
        let v: Vec<String> = p
            .arr("pct")
            .iter()
            .take(4)
            .map(|x| {
                let a = x.as_arr().unwrap_or(&[]);
                format!("{} {}%", py_str(a.first()), py_str(a.get(1)))
            })
            .collect();
        bits.push(format!("pct {}", v.join(", ")));
    }
    let updates = p.i("updates").unwrap_or(0);
    if updates != 0 && bits.is_empty() {
        bits.push(format!("{updates} task updates"));
    }
    if !bits.is_empty() {
        l.push(format!("- tasks: {}", bits.join(" | ")));
    }
    let acts = p.arr("acts");
    for r in &acts[acts.len().saturating_sub(3)..] {
        l.push(format!(
            "- {} {}",
            hhmm(r.get("ts")),
            cut(r.get("what"), 130)
        ));
    }
    if acts.len() > 3 {
        l.push(format!("- (+{} older acts)", acts.len() - 3));
    }
    let waiting: Vec<String> = p
        .arr("waiting_on")
        .iter()
        .map(|x| py_str(Some(x)))
        .collect();
    let next = cut(p.get("next"), 110);
    let wait = cut_str(&waiting.join("; "), 90);
    l.push(format!(
        "- next: {} | waiting_on: {} | owed: {}",
        if next.is_empty() { "-" } else { &next },
        if wait.is_empty() { "-" } else { &wait },
        py_str(p.get("owed"))
    ));
}

/// Why: the report as the Architect reads it.
/// What: see the module doc; `max_lines` cuts as Python's `L[:max_lines - 1]` does.
/// Test: `hydrate_goldens_replay_against_the_port`.
pub(crate) fn render(data: &Json, max_lines: i64) -> String {
    let mut l = vec![format!(
        "# HYDRATE since {} ({}), now {}",
        data.s("since"),
        data.s("since_source"),
        data.s("now")
    )];
    let empty = Json::Obj(Vec::new());
    let a = data.get("architect").unwrap_or(&empty);
    let acts = a.arr("acts");
    let mut head = format!("## Architect acts ({})", len_of(a.get("acts")));
    if !is(a, "status", "ok") {
        head.push_str(&format!(
            "  [IL {}: {}]",
            a.s("status"),
            py_str(a.get("error"))
        ));
    }
    l.push(head);
    for r in &acts[acts.len().saturating_sub(12)..] {
        let mut line = format!("- {} {}", hhmm(r.get("ts")), cut(r.get("what"), 150));
        if r.get("refs").is_some_and(Json::truthy) {
            line.push_str(&format!(" [{}]", cut(r.get("refs"), 30)));
        }
        l.push(line);
    }
    if acts.len() > 12 {
        l.push(format!("- (+{} older acts not shown)", acts.len() - 12));
    }
    if is(a, "fresh", "stale") {
        l.push("- Architect IL is STALE".into());
    }
    // #12290: a failed Architect IL read is shown, not dropped.
    l.extend(notes(a).into_iter().map(|n| format!("- Architect IL: {n}")));
    let pms = data.arr("pms");
    let ok = |p: &&Json| is(p, "status", "ok");
    let changed = |p: &&Json| p.get("changed") == Some(&Json::Bool(true));
    let live: Vec<&Json> = pms.iter().filter(|p| ok(p) && changed(p)).collect();
    let flagged: Vec<&Json> = pms.iter().filter(|p| !ok(p)).collect();
    let quiet: Vec<&Json> = pms.iter().filter(|p| ok(p) && !changed(p)).collect();
    let mut head = format!(
        "## PM sessions ({} live, {} changed)",
        pms.len(),
        live.len()
    );
    if let Some(e) = data.get("pms_error") {
        // #12290: a tmux that cannot run is named, not read as no sessions.
        head.push_str(&format!("  [{}]", py_str(Some(e))));
    }
    l.push(head);
    for p in &live {
        pm_lines(p, &mut l);
    }
    if !quiet.is_empty() {
        let names: Vec<String> = quiet
            .iter()
            .map(|p| {
                let stale = if is(p, "fresh", "stale") {
                    " (IL STALE)"
                } else {
                    ""
                };
                format!("{}{stale}", p.s("name"))
            })
            .collect();
        l.push(format!("no change: {}", names.join(", ")));
    }
    for p in &flagged {
        l.push(format!(
            "!! {}: IL {} ({})",
            p.s("name"),
            p.s("status"),
            cut(p.get("error"), 90)
        ));
    }
    // #12290: a PM whose acts, freshness or log read failed is flagged too.
    for p in pms.iter().filter(ok) {
        l.extend(
            notes(p)
                .into_iter()
                .map(|n| format!("!! {}: {n}", p.s("name"))),
        );
    }
    let db = data.arr("db");
    let mut head = format!("## Open D/B ({})", db.len());
    if !data.s("db_error").is_empty() {
        head.push_str(&format!("  [{}]", data.s("db_error")));
    }
    l.push(head);
    for r in db {
        l.push(format!("- {} {}", r.s("id"), cut(r.get("title"), 110)));
    }
    let m = data.arr("mcp");
    let mut head = format!("## Unread MCP: {}", m.len());
    if !data.s("mcp_error").is_empty() {
        head.push_str(&format!("  [{}]", data.s("mcp_error")));
    }
    l.push(head);
    if !m.is_empty() {
        let ids: Vec<&str> = m.iter().take(12).map(|r| r.s("id")).collect();
        let more = if m.len() > 12 {
            format!(" (+{})", m.len() - 12)
        } else {
            String::new()
        };
        l.push(format!("- {}{more}", ids.join(" ")));
    }
    let n = i64::try_from(l.len()).unwrap_or(i64::MAX);
    if n > max_lines {
        let keep = max_lines - 1;
        let keep = if keep < 0 {
            (n + keep).max(0)
        } else {
            keep.min(n)
        };
        l.truncate(usize::try_from(keep).unwrap_or(0));
        l.push(format!(
            "... cut at {max_lines} lines; use --json for the rest"
        ));
    }
    l.join("\n")
}
