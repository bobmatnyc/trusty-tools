//! #14813: the caller check of `panel_page` over a made process table.

use super::*;

fn argv(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_owned()).collect()
}

/// Process 10 is the caller; each entry of `chain` is the parent of the one before.
fn table(chain: &[&[&str]]) -> Processes {
    let chain: Vec<_> = chain.iter().map(|a| argv(a)).collect();
    Arc::new(move |pid| {
        let i = usize::try_from(pid - 10).map_err(io::Error::other)?;
        if i == 0 {
            return Ok((11, argv(&["trusty-browser", "mcp"])));
        }
        let found = chain.get(i - 1).cloned();
        let found = found.ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?;
        Ok((pid + 1, found))
    })
}

#[test]
fn the_nearest_claude_process_decides() {
    let own: &[&str] = &["/opt/bin/claude", "--name", "synthetic-lead"];
    let other: &[&str] = &["claude", "--name", "synthetic-worker"];
    let shell: &[&str] = &["/bin/sh", "-c", "claude --name synthetic-lead"];
    let cases: &[(&[&[&str]], bool)] = &[
        (&[own], true),
        (&[shell, own], true),
        (&[&["claude", "--name=synthetic-lead"]], true),
        // A session the Architect started is not the Architect.
        (&[other, own], false),
        (&[other], false),
        (&[&["claude"], own], false),
        // A similar name, a second name, and the name as another option's text.
        (&[&["claude", "--name", "synthetic-lead2"]], false),
        (&[&["claude", "--name", "Synthetic-Lead"]], false),
        (
            &[&["claude", "--name", "synthetic-lead", "--name", "x"]],
            false,
        ),
        (&[&["claude", "-p", "--name synthetic-lead"]], false),
        (&[&["claude", "--name"]], false),
        // No claude process at all, or one too far up.
        (&[shell], false),
        (&[], false),
        (&[shell, shell, shell, shell, shell, shell, own], false),
    ];
    for (chain, want) in cases {
        let got = is_session(Some(10), "synthetic-lead", &table(chain));
        assert_eq!(got, *want, "{chain:?}");
    }
    assert!(!is_session(None, "synthetic-lead", &table(&[own])));
}
