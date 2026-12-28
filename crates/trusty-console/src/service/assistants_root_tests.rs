//! Tests of `super::carry_root` (#13330). Every plist is an invented file in a
//! temporary folder; nothing reads the real LaunchAgents or runs launchctl.

use super::*;

/// A minimal launch agent plist whose environment block holds `env`.
fn plist(env: &str) -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\">\n<dict>\n  \
         <key>ProgramArguments</key>\n  <array>\n    <string>/opt/demo/bin</string>\n    \
         <string>serve</string>\n  </array>\n  <key>EnvironmentVariables</key>\n  <dict>\n    \
         <key>PATH</key>\n    <string>/usr/bin</string>\n{env}  </dict>\n</dict>\n</plist>\n"
    )
}

/// [`plist`] setting the root to `raw`, which is XML text.
fn rooted(raw: &str) -> String {
    plist(&var("TA_ASSISTANTS_DIR", raw))
}

/// [`plist`] setting the root to `raw` under the old name only.
fn old_rooted(raw: &str) -> String {
    plist(&var("TAGENT_ASSISTANTS_DIR", raw))
}

/// [`plist`] setting the root under both names.
fn both(new: &str, old: &str) -> String {
    plist(&(var("TAGENT_ASSISTANTS_DIR", old) + &var("TA_ASSISTANTS_DIR", new)))
}

/// Write `body` as the ask agent `id`'s plist in `dir`.
fn ask(dir: &Path, id: &str, body: impl AsRef<[u8]>) {
    let name = format!("com.trusty.assistants.ask.{id}.plist");
    std::fs::write(dir.join(name), body).expect("write the ask plist");
}

/// An environment block entry, `raw` being XML text.
fn var(key: &str, raw: &str) -> String {
    format!("    <key>{key}</key>\n    <string>{raw}</string>\n")
}

/// The variables added to the environment, and the note.
type Carried = (Vec<(String, String)>, Option<String>);

/// What `carry_root` adds over an empty environment, and its note.
fn carried(existing: Option<&str>, dir: &Path) -> Result<Carried> {
    let mut env = Vec::new();
    let note = carry_root(&mut env, existing, dir)?;
    Ok((env, note))
}

fn root_var(value: &str) -> Vec<(String, String)> {
    vec![("TA_ASSISTANTS_DIR".to_string(), value.to_string())]
}

/// #13330 criterion 1: the common root is written, unescaped, for a new
/// console plist and for one that sets none; other agents do not count.
#[test]
fn the_ask_agents_root_is_written() {
    let dir = tempfile::tempdir().expect("dir");
    ask(dir.path(), "demo-a", rooted("/srv/a &amp; b"));
    ask(dir.path(), "demo-b", rooted("/srv/a &amp; b"));
    let plan = dir.path().join("com.trusty.assistants.plan.plist");
    std::fs::write(plan, rooted("/srv/other")).expect("plan plist");

    let unset = plist("");
    for existing in [None, Some(unset.as_str())] {
        let (env, note) = carried(existing, dir.path()).expect("agreed");
        assert_eq!(env, root_var("/srv/a & b"));
        assert_eq!(note, None);
    }
}

/// #13330 criterion 1: with no agents folder, no ask agent, or none that sets
/// a root, nothing is written; the first root they share is.
#[test]
fn nothing_is_written_until_the_ask_agents_set_a_root() {
    let dir = tempfile::tempdir().expect("dir");
    let nothing: Carried = (Vec::new(), None);
    let missing = dir.path().join("missing");
    assert_eq!(carried(None, &missing).expect("no folder"), nothing);
    assert_eq!(carried(None, dir.path()).expect("no agent"), nothing);
    ask(dir.path(), "demo-a", plist(""));
    ask(dir.path(), "demo-b", rooted(""));
    assert_eq!(carried(None, dir.path()).expect("none sets it"), nothing);

    ask(dir.path(), "demo-a", rooted("/srv/a"));
    ask(dir.path(), "demo-b", rooted("/srv/a"));
    let (env, _) = carried(None, dir.path()).expect("agreed");
    assert_eq!(env, root_var("/srv/a"));
}

/// #13330 criterion 2: two roots, or a root beside the default, are refused
/// with both files named, and nothing is written.
#[test]
fn ask_agents_that_disagree_are_refused() {
    for other in [rooted("/srv/b"), plist("")] {
        let dir = tempfile::tempdir().expect("dir");
        ask(dir.path(), "demo-a", rooted("/srv/a"));
        ask(dir.path(), "demo-b", other);
        let mut env = Vec::new();
        let err = carry_root(&mut env, Some(&plist("")), dir.path())
            .expect_err("disagreement")
            .to_string();
        assert!(env.is_empty(), "{env:?}");
        for part in ["disagree", "ask.demo-a.plist", "ask.demo-b.plist", "/srv/a"] {
            assert!(err.contains(part), "{part}: {err}");
        }
    }
}

/// #13330 criterion 2: an ask plist that is binary, cut off, or holds a value
/// that is no string is refused by name, never read as "sets no root".
#[test]
fn an_unreadable_ask_plist_is_refused() {
    let cut = rooted("/srv/a");
    let cut = &cut[..cut.find("</string>\n  </dict>").expect("the value's end")];
    let number = plist("    <key>TA_ASSISTANTS_DIR</key>\n    <integer>7</integer>\n");
    let bodies: [&[u8]; 4] = [b"bplist00\xff\xfe", b"", cut.as_bytes(), number.as_bytes()];
    for body in bodies {
        let dir = tempfile::tempdir().expect("dir");
        ask(dir.path(), "demo-a", rooted("/srv/a"));
        ask(dir.path(), "demo-b", body);
        let err = carried(None, dir.path())
            .expect_err("unreadable")
            .to_string();
        assert!(err.contains("ask.demo-b.plist"), "{err}");
        assert!(err.contains("cannot read"), "{err}");
    }
}

/// #13330 criterion 3: a root set by hand survives a new run whatever the ask
/// agents say, and any difference is named.
#[test]
fn a_root_set_by_hand_is_kept_and_named() {
    let hand = rooted("/srv/hand");
    let cases = [
        (vec![rooted("/srv/hand")], None),
        (vec![rooted("/srv/a")], Some("/srv/a")),
        (vec![], Some("no ask agent sets one")),
        (vec![plist("")], Some("no ask agent sets one")),
        (vec![rooted("/srv/a"), rooted("/srv/b")], Some("disagree")),
        (vec![String::new()], Some("cannot read")),
    ];
    for (agents, said) in cases {
        let dir = tempfile::tempdir().expect("dir");
        for (i, body) in agents.iter().enumerate() {
            ask(dir.path(), &format!("demo-{i}"), body);
        }
        let (env, note) = carried(Some(&hand), dir.path()).expect("kept");
        assert_eq!(env, root_var("/srv/hand"));
        match said {
            None => assert_eq!(note, None),
            Some(said) => {
                let note = note.expect("a note");
                assert!(note.contains("/srv/hand") && note.contains(said), "{note}");
            }
        }
    }
}

/// #13330 criterion 3: a console root that cannot be read is refused, not lost.
#[test]
fn an_unreadable_console_root_is_refused() {
    let dir = tempfile::tempdir().expect("dir");
    let odd = plist("    <key>TA_ASSISTANTS_DIR</key>\n    <integer>7</integer>\n");
    let err = carried(Some(&odd), dir.path()).expect_err("unreadable");
    assert!(err.to_string().contains("existing plist"), "{err}");
}

/// #13330: an ask plist's root under the old name counts when the new name is
/// absent or empty, agrees with one under the new name, and is written as the
/// new name; it disagrees with an agent that sets none.
#[test]
fn the_old_name_counts_in_the_ask_plists() {
    let dir = tempfile::tempdir().expect("dir");
    ask(dir.path(), "demo-a", old_rooted("/srv/a"));
    ask(dir.path(), "demo-b", both("", "/srv/a"));
    ask(dir.path(), "demo-c", rooted("/srv/a"));
    let (env, note) = carried(None, dir.path()).expect("agreed");
    assert_eq!(env, root_var("/srv/a"));
    assert_eq!(note, None);

    ask(dir.path(), "demo-c", plist(""));
    let err = carried(None, dir.path()).expect_err("disagreement");
    assert!(err.to_string().contains("disagree"), "{err}");
}

/// #13330: a root set by hand under the old name, alone or beside an empty new
/// one, is kept and written as the new name.
#[test]
fn the_old_name_counts_in_the_console_plist() {
    let dir = tempfile::tempdir().expect("dir");
    ask(dir.path(), "demo-a", rooted("/srv/a"));
    for hand in [old_rooted("/srv/hand"), both("", "/srv/hand")] {
        let (env, note) = carried(Some(&hand), dir.path()).expect("kept");
        assert_eq!(env, root_var("/srv/hand"));
        let note = note.expect("a note");
        assert!(note.contains("/srv/hand"), "{note}");
        assert!(note.contains("/srv/a"), "{note}");
    }
}

/// #13330: with both names set, the new one wins in the ask plists and in the
/// console's.
#[test]
fn the_new_name_wins_over_the_old_one() {
    let dir = tempfile::tempdir().expect("dir");
    ask(dir.path(), "demo-a", both("/srv/a", "/srv/old"));
    let (env, _) = carried(None, dir.path()).expect("agreed");
    assert_eq!(env, root_var("/srv/a"));
    let hand = both("/srv/hand", "/srv/old");
    let (env, _) = carried(Some(&hand), dir.path()).expect("kept");
    assert_eq!(env, root_var("/srv/hand"));
}

/// #13330: every variable the new plist does not carry is named, never with
/// its value; the old root name only when its value was not used. Keys outside
/// the environment block do not count.
#[test]
fn dropped_variables_are_named_without_values() {
    let others = var("DEMO_TOKEN", "hidden") + &var("DEMO_BIND", "hidden");
    let old = var("TAGENT_ASSISTANTS_DIR", "/srv/old");
    let new = var("TA_ASSISTANTS_DIR", "/srv/new");
    let used = plist(&format!("{others}{old}"));
    assert_eq!(
        dropped_names(&used).expect("readable"),
        ["DEMO_BIND", "DEMO_TOKEN"]
    );
    let unused = plist(&format!("{others}{old}{new}"));
    assert_eq!(
        dropped_names(&unused).expect("readable"),
        ["DEMO_BIND", "DEMO_TOKEN", "TAGENT_ASSISTANTS_DIR"]
    );
}

/// #13330: the plist `service install` renders carries the ask agents' root,
/// and a second run over a hand-edited one keeps its root and arguments.
#[cfg(target_os = "macos")]
#[test]
fn the_rendered_console_plist_carries_the_root() {
    let dir = tempfile::tempdir().expect("dir");
    ask(dir.path(), "demo-a", rooted("/srv/a"));
    let path = dir.path().join("com.trusty.console.plist");
    let render = || {
        let mut cfg = trusty_common::launchd::LaunchdConfig {
            label: "com.trusty.console".to_string(),
            exe_path: "/opt/demo/trusty-console".into(),
            args: Vec::new(),
            log_dir: dir.path().join("logs"),
            keep_alive: trusty_common::launchd::KeepAlive::OnSuccess,
            throttle_interval: 10,
            env_vars: Vec::new(),
            fd_limit: None,
            working_directory: None,
        };
        crate::service::carry_over(&mut cfg, &path).expect("carry over");
        cfg.render_plist().expect("render")
    };
    let first = render();
    let entry = |root: &str| format!("<key>TA_ASSISTANTS_DIR</key>\n    <string>{root}</string>");
    assert!(first.contains(&entry("/srv/a")), "{first}");

    let hand = first.replace("/srv/a", "/srv/hand").replace(
        "<string>serve</string>",
        "<string>serve</string>\n    <string>--tailscale</string>",
    );
    std::fs::write(&path, hand).expect("hand edit");
    let second = render();
    assert!(second.contains(&entry("/srv/hand")), "{second}");
    assert!(second.contains("<string>--tailscale</string>"), "{second}");
}
