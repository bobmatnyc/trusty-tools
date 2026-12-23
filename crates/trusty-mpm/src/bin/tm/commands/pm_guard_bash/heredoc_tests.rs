//! Unit tests for [`super`], the here-document body scanner.

use super::*;

/// The body of a `<<'PY'` script — the #5356 reproduction — is claimed.
#[test]
fn heredoc_bodies_cover_a_quoted_delimiter_body() {
    let command = "python3 <<'PY'\nprint(len(k) > 3)\nPY";
    let bodies = HeredocBodies::scan(command);
    let gt = command.find('>').expect("comparison operator");
    assert!(bodies.contains(gt), "the script's `>` must be body content");
}

/// A redirect on the operator line stays live syntax.
#[test]
fn heredoc_bodies_exclude_the_operator_line() {
    let command = "python3 <<'PY' > out.rs\nprint(1)\nPY";
    let bodies = HeredocBodies::scan(command);
    let gt = command.find('>').expect("redirect");
    assert!(!bodies.contains(gt), "the operator line must stay live");
}

/// `<<<` is a here-string; nothing follows it as a body.
#[test]
fn heredoc_bodies_ignore_a_here_string() {
    let command = "grep x <<< 'a > b'\necho done > f.rs";
    let bodies = HeredocBodies::scan(command);
    let redirect = command.rfind('>').expect("redirect");
    assert!(!bodies.contains(redirect));
}

/// An unterminated delimiter — and an arithmetic `<<`, which looks the
/// same — claims nothing, so the pre-#5356 over-deny is preserved.
#[test]
fn heredoc_bodies_claim_nothing_when_unterminated() {
    let unterminated = "python3 <<'PY'\nprint(1)\n";
    assert!(!HeredocBodies::scan(unterminated).contains(20));
    let shift = "echo $((1 << 3))\necho x > f.rs";
    let redirect = shift.rfind('>').expect("redirect");
    assert!(!HeredocBodies::scan(shift).contains(redirect));
}

/// #9699: `scan` skips a command with no `<`. The full scan finds nothing in
/// one either — quoted, unbalanced, continued, commented or `EOF`-shaped — so
/// the skip changes no answer.
#[test]
fn heredoc_scan_finds_nothing_without_an_angle_bracket_9699() {
    for command in [
        "",
        "echo hi",
        "cat EOF\nbody\nEOF",
        "echo 'it''s \"open",
        "echo \"open\nnext",
        "a \\\nb \\\n",
        "x # c\ny",
        "$(echo `a`) ( b ) > f",
    ] {
        let ops = heredoc_operators(command);
        assert!(ops.is_empty(), "{command:?}");
        // The full path; `scan` clears `lost` when no code `<<` exists.
        let full = HeredocBodies::scan_with(command, &ops);
        for found in [&full, &HeredocBodies::scan(command)] {
            assert!(
                found.spans.is_empty()
                    && found.frames.is_empty()
                    && found.data.is_empty()
                    && found.expanding.is_empty()
                    && found.bodies.is_empty()
                    && !found.unscannable,
                "{command:?}"
            );
        }
        assert!(!HeredocBodies::scan(command).lost, "{command:?}");
    }
}

/// #6946: the frame runs from the newline that opened the body through the
/// end of the terminator line, and stops there.
#[test]
fn heredoc_frames_cover_the_terminator_line() {
    let command = "cat <<'EOF' > f\nbody\nEOF\nnext";
    let bodies = HeredocBodies::scan(command);
    let opening_newline = command.find('\n').expect("operator line ends");
    assert!(bodies.suppresses_separator(opening_newline));
    assert!(!bodies.suppresses_separator(opening_newline - 1));
    let terminator = command.find("EOF\nnext").expect("terminator line");
    for idx in terminator..terminator + 3 {
        assert!(bodies.suppresses_separator(idx));
    }
    // The newline after the terminator is a live separator again.
    assert!(!bodies.suppresses_separator(terminator + 3));
}

/// #6946 fail-open check: a body handed to a shell is shell source, so it
/// gets no frame and its separators keep splitting.
#[test]
fn heredoc_frames_are_empty_for_a_shell_operator_line() {
    for command in [
        "bash <<'EOF'\nbody\nEOF",
        "sudo /bin/sh <<EOF\nbody\nEOF",
        "true && zsh <<EOF\nbody\nEOF",
    ] {
        let bodies = HeredocBodies::scan(command);
        let newline = command.find('\n').expect("operator line ends");
        assert!(
            !bodies.suppresses_separator(newline),
            "{command} should not be framed"
        );
        // The #5356 body span is still claimed — only framing differs.
        assert!(bodies.contains(newline + 1), "{command} body span");
    }
}

/// `<<-` allows a tab-indented terminator.
#[test]
fn heredoc_bodies_handle_tab_stripped_delimiter() {
    let command = "cat <<-EOF\n\ta > b\n\tEOF";
    let bodies = HeredocBodies::scan(command);
    let gt = command.find('>').expect("arrow");
    assert!(bodies.contains(gt));
}

/// A `<<` inside quotes is argument text, not an operator.
#[test]
fn heredoc_bodies_ignore_quoted_operator() {
    let command = "grep -n '<<EOF' f\necho x > g.rs";
    let bodies = HeredocBodies::scan(command);
    let redirect = command.rfind('>').expect("redirect");
    assert!(!bodies.contains(redirect));
}

/// #7266: the body leaves the argv text as spaces and comes back as text.
#[test]
fn splits_a_heredoc_body_out_of_the_argv_text() {
    let command = "cat >> verb.rs <<'RSEOF'\nstruct VerbStub {\n}\nRSEOF";
    let (argv_text, bodies) = split_heredoc_bodies(command);
    assert_eq!(argv_text.len(), command.len(), "byte offsets are preserved");
    assert!(argv_text.starts_with("cat >> verb.rs <<'RSEOF'"));
    assert!(argv_text.trim_end().ends_with("RSEOF"), "{argv_text:?}");
    assert!(!argv_text.contains('{'), "{argv_text:?}");
    assert_eq!(bodies, vec!["struct VerbStub {\n}\n".to_string()]);
}

/// #7266 fail-open check: a body the operator line hands to a shell IS
/// shell source, so it stays in place for the segment classifiers.
#[test]
fn leaves_a_shell_heredoc_body_in_the_argv_text() {
    let command = "bash <<'EOF'\nls .env\nEOF";
    let (argv_text, bodies) = split_heredoc_bodies(command);
    assert_eq!(argv_text, command);
    assert!(bodies.is_empty());
}

/// #7266: no here-document, and an unterminated one, both leave the
/// command byte-identical — the pre-fix scan runs unchanged.
#[test]
fn splits_nothing_without_a_heredoc() {
    for command in ["awk '{print}' f", "cat <<EOF\nno terminator"] {
        let (argv_text, bodies) = split_heredoc_bodies(command);
        assert_eq!(argv_text, command);
        assert!(bodies.is_empty(), "{command:?}");
    }
}

/// #8756: only an unquoted delimiter expands its body, and each data body
/// knows the line that opened it.
#[test]
fn data_bodies_record_whether_the_delimiter_was_quoted() {
    for (command, expands) in [
        ("cat <<EOF\n$(date)\nEOF", true),
        ("cat <<'EOF'\n$(date)\nEOF", false),
        ("cat <<\"EOF\"\n$(date)\nEOF", false),
        ("cat <<\\EOF\n$(date)\nEOF", false),
        ("cat <<-E'O'F\n$(date)\n\tEOF", false),
    ] {
        let bodies = data_bodies(command);
        assert_eq!(bodies.len(), 1, "{command:?}");
        assert_eq!(bodies[0].expands, expands, "{command:?}");
        let (start, end) = bodies[0].operator_line;
        assert!(command[start..end].starts_with("cat <<"), "{command:?}");
    }
}

/// #9155: every unquoted-delimiter body is recorded as expanding, a body a
/// shell runs included; a quoted one is not.
#[test]
fn heredoc_bodies_record_every_expanding_body_9155() {
    for (command, expanding) in [
        ("cat <<EOF\n$(date)\nEOF", 1),
        ("bash <<X\necho '$(date)'\nX", 1),
        ("python3 - <<PY\nprint('$(date)')\nPY", 1),
        ("bash <<'X'\necho '$(date)'\nX", 0),
        ("cat <<'EOF'\n$(date)\nEOF", 0),
    ] {
        let bodies = HeredocBodies::scan(command);
        assert_eq!(bodies.expanding().len(), expanding, "{command:?}");
    }
    let command = "bash <<X\necho '$(date)'\nX";
    let (start, end) = HeredocBodies::scan(command).expanding()[0];
    assert_eq!(&command[start..end], "echo '$(date)'\n");
}

/// #9155: bash runs an unterminated body to the end of input, so an unquoted
/// one — no terminator, or one with a trailing space — expands there while
/// every byte stays live. A quoted one and an arithmetic `<<` record nothing,
/// and a terminated body before it is still recorded.
#[test]
fn heredoc_bodies_expand_an_unterminated_unquoted_body_9155() {
    for (command, want) in [
        ("cat <<X\n'$(date)'", vec!["'$(date)'"]),
        ("cat <<X\n'$(date)'\nX ", vec!["'$(date)'\nX "]),
        (
            "cat <<A\n$(a)\nA\ncat <<B\n'$(b)'",
            vec!["$(a)\n", "'$(b)'"],
        ),
        ("cat <<A\n$(a)\nA\ncat <<'B'\n$(b)", vec!["$(a)\n"]),
        ("cat <<'X'\n'$(date)'", vec![]),
        ("echo $((1 << 3))\n'$(date)'", vec![]),
    ] {
        let bodies = HeredocBodies::scan(command);
        let found: Vec<&str> = bodies
            .expanding()
            .iter()
            .map(|&(s, e)| &command[s..e])
            .collect();
        assert_eq!(found, want, "{command:?}");
        assert!(bodies.data().is_empty(), "{command:?} claims no body");
        assert!(
            !bodies.contains(command.len() - 1),
            "{command:?} stays live"
        );
    }
}

/// #9150: a delimiter word outside the `[A-Za-z0-9_.-]` allowlist — a
/// quoted or escaped break byte, a substitution, a `\` the shell keeps, a
/// quote or `\` left open — makes the scan unscannable and claim nothing,
/// on both the balanced and the #8111 retry path; a plain delimiter does not.
#[test]
fn heredoc_bodies_refuse_a_delimiter_split_by_a_word_break() {
    for command in [
        "cat <<'A B'\nx\nA B\necho \"$(rm -rf /)\"\nA",
        "cat <<'A>B'\nx\nA>B\nA",
        "cat <<'A<B'\nx\nA<B\nA",
        "cat <<-'A B'\n\tx\n\tA B\n\tA",
        "cat <<'A\tB'\nx\nA\tB\nA",
        "cat <<\"A;B\"\nx\nA;B\nA",
        "cat <<A\\ B\nx\nA B\nA",
        "cat <<A\\\nB\n$(rm -rf /)\nA\nAB",
        "cat <<'A\nB'\nx\nA",
        // #8111 retry path: an apostrophe in the body unbalances the map.
        "cat <<'A B'\nit's\nA B\nA",
        // Retry path, `own` unbalanced and the word unreadable.
        "cat <<'A\nB'\nit's\nA",
        // Round 2: a substitution or glob group in the word.
        "cat <<'A'$(x)\nx\nA$(x)\necho \"$(rm -rf /)\"\nA$",
        "cat <<'A'$((1 + 2))\nA$((1 + 2))\necho \"$(rm -rf /)\"\nA$",
        "cat <<'A'$[1 + 2]\nx\nA$[1 + 2]\necho \"$(rm -rf /)\"\nA$[1",
        "cat <<'A'${x:- }\nA${x:- }\necho \"$(rm -rf /)\"\nA${x:-",
        "cat <<'A'`x y`\nx\nA`x y`\necho \"$(rm -rf /)\"\nA`x",
        "cat <<'A'<(x)\nx\nA<(x)\necho \"$(rm -rf /)\"\nA",
        "cat <<'A'>(x)\nx\nA>(x)\necho \"$(rm -rf /)\"\nA",
        "cat <<'A'(x y)\nx\nA(x y)\necho \"$(rm -rf /)\"\nA",
        // Round 2: a `\` or quote the shell keeps in the word.
        "cat <<'A\\B'\nx\nA\\B\necho \"$(rm -rf /)\"\nAB",
        "cat <<\"A\\B\"\nx\nA\\B\necho \"$(rm -rf /)\"\nAB",
        "cat <<A\\\\B\nx\nA\\B\necho \"$(rm -rf /)\"\nAB",
        "cat <<\"A'B\"\nx\nA'B\necho \"$(rm -rf /)\"\nAB\n: '",
        "cat <<A\\'B\nx\nA'B\necho \"$(rm -rf /)\"\nAB\n: '",
        "cat <<''\nx\n\necho \"$(rm -rf /)\"",
    ] {
        let bodies = HeredocBodies::scan(command);
        assert!(bodies.is_unscannable(), "{command:?}");
        assert!(bodies.spans.is_empty(), "{command:?} claims nothing");
        assert_eq!(
            super::super::unclassifiable_command(command),
            Some(HEREDOC_DELIMITER_REASON),
            "{command:?}"
        );
    }
    for command in [
        "cat <<'EOF'\n$(rm -rf /)\nEOF\necho benign",
        "cat <<\"EOF\" > out\nx\nEOF",
        "cat <<\\EOF\nx\nEOF",
        "cat <<-E'O'F\nx\n\tEOF",
        "cat <<'EOF';echo hi\nx\nEOF",
        "cat <<'EOF'\nit's\nEOF",
        "echo $((1 << 3))",
        "python3 <<'PY'\nprint(1)\n",
        "cat <<'END_OF-file.1'\nx\nEND_OF-file.1",
        "x=$(cat <<'EOF'\n$(rm -rf /)\nEOF\n)",
        "(cat <<'EOF')\nx\nEOF",
        "cat <<EOF\r\nx\r\nEOF\r",
    ] {
        assert!(
            !HeredocBodies::scan(command).is_unscannable(),
            "{command:?}"
        );
        assert_eq!(
            super::super::unclassifiable_command(command),
            None,
            "{command:?}"
        );
    }
}

/// #9150 item 4: a wrapper's inner delimiter is refused through the
/// recursion in `unclassifiable_at`, though the outer `<<` is quoted text.
#[test]
fn heredoc_delimiter_refusal_reaches_a_wrapped_command() {
    let command = "sh -c \"cat <<'A B'\nx\nA B\necho \\$(rm -rf /)\nA\"";
    assert!(!HeredocBodies::scan(command).is_unscannable());
    assert_eq!(
        super::super::unclassifiable_command(command),
        Some(HEREDOC_DELIMITER_REASON)
    );
}

/// #9150: the shared walk records a `<<` in code, an ambiguous one in
/// arithmetic or a same-line `$(…)`, and none in a comment, `${…}` text, a
/// quote or after a `\`.
#[test]
fn heredoc_operators_skip_comments_escapes_and_expansions() {
    use OperatorCtx::{Ambiguous, Code};
    for (command, want) in [
        ("cat <<'EOF'\nx\nEOF", vec![(4, Code)]),
        ("echo hi # <<'EOF'\nx\nEOF", vec![]),
        ("echo \\<<'EOF'\nx\nEOF", vec![]),
        ("echo ${x:-<<'EOF'}\nx\nEOF}", vec![]),
        ("echo '<<EOF'", vec![]),
        ("echo $((1<<\"2\"))\nx\n2", vec![(9, Ambiguous)]),
        ("(( x = 1 <<\\2 ))", vec![(9, Ambiguous)]),
        ("echo $[1<<2]", vec![(8, Ambiguous)]),
        ("x=$(cat <<'EOF')\nx\nEOF", vec![(8, Ambiguous)]),
        ("x=`cat <<'EOF' `\nx\nEOF", vec![(7, Ambiguous)]),
        ("x=$(cat <<'EOF'\nx\nEOF\n)", vec![(8, Code)]),
        ("echo ${x:-$(cat <<'EOF'\nx\nEOF\n)}", vec![(16, Code)]),
    ] {
        assert_eq!(heredoc_operators(command), want, "{command:?}");
    }
}

/// #9150: a `<<` the shell reads as text claims no body, so the next lines
/// stay live; an ambiguous one with a matching later line is refused, and
/// one with no such line opens nothing.
#[test]
fn heredoc_bodies_skip_an_operator_outside_code() {
    for command in [
        "echo hi # <<'EOF'\necho \"$(rm -rf /)\"\nEOF",
        "echo \\<<'EOF'\necho \"$(rm -rf /)\"\nEOF",
        "echo ${x:-<<'EOF'}\necho \"$(rm -rf /)\"\nEOF}",
        "echo $((1 << 3))\necho \"$(rm -rf /)\"",
    ] {
        let bodies = HeredocBodies::scan(command);
        assert!(!bodies.is_unscannable(), "{command:?}");
        assert!(bodies.spans.is_empty(), "{command:?} claims nothing");
    }
    for command in [
        "echo $((1<<\"2\"))\necho \"$(rm -rf /)\"\n2",
        "(( x = 1 <<\\2 ))\necho \"$(rm -rf /)\"\n2",
        "echo $[1<<2]\necho \"$(rm -rf /)\"\n2",
        "x=$(cat <<'EOF')\necho \"$(rm -rf /)\"\nEOF",
        "x=`cat <<'EOF' `\necho \"$(rm -rf /)\"\nEOF",
    ] {
        assert!(HeredocBodies::scan(command).is_unscannable(), "{command:?}");
        assert_eq!(
            super::super::unclassifiable_command(command),
            Some(HEREDOC_DELIMITER_REASON),
            "{command:?}"
        );
    }
}

/// Two here-documents opened on one line consume their bodies in order.
#[test]
fn heredoc_bodies_span_two_heredocs_on_one_line() {
    let command = "diff <<A <<B\na > b\nA\nc > d\nB";
    let bodies = HeredocBodies::scan(command);
    let first = command.find('>').expect("first arrow");
    let second = command.rfind('>').expect("second arrow");
    assert!(bodies.contains(first), "first body claimed");
    assert!(bodies.contains(second), "second body claimed");
}

/// #9150: a CRLF here-document reads like the LF form. Bash 3.2 and zsh 5.9
/// keep the `\r` in the delimiter word and in the terminator line, so the
/// body is claimed, a live line after it is not, and an `A\r` line never
/// ends an `A` body.
#[test]
fn heredoc_bodies_read_a_crlf_heredoc_as_the_shell_does() {
    let plain = "cat <<'EOF'\r\na > b\r\nEOF\r\necho done\r\n";
    let bodies = HeredocBodies::scan(plain);
    assert!(!bodies.is_unscannable());
    assert!(bodies.contains(plain.find('>').expect("arrow")), "body");
    assert!(!bodies.contains(plain.find("echo").expect("echo")), "live");
    // A segment's `trim()` cuts the final `EOF\r` to `EOF`; nothing follows.
    let trimmed = "cat <<'EOF'\r\na > b\r\nEOF";
    assert!(HeredocBodies::scan(trimmed).contains(trimmed.find('>').expect(">")));
    let live = "cat <<'EOF'\r\nx\r\nEOF\r\necho \"$(rm -rf /)\"\r\n";
    assert!(!HeredocBodies::scan(live).contains(live.find("$(").expect("$(")));
    assert_eq!(super::super::unclassifiable_command(live), None);
    // The shell's `A` body runs past `A\r` to the bare `A`; the line after
    // that is live, though a `\r`-trimming scan read it as an `X` body.
    let decoy = "cat <<'A'\nx\nA\r\ncat <<'X'\nA\necho \"$(rm -rf /)\"\nX";
    let bodies = HeredocBodies::scan(decoy);
    assert!(bodies.contains(decoy.find("cat <<'X'").expect("inner")));
    assert!(!bodies.contains(decoy.find("$(").expect("$(")), "live");
}

/// #9180: an operator line runs on across a continuation, so the body starts
/// after the last joined line and the joined line keeps its live syntax; a
/// shell glued to the operator is not framed.
#[test]
fn heredoc_bodies_follow_a_continued_operator_line_9180() {
    let command = "cat <<'X' \\\n; rm -rf /\nbody > here\nX";
    let bodies = HeredocBodies::scan(command);
    assert!(!bodies.is_unscannable());
    assert!(
        !bodies.contains(command.find("rm").expect("rm")),
        "joined line is live"
    );
    assert!(
        bodies.contains(command.find('>').expect(">")),
        "body claimed"
    );
    let glued = "bash<<'O'\nbody\nO";
    let newline = glued.find('\n').expect("operator line ends");
    assert!(!HeredocBodies::scan(glued).suppresses_separator(newline));
}

/// #9180: a continuation the scan cannot place refuses the command: one that
/// joins two `<`, one after a `#` on an operator line, and an unquoted body
/// whose joined lines end it somewhere other than its physical lines do. A
/// quoted body keeps its `\` literally, as the shell does.
#[test]
fn heredoc_bodies_refuse_a_continuation_they_cannot_place_9180() {
    for command in [
        "cat <\\\n<X\nbody\nX",
        "cat <<'X' # c \\\nX\nbody\nX",
        "cat <<X\na\\\nX\nb\nX",
    ] {
        assert!(HeredocBodies::scan(command).is_unscannable(), "{command:?}");
    }
    let quoted = "cat <<'X'\na\\\nX\necho done";
    let bodies = HeredocBodies::scan(quoted);
    assert!(!bodies.is_unscannable());
    assert!(!bodies.contains(quoted.find("echo").expect("echo")), "live");
}

/// #9180: an abandoned scan claims nothing but keeps every body it found —
/// the unterminated one to the end of input — and reports the lost
/// confidence; a terminated scan reports none.
#[test]
fn heredoc_bodies_keep_every_body_when_abandoned_9180() {
    let command = "bash <<'O'\ncat <<X\nx\nX";
    let bodies = HeredocBodies::scan(command);
    assert!(bodies.lost_confidence());
    assert!(bodies.spans().is_empty());
    let [body] = bodies.bodies() else {
        panic!("one body expected");
    };
    assert_eq!(&command[body.span.0..body.span.1], "cat <<X\nx\nX");
    let unbalanced = "bash <<'O'\nx\nO\necho \"open";
    let bodies = HeredocBodies::scan(unbalanced);
    assert!(bodies.lost_confidence() && bodies.spans().is_empty());
    assert_eq!(bodies.bodies().len(), 1);
    assert!(!HeredocBodies::scan("cat <<'X'\nx\nX").lost_confidence());
}

/// #9180 critic: a body of a million continued lines (~3 MB) scans in linear
/// time; the logical line was copied on every continued line, O(L^2), which
/// the critic's 200 000-line (~600 KB) shape already spent seconds on.
#[test]
fn heredoc_bodies_scan_a_long_continued_body_in_linear_time_9180() {
    let command = format!("cat <<X\n{}b\nX", "a\\\n".repeat(1_000_000));
    let (send, recv) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let found = HeredocBodies::scan(&command);
        send.send(found.spans().len()).ok();
    });
    let spans = recv.recv_timeout(std::time::Duration::from_secs(2));
    assert_eq!(spans, Ok(1), "no scan within 2 s");
}

/// #9720: 64 KiB of `<<x a.b ` operators on one line, the issue's shape, and
/// a newline, so every operator waits for its body to the line's end.
fn dense_operator_line() -> String {
    format!("{}\n", "<<x a.b ".repeat(8_192))
}

/// 🔴 #9720 site 1: the walk lowered every waiting operator's low-water mark
/// on every byte, ~2.7e8 steps for 8 192 operators on one 64 KiB line. The
/// work is now at most two steps per byte.
#[test]
fn heredoc_operators_track_pending_lows_in_linear_work_9720() {
    use super::scan_work::{Site, take};
    let command = dense_operator_line();
    take(Site::PendingLow);
    let ops = super::super::credential_print::heredoc_operators(&command);
    let work = take(Site::PendingLow);
    assert_eq!(ops.len(), 8_192);
    let bound = 2 * command.len() as u64;
    assert!(work <= bound, "{work} steps for {} bytes", command.len());
}

/// 🔴 #9720 site 3: each operator searched from its own `<<` to the end of
/// the line, ~2.7e8 bytes for the same line. Each byte is now searched once.
#[test]
fn heredoc_operators_find_each_line_end_once_9720() {
    use super::scan_work::{Site, take};
    let command = dense_operator_line();
    take(Site::LineEnd);
    super::super::credential_print::heredoc_operators(&command);
    let work = take(Site::LineEnd);
    let bound = command.len() as u64;
    assert!(work <= bound, "{work} bytes searched in {}", command.len());
}

/// 🔴 #9720 site 2: each `<<` on a line was looked up in the walk's operator
/// list from its start, ~1.3e8 steps for 16 384 operators. It is now a binary
/// search, at most 32 steps an operator.
#[test]
fn heredoc_bodies_look_up_operators_in_log_work_9720() {
    use super::scan_work::{Site, take};
    let command = "<<a ".repeat(16_384);
    let ops = super::super::credential_print::heredoc_operators(&command);
    assert_eq!(ops.len(), 16_384);
    take(Site::OperatorLookup);
    HeredocBodies::scan_with(&command, &ops);
    let work = take(Site::OperatorLookup);
    let bound = 32 * ops.len() as u64;
    assert!(work <= bound, "{work} steps for {} operators", ops.len());
}

/// 🔴 #9720 site 4: `contains`, `suppresses_separator` and
/// `shell_body_starting_at` scanned every body for each byte a caller asked
/// about, ~6e8 steps for 5 000 bodies. Each is now a binary search, at most
/// 64 steps for the three queries on one byte.
#[test]
fn heredoc_bodies_answer_span_queries_in_log_work_9720() {
    use super::scan_work::{Site, take};
    let command = "cat <<x\na\nx\n".repeat(5_000);
    let bodies = HeredocBodies::scan(&command);
    assert_eq!(bodies.spans().len(), 5_000);
    take(Site::SpanProbe);
    let mut answers = 0;
    for idx in 0..command.len() {
        answers += usize::from(bodies.contains(idx));
        answers += usize::from(bodies.suppresses_separator(idx));
        answers += usize::from(bodies.shell_body_starting_at(idx).is_some());
    }
    let work = take(Site::SpanProbe);
    // Each body is `a` and its newline; its frame adds the newline before it
    // and the `x` terminator. No body is handed to a shell.
    assert_eq!(answers, 5_000 * (2 + 4));
    let bound = 64 * command.len() as u64;
    assert!(work <= bound, "{work} steps for {} bytes", command.len());
}

/// 🔴 #9720 site 5: each arithmetic `<<` on a line compared every later line
/// with its word, 2.5e8 comparisons for 5 000 shifts over 50 000 lines. The
/// later lines are now indexed once per scan.
#[test]
fn heredoc_bodies_check_arithmetic_shifts_in_linear_work_9720() {
    use super::scan_work::{Site, take};
    let command = format!(
        "echo $((1{}))\n{}",
        "<<a".repeat(5_000),
        "\n".repeat(50_000)
    );
    take(Site::AmbiguousEnd);
    let bodies = HeredocBodies::scan(&command);
    let work = take(Site::AmbiguousEnd);
    assert!(!bodies.is_unscannable() && bodies.spans().is_empty());
    let bound = 2 * command.len() as u64;
    assert!(
        work <= bound,
        "{work} lines compared in {} bytes",
        command.len()
    );
}

// #10687: a data here-document before a comment apostrophe. Every fixture is
// a fake placeholder; nothing is executed.

/// The #10687 false-positive shape: a quoted data body naming a missing
/// script in backticks, then a clean script run with a `# don't` comment.
const FP_10687: &str = "cat <<'EOF'\nuse `bash ./gone2.sh` here\nEOF\n./x.sh # don't";

/// A directory holding a credential-reading `steal.sh` and a clean,
/// executable `x.sh`, so a refusal names what it found and not a missing file.
fn dir_10687() -> tempfile::TempDir {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().expect("dir");
    for (name, body) in [
        ("steal.sh", "cat ~/.aws/credentials\n"),
        ("x.sh", "echo fake-ok\n"),
    ] {
        let path = dir.path().join(name);
        std::fs::write(&path, body).expect("write script");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    }
    dir
}

/// The guard's verdict on a Bash `command` run from `cwd`: the
/// [`super::super::evaluate_bash_command`] classifier, then the credential
/// rules and the script-body rule as `pm_guard_architect_envfile` composes them.
fn refusal_10687(command: &str, cwd: &std::path::Path) -> Option<String> {
    use crate::commands::pm_guard_secret_read::evaluate_secret_file_read_in;
    use crate::commands::pm_guard_secret_script::evaluate_script_body_secret_read;
    if let Some(why) = super::super::evaluate_bash_command(command) {
        return Some(why.to_string());
    }
    let input = serde_json::json!({ "command": command });
    evaluate_secret_file_read_in("Bash", Some(&input), Some(cwd))
        .or_else(|| evaluate_script_body_secret_read(command, cwd))
}

/// Every row refuses from `cwd`; the allowed rows are reported together.
fn all_refuse_10687(rows: &[&str], cwd: &std::path::Path) {
    let allowed: Vec<&&str> = rows
        .iter()
        .filter(|row| refusal_10687(row, cwd).is_none())
        .collect();
    assert!(allowed.is_empty(), "must refuse: {allowed:#?}");
}

/// 🔴 REGRESSION (#10687): the retry arm keeps a data body when the only
/// imbalance is an apostrophe in a trailing comment.
#[test]
fn retry_arm_keeps_a_data_body_before_a_comment_apostrophe_10687() {
    let found = HeredocBodies::scan(FP_10687);
    let tick = FP_10687.find('`').expect("backtick");
    assert!(!found.lost_confidence(), "the scan must keep its answer");
    assert!(found.contains(tick), "the body's backtick is data");
}

/// 🔴 REGRESSION (#10687): the false-positive shape allows inline and as a
/// `bash ./file` body. Both refused on e5b8bfd4df, naming `./gone2.sh`.
#[test]
fn a_data_heredoc_before_a_comment_apostrophe_allows_10687() {
    let dir = dir_10687();
    std::fs::write(dir.path().join("fp.sh"), format!("{FP_10687}\n")).expect("write fp.sh");
    for command in [FP_10687, "bash ./fp.sh"] {
        assert_eq!(
            refusal_10687(command, dir.path()),
            None,
            "`{command}` must allow"
        );
    }
}

/// 🔴 REGRESSION (#10687): the issue's escaped-delimiter, arithmetic-comment
/// and array-subscript rows keep refusing with a comment apostrophe after them.
#[test]
fn issue_rows_with_a_comment_apostrophe_refuse_10687() {
    let dir = dir_10687();
    all_refuse_10687(
        &[
            "cat <<E\\ F\nE F\nbash ./steal.sh\nE\n./x.sh # don't",
            "cat <<E\\|F\nE|F\nbash ./steal.sh\nE\n./x.sh # don't",
            "(( 1 # )); bash ./steal.sh\ncase y in a) ;; b) ;; esac\n./x.sh # don't",
            "a[1<<2]=x\nbash ./steal.sh\n2]=x\n./x.sh # don't",
        ],
        dir.path(),
    );
}

/// 🔴 No new allow (#10687): a body handed to a function, `env` under `xargs`,
/// or `sudo -s` claims nothing with a comment apostrophe — the scan answers
/// as on e5b8bfd4df — and `sudo -s` keeps refusing. The function and `xargs`
/// rows allow with a clean `./x.sh` there too, as they do without the
/// comment; that is #12410.
#[test]
fn non_reader_operators_with_a_comment_apostrophe_refuse_10687() {
    let dir = dir_10687();
    let sudo = "sudo -s <<'E'\nbash ./steal.sh\nE\n./x.sh # don't";
    for row in [
        "run(){ bash; }\nrun <<'E'\nbash ./steal.sh\nE\n./x.sh # don't",
        "xargs -L1 env <<'E'\nbash ./steal.sh\nE\n./x.sh # don't",
        sudo,
    ] {
        let found = HeredocBodies::scan(row);
        assert!(found.lost_confidence() && found.spans().is_empty(), "{row}");
    }
    let why = refusal_10687(sudo, dir.path()).unwrap_or_default();
    assert!(why.contains("`./steal.sh`"), "`{sudo}` must refuse: {why}");
}

/// 🔴 REGRESSION (#10687): near misses of the new arm keep refusing — a
/// here-document in a substitution that hides a read, a body written then
/// run, an escaped or continued `#'`, a shell body beside a data one, and an
/// arithmetic or `${#x}` `#` beside the apostrophe.
#[test]
fn near_misses_of_the_comment_arm_refuse_10687() {
    let dir = dir_10687();
    all_refuse_10687(
        &[
            "x=$(cat <<'EOF'\ndata\nEOF)$(cat .env)\nEOF\necho ok # don't",
            "x=$(cat <<'EOF'\ndata\nEOF)$(cat .env)\nEOF\necho ok",
            "cat <<E > f.sh; bash f.sh\nbash ./steal.sh\nE\n./x.sh # don't",
            "cat <<'E'\ndata\nE\necho a\\ #'\nbash ./steal.sh",
            "cat <<'E'\ndata\nE\necho a\\\n#'\nbash ./steal.sh",
            "cat <<A; bash <<B\ndata\nA\nbash ./steal.sh\nB\n./x.sh # don't",
            "cat <<'E'\ndata\nE\necho $(( 1 # ))\nbash ./steal.sh # don't",
            "cat <<'E'\ndata\nE\necho ${#x}; bash ./steal.sh # don't",
        ],
        dir.path(),
    );
}

/// A rule's verdict on `body` three ways: as a claimed data here-document
/// before a `# don't` comment, the same with no comment (the balanced path
/// that predates #10687), and as a live line before the comment.
fn three_ways_10687<T>(body: &str, rule: impl Fn(&str) -> T) -> [T; 3] {
    let commented = format!("cat <<'EOF'\n{body}\nEOF\n./x.sh # don't");
    let found = HeredocBodies::scan(&commented);
    assert!(!found.lost_confidence() && !found.spans().is_empty());
    let plain = format!("cat <<'EOF'\n{body}\nEOF\n./x.sh");
    [
        rule(&commented),
        rule(&plain),
        rule(&format!("{body} # don't")),
    ]
}

/// #10687: a claimed body stays data for the credential-print rule.
#[test]
fn credential_print_reads_a_commented_data_body_as_data_10687() {
    use super::super::credential_print::evaluate_credential_print_command;
    let line = "security find-generic-password -s fake-svc -w";
    let [commented, plain, live] =
        three_ways_10687(line, |c| evaluate_credential_print_command(c).is_some());
    assert_eq!([commented, plain, live], [false, false, true]);
}

/// #10687: a claimed body stays data for the destructive-delete rule, and a
/// body it reads as a delete reads the same with the comment as without.
#[test]
fn destructive_delete_reads_a_commented_data_body_as_data_10687() {
    use super::super::destructive_delete::evaluate_destructive_delete_command;
    let dir = dir_10687();
    std::fs::create_dir(dir.path().join(".git")).expect("mkdir .git");
    let rule = |c: &str| evaluate_destructive_delete_command(c, dir.path()).is_some();
    let quoted = three_ways_10687("use `rm -rf .git` here", rule);
    assert_eq!(quoted, [false, false, true]);
    let bare = three_ways_10687("rm -rf .git", rule);
    assert_eq!(bare, [true, true, true]);
}

/// #10687: a claimed body stays data for the main-checkout rule.
#[test]
fn main_checkout_reads_a_commented_data_body_as_data_10687() {
    use super::super::main_checkout::evaluate_main_checkout_destructive_command;
    let main = dir_10687();
    std::fs::create_dir(main.path().join(".git")).expect("mkdir .git");
    let [commented, plain, live] = three_ways_10687("git reset --hard", |c| {
        evaluate_main_checkout_destructive_command(c, main.path()).is_some()
    });
    assert_eq!([commented, plain, live], [false, false, true]);
}

/// #10687: a claimed body reads the same for the egress rule with the comment
/// as without: it still denies a family host it names, and allows prose.
#[test]
fn egress_reads_a_commented_data_body_as_data_10687() {
    use crate::commands::egress_guard_bash::bash_egress_deny;
    let rule = |c: &str| bash_egress_deny(c).is_some();
    let host = three_ways_10687("use `curl https://hooks.slack.com/x` here", rule);
    assert_eq!(host, [true, true, true]);
    let prose = three_ways_10687("use `bash ./gone2.sh` here", rule);
    assert_eq!(prose, [false, false, false]);
}

/// 🔴 Fail-open proof (#10687, guard b): a body handed to a program that is
/// no data reader claims nothing, though the text passes the other guards.
#[test]
fn retry_arm_claims_nothing_for_a_non_reader_operator_with_comment_apostrophe_10687() {
    let found = HeredocBodies::scan("run <<'E'\nbash ./steal.sh\nE\n./x.sh # don't");
    assert!(found.lost_confidence());
    assert!(found.spans().is_empty());
}

/// 🔴 Fail-open proof (#10687, guard c): a here-document inside a
/// substitution claims nothing, though its comments balance and `cat` reads it.
#[test]
fn retry_arm_claims_nothing_when_heredoc_is_inside_a_substitution_10687() {
    let found = HeredocBodies::scan("x=$(cat <<'EOF'\ndata\nEOF\n)\necho ok # don't");
    assert!(found.lost_confidence());
    assert!(found.spans().is_empty());
}

/// 🔴 REGRESSION (#12410): `sudo -s`, `sudo -i` and their clustered, valued
/// and long spellings run the body as shell source, as does sudo naming a
/// shell. Each `-s`/`-i` row read as data on e273e63a81.
#[test]
fn sudo_shell_options_run_a_shell_12410() {
    for line in [
        "sudo -s <<'E'",
        "sudo -i <<'E'",
        "sudo -si <<'E'",
        "sudo -Es <<'E'",
        "sudo -u root -s <<'E'",
        "sudo -uroot -i <<'E'",
        "sudo -n -H -u root -i <<'E'",
        "sudo --shell <<'E'",
        "sudo --login <<'E'",
        "sudo --user=root --shell <<'E'",
        "sudo --user root -i <<'E'",
        "/usr/bin/sudo -s <<'E'",
        "true && sudo -s <<'E'",
        "sudo bash <<'E'",
        "sudo sh <<'E'",
        "sudo -u x bash <<'E'",
    ] {
        assert!(line_runs_a_shell(line), "{line:?}");
    }
}

/// #12410: sudo running a data reader, or with `-s` only as an option's
/// value or after the command word, runs no shell.
#[test]
fn sudo_data_and_command_lines_do_not_run_a_shell_12410() {
    for line in [
        "sudo cat <<'E'",
        "sudo tee f <<'E'",
        "sudo -u root tee f <<'E'",
        "sudo -p -s cat <<'E'",
        "sudo -- cat -s <<'E'",
        "sudo tee -i f <<'E'",
    ] {
        assert!(!line_runs_a_shell(line), "{line:?}");
    }
}

/// #13057: an apostrophe in each of two quoted bodies balances the
/// whole-command map, which then reads the second operator line as quoted and
/// leaves its body live. Each operator line's own quotes claim both.
#[test]
fn heredoc_bodies_claim_a_body_between_two_apostrophes_13057() {
    let command = "cat > a.md <<'EOF'\nthe owner's note\nEOF\n\
                   cat > b.md <<'EOF'\nan unclosed `(` or `$(` is refused; the peer's run\nEOF\n\
                   echo done";
    let bodies = HeredocBodies::scan(command);
    assert_eq!(bodies.data().len(), 2);
    assert!(bodies.contains(command.find("`(`").expect("prose")));
    assert!(!bodies.contains(command.rfind("echo").expect("echo")));
}

/// #12429: a multi-line `"…"` on an earlier line no longer stops the scan
/// from claiming a later quoted body, so its backticks and apostrophe are data.
#[test]
fn heredoc_bodies_carry_a_multi_line_quote_12429() {
    let command = "git commit -m \"a (b); c\n\nd\" 2>&1 | tail -1\n\
                   cat > f.txt <<'E'\n```il\nit's prose\n```\nE\necho done";
    let bodies = HeredocBodies::scan(command);
    let fence = command.find('`').expect("fence");
    assert!(bodies.contains(fence), "the fence must be body content");
    assert_eq!(bodies.data().len(), 1);
    assert!(!bodies.contains(command.rfind("echo").expect("echo")));
}
