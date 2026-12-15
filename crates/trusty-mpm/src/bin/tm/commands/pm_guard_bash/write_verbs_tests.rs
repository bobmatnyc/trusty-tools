//! #13078: the files `touch`, `tar -x -C`, `curl -o`/`-O` and a `find -exec`
//! command write, and a write verb read after `case … in x)`, `then`, `else`
//! or `do`, through [`shell_write_targets`] as the write boundary reads them.

use super::super::write_targets::shell_write_targets;

fn targets(command: &str) -> Vec<String> {
    shell_write_targets(command, &|_| false).unwrap_or_else(|e| panic!("`{command}`: {e}"))
}

// #13078: every `touch` operand is a file it creates or stamps; the value of
// `-t`, `-d`, `-r` or `-A`, glued or not, is never one.
#[test]
fn write_targets_read_touch_operands_13078() {
    for (command, want) in [
        ("touch src/lib.rs", vec!["src/lib.rs"]),
        ("touch -c src/a.rs src/b.rs", vec!["src/a.rs", "src/b.rs"]),
        ("touch -t 202601010000 src/lib.rs", vec!["src/lib.rs"]),
        ("touch -ct202601010000 src/lib.rs", vec!["src/lib.rs"]),
        ("touch -r ref.rs src/lib.rs", vec!["src/lib.rs"]),
        ("touch -d yesterday -- src/lib.rs", vec!["src/lib.rs"]),
        ("touch --reference ref.rs src/lib.rs", vec!["src/lib.rs"]),
        ("touch --date=now src/lib.rs", vec!["src/lib.rs"]),
        ("sudo touch src/lib.rs", vec!["src/lib.rs"]),
    ] {
        assert_eq!(targets(command), want, "{command}");
    }
}

// #13078: an extraction writes each named member under the `-C` directory in
// force (`--directory`, glued, and the dashless first word too), and names the
// directory itself; create and list modes only read from `-C`.
#[test]
fn write_targets_read_tar_extract_destination_13078() {
    for (command, want) in [
        ("tar -xf a.tar -C out", vec!["out"]),
        ("tar -xf a.tar -Cout", vec!["out"]),
        ("tar -x -f a.tar --directory=out", vec!["out"]),
        (
            "tar -xzf a.tgz -C out/ src/lib.rs",
            vec!["out/", "out/src/lib.rs"],
        ),
        (
            "tar xf a.tar -C out src/lib.rs",
            vec!["out", "out/src/lib.rs"],
        ),
        (
            "tar --extract --file a.tar --directory out src/lib.rs",
            vec!["out", "out/src/lib.rs"],
        ),
        ("tar -xf a.tar src/lib.rs", vec!["src/lib.rs"]),
    ] {
        assert_eq!(targets(command), want, "{command}");
    }
    for command in [
        "tar -cf - -C src .",
        "tar -czf - -C out lib.rs",
        "tar -tf a.tar -C out",
        "tar cf - src",
    ] {
        assert_eq!(targets(command), Vec::<String>::new(), "{command}");
    }
}

// #13078: `-o`/`--output` name the file (clustered, glued, behind a valued
// option); `-O` writes the URL's last path segment; `--output-dir` places
// both. Standard output (`-o -`, no `-o`) writes no file.
#[test]
fn write_targets_read_curl_output_13078() {
    for (command, want) in [
        (
            "curl -o src/lib.rs https://example.com/x",
            vec!["src/lib.rs"],
        ),
        (
            "curl -sSLo src/lib.rs https://example.com/x",
            vec!["src/lib.rs"],
        ),
        (
            "curl -osrc/lib.rs https://example.com/x",
            vec!["src/lib.rs"],
        ),
        (
            "curl --output src/lib.rs https://example.com/x",
            vec!["src/lib.rs"],
        ),
        (
            "curl -H 'X-A: b' -o src/lib.rs https://example.com/x",
            vec!["src/lib.rs"],
        ),
        ("curl -O https://example.com/a/lib.rs", vec!["lib.rs"]),
        (
            "curl --remote-name https://example.com/a/lib.rs?v=1",
            vec!["lib.rs"],
        ),
        (
            "curl --output-dir src -O https://example.com/a/lib.rs",
            vec!["src/lib.rs"],
        ),
        (
            "curl --output-dir out -o lib.rs https://example.com/x",
            vec!["out/lib.rs"],
        ),
    ] {
        assert_eq!(targets(command), want, "{command}");
    }
    for command in [
        "curl https://example.com/a/lib.rs",
        "curl -o - https://example.com/x",
        "curl -s https://example.com/a/lib.rs",
        "curl -O https://example.com/",
    ] {
        assert_eq!(targets(command), Vec::<String>::new(), "{command}");
    }
}

// #13078: each `-exec`/`-execdir`/`-ok` command is read as a command of its
// own, so its copy, `touch` or `sh -c` redirect names the file; a read-only
// `-exec` names none.
#[test]
fn write_targets_read_find_exec_writes_13078() {
    for command in [
        "find . -name lib.rs -exec cp {} src/lib.rs \\;",
        "find . -name lib.rs -exec cp {} src/lib.rs ';'",
        "find . -name lib.rs -execdir touch src/lib.rs \\;",
        "find . -name x -exec sh -c 'echo y > src/lib.rs' \\;",
        "find . -name x -exec sh -c 'cp \"$1\" src/lib.rs' sh {} +",
        "find . -exec cat {} \\; -exec cp a.rs src/lib.rs \\;",
    ] {
        assert_eq!(targets(command), vec!["src/lib.rs"], "{command}");
    }
    for command in [
        "find . -name '*.rs'",
        "find . -name '*.rs' -exec cat {} +",
        "find . -name x -print",
    ] {
        assert_eq!(targets(command), Vec::<String>::new(), "{command}");
    }
}

// #13078: a `case` arm's `pattern)` and a `then`, `else` or `do` body word
// come before the program, so the verb after them is read.
#[test]
fn write_targets_read_a_verb_in_a_case_arm_or_body_13078() {
    for command in [
        "case x in x) cp a.rs src/lib.rs ;; esac",
        "case x in\n  x) cp a.rs src/lib.rs ;;\nesac",
        "case x in a) : ;; x) cp a.rs src/lib.rs ;; esac",
        "case x in x) curl -o src/lib.rs https://example.com/x ;; esac",
        "if true; then cp a.rs src/lib.rs; fi",
        "if false; then :; else cp a.rs src/lib.rs; fi",
        "for f in a; do cp a.rs src/lib.rs; done",
        "while false; do touch src/lib.rs; done",
        "if true; then tee src/lib.rs < a.rs; fi",
        // Still read: the redirect scan never looked for the program.
        "case x in x) echo y > src/lib.rs ;; esac",
    ] {
        assert_eq!(targets(command), vec!["src/lib.rs"], "{command:?}");
    }
}

// #13078 fail closed: each new verb, and a verb behind a lead word, that does
// not lex is refused, as an unlexable `cp` is; a `find -exec` nested past the
// guard's depth too. A missing option value names nothing, as before.
#[test]
fn write_targets_place_or_refuse_a_new_write_verb_13078() {
    let deep = format!(
        "{}cp a.rs src/lib.rs{}",
        "find . -exec ".repeat(12),
        " \\;".repeat(12)
    );
    for command in [
        "touch 'src/lib.rs",
        "tar -xf a.tar -C 'out",
        "curl -o 'src/lib.rs https://example.com/x",
        "find . -exec cp a.rs 'src/lib.rs \\;",
        "then cp a.rs 'src/lib.rs",
        "case x in x) cp a.rs 'src/lib.rs",
        deep.as_str(),
    ] {
        assert!(
            shell_write_targets(command, &|_| false).is_err(),
            "{command:?}"
        );
    }
    for command in [
        "touch",
        "touch -t",
        "tar -xf a.tar -C",
        "curl https://example.com/x -o",
        "find . -exec",
        "find . -exec \\;",
    ] {
        assert_eq!(targets(command), Vec::<String>::new(), "{command}");
    }
}
