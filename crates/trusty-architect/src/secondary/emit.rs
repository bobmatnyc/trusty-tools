//! Writing the secondary guard's [`Outcome`] to the process's streams (#13879).
//!
//! Why: `begin` prints the prompt to submit. A line the sender never got must
//! not leave its request staged under exit 0.
//! What: [`emit`] writes stdout, then stderr, and answers the exit code. When
//! `begin`'s line cannot be written it takes the request back and answers 1.
//! Any other command keeps its code: a reader that closed the pipe is not this
//! program's failure.
//! Test: `a_line_that_cannot_be_written_takes_its_request_back`,
//! `a_line_that_cannot_be_printed_stages_nothing` (tests/secondary_staged_match.rs).

use std::io::Write;

use super::cli::Options;
use super::{intake, sender};
use crate::writers::Outcome;

/// Writes `out`; the exit code. See the module doc.
pub fn emit(out: &Outcome, opts: &Options, stdout: &mut dyn Write, stderr: &mut dyn Write) -> i32 {
    let wrote = stdout
        .write_all(out.stdout.as_bytes())
        .and_then(|()| stdout.flush());
    let _ = stderr.write_all(out.stderr.as_bytes());
    let Err(e) = wrote else {
        return out.code;
    };
    // #13879: only `begin` prints a line that starts with the marker.
    if !sender::marked(&out.stdout) {
        return out.code;
    }
    let dir = sender::users_dir(opts.env("SECONDARY_USERS_DIR"), opts.checkout.as_deref());
    let state = match dir.map(|d| intake::unstage(&d, &out.stdout)) {
        Some(Ok(())) => "the request is not staged".to_owned(),
        Some(Err(e)) => format!("the request may still be staged ({})", e.text),
        None => "the request may still be staged (no users directory)".to_owned(),
    };
    let _ = writeln!(
        stderr,
        "secondary-guard: cannot print the prompt to submit: {e}; {state}"
    );
    1
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::writers::outcome;

    struct Closed;

    impl Write for Closed {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            Err(std::io::ErrorKind::BrokenPipe.into())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn sent(dir: &std::path::Path, line: &str) -> (i32, String) {
        let opts = Options {
            environ: vec![(
                "SECONDARY_USERS_DIR".into(),
                dir.to_string_lossy().into_owned(),
            )],
            ..Options::default()
        };
        let mut err = Vec::new();
        let out = outcome(line.into(), String::new(), 0);
        let code = emit(&out, &opts, &mut Closed, &mut err);
        (code, String::from_utf8(err).unwrap())
    }

    /// Why: exit 0, or a request left staged, would hide the lost line.
    /// What: the line's own request is removed; another's stays; a record that
    /// cannot be read is reported and stays; each exits 1. Output that is not
    /// `begin`'s keeps its code and touches nothing.
    /// Test: this test.
    #[test]
    fn a_line_that_cannot_be_written_takes_its_request_back() {
        let line = "[SECONDARY USER u via g req r1] hi\n";
        let record = |id: &str| {
            format!(
                r#"{{"request_id": "{id}", "user": "u", "channel": "g", "space": "s", "received": "2026-11-30T12:00:00Z", "text": "hi"}}"#
            )
        };
        for (staged, said, stays) in [
            (record("r1"), "the request is not staged", false),
            (record("r2"), "the request is not staged", true),
            ("{".to_owned(), "may still be staged", true),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let pending = dir.path().join("pending.json");
            std::fs::write(&pending, &staged).unwrap();
            assert_eq!(sent(dir.path(), "usage: x\n"), (0, String::new()));
            assert!(pending.exists());
            let (code, err) = sent(dir.path(), line);
            assert_eq!(code, 1, "{staged}");
            assert!(err.contains(said), "{staged}: {err}");
            assert_eq!(pending.exists(), stays, "{staged}");
        }
    }
}
