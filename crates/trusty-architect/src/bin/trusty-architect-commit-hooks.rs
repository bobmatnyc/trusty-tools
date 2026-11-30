//! `trusty-architect-commit-hooks`: the Rust port of `commit_hooks.py` and
//! `install-commit-hooks.py` (#12282).
//!
//! Why: the `.git/hooks` wrappers exec this binary once the cutover lands.
//! What: `[--repo DIR] [--scripts DIR] commit-msg <file> | post-commit |
//! post-commit-worker | install [--python]`. `--repo` defaults to the working
//! directory (git runs a hook at the worktree's top), `--scripts` to
//! `<repo>/scripts`. `install` writes wrappers that exec this binary with
//! `--repo`; `install --python` writes the script's own wrappers.
//! Test: `shipped_commit_hooks_install_and_commit_msg`.

use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, ExitCode};

use trusty_architect::commit_hooks::{Paths, install, run};

fn main() -> ExitCode {
    let mut args: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    let mut repo: Option<PathBuf> = None;
    let mut scripts: Option<PathBuf> = None;
    while args.len() >= 2 && (args[0] == "--repo" || args[0] == "--scripts") {
        let v = PathBuf::from(args.remove(1));
        if args.remove(0) == "--repo" {
            repo = Some(v)
        } else {
            scripts = Some(v)
        }
    }
    let repo = match repo.map_or_else(std::env::current_dir, Ok) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("commit hooks: no working directory: {e}");
            return ExitCode::from(1);
        }
    };
    let mut paths = Paths::for_repo(&repo);
    if let Some(s) = scripts {
        paths.scripts = s;
    }
    let exe =
        std::env::current_exe().unwrap_or_else(|_| PathBuf::from("trusty-architect-commit-hooks"));
    if args.first().map(String::as_str) == Some("install") {
        let python = args.get(1).map(String::as_str) == Some("--python");
        let (logic, exec) = if python {
            let py = paths.repo.join("scripts").join("commit_hooks.py");
            (
                "scripts/commit_hooks.py".to_owned(),
                format!("python3 \"{}\"", py.display()),
            )
        } else {
            (
                "trusty-architect-commit-hooks".to_owned(),
                format!("\"{}\" --repo \"{}\"", exe.display(), paths.repo.display()),
            )
        };
        return match install(
            &paths.repo,
            &paths.example_id,
            &logic,
            &exec,
            &mut std::io::stdout(),
        ) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("install failed: {e}");
                ExitCode::from(1)
            }
        };
    }
    let worker = || {
        let mut c = Command::new(&exe);
        c.arg("--repo")
            .arg(&paths.repo)
            .arg("--scripts")
            .arg(&paths.scripts)
            .arg("post-commit-worker")
            .current_dir(&paths.repo);
        c
    };
    let out = run(&args, &paths, worker);
    let _ = std::io::stderr().write_all(out.stderr.as_bytes());
    ExitCode::from(u8::try_from(out.code).unwrap_or(1))
}
