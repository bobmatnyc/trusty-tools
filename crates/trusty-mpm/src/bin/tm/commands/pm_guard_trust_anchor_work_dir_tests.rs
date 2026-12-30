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

/// Every command, with `@F` the fenced and `@P` the plain directory, and
/// `@H` the directory holding the config anchor.
fn each(fx: &Fixture, commands: &[&str], judge: impl Fn(&str, Option<String>)) {
    let (f, p) = (
        fenced(fx).display().to_string(),
        plain(fx).display().to_string(),
    );
    let h = fx.anchor.parent().expect("parent").display().to_string();
    for command in commands {
        let command = command
            .replace("@F", &f)
            .replace("@P", &p)
            .replace("@H", &h);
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
            "env -C @P -u X tool install --rev 1 trusty-mpm --locked",
            "env -C @P tee config.toml",
        ],
    );
}

/// A relative link made after a `cd` is judged where its text leads, whether
/// or not the link exists yet.
#[test]
fn a_relative_link_after_a_cd_is_judged_where_it_leads_followup() {
    let fx = fixture();
    let dir = plain(&fx);
    std::fs::write(dir.join("a.md"), "a").expect("write");
    std::os::unix::fs::symlink("../a.md", dir.join("sub/made.md")).expect("symlink");
    all_allowed(
        &fx,
        &[
            "cd @P/sub && ln -s ../a.md new.md",
            "cd @P/sub && ln -sf ../a.md made.md",
            "cd @P && ln -s ../../x/a.md none/yet/new.md",
            "cd @P/sub && ls; cd ../deep && sed -i s/a/b/ ../a/../b/new.md",
            "for d in sub; do (cd @P/$d && ln -sf ../a.md made.md); done",
        ],
    );
    all_refused(
        &fx,
        &[
            "cd @F/sub && ln -s ../a.md new.md",
            "cd @F/sub && ln -s ../a.md @P/new.md",
            "cd @F && ln -s none/../a.md @P/new.md",
        ],
    );
}

/// A destination variable after a `cd` through another variable into an anchor
/// directory is judged by the values the command gives it.
#[test]
fn a_resolved_variable_after_a_read_cd_is_judged_by_its_values_followup() {
    let fx = fixture();
    let holder = fx.anchor.parent().expect("parent").display().to_string();
    let name = fx.anchor.file_name().expect("name").to_string_lossy();
    let spell = |command: &str| command.replace("@H", &holder).replace("@N", &name);
    let allowed = [
        "O=@P/out; D=@H/x; cd $D; echo x > $O",
        "cd @P; O=@P/out\n./a.sh > $O 2>&1\nD=@H/x; (cd $D; ls > S); rm -f $O",
        "D=@H; cd $D; O=out.md; echo x > $O",
        "D=@H; cd $D; for f in a b; do echo x > $f.md; done",
        "D=@H; cd $D; T=$(mktemp); echo x > $T",
    ]
    .map(spell);
    all_allowed(&fx, &allowed.each_ref().map(String::as_str));
    let refused = [
        "O=@P/out; cd @H; echo x > $O",
        "O=@N; D=@H; cd $D; echo x > $O",
        "O=@P/out; O=@N; D=@H; cd $D; echo x > $O",
        "D=@H; cd $D; O=*; echo x > $O",
        "D=@H; cd $D; echo x > $O",
        "D=@H; cd $D; O=$(cat f); echo x > $O",
        "O=@P/out; D=@H; cd $D; read O; echo x > $O",
        "D=@H; cd $D; echo x > *",
        "D=@F; O=new.md; cd $D; echo x > $O",
    ]
    .map(spell);
    all_refused(&fx, &refused.each_ref().map(String::as_str));
}

/// A variable or a glob after a `cd ..` is judged by the directory the `cd`
/// leaves, not by the parent of the hook's own directory.
#[test]
fn a_variable_after_a_relative_cd_follows_the_cds_followup() {
    let fx = fixture();
    let hook = fx.home.join("repo");
    std::fs::create_dir_all(&hook).expect("mkdir");
    let (p, f) = (plain(&fx), fenced(&fx));
    let run = |command: &str| {
        let command = command.replace("@P", &p.display().to_string());
        bash_in(&fx, &hook, &command.replace("@F", &f.display().to_string()))
    };
    for command in [
        "cd @P/sub && ls && cd .. && S=/srv/out; echo x > $S/a.log",
        "S=/srv/out; cd @P/sub; cd ..; echo x > $S/a.log",
        "S=/srv/out; D=@P/gone; cd $D/../sub; echo x > $S/a.log",
        "S=/srv/out; D=gone; cd @P/$D; cd ..; echo x > $S/a.log",
    ] {
        assert_eq!(run(command), None, "{command}");
    }
    for command in [
        "S=out; cd ..; echo x > $S/a.log",
        "S=out; cd sub; cd ../..; echo x > $S/a.log",
        "S=out; cd @F/sub; cd ..; echo x > $S/a.log",
        "S=out; cd @P; cd @F; echo x > $S/a.log",
        "S=out; env -C @F env -C sub tee $S/a.log",
        "S=out; D=@F/gone; cd $D/..; echo x > $S/a.log",
        "S=out; D=gone; cd @F/$D; cd ..; echo x > $S/a.log",
    ] {
        let reason = run(command).expect(command);
        assert!(reason.contains("rust-anchor"), "{command}: {reason}");
    }
}

/// A directory option with one value the guard reads and one it does not is an
/// unknown directory, so a protected name is refused there.
#[test]
fn a_program_directory_is_judged_by_all_its_values_followup() {
    let fx = fixture();
    all_refused(
        &fx,
        &[
            "D=@P; D=$(cat f); env -C $D tee config.toml",
            "D=@P; read D; env -C $D tee config.toml",
            "D=@P; D=$(cat f); sudo -D \"$D\" tee config.toml",
            "D=@P; D=$(cat f); env -C $D/sub tee config.toml",
            "S=sub; S=$(cat f); env -C @P/$S tee config.toml",
            "S=sub; S=$(cat f); D=@P/$S; env -C $D tee config.toml",
            "D=@P; D=$X; env -C $D tee config.toml",
            "D=@P; D=~bob; env -C $D tee config.toml",
            "env -C \"${D:-@P}\" tee config.toml",
            "read HOME; env -C ~/x tee config.toml",
        ],
    );
}

/// One directory option the guard cannot read leaves the command in an unknown
/// directory, whatever other directories it names.
#[test]
fn several_program_directories_are_judged_together_followup() {
    let fx = fixture();
    all_refused(
        &fx,
        &[
            "D=@P; D=$(cat f); env -C @P env -C $D tee config.toml",
            "D=@P; D=$(cat f); env -C $D env -C sub tee config.toml",
            "D=@P; D=$(cat f); env -C $D ls; env -C @P tee config.toml",
            "D=@P; D=$(cat f); sudo -D $D env -C @P tee config.toml",
        ],
    );
}

/// The neighbours of a partly read directory option: a `cd`, an option with no
/// value the guard reads, and a spelled fenced tree stay refused; a directory
/// the guard reads in full, and an ordinary name, stay allowed.
#[test]
fn the_neighbours_of_a_program_directory_keep_their_verdict_followup() {
    let fx = fixture();
    all_refused(
        &fx,
        &[
            "D=@P; D=$(cat f); cd $D; tee config.toml",
            "D=$(cat f); env -C $D tee config.toml",
            "read D; env -C $D tee config.toml",
            "D=@P; D=$(cat f); cd $D; env -C @P tee config.toml",
            "D=@P; D=$(cat f); env -C $D sh -c 'cd sub; echo x > config.toml'",
            "D=@F; D=$(cat f); env -C $D tee new.md",
            "D=@P; D=$D/sub; env -C $D tee config.toml",
        ],
    );
    all_allowed(
        &fx,
        &[
            "D=@P; env -C $D tee config.toml",
            "D=@P; D=@P/sub; env -C $D tee config.toml",
            "P=@P; D=$P/sub; env -C \"$D\" tee config.toml",
            "D=@P; env -C \"${D:?}\" tee config.toml",
            "D=@P; echo \"D=$D\"; env -C $D tee config.toml",
            "for d in @P @P/sub; do env -C $d tee config.toml; done",
            "env -C \"$PWD/sub\" tee config.toml",
            "env -C \"$HOME/x\" tee config.toml",
            "env -C ~/x tee config.toml",
            "D=@P; D=$(cat f); env -C $D tee new.md",
        ],
    );
}

/// A fallback word is one value of a directory option and the variable is the
/// other: where the command does not assign it, `HOME` and `PWD` included, the
/// option is an unknown directory.
#[test]
fn a_program_directory_with_a_fallback_is_judged_by_all_its_values_followup() {
    let fx = fixture();
    all_refused(
        &fx,
        &[
            "env -C \"${HOME:-/tmp}/.trusty-mpm\" tee config.toml", // path-literal: allow (guard input)
            "sudo -D \"${HOME:-/tmp}/.trusty-mpm\" tee config.toml", // path-literal: allow (guard input)
            "env -C \"${HOME:-@P}/x\" tee config.toml",
            "env -C \"${HOME-@P}/x\" tee config.toml",
            "env --chdir=\"${HOME:-@P}/x\" tee config.toml",
            "sudo --chdir=\"${HOME-@P}/x\" tee config.toml",
            "env -C \"${PWD:-@P}/x\" tee config.toml",
            "sudo -D \"${PWD-@P}/x\" tee config.toml",
            "D=\"${HOME:-@P}/x\"; env -C \"$D\" tee config.toml",
            "env -C @P env -C \"${HOME:-@P}/x\" tee config.toml",
        ],
    );
}

/// The neighbours of a directory option with a fallback word: the plain
/// variable keeps its verdict, and an ordinary name stays allowed.
#[test]
fn the_neighbours_of_a_fallback_directory_keep_their_verdict_followup() {
    let fx = fixture();
    all_refused(
        &fx,
        &[
            "env -C \"$HOME/.trusty-mpm\" tee config.toml", // path-literal: allow (guard input)
            "env -C \"${HOME}/.trusty-mpm\" tee config.toml", // path-literal: allow (guard input)
            "env -C \"${HOME:=@P}/x\" tee config.toml",
            "env -C \"${X:-@P}\" tee config.toml",
        ],
    );
    all_allowed(
        &fx,
        &[
            "env -C \"${HOME}/x\" tee config.toml",
            "env -C \"${PWD}/sub\" tee config.toml",
            "env -C \"${HOME:-/tmp}/x\" tee new.md",
            "sudo -D \"${PWD:-/tmp}\" tee new.md",
            "D=@P; env -C \"${D:-@P/sub}\" tee config.toml",
        ],
    );
}

/// `run` in a loop whose `$d` takes 66 values, more than one word may take.
fn looped(run: &str) -> String {
    let dirs: String = (0..66).map(|n| format!(" @P/{n}")).collect();
    format!("for d in{dirs}; do {run}; done")
}

/// A `cd` or a directory option with more readings than the limit is one the
/// guard does not know, not a reason to refuse an ordinary write.
#[test]
fn an_ordinary_write_in_many_directories_stays_allowed_followup() {
    let fx = fixture();
    let nested = "for a in 1 2 3 4 5 6 7 8 9; do for b in 1 2 3 4 5 6 7 8; do \
                  (cd @P/$a/$b && make > @P/log); done; done";
    let loops = [
        "(cd $d && make > @P/log)",
        "(cd $d && echo x > new.md)",
        "cd \"$d\"; sed -i s/a/b/ new.md",
        "env -C $d tee new.md",
        "sudo -D $d tee new.md",
    ]
    .map(looped);
    let mut commands: Vec<&str> = loops.iter().map(String::as_str).collect();
    commands.extend([nested, "D=@P; D=$D/sub; cd $D; echo x > new.md"]);
    all_allowed(&fx, &commands);
}

/// Beside a directory with too many readings, a write the guard refuses in an
/// unread directory, or through too many readings of its own, stays refused.
#[test]
fn a_protected_write_in_many_directories_stays_refused_followup() {
    let fx = fixture();
    let loops = [
        "(cd $d && echo x > config.toml)",
        "(cd $d && cp @P/a.md .)",
        "(cd $d && echo x > *)",
        "env -C $d tee config.toml",
        "(cd $d && echo x > $d/new.md)",
        "echo x > $d",
        "(cd $d && ls); cd @F; echo x > new.md",
        "(cd $d && ls); env -C @F tee new.md",
    ]
    .map(looped);
    let commands: Vec<&str> = loops.iter().map(String::as_str).collect();
    let unread = [
        "cd \"$X\" && echo x > config.toml",
        "cd \"$X\" && cp @P/a.md .",
        "cd \"$X\" && echo x > *",
    ];
    all_refused(&fx, &commands);
    all_refused(&fx, &unread);
}

/// #13887: a variable the shell resets (`PWD` at a `cd`) or removes (`unset`,
/// `local`, `env -u`) holds no value the guard reads, so a relative write
/// through it after a `cd` into a fenced tree is refused.
#[test]
fn a_variable_the_shell_resets_or_removes_is_unread_13887() {
    let fx = fixture();
    all_refused(
        &fx,
        &[
            "D=@F; PWD=@P; cd $D; echo x > $PWD/new.md",
            "D=@F; O=@P/out; unset O; cd $D; echo x > ${O}new.md",
            "D=@F; O=@P/out; unset -v O; cd $D; echo x > ${O}new.md",
            "D=@F; O=@P/out; f() { local O; cd $D; echo x > ${O}new.md; }; f",
            "D=@F; O=@P/out; cd $D; env -u O sh -c 'echo x > ${O}new.md'",
            "D=@F; O=@P/out; cd $D; env --unset=O sh -c 'echo x > ${O}new.md'",
        ],
    );
    all_allowed(
        &fx,
        &[
            "PWD=@P; echo x > $PWD/new.md",
            "D=@F; O=@P/out; cd $D; echo x > $O",
            "D=@F; O=@P/out; cd $D; echo x > ${O}new.md",
        ],
    );
}

/// #13887: a value word splitting can split (a blank in it, or an `IFS`
/// character) is unread; an ordinary value keeps its verdict.
#[test]
fn a_variable_word_splitting_can_split_is_unread_13887() {
    let fx = fixture();
    all_refused(
        &fx,
        &[
            "D=@F; O=\"@P/a new.md\"; cd $D; tee $O",
            "D=@F; O=@P/out; IFS=/; cd $D; tee $O",
        ],
    );
    all_allowed(&fx, &["D=@F; O=@P/out; cd $D; tee $O"]);
}

/// #13887: an array, an array element or a name reference holds a value the
/// guard does not read.
#[test]
fn an_array_or_nameref_variable_is_unread_13887() {
    let fx = fixture();
    all_refused(
        &fx,
        &[
            "D=@F; O=(new.md); cd $D; echo x > $O",
            "D=@F; O=@P/out; O[0]=new.md; cd $D; echo x > $O",
            "D=@F; R=new.md; declare -n O=R; cd $D; echo x > $O",
        ],
    );
}

/// #13887: an append repeated in a loop and an attached `printf -vNAME`
/// leave a directory option the guard does not know.
#[test]
fn a_repeated_append_or_attached_printf_is_unread_13887() {
    let fx = fixture();
    let holder = fx.anchor.parent().expect("parent");
    std::fs::create_dir_all(holder.join("a/b")).expect("mkdir a/b");
    all_refused(
        &fx,
        &[
            "D=@H/a/b; for i in 1 2; do D+=/..; done; env -C $D tee config.toml",
            "D=@H/a/b; for i in 1 2; do D=$D/..; done; env -C $D tee config.toml",
            "D=@P; printf -vD %s @H; env -C $D tee config.toml",
        ],
    );
    all_allowed(
        &fx,
        &[
            "D=@P; env -C $D tee config.toml",
            "D=@P; for i in 1 2; do echo $i; done; env -C $D tee config.toml",
        ],
    );
}

/// #13887: an append in a function body, a zsh `repeat` or a zsh short
/// `for` runs more than once without a `do`.
#[test]
fn an_append_in_a_function_or_zsh_repeat_is_unread_13887() {
    let fx = fixture();
    let holder = fx.anchor.parent().expect("parent");
    std::fs::create_dir_all(holder.join("a/b")).expect("mkdir a/b");
    all_refused(
        &fx,
        &[
            "D=@H/a/b; f() { D+=/..; }; f; f; env -C $D tee config.toml",
            "D=@H/a/b; function f { D+=/..; }; f; f; env -C $D tee config.toml",
            "D=@H/a/b; f() D+=/..; f; f; env -C $D tee config.toml",
            "D=@H/a/b; repeat 2 D+=/..; env -C $D tee config.toml",
            "D=@H/a/b; for i (1 2) D+=/..; env -C $D tee config.toml",
            "D=@H/a/b; for i in 1 2; { D+=/..; }; env -C $D tee config.toml",
        ],
    );
    all_allowed(
        &fx,
        &["D=@P; f() { echo x; }; f; f; env -C $D tee config.toml"],
    );
}

/// #13887: a `HOME` or `PWD` fallback is unread even where the command
/// assigns the name, as a child's or a skipped assignment leaves the
/// inherited value in place.
#[test]
fn an_assigned_home_does_not_hide_the_inherited_one_13887() {
    let fx = fixture();
    all_refused(
        &fx,
        &[
            "HOME=@P true; env -C \"${HOME:-@P}/x\" tee config.toml",
            "false && HOME=@P; env -C \"${HOME:-@P}/x\" tee config.toml",
            "PWD=@P true; env --chdir=\"${PWD-@P}/x\" tee config.toml",
            "HOME=@P true; sudo -D \"${HOME-@P}/x\" tee config.toml",
        ],
    );
    all_allowed(
        &fx,
        &[
            "D=@P; env -C \"${D:-@P/sub}\" tee config.toml",
            "env -C \"${HOME:-/tmp}/x\" tee new.md",
        ],
    );
}

/// #13941: a `trap` handler runs before each command (DEBUG) or at each
/// failure (ERR), so a name it assigns holds a value the guard does not read.
#[test]
fn an_assignment_in_a_trap_handler_is_unread_13941() {
    let fx = fixture();
    let holder = fx.anchor.parent().expect("parent");
    std::fs::create_dir_all(holder.join("a/b")).expect("mkdir a/b");
    all_refused(
        &fx,
        &[
            "D=@H/a/b; trap 'D+=/..' DEBUG; true; true; env -C $D tee config.toml",
            "D=@H/a/b; trap 'D+=/..' ERR; false; false; env -C $D tee config.toml",
            "D=@H/a/b; trap -- 'D=$D/..' DEBUG; true; env -C $D tee config.toml",
        ],
    );
}

/// #13941: an alias body runs at each use of the alias name, and every
/// operand of `alias` is a body, even after one whose value ends in `;`.
#[test]
fn an_assignment_in_an_alias_body_is_unread_13941() {
    let fx = fixture();
    let holder = fx.anchor.parent().expect("parent");
    std::fs::create_dir_all(holder.join("a/b")).expect("mkdir a/b");
    all_refused(
        &fx,
        &[
            "D=@H/a/b; shopt -s expand_aliases; alias up='D+=/..'; up; up; env -C $D tee config.toml",
            "D=@H/a/b; alias up='D+=/..' ll='ls -l'; up; up; env -C $D tee config.toml",
            "D=@H/a/b; alias x='true;' up='D+=/..'; up; up; env -C $D tee config.toml",
        ],
    );
}

/// #13941: `${NAME::=word}` (zsh), `${NAME:=word}` and `${NAME=word}` assign
/// `NAME` inside a word.
#[test]
fn a_default_assignment_in_a_word_is_unread_13941() {
    let fx = fixture();
    all_refused(
        &fx,
        &[
            "D=@P; : ${D::=@H}; env -C $D tee config.toml",
            "D=@P; echo ${D::=@H} > /dev/null; env -C $D tee config.toml",
            "D=@P; D=; : ${D:=@H}; env -C $D tee config.toml",
            "D=@P; D=; : ${D=@H}; env -C $D tee config.toml",
        ],
    );
}

/// #13941: a `source` or `.` file may assign any name, so every name the
/// command assigns is unread after one in command position.
#[test]
fn a_sourced_file_leaves_every_assigned_name_unread_13941() {
    let fx = fixture();
    all_refused(
        &fx,
        &[
            "D=@P; source ./x.sh; env -C $D tee config.toml",
            "D=@P; . ./x.sh; env -C $D tee config.toml",
            "D=@P; true && . ./x.sh; env -C $D tee config.toml",
            "D=@P; command -p . ./x.sh; env -C $D tee config.toml",
            "D=@P; case $x in *) . ./x.sh ;; esac; env -C $D tee config.toml",
            "D=@P; noglob . f; env -C $D tee config.toml",
        ],
    );
}

/// #13941: a redirect before `.` or `source` leaves it in command position;
/// each spelling sources `./x.sh` in zsh 5.9, which changes `D`. A redirect
/// whose `.` is an operand still sources nothing.
#[test]
fn a_redirect_before_a_source_word_is_skipped_13941() {
    let fx = fixture();
    all_refused(
        &fx,
        &[
            "D=@P; >/dev/null . ./x.sh; env -C $D tee config.toml",
            "D=@P; 2>&1 . ./x.sh; env -C $D tee config.toml",
            "D=@P; > /dev/null . ./x.sh; env -C $D tee config.toml",
            "D=@P; 2> /dev/null source ./x.sh; env -C $D tee config.toml",
            "D=@P; >>/dev/null . ./x.sh; env -C $D tee config.toml",
            "D=@P; </dev/null . ./x.sh; env -C $D tee config.toml",
            "D=@P; &>/dev/null . ./x.sh; env -C $D tee config.toml",
            "D=@P; >|/dev/null . ./x.sh; env -C $D tee config.toml",
            "D=@P; 1>&2 . ./x.sh; env -C $D tee config.toml",
            "D=@P; >> /dev/null 2>&1 source ./x.sh; env -C $D tee config.toml",
            "D=@P; true && >/dev/null . ./x.sh; env -C $D tee config.toml",
            // #13941: `repeat N` and the zsh precommand `-` run the source.
            "D=@P; repeat 1 . ./x.sh; env -C $D tee config.toml",
            "D=@P; repeat 1 >/dev/null . ./x.sh; env -C $D tee config.toml",
            "D=@P; - . ./x.sh; env -C $D tee config.toml",
            "D=@P; 2>/dev/null - . ./x.sh; env -C $D tee config.toml",
            "D=@P; noglob - . ./x.sh; env -C $D tee config.toml",
        ],
    );
    all_allowed(
        &fx,
        &[
            "D=@P; print >/dev/null .; env -C $D tee config.toml",
            "D=@P; print > /dev/null .; env -C $D tee config.toml",
            "D=@P; ls 2>&1 .; env -C $D tee config.toml",
        ],
    );
}

/// #13941 Option 1: zsh glob-qualifier code (`e`, `+NAME`, a `$` in the
/// list, `(#q`) may assign any name, so every assigned name is unread. Each
/// spelling below runs its code in zsh 5.9.
#[test]
fn zsh_glob_qualifier_code_leaves_every_assigned_name_unread_13941() {
    let fx = fixture();
    all_refused(
        &fx,
        &[
            "D=@P; print *(e:'D=@H':); env -C $D tee config.toml",
            "D=@P; print *(.e:'D=@H':); env -C $D tee config.toml",
            "D=@P; print *(N''e:'D=@H':); env -C $D tee config.toml",
            "D=@P; print a(e|D=@H|); env -C $D tee config.toml",
            "D=@P; print *(e\nD=@H\n); env -C $D tee config.toml",
            "D=@P; print '*'(+f); env -C $D tee config.toml",
            "D=@P; print *(\\+f); env -C $D tee config.toml",
            "D=@P; q=e; print *($q:'D=@H':); env -C $D tee config.toml",
            "D=@P; print *($'\\x65':'D=@H':); env -C $D tee config.toml",
            "D=@P; setopt extendedglob; print *(#qe:'D=@H':); env -C $D tee config.toml",
            "D=@P; print 'x<'(e:'D=@H':); env -C $D tee config.toml",
            "D=@P; print a=(e:'D=@H':); env -C $D tee config.toml",
            // #13941: the `)` in the code ends the paired list early.
            "D=@P; print *(e:'case a in a)D=@H;;esac':); env -C $D tee config.toml",
        ],
    );
}

/// #13992: a zsh array assignment at offset 0 of the command is not
/// qualifier code, so an `e` and a delimiter in its elements leave `D` read.
#[test]
fn an_array_assignment_keeps_the_assigned_names_read_13992() {
    let fx = fixture();
    all_allowed(
        &fx,
        &["path=(/private/var/e $path); D=@P; env -C $D tee config.toml"],
    );
}

/// #13992: qualifier code inside array elements, or a `name=(` word that is
/// not at offset 0 of the command, still leaves every assigned name unread.
#[test]
fn qualifier_code_in_or_beside_an_array_assignment_is_refused_13992() {
    let fx = fixture();
    all_refused(
        &fx,
        &[
            "D=@P; a=( *(e:'D=@H':) ); env -C $D tee config.toml",
            "D=@P; print x\\;a=(e:'D=@H':); env -C $D tee config.toml",
            "D=@P; print x >&a=(e:'D=@H':); env -C $D tee config.toml",
            "D=@P; print x >&|a=(e:'D=@H':); env -C $D tee config.toml",
            "D=@P; print x 2>&| a=(e:'D=@H':); env -C $D tee config.toml",
            "D=@P; print x \\\na=(e:'D=@H':); env -C $D tee config.toml",
            "D=@P; a=(e:'D=@H':); env -C $D tee config.toml",
            "b=(x;a=(e:'D=@H':)); D=@P; env -C $D tee config.toml",
            "D=@P; print ${x:-;a=(e:'D=@H':)}; env -C $D tee config.toml",
        ],
    );
}

/// #13941 Option 1: a qualifier-code refusal says how to rephrase, and a
/// `mktemp` name is refused too, since qualifier code can reassign it.
#[test]
fn a_qualifier_code_refusal_says_how_to_rephrase_13941() {
    let command = "D=$(mktemp -d); grep -E '(e|es)' f > $D/out.txt";
    let reason = opaque_dest(command).expect("refused");
    assert!(reason.contains("#13941"), "{reason}");
    assert!(reason.contains("grep -f FILE"), "{reason}");
    assert!(reason.contains("literal absolute path"), "{reason}");
    // The same shape with the regex out of the command line passes.
    let clean = "D=$(mktemp -d); grep -E -f pat.txt f > $D/out.txt";
    assert_eq!(opaque_dest(clean), None);
}

/// #13941: a handler or alias that assigns nothing, a `.` operand, and a
/// default form that does not assign keep their verdict.
#[test]
fn ordinary_trap_alias_and_dot_words_keep_their_verdict_13941() {
    let fx = fixture();
    all_allowed(
        &fx,
        &[
            "D=@P; trap 'echo hi' DEBUG; env -C $D tee config.toml",
            "D=@P; alias ll='ls -l'; env -C $D tee config.toml",
            "D=@P; cp a .; env -C $D tee config.toml",
            "D=@P; ls -la -- .; env -C $D tee config.toml",
            "D=@P; echo ${D:-x}; env -C $D tee config.toml",
            "D=@P; print *(.N); env -C $D tee config.toml",
        ],
    );
}

/// #13941: a sourced file or glob-qualifier code may change `PWD`, `HOME`,
/// `TMPDIR` or `PATH`, so an inherited one is unread after it.
#[test]
fn unseen_code_leaves_the_inherited_environment_unread_13941() {
    let fx = fixture();
    all_refused(
        &fx,
        &[
            ". ./x.sh; env -C $PWD/sub tee config.toml",
            ". ./x.sh; env -C \"$HOME/x\" tee config.toml",
            ". ./x.sh; env -C ~/x tee config.toml",
            "print *(e:'cd @H':); env -C $PWD tee config.toml",
        ],
    );
    all_allowed(
        &fx,
        &[
            ". ./x.sh; env -C @P tee config.toml",
            "env -C \"${PWD}/sub\" tee config.toml",
        ],
    );
}

/// #13941: a handler body that takes its code from an expansion may change any
/// name, so every name the command assigns is unread.
#[test]
fn a_handler_body_the_guard_cannot_read_leaves_assigned_names_unread() {
    let fx = fixture();
    all_refused(
        &fx,
        &[
            "D=@P; h='D+=/..'; trap $h DEBUG; true; env -C $D tee config.toml",
            "D=@P; h='D=@H'; trap \"$h\" DEBUG; true; env -C $D tee config.toml",
            "D=@P; h='D=$D/..'; trap '$h' DEBUG; true; env -C $D tee config.toml",
            "D=@P; trap \"${h}\" DEBUG; true; env -C $D tee config.toml",
            "D=@P; trap ': ; $h' DEBUG; true; env -C $D tee config.toml",
            "D=@P; trap ':;$h' DEBUG; true; env -C $D tee config.toml",
            "D=@P; trap '$=h' DEBUG; true; env -C $D tee config.toml",
            "D=@P; trap \"$(cat h)\" DEBUG; true; env -C $D tee config.toml",
            "D=@P; trap -- \"$h\" DEBUG; true; env -C $D tee config.toml",
            "D=@P; trap 2>/dev/null \"$h\" DEBUG; true; env -C $D tee config.toml",
            "D=@P; trap ':\n$h' DEBUG; true; env -C $D tee config.toml",
            "D=@P; trap '\nD+=/..\n' DEBUG; true; env -C $D tee config.toml",
        ],
    );
}

/// #13941: the shell expands a body in double quotes when it installs it, so a
/// value that holds shell syntax becomes code.
#[test]
fn a_double_quoted_handler_body_with_code_in_a_value_is_unread() {
    let fx = fixture();
    all_refused(
        &fx,
        &[
            "D=@P; h='; D+=/..'; trap \": $h\" DEBUG; true; env -C $D tee config.toml",
            "D=@P; h='; D+=/..'; g=$h; trap \": $g\" DEBUG; true; env -C $D tee config.toml",
            "D=@P; read h; trap \": $h\" DEBUG; true; env -C $D tee config.toml",
            "D=@P; trap \": ${h:-x}\" DEBUG; true; env -C $D tee config.toml",
            "D=@P; trap \": $1\" DEBUG; true; env -C $D tee config.toml",
        ],
    );
}

/// #13941: an alias body is read as a handler body is.
#[test]
fn an_alias_body_the_guard_cannot_read_leaves_assigned_names_unread() {
    let fx = fixture();
    all_refused(
        &fx,
        &[
            "D=@P; h='D+=/..'; alias up=\"$h\"; up; env -C $D tee config.toml",
            "D=@P; alias up='$h'; up; env -C $D tee config.toml",
            "D=@P; h='; D+=/..'; alias up=\": $h\"; up; env -C $D tee config.toml",
        ],
    );
}

/// #13941: a function a handler names changes a name in every spelling of its
/// body.
#[test]
fn a_named_handler_function_change_is_unread() {
    let fx = fixture();
    let holder = fx.anchor.parent().expect("parent");
    std::fs::create_dir_all(holder.join("a/b")).expect("mkdir a/b");
    all_refused(
        &fx,
        &[
            "D=@H/a/b; f() { D+=/..; }; trap f DEBUG; true; env -C $D tee config.toml",
            "D=@H/a/b; function f { D+=/..; }; trap f DEBUG; true; env -C $D tee config.toml",
            "D=@H/a/b; f(){D+=/..}; trap f DEBUG; true; env -C $D tee config.toml",
            "D=@H/a/b; h='D+=/..'; functions[f]=$h; trap f DEBUG; true; env -C $D tee config.toml",
        ],
    );
}

/// #13941: a handler the guard can read, and a call that installs none, keep
/// the assigned names read.
#[test]
fn ordinary_handlers_keep_their_verdict() {
    let fx = fixture();
    all_allowed(
        &fx,
        &[
            "D=@P; tmp=$(mktemp -d); trap 'rm -rf \"$tmp\"' EXIT; env -C $D tee config.toml",
            "D=@P; tmp=$(mktemp -d); trap \"rm -rf $tmp\" EXIT; env -C $D tee config.toml",
            "D=@P; tmp=$(mktemp -d); f=$tmp/x; trap \"rm -f $f\" EXIT; env -C $D tee config.toml",
            "D=@P; trap 'kill $pid 2>/dev/null' EXIT INT TERM; env -C $D tee config.toml",
            "D=@P; trap 'echo x >&$fd' EXIT; env -C $D tee config.toml",
            "D=@P; trap - \"$sig\"; env -C $D tee config.toml",
            "D=@P; trap '' PIPE; env -C $D tee config.toml",
            "D=@P; trap INT; env -C $D tee config.toml",
            "D=@P; trap \"kill $$\" EXIT; env -C $D tee config.toml",
            "D=@P; trap 'echo \"failed at $LINENO\"' ERR; env -C $D tee config.toml",
            "D=@P; alias g='git -C \"$repo\"'; env -C $D tee config.toml",
        ],
    );
    // #13972: a handler that calls a function is code the guard does not read,
    // so the relative delete in that function is refused.
    let row = "D=@P; cleanup() { rm -f x; }; trap cleanup EXIT; env -C $D tee config.toml";
    each(&fx, &[row], |command, verdict| {
        let reason = verdict.unwrap_or_else(|| panic!("allowed: {command}"));
        for part in [
            "(#13972)",
            "starts in the working directory",
            "Use a literal absolute path, or run the write in its own command",
        ] {
            assert!(reason.contains(part), "{command}: no {part:?} in: {reason}");
        }
    });
}

/// #13941: a handler the guard cannot read may change the inherited names too.
#[test]
fn an_unread_handler_leaves_the_inherited_environment_unread() {
    let fx = fixture();
    all_refused(
        &fx,
        &[
            "trap \"$h\" DEBUG; env -C $PWD/sub tee config.toml",
            "trap \"$h\" DEBUG; env -C \"$HOME/x\" tee config.toml",
            "trap \"$h\" DEBUG; env -C ~/x tee config.toml",
            "trap \"$h\" DEBUG; env -C \"$TMPDIR/x\" tee config.toml",
        ],
    );
}

/// #13941: a value zsh reads as a pattern may hold qualifier code, so every
/// assigned name and the inherited ones are unread.
#[test]
fn a_run_time_pattern_leaves_every_assigned_name_unread() {
    let fx = fixture();
    all_refused(
        &fx,
        &[
            "D=@P; print $~q; env -C $D tee config.toml",
            "D=@P; print ${~q}; env -C $D tee config.toml",
            "D=@P; setopt globsubst; print $q; env -C $D tee config.toml",
            "D=@P; emulate sh; print $q; env -C $D tee config.toml",
            "print $~q; env -C \"$HOME/x\" tee config.toml",
        ],
    );
    all_allowed(
        &fx,
        &[
            "D=@P; [[ $a =~ $re ]]; env -C $D tee config.toml",
            "D=@P; emulate zsh; env -C $D tee config.toml",
            "D=@P; set -euo pipefail; env -C $D tee config.toml",
        ],
    );
}
