//! Tests for the `plan_runner` doctor row (#13141).
//!
//! Every `launchctl` call goes to [`Fake`], which panics on a verb that could
//! change launchd; no test here reads the real GUI domain. The LaunchAgents
//! directory and the assistants root are temp directories.

use std::cell::RefCell;

use super::super::doctor_console_launchd::LaunchctlOutput;
use super::*;

type Answer = Result<LaunchctlOutput, String>;

fn ok(stdout: &str) -> Answer {
    Ok(LaunchctlOutput {
        success: true,
        stdout: stdout.to_string(),
        stderr: String::new(),
    })
}

fn failed(stderr: &str) -> Answer {
    Ok(LaunchctlOutput {
        success: false,
        stdout: String::new(),
        stderr: stderr.to_string(),
    })
}

fn not_found() -> Answer {
    failed("Bad request.\nCould not find service in domain for user gui: 501\n")
}

/// `launchctl print` output with `lines` at the job's own depth.
fn printed(lines: &str) -> Answer {
    ok(&format!(
        "gui/501/job = {{\n\tactive count = 1\n{lines}\n\tenvironment = {{\n\t\tPATH => /bin\n\t}}\n}}\n"
    ))
}

/// A `launchctl` that answers for the plan runner's label and records calls.
struct Fake {
    print: Answer,
    disabled: Answer,
    calls: RefCell<Vec<Vec<String>>>,
}

impl Fake {
    fn new(print: Answer) -> Self {
        Self {
            print,
            disabled: ok("disabled services = {\n}\n"),
            calls: RefCell::new(Vec::new()),
        }
    }
}

impl Launchctl for Fake {
    fn run(&self, args: &[String]) -> Result<LaunchctlOutput, String> {
        self.calls.borrow_mut().push(args.to_vec());
        match args[0].as_str() {
            "print" => self.print.clone(),
            "print-disabled" => self.disabled.clone(),
            other => panic!("the row must only read, but ran launchctl {other}"),
        }
    }
}

/// A scratch LaunchAgents directory and assistants root.
struct Host {
    _dir: tempfile::TempDir,
    job: PlanJob,
}

impl Host {
    /// No assistant and no plist.
    fn bare() -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let agents = dir.path().join("LaunchAgents");
        let root = dir.path().join("trusty-agents");
        std::fs::create_dir_all(&agents).expect("agents dir");
        std::fs::create_dir_all(&root).expect("assistants root");
        let mut job = PlanJob::current(agents, root);
        job.uid = 501;
        Self { _dir: dir, job }
    }

    /// One assistant, no plan runner plist.
    fn with_assistant() -> Self {
        let host = Self::bare();
        let home = host.job.assistants_root.join("demo");
        std::fs::create_dir_all(&home).expect("assistant home");
        std::fs::write(home.join("instructions.md"), "").expect("instructions");
        host
    }

    /// One assistant and the plan runner's plist.
    fn installed() -> Self {
        let host = Self::with_assistant();
        std::fs::write(host.job.plist(), "").expect("plist");
        host
    }

    fn row(&self, print: Answer) -> DoctorCheck {
        check_with(&Fake::new(print), &self.job)
    }

    /// The row when `print-disabled` answers `disabled`.
    fn row_with(&self, print: Answer, disabled: Answer) -> DoctorCheck {
        let mut lc = Fake::new(print);
        lc.disabled = disabled;
        check_with(&lc, &self.job)
    }

    /// `print-disabled` output that lists the job's label as disabled.
    fn label_disabled(&self) -> Answer {
        ok(&format!(
            "disabled services = {{\n\t\"{}\" => disabled\n}}\n",
            self.job.label
        ))
    }
}

/// `launchctl print` of a running job.
fn running() -> Answer {
    printed("\tstate = running\n\tpid = 4242")
}

/// `launchctl print` of a loaded job with no process.
fn stopped() -> Answer {
    printed("\tstate = not running\n\tlast exit code = 1")
}

#[test]
fn the_label_is_the_plan_sub_unit_of_trusty_assistants() {
    let job = PlanJob::current(PathBuf::new(), PathBuf::new());
    assert_eq!(job.label, "com.trusty.assistants.plan");
}

#[test]
fn a_running_job_is_ok() {
    let host = Host::installed();
    let row = host.row(printed("\tstate = running\n\tpid = 4242"));
    assert_eq!(row.name, CHECK_NAME);
    assert_eq!(row.status, CheckStatus::Ok, "{}", row.message);
    assert_eq!(
        row.message,
        "com.trusty.assistants.plan loaded in gui/501, running (pid 4242)"
    );
}

#[test]
fn a_running_job_without_its_plist_warns() {
    let host = Host::with_assistant();
    let row = host.row(printed("\tstate = running\n\tpid = 4242"));
    assert_eq!(row.status, CheckStatus::Warn, "{}", row.message);
    assert!(
        row.message.contains("no LaunchAgent plist"),
        "{}",
        row.message
    );
    assert!(row.message.contains(LOAD), "{}", row.message);
}

#[test]
fn a_stopped_job_warns_with_its_last_exit_status() {
    let host = Host::installed();
    for (lines, shown) in [
        (
            "\tstate = not running\n\tlast exit code = 78: EX_CONFIG",
            "(state: not running, last exit code 78: EX_CONFIG)",
        ),
        (
            "\tstate = spawn scheduled\n\tlast terminating signal = Killed: 9",
            "(state: spawn scheduled, last terminating signal Killed: 9)",
        ),
        (
            "\tstate = not running\n\tlast exit code = (never exited)",
            "(state: not running)",
        ),
    ] {
        let row = host.row(printed(lines));
        assert_eq!(row.status, CheckStatus::Warn, "{}", row.message);
        assert!(row.message.contains("but not running"), "{}", row.message);
        assert!(row.message.contains(shown), "{}", row.message);
        assert!(
            row.message.contains(&format!("`{RESTART}`")),
            "{}",
            row.message
        );
    }
}

#[test]
fn an_unloaded_job_warns_and_names_the_load() {
    let host = Host::installed();
    let row = host.row(not_found());
    assert_eq!(row.status, CheckStatus::Warn, "{}", row.message);
    assert!(
        row.message.contains("is present but") && row.message.contains("is not loaded"),
        "{}",
        row.message
    );
    assert!(
        row.message.ends_with(&format!("`{LOAD}` loads it")),
        "{}",
        row.message
    );
}

/// `ta plan install-agent --load` does not enable a label, so the row names
/// the enable first.
#[test]
fn a_disabled_job_names_the_enable_before_the_load() {
    let host = Host::installed();
    let row = host.row_with(not_found(), host.label_disabled());
    assert_eq!(row.status, CheckStatus::Warn, "{}", row.message);
    let enable = format!("`launchctl enable {}`, then `{LOAD}`", host.job.target());
    assert!(row.message.contains(&enable), "{}", row.message);
}

#[test]
fn a_disabled_job_that_is_not_installed_names_the_enable_before_the_install() {
    let host = Host::with_assistant();
    let row = host.row_with(not_found(), host.label_disabled());
    assert_eq!(row.status, CheckStatus::Warn, "{}", row.message);
    assert!(row.message.contains("not installed"), "{}", row.message);
    let repair = format!(
        "`launchctl enable {}`, then `{LOAD}`, installs it",
        host.job.target()
    );
    assert!(row.message.ends_with(&repair), "{}", row.message);
}

/// The restart boots the job out, and launchd refuses to load a disabled label
/// again, so the enable must come first.
#[test]
fn a_stopped_disabled_job_names_the_enable_before_the_restart() {
    let host = Host::installed();
    let row = host.row_with(stopped(), host.label_disabled());
    assert_eq!(row.status, CheckStatus::Warn, "{}", row.message);
    assert!(row.message.contains("but not running"), "{}", row.message);
    let repair = format!(
        "the label is disabled: `launchctl enable {}`, then `{RESTART}`, restarts it",
        host.job.target()
    );
    assert!(row.message.ends_with(&repair), "{}", row.message);
}

#[test]
fn a_running_disabled_job_warns_about_the_next_login() {
    let host = Host::installed();
    let row = host.row_with(running(), host.label_disabled());
    assert_eq!(row.status, CheckStatus::Warn, "{}", row.message);
    let tail = format!(
        "will not start at the next login — `launchctl enable {}` enables it",
        host.job.target()
    );
    assert!(row.message.ends_with(&tail), "{}", row.message);

    // With no plist either, the enable still comes before the install.
    let host = Host::with_assistant();
    let row = host.row_with(running(), host.label_disabled());
    assert_eq!(row.status, CheckStatus::Warn, "{}", row.message);
    let repair = format!(
        "`launchctl enable {}`, then `{LOAD}`, writes it",
        host.job.target()
    );
    assert!(row.message.ends_with(&repair), "{}", row.message);
}

#[test]
fn an_unreadable_disabled_state_is_never_better_than_what_is_known() {
    let host = Host::installed();
    for (disabled, cause) in [
        (Err("no answer in time".to_string()), "no answer in time"),
        (failed("no such domain"), "failed: no such domain"),
        (ok(""), "answered without a list"),
    ] {
        for (print, status) in [
            (running(), CheckStatus::Unknown),
            (stopped(), CheckStatus::Warn),
            (not_found(), CheckStatus::Warn),
        ] {
            let row = host.row_with(print, disabled.clone());
            assert_eq!(row.status, status, "{}", row.message);
            assert!(row.message.ends_with(cause), "{}", row.message);
        }
    }
}

#[test]
fn a_job_that_is_not_installed_warns_and_names_the_install() {
    let host = Host::with_assistant();
    let row = host.row(not_found());
    assert_eq!(row.status, CheckStatus::Warn, "{}", row.message);
    assert!(row.message.contains("not installed"), "{}", row.message);
    assert!(
        row.message.ends_with(&format!("`{LOAD}` installs it")),
        "{}",
        row.message
    );
}

#[test]
fn no_assistants_is_a_neutral_row_that_asks_launchd_nothing() {
    let mut host = Host::bare();
    // Neither another product's agent nor a plain directory is an assistant.
    std::fs::write(host.job.agents_dir.join("com.trusty.console.plist"), "").expect("plist");
    std::fs::create_dir_all(host.job.assistants_root.join("demo")).expect("plain directory");
    let lc = Fake::new(not_found());
    let row = check_with(&lc, &host.job);
    assert_eq!(row.status, CheckStatus::Ok, "{}", row.message);
    assert!(
        row.message.contains("no assistant is set up"),
        "{}",
        row.message
    );
    // Neither directory exists at all.
    host.job.agents_dir = host.job.agents_dir.join("absent");
    host.job.assistants_root = host.job.assistants_root.join("absent");
    assert_eq!(check_with(&lc, &host.job).status, CheckStatus::Ok);
    assert!(lc.calls.borrow().is_empty(), "{:?}", lc.calls.borrow());
}

#[test]
fn an_ask_agent_or_an_assistant_home_counts_as_set_up() {
    assert_eq!(set_up(&Host::bare().job), Ok(false));
    assert_eq!(set_up(&Host::with_assistant().job), Ok(true));
    let host = Host::bare();
    let ask = format!("{}.ask.demo.plist", assistants_label());
    std::fs::write(host.job.agents_dir.join(ask), "").expect("ask plist");
    assert_eq!(set_up(&host.job), Ok(true));
}

#[test]
fn an_answer_that_cannot_be_read_is_unknown() {
    let host = Host::installed();
    for print in [
        Err("`launchctl print` did not answer within its budget".to_string()),
        failed("Could not find domain for user gui: 501"),
        failed(""),
        ok(""),
        printed("\tpid = 4242"),
        printed("\tstate = running"),
        printed("\tstate = running\n\tpid = many"),
    ] {
        let row = host.row(print.clone());
        assert_eq!(
            row.status,
            CheckStatus::Unknown,
            "{print:?}: {}",
            row.message
        );
        assert!(
            row.message.starts_with("could not read the state of"),
            "{}",
            row.message
        );
    }
}

/// An assistants root that cannot be listed is not "no assistants".
#[test]
fn an_unreadable_assistants_root_is_unknown() {
    let mut host = Host::bare();
    let file = host.job.agents_dir.join("not-a-directory");
    std::fs::write(&file, "").expect("file");
    host.job.assistants_root = file;
    let row = host.row(not_found());
    assert_eq!(row.status, CheckStatus::Unknown, "{}", row.message);
}

#[test]
fn a_nested_block_does_not_pass_for_the_jobs_state() {
    let text = "job = {\n\tsub = {\n\t\tstate = running\n\t\tpid = 7\n\t}\n\tstate = waiting\n}\n";
    assert_eq!(job_value(text, "state"), Some("waiting"));
    assert_eq!(job_value(text, "pid"), None);
}

/// #12951: `ta runner run` has no scheduler, so its plist beside a missing
/// plan runner is still a finding, and only the plan runner's label is read.
/// Both installed at once is the normal state, not a finding.
#[test]
fn the_assistant_runner_does_not_stand_in_for_the_plan_runner() {
    let host = Host::bare();
    let runner = format!("{}.plist", sub_label(&assistants_label(), "runner"));
    std::fs::write(host.job.agents_dir.join(runner), "").expect("runner plist");
    let lc = Fake::new(not_found());
    let row = check_with(&lc, &host.job);
    assert_eq!(row.status, CheckStatus::Warn, "{}", row.message);
    assert_eq!(
        *lc.calls.borrow(),
        [
            ["print".to_string(), host.job.target()],
            ["print-disabled".to_string(), host.job.domain()],
        ]
    );

    std::fs::write(host.job.plist(), "").expect("plan plist");
    let row = host.row(printed("\tstate = running\n\tpid = 4242"));
    assert_eq!(row.status, CheckStatus::Ok, "{}", row.message);
}

#[test]
fn the_assistants_root_is_the_one_ta_uses() {
    let home = Path::new("/h");
    let root = |set: &[(&str, &str)]| {
        assistants_root(home, |key| {
            set.iter()
                .find(|(name, _)| *name == key)
                .map(|(_, value)| OsString::from(value))
        })
    };
    assert_eq!(root(&[]), home.join("trusty-agents"));
    let old = ("TAGENT_ASSISTANTS_DIR", "/b");
    assert_eq!(root(&[("TA_ASSISTANTS_DIR", "/a"), old]), Path::new("/a"));
    assert_eq!(root(&[("TA_ASSISTANTS_DIR", ""), old]), Path::new("/b"));
}

#[test]
fn the_live_row_never_reads_launchd_in_a_test_build() {
    let home = tempfile::tempdir().expect("tempdir");
    let row = check_plan_runner(home.path());
    assert_eq!(row.status, CheckStatus::Ok, "{}", row.message);
    assert!(row.message.contains("not applicable"), "{}", row.message);
}
