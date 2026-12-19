//! `init.sh [--start] [--guard-lift]`: prepare an Architect checkout for first use; safe to re-run (#12290 W3b-1).
//!
//! Why: everything the Architect needs on a fresh machine comes from the repo
//! plus this one step.
//! What: [`run`] creates `inbox/`, `local/` and `owner/` (templates copied,
//! never overwritten), links `inbox/briefs` to `local/briefs`, creates the
//! ledgers and `local/.gitignore`, merges into `.claude/settings.json` only
//! when absent the `statusLine` and, on the owner's opt-in (`--guard-lift` or
//! `ARCHITECT_GUARD_LIFT=1`, #13749), `env.TRUSTY_MPM_PM_UNRESTRICTED`, removes the `turn_record.py` Stop
//! hook the router now runs (#12599, [`crate::hooks::settings_cut`]), installs the notify hook in each
//! watch-set project tmux can show, prints (never writes) the tm supervisor
//! grant, runs the doctor (its failure does not stop init) and, with
//! `--start`, the architect start. A step that fails stops the run with its
//! exit code, as `set -euo pipefail` does. Departures: see [`crate::bootstrap`].
//! Test: `bootstrap_goldens_replay_against_the_port` (`init-*`),
//! `init_without_the_opt_in_writes_no_guard_lift`, `init_lifts_the_guard_on_the_opt_in`,
//! `init_without_the_opt_in_keeps_an_existing_key`, `init_starts_after_the_guard_lift_flag`.

use std::path::Path;

use super::{Deps, command_var, done, grant_config, grep_qs, root, run_child, tmux};
use crate::ctxwatch::ascii;
use crate::il::Json;
use crate::questions::ExactTarget;
use crate::spec_drift::Outcome;

const DIRS: [&str; 9] = [
    "inbox",
    "local/briefs",
    "local/projects",
    "local/archive",
    "local/mandates",
    "local/users",
    "local/improvements/runs",
    "local/usage",
    "owner",
];
const TEMPLATES: [(&str, &str); 5] = [
    ("templates/state.md", "local/state.md"),
    ("templates/actions.md", "local/actions.md"),
    ("templates/goals.md", "local/goals.md"),
    ("templates/user.md", "local/user.md"),
    (
        "templates/projects/_template.md",
        "local/projects/_template.md",
    ),
];
const LEDGERS: [&str; 3] = [
    "local/improvements/ledger.jsonl",
    "local/improvements/rules.jsonl",
    "local/usage/ledger.jsonl",
];
const NEXT: &str = "\nNext (full checklist: README.md, \"Post-launch\"):\n  1. Edit local/state.md: fill in the watch set, then re-run scripts/init.sh.\n  2. Launch: tm sessions resume tm-architect (or tm fleet init), then scripts/architect-start.sh [--rc].\n  3. In the Architect session: /remote-control tm-architect; create the daily cron; arm one inbox Monitor.\n  4. Palaces: memory_palace_create \"supervisor\" and \"owner\" (MCP call, not shell).\n  5. Logins you complete yourself: Claude, gh, Full Disk Access for the claude binary.\n";

/// The guard-lift key; set only on the owner's opt-in (#13749, ruling Dca A).
const LIFT_KEY: &str = "TRUSTY_MPM_PM_UNRESTRICTED";

/// A failed step: what the shell printed to stderr and its exit code.
struct Stop(String, i32);

/// The `strerror` text of `e` (`No such file or directory`).
fn strerror(e: &std::io::Error) -> String {
    let m = e.to_string();
    m.split(" (os error").next().unwrap_or(&m).to_owned()
}

/// `copy <template> <dest>`: never overwrites; a missing template stops as `cp` does.
fn copy(root: &Path, src: &str, dest: &str, out: &mut String) -> Result<(), Stop> {
    if root.join(dest).exists() {
        out.push_str(&format!("kept     {dest}\n"));
        return Ok(());
    }
    std::fs::copy(root.join(src), root.join(dest))
        .map_err(|e| Stop(format!("cp: {src}: {}\n", strerror(&e)), 1))?;
    out.push_str(&format!("created  {dest}\n"));
    Ok(())
}

/// `templates/owner/*.md` as bash expands it: sorted, no dot files, the literal pattern when nothing matches.
fn owner_templates(root: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(root.join("templates/owner"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| !n.starts_with('.') && n.ends_with(".md"))
        .collect();
    names.sort();
    if names.is_empty() {
        return vec!["*.md".to_owned()];
    }
    names
}

/// Python `==` for JSON: dicts ignore key order, numbers compare by value, `True == 1`.
fn py_eq(a: &Json, b: &Json) -> bool {
    let num = crate::ctxwatch::num;
    match (a, b) {
        (Json::Obj(x), Json::Obj(y)) => {
            x.len() == y.len() && x.iter().all(|(k, v)| b.get(k).is_some_and(|w| py_eq(v, w)))
        }
        (Json::Arr(x), Json::Arr(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(v, w)| py_eq(v, w))
        }
        _ => match (num(a), num(b)) {
            (Some(x), Some(y)) => x == y,
            _ => a == b,
        },
    }
}

/// Why: init must not lift the PM guard unless the owner asks (#13749, ruling Dca A).
/// What: the settings merge: the `statusLine` when absent and, only when `lift`,
/// the guard-lift key when not `"1"`; without `lift` the `env` entry is never
/// added or changed. One line of output.
/// Test: `init_without_the_opt_in_keeps_an_existing_key`, `init_lifts_the_guard_on_the_opt_in`.
fn merge_settings(root: &Path, lift: bool, out: &mut String) -> Result<(), Stop> {
    let rel = ".claude/settings.json";
    let path = root.join(rel);
    // #12290: a settings file that cannot be read or parsed is one line naming it (the script prints a traceback).
    let fail = |e: String| Stop(format!("init: {rel}: {e}\n"), 1);
    let mut data = Json::Obj(Vec::new());
    if path.exists() {
        let text = crate::pyjson_file::read_text(&path).map_err(|e| {
            fail(match e {
                crate::pyjson_file::LoadError::NotFound(t)
                | crate::pyjson_file::LoadError::Other(t) => t,
            })
        })?;
        let raw = crate::pystr::strip(&text);
        if !raw.is_empty() {
            crate::pyjson_load::loads(raw).map_err(|e| fail(e.py_str()))?;
            data = Json::parse(raw).map_err(fail)?;
        }
    }
    if !matches!(data, Json::Obj(_)) {
        return Err(fail(crate::ilcron::no_get(&data).to_string()));
    }
    let mut changed = Vec::new();
    let mut env = data.get("env").cloned().unwrap_or(Json::Obj(Vec::new()));
    // #13749: an `env` that is not an object still stops init, lift or not (the bundled script checks it under the lift only).
    if !matches!(env, Json::Obj(_)) {
        return Err(fail(crate::ilcron::no_get(&env).to_string()));
    }
    // #13749: the lift is the owner's opt-in; without it the key is neither added nor changed.
    if lift && env.get(LIFT_KEY) != Some(&Json::Str("1".into())) {
        env.set(LIFT_KEY, "1");
        data.set("env", env);
        changed.push("TRUSTY_MPM_PM_UNRESTRICTED=1 (guard lift, owner's choice)");
    }
    let tee = root.join("scripts").join("statusline-tee.sh");
    let want = Json::Obj(vec![
        ("type".into(), "command".into()),
        ("command".into(), tee.to_string_lossy().into_owned().into()),
        ("padding".into(), Json::Int(0)),
    ]);
    match data.get("statusLine") {
        None | Some(Json::Null) => {
            data.set("statusLine", want);
            changed.push("statusLine");
        }
        Some(cur) if !py_eq(cur, &want) => out.push_str(&format!(
            "kept     {rel} statusLine (existing value; would set {})\n",
            ascii(&want.dump_spaced())
        )),
        Some(_) => {}
    }
    if changed.is_empty() {
        out.push_str(&format!("kept     {rel}\n"));
        return Ok(());
    }
    let tmp = root.join(format!("{rel}.tmp"));
    std::fs::write(&tmp, format!("{}\n", data.dump_indent(2)))
        .and_then(|()| std::fs::rename(&tmp, &path))
        .map_err(|e| fail(crate::writers::errno_text(&e, &tmp.to_string_lossy())))?;
    out.push_str(&format!("updated  {rel} ({})\n", changed.join(", ")));
    Ok(())
}

/// The `## Watch set` entries of `local/state.md`, as the script's `awk` prints `$2`.
fn watch_set(root: &Path) -> Vec<String> {
    let Ok(bytes) = std::fs::read(root.join("local/state.md")) else {
        return Vec::new();
    };
    let text = String::from_utf8_lossy(&bytes);
    let mut on = false;
    let mut out = Vec::new();
    for line in text.split('\n') {
        if line.starts_with("## Watch set") {
            on = true;
            continue;
        }
        if line.starts_with("## ") {
            on = false;
        }
        if on && line.starts_with("- ") {
            let field = line.split([' ', '\t']).filter(|w| !w.is_empty()).nth(1);
            out.extend(field.map(str::to_owned));
        }
    }
    out
}

/// One watch-set session: install the notify hook in its pane's project, or say why not.
fn hook(
    root: &Path,
    s: &str,
    d: &Deps<'_>,
    out: &mut String,
    err: &mut String,
) -> Result<(), Stop> {
    // #13643: a dotted watch-set name lists as `=<s>:`, not as pane `y` of `tm-x`.
    let target = ExactTarget::session(s);
    let pane = tmux(
        d.environ,
        &[
            "list-panes",
            "-t",
            target.as_target(),
            "-F",
            "#{pane_current_path}",
        ],
    );
    let dir = pane
        .map(|r| r.stdout.split('\n').next().unwrap_or("").to_owned())
        .unwrap_or_default();
    if dir.is_empty() || !Path::new(&dir).join(".claude").is_dir() {
        out.push_str(&format!(
            "skipped  hook for {s} (session or project dir not found; run scripts/install-notify-hook.sh <dir>)\n"
        ));
        return Ok(());
    }
    let script = root.join("scripts").join("install-notify-hook.sh");
    let argv = [script.to_string_lossy().into_owned(), dir];
    let r = run_child(&argv, Some(root), d.environ, None).map_err(|e| {
        Stop(
            format!("init: scripts/install-notify-hook.sh: {}\n", e.text),
            127,
        )
    })?;
    let body = r.stdout.strip_suffix('\n').unwrap_or(&r.stdout);
    if !r.stdout.is_empty() {
        let lines: Vec<String> = body
            .split('\n')
            .map(|l| format!("hook     {s}: {l}"))
            .collect();
        out.push_str(&lines.join("\n"));
        if r.stdout.ends_with('\n') {
            out.push('\n');
        }
    }
    err.push_str(&r.stderr);
    if r.code != 0 {
        return Err(Stop(String::new(), r.code));
    }
    Ok(())
}

/// The steps up to the doctor; `Err` stops the run as `set -e` does.
fn prepare(
    root: &Path,
    lift: bool,
    d: &Deps<'_>,
    out: &mut String,
    err: &mut String,
) -> Result<(), Stop> {
    for dir in DIRS {
        std::fs::create_dir_all(root.join(dir))
            .map_err(|e| Stop(format!("mkdir: {dir}: {}\n", strerror(&e)), 1))?;
    }
    let link = root.join("inbox/briefs");
    if !link.exists() && link.symlink_metadata().is_err() {
        std::os::unix::fs::symlink("../local/briefs", &link)
            .map_err(|e| Stop(format!("ln: inbox/briefs: {}\n", strerror(&e)), 1))?;
        out.push_str("linked   inbox/briefs -> ../local/briefs\n");
    } else {
        out.push_str("kept     inbox/briefs\n");
    }
    for (src, dest) in TEMPLATES {
        copy(root, src, dest, out)?;
    }
    for name in owner_templates(root) {
        copy(
            root,
            &format!("templates/owner/{name}"),
            &format!("owner/{name}"),
            out,
        )?;
    }
    for f in LEDGERS {
        if root.join(f).exists() {
            out.push_str(&format!("kept     {f}\n"));
        } else {
            std::fs::write(root.join(f), "")
                .map_err(|e| Stop(format!("init: {f}: {}\n", strerror(&e)), 1))?;
            out.push_str(&format!("created  {f}\n"));
        }
    }
    if root.join("local/.gitignore").exists() {
        out.push_str("kept     local/.gitignore\n");
    } else {
        std::fs::write(root.join("local/.gitignore"), "*.bundle\n*.tmp\n")
            .map_err(|e| Stop(format!("init: local/.gitignore: {}\n", strerror(&e)), 1))?;
        out.push_str("created  local/.gitignore\n");
    }
    std::fs::create_dir_all(root.join(".claude"))
        .map_err(|e| Stop(format!("mkdir: .claude: {}\n", strerror(&e)), 1))?;
    merge_settings(root, lift, out)?;
    // #12599: AC1, the router's turn-record rule replaces the Python Stop hook;
    // a cut it cannot make stops init (fail closed).
    match crate::hooks::settings_cut::apply(root) {
        Ok(None) => {}
        Ok(Some(n)) => out.push_str(&format!(
            "updated  .claude/settings.json (removed {n} {} Stop hook(s))\n",
            crate::hooks::settings_cut::PYTHON_HOOK
        )),
        Err(e) => return Err(Stop(format!("init: .claude/settings.json: {e}\n"), 1)),
    }
    let watch = if root.join("local/state.md").is_file() {
        watch_set(root)
    } else {
        Vec::new()
    };
    for s in watch.iter().filter(|s| !s.starts_with('<')) {
        hook(root, s, d, out, err)?;
    }
    let root_s = root.to_string_lossy();
    let config = grant_config(d.env); // #12290: the resolved config dir, not `$HOME`
    if !config.is_some_and(|c| grep_qs(&c, &root_s)) {
        out.push_str(&format!("\nGrant (add to ~/.trusty-mpm/config.toml, or run: tm fleet init --no-launch):\n  [supervisor]\n  projects = [\"{root_s}\"]\n  session = \"tm-architect\"\n")); // path-literal: allow (printed hint, init.sh's text byte for byte)
    }
    Ok(())
}

/// Why: the `trusty-architect-session init` entry point.
/// What: `--start` and `--guard-lift` in any position (other arguments are
/// ignored, as before); `ARCHITECT_GUARD_LIFT=1` is the same opt-in as
/// `--guard-lift`. See the module doc.
/// Test: `init_lifts_the_guard_on_the_opt_in`, `init_starts_after_the_guard_lift_flag`.
pub fn run(args: &[String], d: &Deps<'_>) -> Outcome {
    let root = match root(d, "init") {
        Ok(r) => r,
        Err(o) => return o,
    };
    let datg = match command_var(d.env, "init", "DATG_CMD", &d.datg) {
        Ok(c) => c,
        Err(e) => return done(String::new(), e, 1),
    };
    // #13749: the guard lift is the owner's opt-in (ruling Dca A), as in the bundled init.sh.
    let lift = args.iter().any(|a| a == "--guard-lift")
        || (d.env)("ARCHITECT_GUARD_LIFT").as_deref() == Some("1");
    let start = args.iter().any(|a| a == "--start");
    let (mut out, mut err) = (String::new(), String::new());
    if let Err(Stop(msg, code)) = prepare(root, lift, d, &mut out, &mut err) {
        err.push_str(&msg);
        return done(out, err, code);
    }
    // `scripts/doctor.sh || true`: the doctor reports; its failure does not stop init.
    let _ = super::doctor::report(root, true, d, &datg, &mut out);
    if start {
        let code = super::start::report(root, false, d, &mut out, &mut err);
        if code != 0 {
            return done(out, err, code);
        }
    }
    out.push_str(NEXT);
    done(out, err, 0)
}
