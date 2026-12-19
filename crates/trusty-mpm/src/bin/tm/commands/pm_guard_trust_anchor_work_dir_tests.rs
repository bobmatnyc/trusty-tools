//! A relative write is judged in every directory the command spells: each
//! `cd`/`pushd` target, and the directory option of `env` or `sudo`.

use super::tests::{Fixture, fixture, payload, pm_env};
use super::*;
use serde_json::json;

fn bash_in(fx: &Fixture, cwd: &Path, command: &str) -> Option<String> {
    let mut payload = payload(fx, "Bash", json!({ "command": command }));
    payload["cwd"] = json!(cwd.display().to_string());
    evaluate(&payload, &pm_env(fx), MpmConfig::default)
}

fn bash(fx: &Fixture, command: &str) -> Option<String> {
    bash_in(fx, &fx.cwd, command)
}

/// The fenced carrier body directory, created with one subdirectory.
fn fenced(fx: &Fixture) -> PathBuf {
    let dir = trusty_common::crate_config::crate_config_dir_at(&fx.home, "trusty-mpm")
        .join(trusty_mpm::core::launch_policy::carrier::SESSION_SETTINGS_DIR);
    std::fs::create_dir_all(dir.join("sub")).expect("mkdir fenced");
    dir
}

/// A plain directory beside the fixture home, so no anchor sits under it.
fn plain(fx: &Fixture) -> PathBuf {
    let dir = fx.home.parent().expect("parent").join("plain");
    std::fs::create_dir_all(dir.join("sub")).expect("mkdir plain");
    dir
}

/// Every command, with `@F` the fenced and `@P` the plain directory.
fn each(fx: &Fixture, commands: &[&str], judge: impl Fn(&str, Option<String>)) {
    let (f, p) = (
        fenced(fx).display().to_string(),
        plain(fx).display().to_string(),
    );
    for command in commands {
        let command = command.replace("@F", &f).replace("@P", &p);
        judge(&command, bash(fx, &command));
    }
}

fn all_refused(fx: &Fixture, commands: &[&str]) {
    let mut allowed = Vec::new();
    let seen = std::cell::RefCell::new(&mut allowed);
    each(fx, commands, |command, verdict| match verdict {
        None => seen.borrow_mut().push(command.to_owned()),
        Some(reason) => assert!(reason.contains("rust-anchor"), "{command}: {reason}"),
    });
    assert!(allowed.is_empty(), "allowed: {allowed:#?}");
}

fn all_allowed(fx: &Fixture, commands: &[&str]) {
    each(fx, commands, |command, verdict| {
        assert_eq!(verdict, None, "refused: {command}");
    });
}

/// A literal relative name written after a `cd` into a fenced tree is a write
/// inside that tree, whatever the name.
#[test]
fn a_relative_write_after_a_cd_into_a_fenced_tree_is_refused_followup() {
    let fx = fixture();
    all_refused(
        &fx,
        &[
            "cd @F && echo x > new.md",
            "cd @F; echo x > ./new.md",
            "cd @F/sub && echo x > ../new.md",
            "mkdir -p @F/made && cd @F/made && echo x > ../new.md",
            "mkdir -p @F/made && cd @F/made/.. && echo x > new.md",
            "cd @F && echo x > sub/new.md",
            "cd @F && echo x | tee new.md",
            "cd @F && cp @P/a.md new.md",
            "cd @F && cp @P/a.md sub/",
            "cd @F && mv new.md @P/",
            "cd @F && ln -s @P/a.md new.md",
            "cd @F && sed -i s/a/b/ new.md",
            "cd @F && truncate -s 0 new.md",
            "cd @F && rm new.md",
            "pushd @F && echo x > new.md",
            "cd @F/.. && echo x > session-settings/new.md",
            "cd @F && bash -c 'echo x > new.md'",
            "bash -c 'cd @F; echo x > new.md'",
            "(cd @P && ls); cd @F; echo x > new.md",
            "cd @F; ls; cd @P; echo x > out.md",
        ],
    );
}

/// The `cd` target counts at each value the command assigns its variable.
#[test]
fn a_cd_target_is_read_through_the_assignments_followup() {
    let fx = fixture();
    all_refused(
        &fx,
        &[
            "D=@F; cd \"$D\" && echo x > new.md",
            "D=@F; cd \"${D:?}\" && echo x > new.md",
            "D=@F; cd \"$D/sub\" && echo x > new.md",
            "cd \"${D:-@F}\" && echo x > new.md",
            "D=sub; cd @F; cd \"$D\"; echo x > new.md",
            "for d in @P @F; do cd \"$d\" && echo x > new.md; done",
        ],
    );
    all_allowed(
        &fx,
        &[
            "D=@P; cd \"$D\" && echo x > new.md",
            "D=@P; cd \"${D:?}\" && sed -i s/a/b/ new.md",
            "for d in @P @P/sub; do cd \"$d\" && echo x > new.md; done",
            "D=@F; cd \"$D\" && ls",
        ],
    );
}

/// A `cd` to an ordinary directory, or an absolute target outside the fence,
/// keeps its verdict.
#[test]
fn a_relative_write_after_an_ordinary_cd_stays_allowed_followup() {
    let fx = fixture();
    all_allowed(
        &fx,
        &[
            "cd @P && echo x > new.md",
            "cd @P/sub && echo x > ../new.md",
            "cd @P && cp a.md sub/",
            "mkdir -p @P/made && cd @P/made && cp a.md ../new.md",
            "mkdir -p @P/made && cd @P/made/.. && echo x > new.md",
            "cd @P && rm -rf *",
            "cd @F && echo x > @P/new.md",
            "cd @F && ls && cat a.md",
            "cd @F",
        ],
    );
}

/// The directory option of `env` and `sudo` names where the program's own
/// relative writes land.
#[test]
fn a_program_directory_option_places_relative_writes_followup() {
    let fx = fixture();
    all_refused(
        &fx,
        &[
            "env -C @F cp @P/a.md new.md",
            "env -C@F cp @P/a.md new.md",
            "env --chdir @F cp @P/a.md new.md",
            "env --chdir=@F cp @P/a.md new.md",
            "env --chd=@F cp @P/a.md new.md",
            "env --ch @F cp @P/a.md new.md",
            "env -iC @F cp @P/a.md new.md",
            "env -iC@F cp @P/a.md new.md",
            "env -u X -C @F A=1 cp @P/a.md new.md",
            "genv -C @F cp @P/a.md new.md",
            "/usr/bin/env -C @F tee new.md",
            "sudo -D @F tee new.md",
            "sudo -D@F tee new.md",
            "sudo -nD @F tee new.md",
            "sudo --chdir=@F tee new.md",
            "sudo --chdir @F tee new.md",
            "sudo --chd=@F tee new.md",
            "sudo -u root -D @F tee new.md",
            "nice -n 5 env -C @F tee new.md",
            "timeout 5 env -C @F tee new.md",
            "A=1 env -C @F tee new.md",
            "sudo env -C @F tee new.md",
            "env --unknown-option -C @F tee new.md",
            "env -C @F env -C sub tee ../new.md",
            "env -C @F/.. env -C session-settings tee new.md",
            "env -C @F sh -c 'echo x > new.md'",
            "env -C @F/.. sh -c 'cd session-settings; echo x > new.md'",
            "env -S '-C @F tee new.md'",
            "env -S'-C @F' tee new.md",
            "env --split-string='-C @F tee new.md'",
            "echo a | xargs env -C @F tee new.md",
            "D=@F; env -C \"$D\" tee new.md",
            "if true; then env -C @F tee new.md; fi",
        ],
    );
}

/// A directory option the command does not show still leaves a protected name
/// unplaceable, as a `cd` does.
#[test]
fn an_unknown_program_directory_judges_the_name_followup() {
    let fx = fixture();
    all_refused(
        &fx,
        &[
            "env -C \"$X\" tee config.toml",
            "sudo -i tee config.toml",
            "sudo --login tee config.toml",
            "sudo -D \"$(cat f)\" tee config.toml",
        ],
    );
    let reason = bash(&fx, "env -C proj tee .claude/settings.json").expect("refused");
    assert!(reason.contains("#8454"), "{reason}");
}

/// The option moves the program only: a link in the hook's own directory and
/// the shell's redirect are still judged there.
#[test]
fn a_program_directory_keeps_the_hook_directory_judged_followup() {
    let fx = fixture();
    std::os::unix::fs::symlink(&fx.anchor, fx.cwd.join("link.md")).expect("symlink");
    all_refused(
        &fx,
        &[
            "echo x > link.md",
            "env -C @P cat a > link.md",
            "sudo -D @P cat a > link.md",
        ],
    );
}

/// An ordinary directory option, and a wrapper without one, stay allowed.
#[test]
fn an_ordinary_program_directory_stays_allowed_followup() {
    let fx = fixture();
    all_allowed(
        &fx,
        &[
            "env -C @P tee new.md",
            "env --chdir=@P cp a.md new.md",
            "sudo -D @P tee new.md",
            "env A=1 cp a.txt new.md",
            "env -u X cp a.txt new.md",
            "sudo -u root tee new.md",
            "env -C @F ls",
            "env -C @F cat a.md",
            "grep -C 3 x a.txt > out.md",
            "env -C @F tee @P/new.md",
        ],
    );
}
