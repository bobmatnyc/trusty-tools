//! `tm doctor` row and `--fix` repair for a daemon plist that still passes
//! `--addr` (#12267).
//!
//! Why: since #6288 S3a the daemon binds no TCP port and ignores `--addr`, but
//! the `com.trusty.mpm` LaunchAgent plist on an existing install still runs
//! `trusty-mpm daemon --addr 127.0.0.1:7880`, and launchd restarts a failed
//! daemon every few seconds. The flag stays accepted through 2.0.x; the release
//! that removes it (3.0.0) would turn every such plist into a restart loop. This
//! row finds those plists, and the repair is the supported migration.
//!
//! What: [`check_launchd_addr_flag_in`] reads `<agents>/com.trusty.mpm.plist`,
//! parses its `ProgramArguments`, and fails when a `trusty-mpm daemon` or
//! `tm daemon` invocation passes `--addr`; the message lists exactly what
//! `tm doctor --fix --yes` would remove. [`repair_launchd_addr_flag`] removes
//! those array elements and nothing else, and writes the file atomically.
//! It ONLY rewrites the file (#8562, owner ruling: a plist repair must not
//! restart the daemon, as `launchd_process_type` does): it never runs
//! `launchctl`. The step is Applied with a "pending reload" note; launchd reads
//! the new plist when it next loads the label (login, or `launchctl bootout`
//! then `bootstrap`). A plist it cannot parse, a symlink, or one that does not
//! run the tm daemon is refused and left byte-identical. No backup is taken: a
//! plist may carry credentials (#8236).
//!
//! Test: `doctor_launchd_addr_flag_tests.rs`.

use std::ops::Range;
use std::path::Path;

use trusty_common::atomic_file::write_atomic;
use trusty_common::launchd_labels::MPM;

use super::doctor_launchd_process_type::repair::outside_comments;
use super::doctor_launchd_process_type::{
    AgentsDir, LAUNCH_AGENTS_DIR_ENV, launch_agents_dir, load_note,
};
use crate::core::doctor::{CheckStatus, DoctorCheck};
use crate::core::doctor_repair::{RepairMode, RepairStep, StepStatus};

/// The `tm doctor` row name, and the `tm doctor --fix --only` id.
pub(crate) const CHECK_NAME: &str = "launchd_addr_flag";

/// The deprecated daemon flag.
const FLAG: &str = "--addr";

/// One `<string>` element of `ProgramArguments`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Arg {
    /// The text between `<string>` and `</string>`, as written.
    value: String,
    /// The element's bytes, from the whitespace before `<string>` through
    /// `</string>`, so removing it leaves the surrounding layout intact.
    span: Range<usize>,
}

/// A plist's `ProgramArguments` array, read from XML text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProgramArgs {
    args: Vec<Arg>,
}

impl ProgramArgs {
    /// The argument values, in order.
    pub(crate) fn values(&self) -> Vec<&str> {
        self.args.iter().map(|a| a.value.as_str()).collect()
    }

    /// The index of the `daemon` subcommand, when argv[0] is `trusty-mpm` or `tm`.
    ///
    /// Why: the repair must never edit a plist that runs something else, even
    /// one that happens to carry the label or an `--addr` flag of its own.
    fn tm_daemon_index(&self) -> Option<usize> {
        let program = self.args.first()?.value.rsplit('/').next()?;
        if !matches!(program, "trusty-mpm" | "tm") {
            return None;
        }
        self.args
            .iter()
            .skip(1)
            .position(|a| a.value == "daemon")
            .map(|i| i + 1)
    }

    /// Whether any element is `--addr` or `--addr=<value>`, wherever it sits.
    fn mentions_addr(&self) -> bool {
        self.args
            .iter()
            .any(|a| a.value == FLAG || a.value.starts_with("--addr="))
    }

    /// Indices of the `--addr` elements after the `daemon` subcommand: the flag
    /// and its separate value, or one `--addr=<value>` element.
    fn addr_indices(&self, daemon: usize) -> Vec<usize> {
        let mut out = Vec::new();
        let mut i = daemon + 1;
        while i < self.args.len() {
            let value = self.args[i].value.as_str();
            if value == FLAG {
                out.push(i);
                if i + 1 < self.args.len() {
                    out.push(i + 1);
                }
                i += 2;
                continue;
            }
            if value.starts_with("--addr=") {
                out.push(i);
            }
            i += 1;
        }
        out
    }
}

/// Byte offset of the first non-whitespace character at or after `from`.
fn skip_ws(xml: &str, from: usize) -> usize {
    let rest = &xml[from..];
    from + (rest.len() - rest.trim_start().len())
}

/// Parse the `ProgramArguments` array out of XML plist text.
///
/// What: the key must appear exactly once outside comments and be followed,
/// after whitespace only, by `<array>`, then only `<string>…</string>`
/// elements, then `</array>`. Anything else — a duplicate key, `<array/>`, an
/// empty `<string/>`, a comment or another element inside the array, an
/// unclosed tag, an empty array — is `Err`, which the row reports as Unknown
/// and the repair refuses.
/// Test: `parse_reads_the_array_and_rejects_every_other_shape`.
pub(crate) fn parse_program_args(xml: &str) -> Result<ProgramArgs, String> {
    const KEY: &str = "<key>ProgramArguments</key>";
    let at = match outside_comments(xml, KEY).as_slice() {
        [] => return Err("the plist has no ProgramArguments key".to_owned()),
        [at] => *at,
        _ => return Err("ProgramArguments appears more than once".to_owned()),
    };
    let open = skip_ws(xml, at + KEY.len());
    if !xml[open..].starts_with("<array>") {
        return Err("ProgramArguments is not followed by an <array>".to_owned());
    }
    let mut pos = open + "<array>".len();
    let mut args = Vec::new();
    loop {
        let tag = skip_ws(xml, pos);
        let rest = &xml[tag..];
        if rest.starts_with("</array>") {
            break;
        }
        if !rest.starts_with("<string>") {
            let token: String = rest.chars().take(24).collect();
            return Err(format!(
                "ProgramArguments holds something other than a <string>: {token:?}"
            ));
        }
        let body = tag + "<string>".len();
        let len = xml[body..]
            .find("</string>")
            .ok_or("a ProgramArguments <string> is not closed")?;
        let value = &xml[body..body + len];
        if value.contains('<') {
            return Err(format!(
                "a ProgramArguments <string> holds markup: {value:?}"
            ));
        }
        let end = body + len + "</string>".len();
        args.push(Arg {
            value: value.to_owned(),
            span: pos..end,
        });
        pos = end;
    }
    if args.is_empty() {
        return Err("ProgramArguments is empty".to_owned());
    }
    Ok(ProgramArgs { args })
}

/// What the daemon plist says about `--addr`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum AddrReading {
    /// No plist for the label.
    NotInstalled,
    /// It runs the tm daemon without `--addr`.
    Clean,
    /// It runs the tm daemon with `--addr`: the removed values, and the text
    /// with them removed.
    PassesAddr {
        removed: Vec<String>,
        edited: String,
    },
    /// Its `ProgramArguments` does not run `trusty-mpm daemon` or `tm daemon`;
    /// `has_addr` is whether it carries an `--addr` element anyway.
    NotTmDaemon { has_addr: bool },
    /// It could not be read or parsed, and why.
    Unjudged(String),
}

/// Return `xml` with every `--addr` element of the tm daemon's
/// `ProgramArguments` removed, or `None` when it passes none.
///
/// # Code Contract
/// Postcondition: on `Ok(Some((out, removed)))`, `out` parses, its arguments
/// are the input's minus exactly the `removed` elements, in order, none of
/// them is `--addr`, and every byte outside the removed element spans is
/// unchanged. The function checks the first three before returning.
///
/// Test: `strip_removes_only_the_flag_and_its_value`,
/// `strip_removes_the_equals_form`.
pub(crate) fn strip_addr_flag(xml: &str) -> Result<Option<(String, Vec<String>)>, String> {
    let parsed = parse_program_args(xml)?;
    let daemon = parsed
        .tm_daemon_index()
        .ok_or("ProgramArguments does not run `trusty-mpm daemon` or `tm daemon`")?;
    let drop = parsed.addr_indices(daemon);
    if drop.is_empty() {
        return Ok(None);
    }
    let mut out = String::with_capacity(xml.len());
    let mut from = 0;
    for &i in &drop {
        let span = &parsed.args[i].span;
        out.push_str(&xml[from..span.start]);
        from = span.end;
    }
    out.push_str(&xml[from..]);
    let removed: Vec<String> = drop.iter().map(|&i| parsed.args[i].value.clone()).collect();
    let expected: Vec<&str> = parsed
        .args
        .iter()
        .enumerate()
        .filter(|(i, _)| !drop.contains(i))
        .map(|(_, a)| a.value.as_str())
        .collect();
    let reparsed =
        parse_program_args(&out).map_err(|e| format!("the edit broke the plist: {e}"))?;
    let left = reparsed.values();
    if left != expected || left.iter().any(|v| *v == FLAG || v.starts_with("--addr=")) {
        return Err(format!("the edit left unexpected arguments: {left:?}"));
    }
    Ok(Some((out, removed)))
}

/// Read one plist into an [`AddrReading`].
///
/// Test: `reading_classifies_every_plist_shape`.
pub(crate) fn read_addr_flag(path: &Path) -> AddrReading {
    let bytes = match std::fs::read(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return AddrReading::NotInstalled,
        Err(e) => return AddrReading::Unjudged(e.to_string()),
        Ok(bytes) => bytes,
    };
    if bytes.starts_with(b"bplist00") {
        return AddrReading::Unjudged(
            "binary plist; convert with `plutil -convert xml1 <plist>`".to_owned(),
        );
    }
    let Ok(xml) = String::from_utf8(bytes) else {
        return AddrReading::Unjudged("not UTF-8 text".to_owned());
    };
    match parse_program_args(&xml) {
        Err(why) => AddrReading::Unjudged(why),
        Ok(parsed) if parsed.tm_daemon_index().is_none() => AddrReading::NotTmDaemon {
            has_addr: parsed.mentions_addr(),
        },
        Ok(_) => match strip_addr_flag(&xml) {
            Ok(None) => AddrReading::Clean,
            Ok(Some((edited, removed))) => AddrReading::PassesAddr { removed, edited },
            Err(why) => AddrReading::Unjudged(why),
        },
    }
}

/// Build the row for the plist at `path`.
///
/// What: `Fail` when the tm daemon is passed `--addr`, naming the values and
/// the change `tm doctor --fix --yes` would make (the dry run); `Unknown`
/// when the plist cannot be judged or does not run the tm daemon; `Ok`
/// otherwise, including no plist at all.
/// Test: `reading_classifies_every_plist_shape`,
/// `the_row_is_red_before_the_fix_and_green_after`.
pub(crate) fn build_addr_flag_check(path: &Path, reading: &AddrReading) -> DoctorCheck {
    let shown = path.display();
    let (status, message) = match reading {
        AddrReading::NotInstalled => (
            CheckStatus::Ok,
            format!("no `{MPM}` LaunchAgent plist is installed"),
        ),
        AddrReading::Clean => (
            CheckStatus::Ok,
            format!("`{MPM}` runs the daemon without `{FLAG}`"),
        ),
        AddrReading::PassesAddr { removed, .. } => (
            CheckStatus::Fail,
            format!(
                "`{MPM}` (`{shown}`) still passes `{}` to the daemon. 2.0.x ignores it, but \
                 the release that removes the flag (3.0.0) would make launchd restart-loop \
                 the daemon. `tm doctor --fix --yes` would remove those ProgramArguments \
                 elements and leave every other byte unchanged; it does not restart \
                 `{MPM}`, so launchd applies it when it next loads the label",
                removed.join(" ")
            ),
        ),
        AddrReading::NotTmDaemon { .. } => (
            CheckStatus::Unknown,
            format!(
                "`{shown}` does not run `trusty-mpm daemon` or `tm daemon`; not judged, \
                 and `tm doctor --fix` leaves it untouched"
            ),
        ),
        AddrReading::Unjudged(why) => (
            CheckStatus::Unknown,
            format!(
                "could not read ProgramArguments of `{shown}`: {why}; `tm doctor --fix` \
                 leaves it untouched"
            ),
        ),
    };
    DoctorCheck::new(CHECK_NAME, status, message)
}

/// The row, read from `<dir>/com.trusty.mpm.plist`.
///
/// What: when the override chose the directory, the message names it.
/// Test: `the_row_is_red_before_the_fix_and_green_after`.
pub(crate) fn check_launchd_addr_flag_in(dir: &AgentsDir) -> DoctorCheck {
    let path = dir.path.join(format!("{MPM}.plist"));
    let mut row = build_addr_flag_check(&path, &read_addr_flag(&path));
    if dir.from_env {
        row.message = format!(
            "{} — read `{}` (from `{LAUNCH_AGENTS_DIR_ENV}`)",
            row.message,
            dir.path.display()
        );
    }
    row
}

/// Remove `--addr` from the tm daemon plist; the file only, no restart.
///
/// Why/What: see the module docs. Reads the same LaunchAgents directory the
/// row reads.
/// Test: as [`repair_addr_flag_in`].
pub fn repair_launchd_addr_flag(home: &Path, mode: RepairMode) -> Vec<RepairStep> {
    repair_addr_flag_in(&launch_agents_dir(home).path, mode)
}

/// [`repair_launchd_addr_flag`] against an explicit directory.
///
/// What: no step when the plist is absent or clean, or does not run the tm
/// daemon and carries no `--addr`. Otherwise one step:
/// [`StepStatus::Planned`] under [`RepairMode::DryRun`];
/// [`StepStatus::Refused`] for a symlink, a plist that cannot be parsed or
/// does not run the tm daemon but passes `--addr`, all left byte-identical;
/// [`StepStatus::Failed`] when the write fails (the plist is unchanged);
/// [`StepStatus::Applied`] once written, its text saying the change is pending
/// until launchd next loads the label. No launchctl call is made (#8562).
/// Test: `the_row_is_red_before_the_fix_and_green_after`,
/// `a_dry_run_writes_nothing`,
/// `an_unparseable_plist_is_refused_and_left_unchanged`,
/// `a_plist_that_runs_something_else_is_never_touched`,
/// `a_foreign_plist_without_addr_yields_no_step`,
/// `a_symlinked_plist_is_refused`,
/// `a_failed_write_leaves_the_plist_unchanged`.
pub(crate) fn repair_addr_flag_in(agents: &Path, mode: RepairMode) -> Vec<RepairStep> {
    let path = agents.join(format!("{MPM}.plist"));
    let step = |what: String, status| RepairStep {
        check: CHECK_NAME,
        path: path.clone(),
        what,
        status,
    };
    let refused = |why: String| {
        step(
            format!("leave `{MPM}` untouched"),
            StepStatus::Refused(format!("{why}; remove `{FLAG}` by hand")),
        )
    };
    let (edited, removed) = match read_addr_flag(&path) {
        AddrReading::NotInstalled | AddrReading::Clean => return Vec::new(),
        // A foreign plist without `--addr` has nothing for this repair to do.
        AddrReading::NotTmDaemon { has_addr: false } => return Vec::new(),
        AddrReading::NotTmDaemon { has_addr: true } => {
            return vec![refused(
                "the plist does not run `trusty-mpm daemon` or `tm daemon`".to_owned(),
            )];
        }
        AddrReading::Unjudged(why) => return vec![refused(why)],
        AddrReading::PassesAddr { removed, edited } => (edited, removed),
    };
    if std::fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_symlink()) {
        return vec![refused(
            "the plist is a symlink, and rewriting it would sever the link".to_owned(),
        )];
    }
    // #8562: the file only — launchd is never told; the note says when it applies.
    let what = format!(
        "remove `{}` from the ProgramArguments of `{MPM}`, every other byte unchanged; the \
         plist file only, written; pending reload — `{MPM}` is not restarted. {}",
        removed.join(" "),
        load_note(MPM, &path)
    );
    if mode == RepairMode::DryRun {
        return vec![step(what, StepStatus::Planned)];
    }
    if let Err(e) = write_atomic(&path, edited.as_bytes()) {
        return vec![step(
            what,
            StepStatus::Failed(format!("could not write it, plist unchanged: {e}")),
        )];
    }
    vec![step(what, StepStatus::Applied { backup: None })]
}

#[cfg(test)]
#[path = "doctor_launchd_addr_flag_tests.rs"]
mod tests;
