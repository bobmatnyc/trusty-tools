//! `db-ro.py`'s connection-string sources and `whereis` (#12295 W3f-1).
//!
//! Why: each source hands back one connection string that must never reach
//! the caller; `whereis` names where it points without opening a connection.
//! What: [`read_source`] runs the `secrets` source (the operator command,
//! HOLD D78), `vercel` (`vercel env pull` into a 0600 file in a 0700 temp
//! dir, removed on every path) or `neon` (`neonctl connection-string`);
//! [`neon_profile`] is the script's profile pick; [`whereis`] maps the
//! endpoint to its Neon branch.
//! Test: the `secrets`, `vercel`, `neon-*` and `whereis*` goldens,
//! `vercel_temp_dir_is_removed_on_failure`.

use std::path::{Path, PathBuf};
use std::time::Duration;

use super::dbro::{A, DbRoError};
use super::dbro_guard::check_key;
use super::dbro_url::parse_url;
use super::{Call, Options, Reply, secret_command};
use crate::profiles::odict::{dict, get};
use crate::pyjson_load::{PyValue, loads};

/// `TIMEOUT_S`.
pub(crate) const TIMEOUT: Duration = Duration::from_secs(60);

/// `_run`: the reply, or the script's not-found / timed-out refusal.
pub(crate) fn run(
    opts: &Options<'_>,
    argv: &[String],
    cwd: Option<&Path>,
    env: &[(String, String)],
    input: Option<&str>,
) -> Result<(i32, String, String), DbRoError> {
    let call = Call {
        argv,
        cwd,
        env,
        input,
        null_stdin: false,
        group: false,
        timeout: TIMEOUT,
    };
    let name = argv.first().map_or("", String::as_str);
    match opts.proc.run(&call) {
        Reply::Done {
            code,
            stdout,
            stderr,
        } => Ok((code, stdout, stderr)),
        Reply::NotFound => Err(DbRoError::new(&format!("{name} not found on PATH"))),
        Reply::TimedOut { .. } => Err(DbRoError::new(&format!(
            "{name} timed out after {} s",
            TIMEOUT.as_secs()
        ))),
        // #12295: an OSError other than not-found refuses; the script raised a traceback.
        Reply::Failed(_) | Reply::NotExecutable => {
            Err(DbRoError::new(&format!("{name} could not start")))
        }
    }
}

fn s(v: &str) -> String {
    v.to_owned()
}

/// Why: `SOURCES[a.source](a)`; the one place a connection string is read.
/// What: dispatches on `a.source`; see the module doc.
/// Test: the source goldens.
pub(crate) fn read_source(a: &A, opts: &Options<'_>) -> Result<String, DbRoError> {
    match a.source.as_str() {
        "secrets" => {
            check_key(&a.key)?;
            let root = opts.realpath(&a.project_path);
            // #12295: SECURITY, HOLD D78; no `tm secrets` / Keychain read.
            let v = secret_command(opts, &root, &a.key).map_err(|e| DbRoError::new(&e))?;
            if v.is_empty() {
                return Err(DbRoError::new(
                    "secret lookup failed (item missing, or the secret command printed nothing)",
                ));
            }
            Ok(v)
        }
        "vercel" => read_vercel(a, opts),
        _ => read_neon(a, opts),
    }
}

/// A private temp dir, removed when dropped (the script's `finally`).
struct TempDir(PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn private_dir(opts: &Options<'_>) -> Result<TempDir, DbRoError> {
    use std::os::unix::fs::DirBuilderExt;
    let base = opts
        .env("TMPDIR")
        .filter(|t| !t.is_empty())
        .map_or_else(|| PathBuf::from("/tmp"), PathBuf::from);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    for n in 0..100u32 {
        let p = base.join(format!("db-ro-{}-{nanos:x}-{n}", std::process::id()));
        match std::fs::DirBuilder::new().mode(0o700).create(&p) {
            Ok(()) => return Ok(TempDir(p)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(_) => break,
        }
    }
    // #12295: an OSError here refuses; the script raised a traceback.
    Err(DbRoError::new("could not create a private temp directory"))
}

fn read_vercel(a: &A, opts: &Options<'_>) -> Result<String, DbRoError> {
    use std::os::unix::fs::OpenOptionsExt;
    check_key(&a.key)?;
    let root = opts.realpath(&a.project_path);
    if !root.join(".vercel").join("project.json").is_file() {
        return Err(DbRoError::new(
            "no .vercel/project.json under the project path",
        ));
    }
    let tmp = private_dir(opts)?;
    let path = tmp.0.join("env");
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
        .map_err(|_| DbRoError::new("could not create the pulled env file"))?;
    let p = path.to_string_lossy().into_owned();
    let mut argv = vec![
        s("vercel"),
        s("env"),
        s("pull"),
        p,
        s("--environment"),
        a.env.clone(),
    ];
    if let Some(b) = a.git_branch.as_deref().filter(|b| !b.is_empty()) {
        argv.extend([s("--git-branch"), b.to_owned()]);
    }
    argv.push(s("--yes"));
    let (code, _, _) = run(opts, &argv, Some(&root), &opts.environ, None)?;
    if code != 0 {
        return Err(DbRoError::new(
            "vercel env pull failed (not logged in, or the project is not linked)",
        ));
    }
    let text = std::fs::read_to_string(&path)
        .map_err(|_| DbRoError::new("could not read the pulled env file"))?;
    for line in text.replace("\r\n", "\n").replace('\r', "\n").split('\n') {
        let line = crate::pystr::strip(line);
        if let Some((k, v)) = line.split_once('=')
            && k == a.key
        {
            let mut v = crate::pystr::strip(v);
            let c: Vec<char> = v.chars().collect();
            if c.len() >= 2 && c[0] == c[c.len() - 1] && matches!(c[0], '"' | '\'') {
                v = &v[1..v.len() - 1];
            }
            if !v.is_empty() {
                return Ok(v.to_owned());
            }
        }
    }
    let branch = a.git_branch.as_deref().filter(|b| !b.is_empty());
    let mut where_ = format!("the {} environment", a.env);
    if let Some(b) = branch {
        where_.push_str(&format!(" for git branch {b}"));
    }
    let hint = if a.env == "preview" && branch.is_none() {
        "; Preview values are often scoped to a git branch, retry with --git-branch <branch> (e.g. staging)"
    } else {
        ""
    };
    Err(DbRoError::new(&format!(
        "key {} is not in {where_}{hint}",
        a.key
    )))
}

/// Why: `neon_profile`; neonctl must run under the project's mapped account.
/// What: `--neon-profile`, else the `neon` pick of the CLI profile table under
/// the checkout for the Neon project id, then the project path; any missing
/// or unreadable table reads as no profile, as the script says.
/// Test: the `neon-profile` golden.
pub(crate) fn neon_profile(a: &A, opts: &Options<'_>) -> Option<String> {
    if let Some(p) = a.neon_profile.as_deref().filter(|p| !p.is_empty()) {
        return Some(p.to_owned());
    }
    let checkout = opts.checkout.as_ref()?;
    let data =
        crate::profiles::Profiles::load(&checkout.join("local").join("cli-profiles.json")).ok()?;
    let env = |k: &str| opts.env(k).map(str::to_owned);
    let root = crate::architect_config::load(checkout, &env)
        .ok()?
        .projects_root;
    let home = opts.env("HOME");
    let roots = [PathBuf::from(crate::profiles::expand_user(&root, home))];
    let targets = [a.neon_project.as_deref(), Some(a.project_path.as_str())];
    for t in targets.into_iter().flatten().filter(|t| !t.is_empty()) {
        let (_, tools) =
            crate::profiles::resolve(&data, t, &crate::profiles::SystemRunner, &roots, home);
        if let Some((_, (Some(p), _, _))) = tools.iter().find(|(n, _)| n == "neon")
            && !p.is_empty()
        {
            return Some(p.clone());
        }
    }
    None
}

fn read_neon(a: &A, opts: &Options<'_>) -> Result<String, DbRoError> {
    let (Some(project), Some(branch)) = (
        a.neon_project.as_deref().filter(|p| !p.is_empty()),
        a.branch.as_deref().filter(|b| !b.is_empty()),
    ) else {
        return Err(DbRoError::new(
            "neon source needs --neon-project and --branch",
        ));
    };
    let mut argv = vec![s("neonctl")];
    if let Some(p) = neon_profile(a, opts) {
        argv.extend([s("--profile"), p]);
    }
    argv.extend([
        s("connection-string"),
        s(branch),
        s("--project-id"),
        s(project),
    ]);
    if let Some(r) = a.role.as_deref().filter(|r| !r.is_empty()) {
        argv.extend([s("--role-name"), s(r)]);
    }
    if let Some(d) = a.database.as_deref().filter(|d| !d.is_empty()) {
        argv.extend([s("--database-name"), s(d)]);
    }
    let (code, out, _) = run(opts, &argv, None, &opts.environ, None)?;
    let v = crate::pystr::strip(&out);
    if code != 0 || v.is_empty() {
        return Err(DbRoError::new("neonctl connection-string failed"));
    }
    Ok(v.to_owned())
}

fn neon_list(
    opts: &Options<'_>,
    profile: Option<&str>,
    project: &str,
    verb: &str,
) -> Result<Vec<PyValue>, DbRoError> {
    let mut argv = vec![s("neonctl")];
    if let Some(p) = profile {
        argv.extend([s("--profile"), s(p)]);
    }
    argv.extend([
        s(verb),
        s("list"),
        s("--project-id"),
        s(project),
        s("-o"),
        s("json"),
    ]);
    let (code, out, _) = run(opts, &argv, None, &opts.environ, None)?;
    if code != 0 {
        return Err(DbRoError::new(&format!("neonctl {verb} list failed")));
    }
    let v = loads(&out)
        .map_err(|_| DbRoError::new(&format!("neonctl {verb} list returned non-JSON")))?;
    let list = match &v {
        PyValue::Dict(_) => get(&v, verb).cloned().unwrap_or(PyValue::List(Vec::new())),
        _ => v,
    };
    // #12295: a shape the script would trip on (a traceback, exit 1) refuses with exit 2.
    let bad = || DbRoError::new(&format!("neonctl {verb} list returned an unexpected shape"));
    match list {
        PyValue::List(items) if items.iter().all(|i| matches!(i, PyValue::Dict(_))) => Ok(items),
        _ => Err(bad()),
    }
}

fn field(v: &PyValue, k: &str) -> PyValue {
    get(v, k).cloned().unwrap_or(PyValue::Null)
}

/// `whereis`: `{endpoint, database, role, pooled, neon}`; no connection opened.
pub(crate) fn whereis(url: &str, a: &A, opts: &Options<'_>) -> Result<PyValue, DbRoError> {
    let parts = parse_url(url)?;
    let text = |v: Option<&str>| v.map_or(PyValue::Null, |x| PyValue::Str(x.to_owned()));
    let mut neon = PyValue::Null;
    if let (Some(project), Some(ep)) = (
        a.neon_project.as_deref().filter(|p| !p.is_empty()),
        parts.endpoint.as_deref(),
    ) {
        let profile = neon_profile(a, opts);
        let eps = neon_list(opts, profile.as_deref(), project, "endpoints")?;
        if let Some(e) = eps
            .iter()
            .find(|e| field(e, "id") == PyValue::Str(ep.to_owned()))
        {
            let brs = neon_list(opts, profile.as_deref(), project, "branches")?;
            let bid = field(e, "branch_id");
            let br = brs.iter().find(|b| field(b, "id") == bid);
            neon = dict(vec![
                ("project", PyValue::Str(project.to_owned())),
                ("branch", br.map_or(PyValue::Null, |b| field(b, "name"))),
                ("branch_id", bid),
                ("type", field(e, "type")),
            ]);
        }
    }
    Ok(dict(vec![
        ("endpoint", text(parts.endpoint.as_deref())),
        ("database", PyValue::Str(parts.database)),
        ("role", PyValue::Str(parts.user)),
        ("pooled", PyValue::Bool(parts.pooled)),
        ("neon", neon),
    ]))
}
