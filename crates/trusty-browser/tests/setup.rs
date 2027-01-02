//! `setup` from every state a Mac can be in (#14847).
//!
//! HOME is a temp directory. `launchctl`, `codesign`, `tm`, the clipboard and the
//! terminal are [`FakeMac`], so no run reaches this Mac's launchd domain, Keychain,
//! Chrome or real configuration. The broker is real, with in-memory keys, and is
//! started and stopped by the fake `launchctl`.
#![cfg(target_os = "macos")]

#[path = "common/chrome.rs"]
mod chrome;
mod common;

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::fs;
use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::fs::MetadataExt;
use std::os::unix::net::UnixListener;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use chrome::{Answer, Profile, Service, once};
use trusty_browser::assets;
use trusty_browser::audit::Audit;
use trusty_browser::build_id;
use trusty_browser::install_host;
use trusty_browser::launchd::{self, Launchctl, Layout, Outcome};
use trusty_browser::mcp_session::CodeSession;
use trusty_browser::pyjson::Json;
use trusty_browser::setup::{
    CONNECT_TRIES, MCP_DECLINED, RECONNECT_TRIES, START_TRIES, SetupError, run,
};
use trusty_browser::setup_machine::{BrokerProcess, Machine};
use trusty_browser::versions::OWN;

/// A program file of the build `uuid`: a Mach-O header with one `LC_UUID` command (#14980).
fn program(uuid: [u8; 16]) -> Vec<u8> {
    let words: [u32; 10] = [0xfeed_facf, 0, 0, 2, 1, 24, 0, 0, 0x1b, 24];
    let mut out: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
    out.extend(uuid);
    out
}

/// The build of this test, which plays the installed program.
fn own_build() -> [u8; 16] {
    let own = hex::decode(build_id::own().expect("a build id")).expect("hex");
    own.try_into().expect("16 bytes")
}

/// The process behind `operator.sock` on a [`FakeMac`].
const LISTENER: i32 = 4711;

/// A Mac whose every effect is recorded.
struct FakeMac {
    layout: Layout,
    service: RefCell<Option<Service>>,
    /// The file launchd loaded the job from.
    job: RefCell<Option<PathBuf>>,
    started: Cell<SystemTime>,
    /// The process that launchd names for the job.
    job_pid: Cell<i32>,
    /// The kernel does not tell when the listener started.
    ageless: Cell<bool>,
    /// The brokers that launchd starts cannot tell their version and build (#14980).
    older: Cell<bool>,
    /// launchd accepts the job, but no broker comes up.
    broken: Cell<bool>,
    /// launchctl refuses to load or restart the job.
    load_fails: Cell<bool>,
    signed: bool,
    interactive: Cell<bool>,
    answers: RefCell<VecDeque<&'static str>>,
    chrome: Profile,
    /// Chrome clicks Connect at this pause.
    connects_at: Cell<Option<u32>>,
    /// The extension has not stored the new grant yet; it has at the next pause.
    storing: Cell<bool>,
    /// The worker comes back at a pause after the broker restarted.
    returns: Cell<bool>,
    pauses: Cell<u32>,
    /// The broker refuses a Connect for this reason at the next pause.
    refuses: Cell<Option<&'static str>>,
    /// Real time each pause takes.
    pause: Duration,
    echo: bool,
    /// `tm`'s entry; `tm` is absent when `has_tm` is false.
    has_tm: bool,
    entry: RefCell<Option<String>>,
    add_fails: bool,
    /// Something else takes the record's path while the MCP question is open.
    record_taken: bool,
    /// `tm mcp get` fails for another reason from this call on, counted from 0.
    get_fails_from: usize,
    lines: RefCell<Vec<String>>,
    asked: RefCell<Vec<String>>,
    clipboard: RefCell<Vec<String>>,
    launchctl: RefCell<Vec<String>>,
    tm: RefCell<Vec<String>>,
}

impl FakeMac {
    fn new(home: &Path) -> FakeMac {
        let bin = home.join("bin");
        fs::create_dir_all(&bin).expect("bin");
        for name in ["trusty-browser", "trusty-browser-mcp"] {
            if !bin.join(name).exists() {
                fs::write(bin.join(name), program(own_build())).expect("binary");
            }
        }
        FakeMac {
            layout: Layout {
                home: home.to_path_buf(),
                state: home.join(".trusty/browser"),
                exe: bin.join("trusty-browser"),
                uid: 501,
            },
            service: RefCell::new(None),
            job: RefCell::new(None),
            started: Cell::new(UNIX_EPOCH),
            job_pid: Cell::new(LISTENER),
            ageless: Cell::new(false),
            older: Cell::new(false),
            broken: Cell::new(false),
            load_fails: Cell::new(false),
            signed: true,
            interactive: Cell::new(true),
            answers: RefCell::default(),
            chrome: Profile::alpha(),
            connects_at: Cell::new(Some(1)),
            storing: Cell::new(false),
            returns: Cell::new(true),
            pauses: Cell::new(0),
            refuses: Cell::new(None),
            pause: Duration::ZERO,
            echo: false,
            has_tm: true,
            entry: RefCell::new(None),
            add_fails: false,
            record_taken: false,
            get_fails_from: usize::MAX,
            lines: RefCell::default(),
            asked: RefCell::default(),
            clipboard: RefCell::default(),
            launchctl: RefCell::default(),
            tm: RefCell::default(),
        }
    }

    /// A finished install: broker, Chrome and the `tm` entry.
    fn finished(home: &Path) -> FakeMac {
        let mac = FakeMac::new(home);
        mac.registered();
        mac.chrome.connect(&mac.layout.state);
        *mac.entry.borrow_mut() = Some("mine".to_owned());
        mac
    }

    /// The files and the job, by the installer's own code.
    fn registered(&self) {
        launchd::register_as_is(&self.layout, self).expect("register");
        self.launchctl.borrow_mut().clear();
    }

    fn run(&self) -> Result<(), SetupError> {
        run(&self.layout, self)
    }

    fn said(&self, text: &str) -> bool {
        self.lines.borrow().iter().any(|l| l.contains(text))
    }

    /// The old broker outlived an upgrade: same files, new binary. Each build of
    /// these tests has the same version number.
    fn upgraded(&self) {
        self.placed([2; 16]);
    }

    /// An installer puts a program of the build `uuid` in place, after the broker started.
    fn placed(&self, uuid: [u8; 16]) {
        let exe = &self.layout.exe;
        fs::write(exe.with_extension("new"), program(uuid)).expect("new binary");
        fs::rename(exe.with_extension("new"), exe).expect("rename");
        self.started.set(UNIX_EPOCH);
    }

    fn start_service(&self) {
        *self.service.borrow_mut() = None;
        if !self.broken.get() {
            let state = &self.layout.state;
            let service = if self.older.get() {
                Service::start_older(state)
            } else {
                Service::start_build(state, build_id::of_file(&self.layout.exe))
            };
            *self.service.borrow_mut() = Some(service);
            self.started.set(SystemTime::now());
        }
    }

    fn verbs(&self) -> Vec<String> {
        let calls = self.launchctl.borrow();
        calls
            .iter()
            .filter_map(|c| c.split(' ').next().map(str::to_owned))
            .collect()
    }

    /// Path, inode, size and change time of every file the install owns.
    fn files(&self) -> Vec<(PathBuf, u64, u64, i64, i64)> {
        fn walk(dir: &Path, out: &mut Vec<(PathBuf, u64, u64, i64, i64)>) {
            for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
                let path = entry.path();
                let m = path.symlink_metadata().expect("stat");
                if m.is_dir() {
                    walk(&path, out);
                }
                out.push((path, m.ino(), m.size(), m.ctime(), m.ctime_nsec()));
            }
        }
        let mut out = Vec::new();
        walk(&self.layout.home.join("Library"), &mut out);
        walk(&self.layout.state.join("extension"), &mut out);
        for name in [
            "chrome-native-host",
            "chrome-native-host.enroll",
            MCP_DECLINED,
        ] {
            if let Ok(m) = self.layout.state.join(name).symlink_metadata() {
                out.push((name.into(), m.ino(), m.size(), m.ctime(), m.ctime_nsec()));
            }
        }
        out.sort();
        out
    }

    /// The grant ids and the pairings, as the operator sees them.
    fn consent(&self) -> (Vec<String>, Json) {
        let state = &self.layout.state;
        let grants = once(state, "operator.sock", r#"{"op":"grants"}"#);
        let Some(Json::Array(rows)) = grants.get("grants") else {
            panic!("{grants:?}");
        };
        let ids = rows.iter().map(|g| common::s(g, "grant").to_owned());
        let pairings = once(state, "operator.sock", r#"{"op":"pairings"}"#);
        (ids.collect(), pairings)
    }

    /// No audit line of this broker ends a grant or a pairing.
    fn assert_nothing_revoked(&self) {
        let audit = fs::read_to_string(self.layout.state.join("audit.jsonl")).unwrap_or_default();
        for line in audit.lines() {
            let row = Json::parse(line.as_bytes()).expect("audit line");
            let event = common::s(&row, "event");
            assert!(
                !["revoke", "unpair", "grant_end", "pair_replaced"].contains(&event),
                "{line}"
            );
        }
    }
}

impl Launchctl for FakeMac {
    fn run(&self, args: &[&str]) -> io::Result<Outcome> {
        self.launchctl.borrow_mut().push(args.join(" "));
        let mut out = Outcome::default();
        match args[0] {
            "print" => match &*self.job.borrow() {
                Some(path) => {
                    out.stdout = format!(
                        "\tpath = {}\n\tstate = running\n\tpid = {}\n",
                        path.display(),
                        self.job_pid.get()
                    )
                }
                None => out.code = 113,
            },
            "bootstrap" | "kickstart" if self.load_fails.get() => {
                out.code = 5;
                out.stderr = "Input/output error".to_owned();
            }
            "bootstrap" => {
                *self.job.borrow_mut() = Some(PathBuf::from(args[2]));
                self.start_service();
            }
            "kickstart" => self.start_service(),
            other => panic!("setup must not call launchctl {other}"),
        }
        Ok(out)
    }
}

impl Machine for FakeMac {
    fn launchctl(&self) -> &dyn Launchctl {
        self
    }
    fn signed(&self, _exe: &Path) -> bool {
        self.signed
    }
    fn broker(&self, _state: &Path) -> io::Result<BrokerProcess> {
        if self.service.borrow().is_none() {
            return Err(io::ErrorKind::NotFound.into());
        }
        Ok(BrokerProcess {
            exe: self.layout.exe.clone(),
            started: self.started.get(),
        })
    }
    fn listener(&self, _state: &Path) -> io::Result<(i32, SystemTime)> {
        if self.ageless.get() {
            return Err(io::Error::other("cannot read the broker's start time"));
        }
        Ok((LISTENER, self.started.get()))
    }
    fn interactive(&self) -> bool {
        self.interactive.get()
    }
    fn say(&self, line: &str) {
        if self.echo {
            println!("{line}");
            io::stdout().flush().expect("flush");
        }
        self.lines.borrow_mut().push(line.to_owned());
    }
    fn ask(&self, question: &str) -> Option<String> {
        assert!(
            self.interactive.get(),
            "asked without a terminal: {question}"
        );
        self.asked.borrow_mut().push(question.to_owned());
        if self.record_taken {
            fs::create_dir(self.layout.state.join(MCP_DECLINED)).expect("mkdir");
        }
        self.answers.borrow_mut().pop_front().map(str::to_owned)
    }
    fn copy(&self, text: &str) -> io::Result<()> {
        self.clipboard.borrow_mut().push(text.to_owned());
        Ok(())
    }
    fn tm(&self, args: &[&str]) -> io::Result<Outcome> {
        if !self.has_tm {
            return Err(io::ErrorKind::NotFound.into());
        }
        let calls = self.tm.borrow().len();
        self.tm.borrow_mut().push(args.join(" "));
        let mut out = Outcome::default();
        match args[1] {
            "get" if calls >= self.get_fails_from => {
                out.code = 1;
                out.stderr = "Error: cannot read the settings".to_owned();
            }
            "get" if self.entry.borrow().is_none() => {
                out.code = 1;
                out.stderr = "Error: MCP server 'trusty-browser-mcp' not found in /x".to_owned();
            }
            "get" => {}
            "add" if self.add_fails => {
                out.code = 1;
                out.stderr = "Error: read-only".to_owned();
            }
            "add" => *self.entry.borrow_mut() = Some(args[3].to_owned()),
            other => panic!("setup must not call tm mcp {other}"),
        }
        Ok(out)
    }
    fn pause(&self, _time: Duration) {
        std::thread::sleep(self.pause);
        let n = self.pauses.get() + 1;
        self.pauses.set(n);
        let state = &self.layout.state;
        if let Some(reason) = self.refuses.take() {
            Audit::new(state).refuse("enrollment", reason, None, None);
        }
        if self.service.borrow().is_none() {
            return;
        }
        if self.storing.take() {
            self.chrome.answers(Answer::NoSuchTab);
        }
        if self.consent().0.is_empty() {
            if self.connects_at.get().is_some_and(|at| n >= at) {
                // As `extension/codes.js`: the broker has the grant before the extension does.
                self.chrome.answers(Answer::Refuse("UnknownGrant"));
                self.storing.set(true);
                self.returns.set(false);
                self.chrome.connect(state);
            }
        } else if self.returns.replace(false) {
            self.chrome.wake(state);
        }
    }
}

#[test]
fn a_clean_install_ends_with_a_proven_connection() {
    let dir = common::state_dir();
    let mac = FakeMac::new(dir.path());
    mac.answers.borrow_mut().extend(["", "n"]);
    mac.run().expect("finished");
    assert_eq!(mac.verbs(), ["print", "bootstrap"]);
    let (plist, hosts) = launchd::registration(&mac.layout).expect("ours");
    assert!(plist == launchd::Presence::Ours && hosts);
    let folder = mac.layout.state.join("extension");
    assert!(folder.join("manifest.json").is_file());
    // The person reads the account rule before the first click, and the real folder.
    let lines = mac.lines.borrow();
    let at = |text: &str| {
        let found = lines.iter().position(|l| l.contains(text));
        found.unwrap_or_else(|| panic!("no line with {text}: {lines:#?}"))
    };
    assert!(at("signed in to a Google account") < at("chrome://extensions"));
    assert!(at("Load unpacked") < at(&folder.display().to_string()));
    assert!(at("then Connect, then Allow") < at("Waiting up to 5 minutes"));
    assert!(at("alpha@example.com: connected.") == lines.len() - 1);
    // #14980: the last line names both versions.
    let installed = assets::installed_version().expect("version");
    let versions = format!(" Extension {installed}: current. Broker {OWN}: current.");
    assert!(lines[lines.len() - 1].ends_with(&versions), "{lines:#?}");
    drop(lines);
    assert!(!mac.said("signature"), "a signed program needs no warning");
    mac.assert_nothing_revoked();
}

#[test]
fn a_second_run_writes_nothing_and_calls_no_launchctl() {
    let dir = common::state_dir();
    let mac = FakeMac::finished(dir.path());
    let (files, consent) = (mac.files(), mac.consent());
    assert!(files.len() > 30, "the walk sees the install");
    for _ in 0..2 {
        mac.run().expect("finished");
    }
    assert_eq!(mac.files(), files);
    assert!(mac.launchctl.borrow().is_empty(), "{:?}", mac.launchctl);
    assert!(mac.asked.borrow().is_empty(), "{:?}", mac.asked);
    assert!(mac.clipboard.borrow().is_empty());
    assert_eq!(mac.pauses.get(), 0);
    assert_eq!(mac.consent(), consent);
    mac.assert_nothing_revoked();
}

/// Owner decision of 31 December 2026: a restart at once, never a question.
#[test]
fn an_old_broker_restarts_with_and_without_agents() {
    for interactive in [true, false] {
        for agents in [0, 1] {
            let case = format!("interactive {interactive}, agents {agents}");
            let dir = common::state_dir();
            let mac = FakeMac::finished(dir.path());
            mac.interactive.set(interactive);
            let mut session = CodeSession::new(mac.layout.state.join("agent.sock"));
            if agents == 1 {
                session.connect(None).expect("attached");
            }
            let consent = mac.consent();
            mac.upgraded();
            mac.run().unwrap_or_else(|e| panic!("{case}: {e}"));
            assert_eq!(mac.verbs(), ["print", "kickstart"], "{case}");
            assert!(mac.asked.borrow().is_empty(), "{case}");
            assert!(
                mac.said("attached agents lose their browser session and must connect again"),
                "{case}"
            );
            if agents == 1 {
                let tab = vec![("tab", Json::Int(1))];
                session
                    .call("select", tab)
                    .expect_err("the session is over");
            }
            assert_eq!(mac.consent(), consent, "{case}: grants and pairings stay");
            mac.assert_nothing_revoked();
        }
    }
}

/// #14980: the same program put in place again is no reason to end the agents' sessions.
#[test]
fn a_broker_of_the_same_build_is_not_restarted_for_a_new_file_time() {
    let dir = common::state_dir();
    let mac = FakeMac::finished(dir.path());
    mac.placed(own_build());
    let mut session = CodeSession::new(mac.layout.state.join("agent.sock"));
    session.connect(None).expect("attached");
    mac.run().expect("finished");
    assert!(mac.launchctl.borrow().is_empty(), "{:?}", mac.launchctl);
    assert!(mac.said("Broker: running on this build."));
    assert!(
        session.connect(None).is_err(),
        "the session is still attached, so a second one is refused"
    );
    // A new build with the same version number is noticed.
    mac.upgraded();
    mac.run().expect("finished");
    assert_eq!(mac.verbs(), ["print", "kickstart"]);
}

/// #14980: an old build that started after the new file was put in place is still the old build.
#[test]
fn a_broker_of_another_build_is_restarted_whatever_its_start_time() {
    let dir = common::state_dir();
    let mac = FakeMac::finished(dir.path());
    mac.upgraded();
    mac.started.set(SystemTime::now() + Duration::from_secs(60));
    mac.run().expect("finished");
    assert_eq!(mac.verbs(), ["print", "kickstart"]);
}

/// #15003: the check at the end names an extension whose older code still runs, and `setup` has done its part.
#[test]
fn older_code_under_the_new_manifest_is_named_at_the_end() {
    let dir = common::state_dir();
    let mac = FakeMac::finished(dir.path());
    let installed = assets::installed_version().expect("version");
    let told = format!(r#"{{"version":"{installed}","code":"0123456789abcdef"}}"#);
    mac.chrome.tells(Some(&told));
    mac.run().expect("finished");
    assert!(mac.said(" Extension: older, Chrome still runs the earlier code"));
    assert!(mac.said("click Reload on Trusty Browser at chrome://extensions, then Connect."));
    assert!(!mac.said(&format!("Extension {installed}: current")));
}

/// #14980: a broker that tells no build, or a file that has none, leaves the start time alone.
#[test]
fn a_broker_without_a_build_is_known_by_its_age() {
    for older in [true, false] {
        let dir = common::state_dir();
        let mac = FakeMac::new(dir.path());
        mac.older.set(older);
        if !older {
            fs::write(&mac.layout.exe, "no Mach-O").expect("binary");
        }
        mac.registered();
        mac.chrome.connect(&mac.layout.state);
        *mac.entry.borrow_mut() = Some("mine".to_owned());
        mac.run().expect("finished");
        assert!(mac.launchctl.borrow().is_empty(), "older {older}: young");
        assert_eq!(mac.said("Broker: older, it cannot give its version"), older);
        assert!(
            !mac.said(&format!("Broker {OWN}: current")),
            "older {older}"
        );
        // The file changed after the broker started, and nothing shows that the build did not.
        mac.started.set(UNIX_EPOCH);
        mac.run().expect("finished");
        assert_eq!(mac.verbs(), ["print", "kickstart"], "older {older}: old");
    }
}

/// The states an interrupted run leaves; each goes on at its first open step.
#[test]
fn an_interrupted_run_goes_on_at_the_first_open_step() {
    type Left = fn(&FakeMac);
    // Name, state, launchctl verbs, and whether the extension is still to be loaded.
    let cases: [(&str, Left, &[&str], bool); 6] = [
        (
            "host files only",
            |m| {
                let hosts = install_host::default_directory(&m.layout.home).expect("dir");
                install_host::install(&m.layout.state, &hosts, &m.layout.exe).expect("hosts");
            },
            &["print", "bootstrap"],
            true,
        ),
        (
            "files written, job not loaded",
            |m| {
                m.registered();
                *m.service.borrow_mut() = None;
                *m.job.borrow_mut() = None;
            },
            &["print", "bootstrap"],
            true,
        ),
        (
            "new binary, old broker",
            |m| {
                m.registered();
                m.chrome.connect(&m.layout.state);
                m.upgraded();
            },
            &["print", "kickstart"],
            false,
        ),
        ("broker up", |m| m.registered(), &[], true),
        (
            "paired, not connected",
            |m| {
                m.registered();
                m.chrome.pair(&m.layout.state);
            },
            &[],
            false,
        ),
        (
            "connected, MCP open",
            |m| {
                m.registered();
                m.chrome.connect(&m.layout.state);
            },
            &[],
            false,
        ),
    ];
    for (name, left, verbs, loads) in cases {
        let dir = common::state_dir();
        let mac = FakeMac::new(dir.path());
        left(&mac);
        mac.launchctl.borrow_mut().clear();
        // Everything after the broker step asks; an ended input answers nothing.
        mac.run().unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(mac.verbs(), verbs, "{name}");
        assert_eq!(mac.said("Load unpacked"), loads, "{name}");
        assert_eq!(mac.entry.borrow().as_deref(), None, "{name}");
        mac.assert_nothing_revoked();
    }
}

/// A missing file is written again; the current broker is not restarted for it.
#[test]
fn a_missing_file_is_repaired_without_a_restart() {
    let dir = common::state_dir();
    let mac = FakeMac::finished(dir.path());
    let state = &mac.layout.state;
    fs::remove_file(state.join("extension/manifest.json")).expect("rm");
    fs::remove_file(state.join("chrome-native-host")).expect("rm");
    mac.run().expect("finished");
    assert!(mac.launchctl.borrow().is_empty());
    let stamp = assets::stamp(&assets::embedded());
    assert_eq!(assets::published(state), Some(stamp));
    assert!(launchd::registration(&mac.layout).expect("ours").1);
}

#[test]
fn no_certificate_does_not_stop_the_run() {
    let dir = common::state_dir();
    let mut mac = FakeMac::new(dir.path());
    mac.signed = false;
    mac.run().expect("finished");
    let lines = mac.lines.borrow();
    let told: Vec<_> = lines.iter().filter(|l| l.contains("signature")).collect();
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(told[0].contains("Keychain") && told[0].matches(". ").count() == 0);
}

fn foreign(path: &Path) {
    fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    let _ = fs::remove_file(path);
    fs::write(path, "foreign").expect("write");
}

#[test]
fn a_foreign_host_file_is_named_and_nothing_changes() {
    for finished in [false, true] {
        for which in 0..3 {
            let dir = common::state_dir();
            let mac = if finished {
                FakeMac::finished(dir.path())
            } else {
                FakeMac::new(dir.path())
            };
            let hosts = install_host::default_directory(dir.path()).expect("dir");
            let path = [
                launchd::plist_path(&mac.layout),
                hosts.join("com.trusty.browser.json"),
                mac.layout.state.join("chrome-native-host.enroll"),
            ][which]
                .clone();
            foreign(&path);
            let files = mac.files();
            let err = mac.run().expect_err("refused");
            assert!(matches!(err, SetupError::Foreign(_)), "{err:?}");
            let text = err.to_string();
            assert!(text.contains(&path.display().to_string()), "{text}");
            assert_eq!(mac.files(), files);
            assert!(mac.launchctl.borrow().is_empty());
        }
    }
}

#[test]
fn a_foreign_launchd_job_is_named_and_nothing_changes() {
    let dir = common::state_dir();
    let mac = FakeMac::new(dir.path());
    *mac.job.borrow_mut() = Some(PathBuf::from("/elsewhere/browser.plist"));
    let err = mac.run().expect_err("refused").to_string();
    assert!(
        err.contains("A different launchd job owns com.trusty.browser (/elsewhere/browser.plist)"),
        "{err}"
    );
    assert!(mac.files().is_empty());
    assert_eq!(mac.verbs(), ["print", "print"]);
}

#[test]
fn a_broker_without_our_registration_is_left_alone() {
    let dir = common::state_dir();
    let mac = FakeMac::finished(dir.path());
    fs::remove_file(launchd::plist_path(&mac.layout)).expect("rm");
    let files = mac.files();
    let err = mac.run().expect_err("refused");
    assert!(matches!(err, SetupError::UnmanagedBroker), "{err:?}");
    assert_eq!(mac.files(), files);
    assert!(mac.launchctl.borrow().is_empty());
    assert!(mac.service.borrow().is_some());
}

#[test]
fn a_broker_that_does_not_come_back_is_not_a_success() {
    let dir = common::state_dir();
    let mac = FakeMac::finished(dir.path());
    mac.upgraded();
    mac.broken.set(true);
    let err = mac.run().expect_err("no broker");
    assert!(matches!(err, SetupError::NotStarted(_)), "{err:?}");
    assert!(err.to_string().contains("Always Allow"), "{err}");
    assert_eq!(mac.pauses.get(), START_TRIES);
    // The next run finds the files in place and brings the broker up.
    mac.broken.set(false);
    mac.run().expect("repaired");
}

#[test]
fn a_launchctl_failure_is_not_a_success() {
    let dir = common::state_dir();
    let mac = FakeMac::new(dir.path());
    mac.load_fails.set(true);
    let err = mac.run().expect_err("not loaded");
    assert!(matches!(err, SetupError::Register(_)), "{err:?}");
    assert!(err.to_string().contains("Input/output error"), "{err}");
}

/// A broker that takes one call and gives no usable answer: `ok:false`, or none at all.
fn stuck(mac: &FakeMac, refuses: bool) -> std::thread::JoinHandle<()> {
    *mac.service.borrow_mut() = None;
    let sock = mac.layout.state.join("operator.sock");
    let listener = UnixListener::bind(&sock).expect("bind");
    std::thread::spawn(move || {
        let (mut s, _) = listener.accept().expect("accept");
        let mut head = [0u8; 4];
        io::Read::read_exact(&mut s, &mut head).expect("head");
        let mut body = vec![0u8; u32::from_ne_bytes(head) as usize];
        io::Read::read_exact(&mut s, &mut body).expect("body");
        if refuses {
            let reply = br#"{"ok":false,"error":"RevokeFailed"}"#;
            s.write_all(&(reply.len() as u32).to_ne_bytes()).expect("w");
            s.write_all(reply).expect("w");
        }
        // Silent until the caller gives up.
        let _ = io::Read::read(&mut s, &mut [0u8; 1]);
    })
}

/// #14979: this broker runs the installed program, so a restart would change nothing.
#[test]
fn a_broker_that_gives_no_usable_answer_is_not_restarted_blindly() {
    let dir = common::state_dir();
    let mac = FakeMac::new(dir.path());
    mac.registered();
    let server = stuck(&mac, true);
    let err = mac.run().expect_err("no answer");
    server.join().expect("join");
    assert!(matches!(err, SetupError::Silent(_)), "{err:?}");
    assert_eq!(mac.verbs(), ["print"], "a look at the job, no restart");
    // `setup` alone would end here again, so the message names what restarts it.
    let text = err.to_string();
    assert!(
        text.contains("run `trusty-browser install-service --no-sign`"),
        "{text}"
    );
}

/// #14979: after an upgrade the old broker is replaced also when it cannot answer.
#[test]
fn a_stuck_broker_older_than_the_program_is_restarted_once() {
    // The silent one takes the 15 s that `setup` gives an answer.
    for refuses in [true, false] {
        let dir = common::state_dir();
        let mac = FakeMac::finished(dir.path());
        let consent = mac.consent();
        let server = stuck(&mac, refuses);
        mac.upgraded();
        mac.run().unwrap_or_else(|e| panic!("{refuses}: {e}"));
        server.join().expect("join");
        assert_eq!(mac.verbs(), ["print", "print", "kickstart"], "{refuses}");
        assert!(mac.said("attached agents lose their browser session"));
        assert_eq!(mac.consent(), consent, "{refuses}: consent stays");
        mac.assert_nothing_revoked();
    }
}

/// #14979: an old broker that is still stuck after its restart is current now, so it is an error.
#[test]
fn a_broker_that_is_stuck_again_is_not_restarted_again() {
    let dir = common::state_dir();
    let mac = FakeMac::finished(dir.path());
    let server = stuck(&mac, true);
    mac.upgraded();
    mac.run().expect("restarted");
    server.join().expect("join");
    mac.launchctl.borrow_mut().clear();
    let server = stuck(&mac, true);
    let err = mac.run().expect_err("stuck again");
    server.join().expect("join");
    assert!(matches!(err, SetupError::Silent(_)), "{err:?}");
    assert_eq!(mac.verbs(), ["print"]);
}

/// #14979: a job from another file, no job, and a job with another process than the listener.
#[test]
fn a_stuck_broker_that_is_not_our_job_is_left_alone() {
    type Left = fn(&FakeMac);
    let cases: [(&str, Left, &str); 3] = [
        (
            "another file",
            |m| *m.job.borrow_mut() = Some(PathBuf::from("/elsewhere/browser.plist")),
            "(/elsewhere/browser.plist)",
        ),
        (
            "no job",
            |m| *m.job.borrow_mut() = None,
            "not started by this install",
        ),
        (
            "another process",
            |m| m.job_pid.set(LISTENER + 1),
            "not started by this install",
        ),
    ];
    for (name, left, want) in cases {
        let dir = common::state_dir();
        let mac = FakeMac::finished(dir.path());
        let server = stuck(&mac, true);
        mac.upgraded();
        left(&mac);
        let files = mac.files();
        let err = mac.run().expect_err(name).to_string();
        server.join().expect("join");
        assert!(err.contains(want), "{name}: {err}");
        assert_eq!(mac.verbs(), ["print"], "{name}");
        assert_eq!(mac.files(), files, "{name}");
    }
}

/// #14979: without the age nothing shows that the broker is an old one.
#[test]
fn a_stuck_broker_of_unknown_age_is_left_alone() {
    let dir = common::state_dir();
    let mac = FakeMac::finished(dir.path());
    let server = stuck(&mac, true);
    mac.upgraded();
    mac.ageless.set(true);
    let err = mac.run().expect_err("unknown age");
    server.join().expect("join");
    assert!(matches!(err, SetupError::Silent(_)), "{err:?}");
    assert_eq!(mac.verbs(), ["print"]);
}

#[test]
fn without_a_terminal_it_asks_nothing_and_does_not_wait() {
    let dir = common::state_dir();
    let mac = FakeMac::new(dir.path());
    mac.interactive.set(false);
    let err = mac.run().expect_err("not proven");
    assert!(matches!(err, SetupError::NotProven), "{err:?}");
    assert_eq!(
        mac.verbs(),
        ["print", "bootstrap"],
        "the broker needs no consent"
    );
    assert_eq!(mac.pauses.get(), 0);
    assert!(mac.asked.borrow().is_empty() && mac.clipboard.borrow().is_empty());
    assert!(mac.said("Load unpacked") && mac.said("then Connect, then Allow"));
    let server = mac.layout.exe.with_file_name("trusty-browser-mcp");
    let add = format!("tm mcp add trusty-browser-mcp {}", server.display());
    assert!(mac.said(&add), "{:#?}", mac.lines);
    assert_eq!(*mac.tm.borrow(), ["mcp get trusty-browser-mcp"]);
    // With Chrome connected, the same run is a success.
    mac.chrome.connect(&mac.layout.state);
    mac.run().expect("proven");
    assert!(mac.entry.borrow().is_none());
}

#[test]
fn the_clipboard_is_written_only_after_enter() {
    for (answer, copies) in [(Some(""), 1), (Some("n"), 0), (None, 0)] {
        let dir = common::state_dir();
        let mac = FakeMac::new(dir.path());
        mac.answers.borrow_mut().extend(answer);
        mac.run().expect("finished");
        let folder = mac.layout.state.join("extension").display().to_string();
        assert_eq!(*mac.clipboard.borrow(), vec![folder; copies], "{answer:?}");
    }
}

#[test]
fn a_connect_that_never_comes_ends_with_the_cause() {
    let dir = common::state_dir();
    let mac = FakeMac::new(dir.path());
    mac.connects_at.set(None);
    let err = mac.run().expect_err("nobody connected");
    assert!(matches!(err, SetupError::NoConnect(_)), "{err:?}");
    assert!(
        err.to_string().contains("No signed-in Chrome account"),
        "{err}"
    );
    assert_eq!(mac.pauses.get(), CONNECT_TRIES);
    // The quoted words are the popup's own.
    let extension = Path::new(env!("CARGO_MANIFEST_DIR")).join("extension");
    for (file, words) in [
        ("worker.js", "No signed-in Chrome account"),
        ("setup.js", "could not reach its local service"),
    ] {
        let text = fs::read_to_string(extension.join(file)).expect(file);
        assert!(text.contains(words) && err.to_string().contains(words));
    }
    assert!(
        mac.tm.borrow().is_empty(),
        "the later steps wait for the next run"
    );
}

#[test]
fn a_refused_connect_names_its_cause() {
    for (reason, want) in [
        (
            "host_parent_not_chrome",
            "Quit Google Chrome, open it again",
        ),
        (
            "host_chrome_update_pending",
            "Quit Google Chrome, open it again",
        ),
        ("host_unsafe_flag", "automation or debug flag"),
        ("host_codesign", "Install Google Chrome again"),
        ("host_not_native_host", "could not verify the caller"),
    ] {
        let dir = common::state_dir();
        let mac = FakeMac::new(dir.path());
        mac.registered();
        // A refusal from before this run is not this run's cause.
        Audit::new(&mac.layout.state).refuse("enrollment", "host_timeout", None, None);
        mac.refuses.set(Some(reason));
        mac.connects_at.set(Some(3));
        mac.run().unwrap_or_else(|e| panic!("{reason}: {e}"));
        let lines = mac.lines.borrow();
        let told: Vec<_> = lines.iter().filter(|l| l.contains("was refused")).collect();
        assert_eq!(told.len(), 1, "{reason}: {told:?}");
        assert!(told[0].contains(want), "{reason}: {told:?}");
    }
}

#[test]
fn a_restarted_broker_is_checked_until_chrome_returns() {
    let dir = common::state_dir();
    let mac = FakeMac::finished(dir.path());
    mac.upgraded();
    mac.run().expect("proven");
    assert_eq!(
        mac.pauses.get(),
        1,
        "one look before the extension was back"
    );
}

/// #14979: `tctl` restarts the broker in an earlier call; this run finds it current.
#[test]
fn a_restart_by_an_earlier_call_is_checked_until_chrome_returns() {
    for (returns, pauses) in [(true, 1), (false, RECONNECT_TRIES)] {
        let dir = common::state_dir();
        let mac = FakeMac::finished(dir.path());
        mac.upgraded();
        mac.start_service();
        mac.returns.set(returns);
        assert_eq!(mac.run().is_ok(), returns, "{:#?}", mac.lines);
        assert!(mac.launchctl.borrow().is_empty(), "no second restart");
        assert_eq!(mac.pauses.get(), pauses, "looks after the first");
    }
}

/// #14979: an old broker and a closed Chrome: nothing is on its way back.
#[test]
fn a_profile_gone_long_before_is_answered_at_once() {
    let dir = common::state_dir();
    let mac = FakeMac::finished(dir.path());
    mac.start_service();
    mac.started
        .set(SystemTime::now() - Duration::from_secs(600));
    let err = mac.run().expect_err("away");
    assert!(matches!(err, SetupError::NotProven), "{err:?}");
    assert!(mac.said("The profile is disconnected"), "{:#?}", mac.lines);
    assert!(mac.launchctl.borrow().is_empty(), "{:?}", mac.launchctl);
    assert_eq!(mac.pauses.get(), 0);
}

#[test]
fn a_profile_that_stays_away_is_not_a_success() {
    let dir = common::state_dir();
    let mac = FakeMac::finished(dir.path());
    mac.returns.set(false);
    let consent = mac.consent();
    mac.upgraded();
    let err = mac.run().expect_err("away");
    assert!(matches!(err, SetupError::NotProven), "{err:?}");
    assert!(mac.said("The profile is disconnected"), "{:#?}", mac.lines);
    assert_eq!(mac.pauses.get(), RECONNECT_TRIES);
    assert_eq!(mac.consent(), consent);
    mac.assert_nothing_revoked();
}

#[test]
fn a_failed_check_is_not_a_success() {
    let dir = common::state_dir();
    let mac = FakeMac::finished(dir.path());
    mac.chrome.answers(Answer::Refuse("InvalidOperation"));
    let err = mac.run().expect_err("older extension");
    assert!(matches!(err, SetupError::NotProven), "{err:?}");
    assert!(mac.said("Chrome runs an older extension"));
}

#[test]
fn the_mcp_server_needs_a_yes() {
    let server = |mac: &FakeMac| {
        let path = mac.layout.exe.with_file_name("trusty-browser-mcp");
        path.display().to_string()
    };
    for answer in [Some(""), Some("n"), Some("no"), Some("x"), None] {
        let dir = common::state_dir();
        let mac = FakeMac::finished(dir.path());
        *mac.entry.borrow_mut() = None;
        mac.answers.borrow_mut().extend(answer);
        mac.run().expect("a no is no failure");
        assert!(mac.entry.borrow().is_none(), "{answer:?}");
        assert_eq!(mac.asked.borrow().len(), 1, "{answer:?}: one question");
        assert!(mac.said(&format!("tm mcp add trusty-browser-mcp {}", server(&mac))));
    }
    for answer in ["y", "YES"] {
        let dir = common::state_dir();
        let mac = FakeMac::finished(dir.path());
        *mac.entry.borrow_mut() = None;
        mac.answers.borrow_mut().push_back(answer);
        mac.run().expect("finished");
        assert_eq!(mac.entry.borrow().as_deref(), Some(server(&mac).as_str()));
        assert!(mac.said("Restart your tm sessions"));
    }
}

#[test]
fn the_check_waits_until_chrome_has_stored_the_new_grant() {
    let dir = common::state_dir();
    let mac = FakeMac::new(dir.path());
    // No question stands between Connect and the check.
    *mac.entry.borrow_mut() = Some("mine".to_owned());
    mac.run().expect("proven");
    assert_eq!(mac.pauses.get(), 2, "one for Connect, one for the store");
    assert_eq!(mac.consent().0.len(), 1);
    mac.assert_nothing_revoked();
}

#[test]
fn a_no_to_the_mcp_server_is_remembered() {
    for (answer, kept) in [
        (Some(""), true),
        (Some("n"), true),
        (Some("No"), true),
        (Some("x"), false),
        (None, false),
    ] {
        let dir = common::state_dir();
        let mac = FakeMac::finished(dir.path());
        *mac.entry.borrow_mut() = None;
        mac.answers.borrow_mut().extend(answer);
        mac.run().expect("a no is no failure");
        assert_eq!(mac.layout.state.join(MCP_DECLINED).exists(), kept);
        let files = mac.files();
        mac.asked.borrow_mut().clear();
        mac.lines.borrow_mut().clear();
        mac.run().expect("finished");
        let asked = mac.asked.borrow().len();
        assert_eq!(asked, usize::from(!kept), "{answer:?}");
        assert_eq!(mac.files(), files, "{answer:?}");
        assert!(mac.said("tm mcp add trusty-browser-mcp "), "{answer:?}");
        assert!(mac.entry.borrow().is_none());
    }
}

#[test]
fn a_run_without_a_terminal_remembers_no_answer() {
    let dir = common::state_dir();
    let mac = FakeMac::finished(dir.path());
    *mac.entry.borrow_mut() = None;
    mac.interactive.set(false);
    mac.run().expect("finished");
    mac.interactive.set(true);
    mac.run().expect("finished");
    assert_eq!(mac.asked.borrow().len(), 1);
}

#[test]
fn an_unreadable_record_is_not_a_yes() {
    let dir = common::state_dir();
    let mac = FakeMac::finished(dir.path());
    *mac.entry.borrow_mut() = None;
    fs::create_dir(mac.layout.state.join(MCP_DECLINED)).expect("mkdir");
    mac.answers.borrow_mut().push_back("y");
    mac.run().expect("finished");
    assert!(mac.entry.borrow().is_none() && mac.asked.borrow().is_empty());
    assert!(mac.said("tm mcp add trusty-browser-mcp "));
}

#[test]
fn a_no_that_cannot_be_saved_is_not_a_success() {
    let dir = common::state_dir();
    let mut mac = FakeMac::finished(dir.path());
    *mac.entry.borrow_mut() = None;
    mac.record_taken = true;
    mac.answers.borrow_mut().push_back("n");
    let err = mac.run().expect_err("not saved");
    assert!(matches!(err, SetupError::McpRecord(..)), "{err:?}");
    assert!(err.to_string().contains(MCP_DECLINED), "{err}");
    assert!(mac.entry.borrow().is_none());
    assert!(
        mac.said("alpha@example.com: connected."),
        "the check still ran"
    );
}

/// An entry may have come while the question was open, so an unclear look adds nothing.
#[test]
fn an_unclear_second_answer_of_tm_adds_nothing() {
    let dir = common::state_dir();
    let mut mac = FakeMac::finished(dir.path());
    *mac.entry.borrow_mut() = None;
    mac.get_fails_from = 1;
    mac.answers.borrow_mut().push_back("y");
    mac.run().expect("finished");
    assert_eq!(
        *mac.tm.borrow(),
        ["mcp get trusty-browser-mcp", "mcp get trusty-browser-mcp"]
    );
    assert!(mac.said("tm mcp add trusty-browser-mcp "));
}

#[test]
fn an_existing_mcp_entry_is_kept_without_a_question() {
    let dir = common::state_dir();
    let mac = FakeMac::finished(dir.path());
    mac.answers.borrow_mut().push_back("y");
    mac.run().expect("finished");
    assert_eq!(mac.entry.borrow().as_deref(), Some("mine"));
    assert!(mac.asked.borrow().is_empty());
    assert_eq!(*mac.tm.borrow(), ["mcp get trusty-browser-mcp"]);
}

#[test]
fn without_tm_the_commands_are_printed() {
    let dir = common::state_dir();
    let mut mac = FakeMac::finished(dir.path());
    mac.has_tm = false;
    mac.run().expect("finished");
    assert!(mac.asked.borrow().is_empty());
    assert!(mac.said("claude mcp add --scope user trusty-browser-mcp -- "));
}

#[test]
fn a_failed_mcp_registration_is_not_a_success() {
    let dir = common::state_dir();
    let mut mac = FakeMac::finished(dir.path());
    *mac.entry.borrow_mut() = None;
    mac.add_fails = true;
    mac.answers.borrow_mut().push_back("y");
    let err = mac.run().expect_err("not registered");
    assert!(matches!(err, SetupError::Mcp(..)), "{err:?}");
    assert!(err.to_string().contains("read-only"), "{err}");
    assert!(
        mac.said("alpha@example.com: connected."),
        "the check still ran"
    );
}

const CHILD_HOME: &str = "TRUSTY_BROWSER_TEST_CTRL_C_HOME";

/// Ctrl-C while `setup` waits for Connect: it ends at once, and the next run goes on.
///
/// The child is this test again, waiting over a [`FakeMac`] in the parent's temp home.
#[test]
fn ctrl_c_ends_the_wait_and_the_next_run_goes_on() {
    if let Some(home) = std::env::var_os(CHILD_HOME) {
        // #14978: a suite started in the background of a script ignores SIGINT, and a child
        // inherits that. SAFETY: this process runs only this test; the default is restored.
        unsafe { libc::signal(libc::SIGINT, libc::SIG_DFL) };
        let mut mac = FakeMac::new(Path::new(&home));
        mac.echo = true;
        mac.pause = Duration::from_millis(50);
        mac.connects_at.set(None);
        let _ = mac.run();
        return;
    }
    let dir = common::state_dir();
    let mut child = Command::new(std::env::current_exe().expect("exe"))
        .args(["ctrl_c_ends_the_wait_and_the_next_run_goes_on", "--exact"])
        .arg("--nocapture")
        .env(CHILD_HOME, dir.path())
        .env("HOME", dir.path())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .expect("spawn");
    let out = BufReader::new(child.stdout.take().expect("stdout"));
    let waiting = out
        .lines()
        .map_while(Result::ok)
        .any(|l| l.contains("Waiting up to 5 minutes"));
    // SAFETY: the pid is this test's own child, which is not reaped yet.
    let sent = unsafe { libc::kill(child.id() as i32, libc::SIGINT) };
    let status = child.wait().expect("wait");
    assert!(waiting && sent == 0);
    assert_eq!(status.signal(), Some(libc::SIGINT), "{status:?}");

    let mac = FakeMac::new(dir.path());
    mac.run().expect("the next run finishes");
    assert_eq!(mac.verbs(), ["print", "bootstrap"]);
}
