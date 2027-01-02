//! Phase 4 parity: embedded extension, published tree, host registration, launchd job.
//!
//! Every path is under a temp directory; `launchctl` is a recording fake.

mod common;

use std::cell::RefCell;
use std::fs;
use std::io;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use base64::Engine as _;
use sha2::{Digest, Sha256};
use trusty_browser::assets::{self, EXTENSION_ID};
use trusty_browser::codesign::{self, Codesign, Signer, Signing};
use trusty_browser::install_host;
use trusty_browser::launchd;
#[cfg(target_os = "macos")]
use trusty_browser::launchd::{Launchctl, Layout, Outcome};

// #11529, #11284, #11371, #11808: the tree published before #11211, as an upgraded install still carries it.
const PY_SIGNATURE: &str = "d2544c740b32cff7d25f3594ccfa88643eda6b5d56cfa22aef97ba3fbdb3cf69";
/// #11211: pins the embedded Rust tree (tabs, screenshots and coordinate input in pages.js);
/// update it with every extension change (#11570: the worker lost its quiet-period table wipe;
/// #11359: pages_read.js lists clickables and reports hidden and covered state;
/// #12244: pages.js and emulation.js name the debugger holder on a refused attach;
/// #12255: pages_frames.js settles the child before a click, and each OutcomeUnknown names its site;
/// #12246: page_type_at checks that the focus holds the click point, last before the text;
/// #12436: setup.js names the cause and remedy of a host_parent_not_chrome refusal;
/// #12437: the popup, codes.js, worker.js and pages.js lose the per-site typing grant;
/// #12438: emulation.js bounds the debugger attach and frees the tab's turn when it hangs, and
/// pages.js names the click stage on a refusal or OutcomeUnknown;
/// #12440: pages.js forces one frame on a hidden tab before page_read reads it;
/// #12446: pages.js falls back to a script click after a refused attach, and emulation.js marks a hung one;
/// #12437: codes.js and worker.js revoke per-site host permissions and clear `pending` at every start;
/// #12619: the manifest declares loopback http, and setup.js and codes.js request and drop it with https;
/// pages.js navigates to http://localhost as to http://127.0.0.1;
/// #12436: setup.js tells the owner to relaunch Chrome on a host_chrome_update_pending refusal;
/// #12639: the manifest version is 0.2.1, and pages.js and pages_frames.js name the reload-and-Connect
/// remedy on PermissionNeeded;
/// #12776: pages_read.js page_find returns a shown container, such as an open dialog, by role or name,
/// focusable or clickable ones included);
/// #12838: the popup (setup.html, setup.css, setup.js) drops the mascot and Forget link, and its header badge
/// is the one connection indicator;
/// #12982: the popup shows the loaded version_name and whether it is the build the service expects, which
/// worker.js returns in `status` and clears whenever a link ends, a refusal's stamp kept until the next hello;
/// #12983: the manifest (0.2.2) adds tabGroups, and indicator.js groups the tabs page_open_tab opens, shows
/// indicator_content.js's border and working banner in each tab pages.js acts on, hidden for
/// page_screenshot (best effort; a failed conceal never refuses the capture), and pages.js has it draw a
/// pointer at each click and type point; tab grouping is bounded and retried once;
/// #13300: the manifest adds sidePanel, the popup opens the Architect side panel (architect_panel.*), and
/// worker.js carries its requests and replies over the native port through panel_link.js;
/// #13486: timing.js holds the page_timing observer, which pages.js wires in and worker.js cancels when the
/// link drops;
/// #13580: netcapture.js holds the page_capture_network capture, which pages.js wires in and worker.js
/// cancels when the link drops, and (review round) its redaction mirrors the broker's; (fix3) an unnamed
/// read-op exception names `worker_exception` and a capture always ends its debugger turn;
/// #14034: an idle capture skips filtered and over-cap requests, and a `worker_exception` names its class;
/// #13420: the Architect panel shows a sent message's wait, scrolls to a new reply, keeps its selected thread
/// and labels an unread one, which panel_link.js stores;
/// #14053: pages_text.js holds page_replace_text, which pages.js wires in;
/// #12440: a hidden tab's read that forces no frame refuses NotPainted;
/// #14340: pages.js sets date, time, color and range fields through page_type;
/// #14102: the manifest (0.2.4) adds declarativeNetRequestWithHostAccess; headers.js holds page_headers, which
/// pages.js wires in and worker.js ends with the link and sweeps at each start; header_masks.js hides the
/// active values in netcapture.js, and emulation.js shares its attachment with them;
/// #12777: pages.js names the captured size and the limit on CaptureTooLarge;
/// #12777: pages_read.js reports an entry's class and id when a read asks for `attributes`, which pages.js passes on;
/// #14448: pages.js waits for the page size to settle after its own attach;
/// #14415: pages.js refuses a screenshot without an image as NotPainted, and
/// asks a second time for an unanswered screenshot or frame of a hidden tab;
/// #14546: netcapture.js refuses a reload that would send a form again, and emulation.js keeps the bypass for it;
/// #12983: cancel.js ends the work in a tab at the user's Cancel, which worker.js takes and pages.js obeys;
/// pages.js takes the broker's tab_mark, and the banner names whose work it is and leaves at the release;
/// #13580: secret_text.js holds the text patterns of netcapture.js, which pages.js loads first;
/// #11213: console_text.js holds the text rules of the console read in console_read.js, which pages.js
/// wires in, and which cancel.js and worker.js end as they end a capture; reload_gate.js holds the checked
/// reload of netcapture.js, moved, which the console read uses too;
/// #14810: pages_read.js reads the text of open shadow roots and same-origin frames and counts what it left out,
/// which pages.js sums over the frames with pages_frames.js, and neither asks a hidden frame for its text;
/// #14812: pages_frames.js places a frame by its position, not by its origin, withholds one that this leaves open, and
/// lets a frame without permission hide nothing inside it;
/// pages_read.js skips a secret field when it reads the drawn text around undrawn SVG text and withholds the secrets
/// of every root and same-origin frame from the text of each, also when repeated with other white space, gives
/// no text that its element, slot or frame skips (content-visibility, a closed details), and
/// pages.js starts each marker line with a random value that the reply names;
/// #14899: header_masks.js compares plain characters without a list each, with the same answers;
/// #14938: console_read.js looks at a reloaded page once more when its first look failed;
/// #13300: the Architect panel's page is redesigned: a compact header, a history in place of the thread tabs, and a
/// lost answer no longer reads as a message that was not sent;
/// #14813: pages_pin.js holds the checks of a lease on an attached page, which pages.js wires in;
/// #14814: pages_dom.js holds page_dom, the full DOM of an attached page in pages, which pages.js wires in and cancel.js
/// drops;
/// #14815: the panel names the session a page was handed to and sends the words it shows, and pages.js drops the giver's
/// held DOM;
/// #11529: worker.js hands a pairing that failed before the acknowledgement without a refusal to the popup, which
/// shows it, also after a Connect that waited in vain, and an unpair clears it;
/// #14980: pages.js answers the loaded version, and setup.js names the README's install command;
/// #14662: worker.js returns its CODE_ID in `status`, and setup.js names a worker that still runs older code;
/// #14662: indicator.js says that it can cancel, and indicator_content.js draws the button only then;
/// #15003: pages.js also answers the CODE_ID of the code that runs, which worker.js gives it, and setup.js asks
/// for Connect after each reload;
/// #14996: setup.js names the README's install command also when the native host exited.
const EMBEDDED_SIGNATURE: &str = "074eeced5ee1d78bc8c21c2261dcffaae507816d14e66da64b301960b7bb0c69";
/// The state path of the Python capture (`tests/fixtures/install/*`).
const PY_STATE: &str = "/private/tmp/p4-cap/home/.trusty/browser";
const PY_EXE: &str = "/tmp/tb-venv-p1/bin/python3";
const PY_PKG: &str = "/private/tmp/tb-venv-p1/lib/python3.12/site-packages/trusty_browser";

fn fixture(name: &str) -> String {
    link_mode_masked(&String::from_utf8(common::read(&format!("install/{name}"))).expect("utf8"))
}

/// A captured listing with each `link` row's mode replaced by `-`, as [`tree`] writes it.
///
/// Why: the fixture was captured on macOS, where a symlink's lstat mode follows the
/// umask; Linux reports 0o777 for every symlink, and neither side sets it.
fn link_mode_masked(listing: &str) -> String {
    listing
        .lines()
        .map(|line| {
            let mut f: Vec<&str> = line.split('\t').collect();
            if f.get(1) == Some(&"link") && f.len() > 2 {
                f[2] = "-";
            }
            format!("{}\n", f.join("\t"))
        })
        .collect()
}

/// The same listing as `capture/tree.py`: path, kind, mode, sha256 or link target.
fn tree(root: &Path) -> String {
    fn walk(root: &Path, rel: &Path, out: &mut Vec<PathBuf>) {
        for e in fs::read_dir(root.join(rel)).expect("read_dir") {
            let rel = rel.join(e.expect("entry").file_name());
            let meta = root.join(&rel).symlink_metadata().expect("lstat");
            out.push(rel.clone());
            if meta.is_dir() {
                walk(root, &rel, out);
            }
        }
    }
    let mut paths = Vec::new();
    walk(root, Path::new(""), &mut paths);
    paths.sort();
    let mut out = String::new();
    for rel in paths {
        let p = root.join(&rel);
        let m = p.symlink_metadata().expect("lstat");
        // A symlink's own mode is the OS's, not the installer's: Linux always
        // reports 0o777, macOS the umask. Mask it on both sides (see `link_mode_masked`).
        let mode = if m.is_symlink() {
            "-".to_owned()
        } else {
            format!("0o{:o}", m.mode() & 0o7777)
        };
        let (kind, tail) = if m.is_symlink() {
            (
                "link",
                fs::read_link(&p).expect("link").display().to_string(),
            )
        } else if m.is_dir() {
            ("dir", "-".to_owned())
        } else {
            (
                "file",
                hex::encode(Sha256::digest(fs::read(&p).expect("read"))),
            )
        };
        out.push_str(&format!("{}\t{kind}\t{mode}\t{tail}\n", rel.display()));
    }
    out
}

#[test]
fn embedded_stamp_is_the_pinned_rust_tree() {
    let files = assets::embedded();
    assert_eq!(assets::signature(&files), EMBEDDED_SIGNATURE);
    assert_eq!(assets::stamp(&files), &EMBEDDED_SIGNATURE[..16]);
}

/// #14980: what `check` compares the loaded extension with is what Chrome loads.
#[test]
fn the_installed_version_is_the_published_version_name() {
    use trusty_browser::pyjson::Json;
    let dir = common::state_dir();
    let state = dir.path().join("state");
    let folder = assets::extension_path(&state).expect("publish");
    let raw = fs::read(folder.join("manifest.json")).expect("manifest");
    let published = Json::parse(&raw).expect("json");
    let installed = assets::installed_version().expect("version");
    assert_eq!(common::s(&published, assets::STAMP), installed);
    assert!(installed.ends_with(&format!("+{}", &EMBEDDED_SIGNATURE[..16])));
}

/// #15003: what `check` compares the running code with cannot drift from the extension's files.
#[test]
fn the_programs_code_id_is_the_hash_of_its_extension_files() {
    let id = assets::code_id().expect("CODE_ID");
    let line = format!("const CODE_ID = \"{id}\";");
    let mut files: Vec<(String, Vec<u8>)> = assets::embedded()
        .into_iter()
        .map(|(p, data)| (p.to_string_lossy().into_owned(), data))
        .collect();
    files.sort();
    let mut sums = String::new();
    for (path, data) in files {
        let data = if matches!(path.as_str(), "worker.js" | "setup.js") {
            let text = String::from_utf8(data).expect("utf8");
            assert!(text.lines().any(|l| l == line), "{path} has another id");
            text.replacen(&line, "", 1).into_bytes()
        } else {
            data
        };
        sums += &format!("{path}\0{}\n", hex::encode(Sha256::digest(data)));
    }
    assert_eq!(id, hex::encode(Sha256::digest(sums))[..16]);
}

/// #14980: the popup's one-line form of the README's Install commands.
#[test]
fn the_popup_names_the_install_command_of_the_readme() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let readme = fs::read_to_string(root.join("README.md")).expect("README");
    let install = readme.split_once("\n## Install\n").expect("Install").1;
    let block = install.split_once("```sh\n").expect("commands").1;
    let block = block.split_once("```").expect("end").0;
    let command = block.lines().collect::<Vec<_>>().join(" && ");
    assert!(command.ends_with("trusty-browser setup"), "{command}");
    let popup = fs::read_to_string(root.join("extension/setup.js")).expect("setup.js");
    assert!(
        popup.contains(&format!("const INSTALL = \"{command}\";")),
        "setup.js does not name: {command}"
    );
}

#[test]
fn embedded_table_is_the_whole_extension_dir() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("extension");
    assert_eq!(assets::read_dir(&dir).expect("read"), assets::embedded());
}

#[test]
fn extension_id_derives_from_the_manifest_key() {
    let manifest =
        trusty_browser::pyjson::Json::parse(&assets::embedded()[Path::new("manifest.json")])
            .expect("manifest");
    let key = manifest.get("key").and_then(|k| k.as_str()).expect("key");
    let der = base64::engine::general_purpose::STANDARD
        .decode(key)
        .expect("b64");
    let id: String = hex::encode(&Sha256::digest(der)[..16])
        .chars()
        .map(|c| (b'a' + c.to_digit(16).expect("hex") as u8) as char)
        .collect();
    assert_eq!(id, EXTENSION_ID);
    assert_eq!(
        trusty_browser::peer_darwin::ORIGIN,
        format!("chrome-extension://{EXTENSION_ID}/")
    );
}

/// The manifest's `version` and one `<key>\t<value>` line per permission, sorted.
fn permission_lines(manifest: &trusty_browser::pyjson::Json) -> (String, Vec<String>) {
    use trusty_browser::pyjson::Json;
    let version = manifest.get("version").and_then(Json::as_str);
    let mut lines = Vec::new();
    for key in [
        "permissions",
        "host_permissions",
        "optional_host_permissions",
    ] {
        if let Some(Json::Array(values)) = manifest.get(key) {
            let values = values
                .iter()
                .map(|v| v.as_str().expect("permission string"));
            lines.extend(values.map(|v| format!("{key}\t{v}")));
        }
    }
    lines.sort();
    (version.expect("version").to_owned(), lines)
}

/// `Err` names what to do when the manifest's permissions or version left `baseline`.
fn manifest_drift(manifest: &trusty_browser::pyjson::Json, baseline: &str) -> Result<(), String> {
    let (version, lines) = permission_lines(manifest);
    let mut recorded: Vec<&str> = baseline
        .lines()
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .collect();
    let at = recorded.iter().position(|l| l.starts_with("version\t"));
    let was = at.map(|i| recorded.remove(i)["version\t".len()..].to_owned());
    recorded.sort_unstable();
    let same = recorded == lines.iter().map(String::as_str).collect::<Vec<_>>();
    match (same, was.as_deref() == Some(version.as_str())) {
        (true, true) => Ok(()),
        (false, true) => Err(format!(
            "the manifest's permissions changed but its version {version} did not; \
             bump `version` in extension/manifest.json so installed copies get them"
        )),
        _ => Err(format!(
            "record version {version} and its permissions in the manifest baseline"
        )),
    }
}

// #12639: #12621 added the loopback hosts at 0.2.0, so no installed 0.2.0 was offered them.
#[test]
fn extension_permissions_change_only_with_a_version_bump() {
    use trusty_browser::pyjson::Json;
    let baseline =
        String::from_utf8(common::read("extension_manifest_baseline.tsv")).expect("utf8");
    let manifest = Json::parse(&assets::embedded()[Path::new("manifest.json")]).expect("manifest");
    assert_eq!(manifest_drift(&manifest, &baseline), Ok(()));

    let parse = |s: &str| Json::parse(s.as_bytes()).expect("json");
    let before = "version\t0.2.0\noptional_host_permissions\thttps://*/*\npermissions\tstorage\n";
    let bumped = parse(
        r#"{"version":"0.2.1","permissions":["storage"],"optional_host_permissions":["https://*/*","http://localhost/*"]}"#,
    );
    let hosts_only = r#"{"version":"0.2.0","permissions":["storage"],"optional_host_permissions":["https://*/*","http://localhost/*"]}"#;
    let required = r#"{"version":"0.2.0","permissions":["storage","tabs"],"optional_host_permissions":["https://*/*"]}"#;
    let granted = r#"{"version":"0.2.0","permissions":["storage"],"host_permissions":["https://a.test/*"],"optional_host_permissions":["https://*/*"]}"#;
    for unbumped in [hosts_only, required, granted] {
        let err = manifest_drift(&parse(unbumped), before).expect_err(unbumped);
        assert!(err.contains("bump `version`"), "{err}");
    }
    let stale = manifest_drift(&bumped, before).expect_err("baseline not recorded");
    assert!(stale.contains("record version 0.2.1"), "{stale}");
    let unchanged = r#"{"version":"0.2.0","permissions":["storage"],"optional_host_permissions":["https://*/*"]}"#;
    assert_eq!(manifest_drift(&parse(unchanged), before), Ok(()));
}

#[test]
fn fresh_publish_matches_python_tree() {
    let dir = common::state_dir();
    let state = dir.path().join("state");
    let path = assets::extension_path(&state).expect("publish");
    assert_eq!(path, state.join("extension"));
    assert_eq!(tree(&state), fixture("assets_fresh.tsv"));
    assert_eq!(
        assets::published(&state).as_deref(),
        Some(&EMBEDDED_SIGNATURE[..16])
    );
}

#[test]
fn republish_migrates_the_symlinked_layout_like_python() {
    let dir = common::state_dir();
    let state = dir.path().join("state");
    let (a, b) = ("a".repeat(64), "b".repeat(64));
    fs::create_dir_all(state.join("assets").join(&a).join("icons")).expect("mkdir");
    fs::create_dir_all(state.join("assets").join(&b)).expect("mkdir");
    for p in [&state, &state.join("assets")] {
        fs::set_permissions(p, fs::Permissions::from_mode(0o700)).expect("chmod");
    }
    fs::write(state.join("assets").join(&a).join("stale.js"), "old\n").expect("w");
    fs::write(state.join("assets").join(&a).join("worker.js"), "old\n").expect("w");
    fs::write(state.join("assets").join(&b).join("manifest.json"), "x\n").expect("w");
    // The live tree Python 0.7.0 published carries its own stamp.
    let py_manifest = format!(r#"{{"version_name":"0.7.0+{}"}}"#, &PY_SIGNATURE[..16]);
    fs::write(
        state.join("assets").join(&a).join("manifest.json"),
        py_manifest,
    )
    .expect("w");
    std::os::unix::fs::symlink(Path::new("assets").join(&a), state.join("extension"))
        .expect("link");
    assert_eq!(
        assets::published(&state).as_deref(),
        Some(&PY_SIGNATURE[..16])
    );
    assets::extension_path(&state).expect("publish");
    assert_eq!(tree(&state), fixture("assets_migrated.tsv"));
    assert_eq!(
        assets::published(&state).as_deref(),
        Some(&EMBEDDED_SIGNATURE[..16])
    );
}

#[test]
fn republish_prunes_stale_files_and_restores_changed_ones() {
    let dir = common::state_dir();
    let state = dir.path().join("state");
    assets::extension_path(&state).expect("publish");
    let ext = state.join("extension");
    fs::write(ext.join("worker.js"), "tampered").expect("w");
    fs::write(ext.join(".DS_Store"), "x").expect("w");
    fs::create_dir_all(ext.join("old/deeper")).expect("mkdir");
    fs::write(ext.join("old/deeper/gone.js"), "x").expect("w");
    assets::extension_path(&state).expect("republish");
    assert_eq!(tree(&state), fixture("assets_fresh.tsv"));
}

#[test]
fn publish_refuses_an_unrelated_extension_path() {
    let dir = common::state_dir();
    let state = dir.path().join("state");
    fs::create_dir_all(&state).expect("mkdir");
    fs::set_permissions(&state, fs::Permissions::from_mode(0o700)).expect("chmod");
    std::os::unix::fs::symlink("/tmp", state.join("extension")).expect("link");
    let err = assets::extension_path(&state).expect_err("refused");
    assert!(
        err.to_string()
            .starts_with("Refusing to replace an unrelated path: "),
        "{err}"
    );
}

#[test]
fn registration_files_match_python_layout() {
    let state = Path::new(PY_STATE);
    let manifests = Path::new("/m");
    let exe = Path::new("/opt/bin/trusty-browser");
    let files = install_host::registration_files(state, manifests, exe);
    let names: Vec<_> = files.iter().map(|r| (r.path.clone(), r.mode)).collect();
    assert_eq!(
        names,
        vec![
            (state.join("chrome-native-host"), 0o700),
            (manifests.join("com.trusty.browser.json"), 0o600),
            (state.join("chrome-native-host.enroll"), 0o700),
            (manifests.join("com.trusty.browser.enroll.json"), 0o600),
        ]
    );
    // The manifests are byte-identical to Python's; they name the same launchers.
    assert_eq!(files[1].content, fixture("com.trusty.browser.json"));
    assert_eq!(files[3].content, fixture("com.trusty.browser.enroll.json"));
    // Python's launcher format, reproduced for Python's argv, then the Rust exec line.
    for (suffix, sock, idx) in [("", "service.sock", 0), (".enroll", "enrollment.sock", 2)] {
        let sock = format!("{PY_STATE}/{sock}");
        let py = install_host::launcher(&[
            PY_EXE,
            &format!("{PY_PKG}/native_host.py"),
            "--socket",
            &sock,
        ]);
        assert_eq!(py, fixture(&format!("python.chrome-native-host{suffix}")));
        // #11927: a guard line before the exec answers a missing binary with a frame.
        assert_eq!(
            files[idx].content,
            install_host::host_launcher("/opt/bin/trusty-browser", &sock)
        );
        assert!(
            files[idx]
                .content
                .starts_with("#!/bin/sh\n[ -x /opt/bin/trusty-browser ] || { printf '\\")
        );
        assert!(files[idx].content.ends_with(&format!(
            "; exit 1; }}\nexec /opt/bin/trusty-browser native-host --socket {sock} \"$@\"\n"
        )));
    }
    assert_eq!(install_host::shquote("a b'c"), "'a b'\"'\"'c'");
    assert_eq!(install_host::shquote(""), "''");
}

#[test]
fn python_plist_renders_byte_identically() {
    let state = Path::new(PY_STATE);
    let service = format!("{PY_PKG}/service.py");
    let text =
        launchd::plist(&[PY_EXE, &service, "--state", PY_STATE, "serve"], state).expect("plist");
    assert_eq!(text, fixture("python.plist"));
    let rust =
        launchd::launch_configuration(Path::new("/opt/bin/trusty-browser"), state).expect("plist");
    assert!(rust.contains(
        "\t<array>\n\t\t<string>/opt/bin/trusty-browser</string>\n\t\t<string>--state</string>\n"
    ));
    assert_eq!(rust.lines().count(), text.lines().count() - 1);
    assert_eq!(
        launchd::plist(&["a&<>"], state)
            .expect("plist")
            .matches("a&amp;&lt;&gt;")
            .count(),
        1
    );
}

#[test]
fn install_host_is_idempotent_and_refuses_a_foreign_file() {
    let dir = common::state_dir();
    let state = dir.path().join("state");
    let manifests = dir.path().join("hosts");
    let exe = Path::new("/opt/bin/trusty-browser");
    let path = install_host::install(&state, &manifests, exe).expect("install");
    assert_eq!(path, manifests.join("com.trusty.browser.json"));
    install_host::install(&state, &manifests, exe).expect("idempotent");
    let launcher = state.join("chrome-native-host");
    assert_eq!(fs::metadata(&launcher).expect("meta").mode() & 0o777, 0o700);
    fs::write(&launcher, "#!/bin/sh\nexec /evil\n").expect("w");
    let err = install_host::install(&state, &manifests, exe).expect_err("refused");
    assert_eq!(
        err.to_string(),
        format!("existing file differs: {}", launcher.display())
    );
}

/// #11927: a build-directory binary is refused, or replaced by an installed one.
#[test]
fn a_build_dir_exe_is_never_registered() {
    use trusty_browser::host_exe::{ExeEnv, is_build_path, registered_exe};
    let dir = common::state_dir();
    let root = fs::canonicalize(dir.path()).expect("canon");
    let build = root.join("cargo-target-pool/o/r/slot-0/debug/trusty-browser");
    fs::create_dir_all(build.parent().expect("p")).expect("mkdir");
    fs::write(&build, b"exe").expect("exe");
    let env = ExeEnv {
        home: root.join("home"),
        ..ExeEnv::default()
    };
    // No installed binary: refuse, naming the rejected path and the install step.
    let err = registered_exe(&build, &env).expect_err("refused");
    assert!(err.contains(&build.display().to_string()), "{err}");
    assert!(err.contains("cargo install"), "{err}");
    // An installed binary is registered instead, and no file names the build path.
    let stable = root.join("home/.cargo/bin/trusty-browser");
    fs::create_dir_all(stable.parent().expect("p")).expect("mkdir");
    fs::write(&stable, b"exe").expect("exe");
    let exe = registered_exe(&build, &env).expect("stable");
    assert_eq!(exe, stable);
    for r in install_host::registration_files(&root.join("state"), &root.join("m"), &exe) {
        assert!(!r.content.contains("cargo-target-pool"), "{}", r.content);
    }
    let plist = launchd::launch_configuration(&exe, &root.join("state")).expect("plist");
    assert!(!plist.contains("cargo-target-pool"), "{plist}");
    // A stable current binary is kept; each build layout is recognised.
    assert_eq!(registered_exe(&stable, &env).expect("kept"), stable);
    for (path, build) in [
        ("/w/target/debug/trusty-browser", true),
        (
            "/w/target/aarch64-apple-darwin/release/trusty-browser",
            true,
        ),
        ("/p/cargo-target-pool/o/r/slot-3/debug/trusty-browser", true),
        ("/u/.cargo/bin/trusty-browser", false),
        ("/opt/debug/trusty-browser", false),
        // Review round: any profile directory, a triple, deps; no later-segment match.
        ("/w/target/ci-smoke/trusty-browser", true),
        (
            "/w/target/x86_64-unknown-linux-gnu/ci-smoke/trusty-browser",
            true,
        ),
        ("/w/target/debug/deps/trusty-browser-0a1b", true),
        ("/x/target/apps/release/trusty-browser", false),
        ("/x/target/apps/bin/sub/trusty-browser", false),
    ] {
        assert_eq!(is_build_path(Path::new(path), None), build, "{path}");
    }
    let custom = Some(Path::new("/b/out"));
    assert!(is_build_path(Path::new("/b/out/x/trusty-browser"), custom));
}

/// #11927: Retry against a launcher whose binary is gone gets a frame naming it.
#[test]
fn retry_against_a_missing_host_binary_names_the_path() {
    let dir = common::state_dir();
    let root = fs::canonicalize(dir.path()).expect("canon");
    let (state, manifests) = (root.join("state"), root.join("hosts"));
    let gone = root.join("gone dir/trusty-browser");
    install_host::install(&state, &manifests, &gone).expect("install");
    // Chrome runs the launcher the enrollment manifest names (popup Retry -> `status`).
    let manifest =
        fs::read_to_string(manifests.join("com.trusty.browser.enroll.json")).expect("manifest");
    let launcher = state.join("chrome-native-host.enroll");
    assert!(manifest.contains(&format!("\"path\": \"{}\"", launcher.display())));
    let run = |launcher: &Path| {
        std::process::Command::new(launcher)
            .arg(trusty_browser::peer_darwin::ORIGIN)
            .stdin(std::process::Stdio::null())
            .output()
            .expect("run launcher")
    };
    let out = run(&launcher);
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stdout.len() > 4, "no frame: {:?}", out);
    let (len, body) = out.stdout.split_at(4);
    let len = u32::from_le_bytes(len.try_into().expect("4 bytes")) as usize;
    assert_eq!(len, body.len());
    let body = String::from_utf8(body.to_vec()).expect("utf8");
    assert!(body.starts_with("{\"ok\":false,\"error\":"), "{body}");
    assert!(body.contains(&gone.display().to_string()), "{body}");
    assert!(body.contains("install-service"), "{body}");
    assert!(
        body.contains("\"reason\":\"host_binary_missing\""),
        "{body}"
    );
    // A present binary is still exec'd with Chrome's argv.
    let real = root.join("bin/trusty-browser");
    fs::create_dir_all(real.parent().expect("p")).expect("mkdir");
    fs::write(&real, "#!/bin/sh\necho ran \"$@\"\n").expect("exe");
    fs::set_permissions(&real, fs::Permissions::from_mode(0o700)).expect("chmod");
    install_host::install(&state, &manifests, &real).expect("reinstall");
    let out = run(&launcher);
    let sock = state.join("enrollment.sock");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        format!(
            "ran native-host --socket {} {}\n",
            sock.display(),
            trusty_browser::peer_darwin::ORIGIN
        )
    );
}

/// #11927: an earlier launcher of ours is replaced; one for another live binary is not.
#[test]
fn install_replaces_a_launcher_whose_binary_is_gone() {
    let dir = common::state_dir();
    let root = fs::canonicalize(dir.path()).expect("canon");
    let (state, manifests) = (root.join("state"), root.join("hosts"));
    let (exe, _) = bin_pair(&root);
    let launcher = state.join("chrome-native-host");
    let sock = state.join("service.sock");
    let old_form = |exe: &Path| {
        install_host::launcher(&[
            &exe.to_string_lossy(),
            "native-host",
            "--socket",
            &sock.to_string_lossy(),
        ])
    };
    let gone = root.join("cargo-target-pool/slot-0/debug/trusty-browser");
    let other = root.join("other/trusty-browser");
    fs::create_dir_all(other.parent().expect("p")).expect("mkdir");
    fs::write(&other, b"exe").expect("exe");
    let cases = [
        (old_form(&exe), true),
        (old_form(&gone), true),
        (
            install_host::host_launcher(&gone.to_string_lossy(), &sock.to_string_lossy()),
            true,
        ),
        (old_form(&other), false),
    ];
    for (text, replaced) in cases {
        let _ = fs::remove_file(&launcher);
        fs::create_dir_all(&state).expect("mkdir");
        fs::set_permissions(&state, fs::Permissions::from_mode(0o700)).expect("chmod");
        install_host::write_owned(&launcher, &text, 0o700).expect("seed");
        let result = install_host::install(&state, &manifests, &exe);
        assert_eq!(result.is_ok(), replaced, "{text}: {result:?}");
        let now = fs::read_to_string(&launcher).expect("read");
        assert_eq!(now != text, replaced, "{now}");
    }
}

/// A directory nobody may search, so `lstat` under it fails with `PermissionDenied`.
///
/// `None` when running as root, where the mode does not deny anything.
fn unsearchable(root: &Path) -> Option<PathBuf> {
    let locked = root.join("locked");
    fs::create_dir_all(&locked).expect("mkdir");
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).expect("chmod");
    let probe = fs::symlink_metadata(locked.join("trusty-browser"));
    if probe.as_ref().err().map(io::Error::kind) == Some(io::ErrorKind::PermissionDenied) {
        Some(locked)
    } else {
        eprintln!("skipping the unreadable-binary case: lstat under 0o000 gave {probe:?}");
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o700)).expect("chmod");
        None
    }
}

/// Review round of #11927: only `NotFound` makes a binary gone; an unreadable one is not.
#[test]
fn a_launcher_whose_binary_is_unreadable_is_not_gone() {
    let dir = common::state_dir();
    let root = fs::canonicalize(dir.path()).expect("canon");
    let (state, manifests) = (root.join("state"), root.join("hosts"));
    let (exe, _) = bin_pair(&root);
    let Some(locked) = unsearchable(&root) else {
        return;
    };
    let hidden = locked.join("trusty-browser");
    let sock = state.join("service.sock");
    let text = install_host::host_launcher(&hidden.to_string_lossy(), &sock.to_string_lossy());
    let launcher = state.join("chrome-native-host");
    fs::create_dir_all(&state).expect("mkdir");
    fs::set_permissions(&state, fs::Permissions::from_mode(0o700)).expect("chmod");
    install_host::write_owned(&launcher, &text, 0o700).expect("seed");
    let result = install_host::install(&state, &manifests, &exe);
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o700)).expect("unlock");
    assert!(result.is_err(), "{result:?}");
    assert_eq!(fs::read_to_string(&launcher).expect("read"), text);
}

#[cfg(target_os = "macos")]
/// Records every call; `print` answers with the configured outcome.
struct FakeCtl {
    print: Outcome,
    /// A verb whose call fails with this outcome (default: every verb but `print` succeeds).
    failing: Option<(String, Outcome)>,
    calls: RefCell<Vec<Vec<String>>>,
}

#[cfg(target_os = "macos")]
impl FakeCtl {
    fn new(code: i32, stdout: &str) -> FakeCtl {
        FakeCtl {
            print: Outcome {
                code,
                stdout: stdout.to_owned(),
                stderr: String::new(),
            },
            failing: None,
            calls: RefCell::new(Vec::new()),
        }
    }
    /// Make `verb` exit non-zero with `stderr`.
    fn failing(mut self, verb: &str, stderr: &str) -> FakeCtl {
        let out = Outcome {
            code: 1,
            stdout: String::new(),
            stderr: stderr.to_owned(),
        };
        self.failing = Some((verb.to_owned(), out));
        self
    }
    fn verbs(&self) -> Vec<String> {
        self.calls.borrow().iter().map(|c| c[0].clone()).collect()
    }
}

#[cfg(target_os = "macos")]
impl Launchctl for FakeCtl {
    fn run(&self, args: &[&str]) -> io::Result<Outcome> {
        self.calls
            .borrow_mut()
            .push(args.iter().map(|s| s.to_string()).collect());
        Ok(if args[0] == "print" {
            self.print.clone()
        } else if let Some((_, out)) = self.failing.as_ref().filter(|(v, _)| v == args[0]) {
            out.clone()
        } else {
            Outcome::default()
        })
    }
}

/// `home/bin/trusty-browser` and its `trusty-browser-mcp` sibling, both present.
fn bin_pair(home: &Path) -> (PathBuf, PathBuf) {
    let bin = home.join("bin");
    fs::create_dir_all(&bin).expect("bin");
    let exe = bin.join("trusty-browser");
    let mcp = bin.join("trusty-browser-mcp");
    fs::write(&exe, b"exe").expect("exe");
    fs::write(&mcp, b"mcp").expect("mcp");
    (exe, mcp)
}

#[cfg(target_os = "macos")]
fn layout(home: &Path) -> Layout {
    Layout {
        home: home.to_path_buf(),
        state: home.join(".trusty/browser"),
        exe: bin_pair(home).0,
        uid: 501,
    }
}

#[cfg(target_os = "macos")]
/// A signer whose binary already satisfies the requirement.
fn signed() -> Signer<'static> {
    let tool: &'static FakeSign = Box::leak(Box::new(FakeSign::new(&[true], Ok(()), "")));
    Signer {
        signing: Signing::Sign(None),
        tool,
    }
}

#[cfg(target_os = "macos")]
fn plist_path(home: &Path) -> PathBuf {
    home.join("Library/LaunchAgents/com.trusty.browser.plist")
}

#[cfg(target_os = "macos")]
#[test]
fn install_service_writes_files_and_bootstraps() {
    let dir = common::state_dir();
    let l = layout(dir.path());
    let ctl = FakeCtl::new(113, "");
    launchd::manage(&l, true, &ctl, &signed()).expect("install");
    let plist = plist_path(dir.path());
    assert_eq!(
        *ctl.calls.borrow(),
        vec![
            vec!["print".to_owned(), "gui/501/com.trusty.browser".to_owned()],
            vec![
                "bootstrap".to_owned(),
                "gui/501".to_owned(),
                plist.display().to_string()
            ],
        ]
    );
    assert_eq!(
        fs::read_to_string(&plist).expect("plist"),
        launchd::launch_configuration(&l.exe, &l.state).expect("render")
    );
    assert_eq!(fs::metadata(&plist).expect("m").mode() & 0o777, 0o600);
    assert_eq!(
        assets::published(&l.state).as_deref(),
        Some(&EMBEDDED_SIGNATURE[..16])
    );
    let hosts = install_host::default_directory(dir.path()).expect("dir");
    assert!(hosts.join("com.trusty.browser.enroll.json").is_file());
    // Loaded with our plist: a second install does not bootstrap; it restarts (#11522).
    let ctl = FakeCtl::new(0, &format!("\tpath = {}\n", plist.display()));
    launchd::manage(&l, true, &ctl, &signed()).expect("reinstall");
    assert_eq!(ctl.verbs(), vec!["print", "kickstart"]);
}

#[cfg(target_os = "macos")]
#[test]
fn install_service_refuses_a_job_owned_elsewhere() {
    let dir = common::state_dir();
    let l = layout(dir.path());
    let err = launchd::manage(&l, true, &FakeCtl::new(0, "path = /elsewhere\n"), &signed())
        .expect_err("refused");
    assert_eq!(
        err.to_string(),
        "A different launchd job owns com.trusty.browser"
    );
    let plist = plist_path(dir.path());
    fs::create_dir_all(plist.parent().expect("p")).expect("mkdir");
    fs::write(&plist, "foreign").expect("w");
    fs::set_permissions(&plist, fs::Permissions::from_mode(0o600)).expect("chmod");
    let err = launchd::manage(&l, false, &FakeCtl::new(113, ""), &signed()).expect_err("refused");
    assert_eq!(
        err.to_string(),
        format!(
            "Refusing to change an unrelated registration: {}",
            plist.display()
        )
    );
}

/// Write the files Python 0.7.0 `install-service` writes, for `l.state`.
#[cfg(target_os = "macos")]
fn python_registration(l: &Layout) {
    let st = l.state.to_string_lossy().into_owned();
    fs::create_dir_all(&l.state).expect("mkdir");
    fs::set_permissions(&l.state, fs::Permissions::from_mode(0o700)).expect("chmod");
    let hosts = install_host::default_directory(&l.home).expect("dir");
    fs::create_dir_all(&hosts).expect("mkdir");
    for r in install_host::registration_files(&l.state, &hosts, &l.exe) {
        let content = match r.path.file_name().and_then(|n| n.to_str()) {
            Some(n) if n.starts_with("chrome-native-host") => {
                let sock = if n.ends_with(".enroll") {
                    "enrollment.sock"
                } else {
                    "service.sock"
                };
                let sock = format!("{st}/{sock}");
                install_host::launcher(&[
                    PY_EXE,
                    &format!("{PY_PKG}/native_host.py"),
                    "--socket",
                    &sock,
                ])
            }
            _ => r.content.clone(),
        };
        install_host::write_owned(&r.path, &content, r.mode).expect("write");
    }
    let plist = plist_path(&l.home);
    fs::create_dir_all(plist.parent().expect("p")).expect("mkdir");
    let service = format!("{PY_PKG}/service.py");
    let text =
        launchd::plist(&[PY_EXE, &service, "--state", &st, "serve"], &l.state).expect("plist");
    install_host::write_owned(&plist, &text, 0o600).expect("plist");
}

#[cfg(target_os = "macos")]
#[test]
fn uninstall_service_replaces_a_python_registration() {
    let dir = common::state_dir();
    let l = layout(dir.path());
    python_registration(&l);
    let plist = plist_path(dir.path());
    let loaded = format!("\tpath = {}\n", plist.display());
    let ctl = FakeCtl::new(0, &loaded);
    launchd::manage(&l, false, &ctl, &signed()).expect("uninstall");
    assert_eq!(ctl.verbs(), vec!["print", "bootout"]);
    assert!(!plist.exists());
    assert!(!l.state.join("chrome-native-host").exists());
    assert!(!l.state.join("chrome-native-host.enroll").exists());
    // Install straight over a Python registration replaces every file.
    python_registration(&l);
    launchd::manage(&l, true, &FakeCtl::new(113, ""), &signed()).expect("install");
    for r in install_host::registration_files(
        &l.state,
        &install_host::default_directory(&l.home).expect("d"),
        &l.exe,
    ) {
        assert_eq!(fs::read_to_string(&r.path).expect("read"), r.content);
    }
    assert_eq!(
        fs::read_to_string(&plist).expect("plist"),
        launchd::launch_configuration(&l.exe, &l.state).expect("render")
    );
}

/// #11927: install-service from a stable binary replaces what a removed build binary left.
#[cfg(target_os = "macos")]
#[test]
fn install_service_replaces_a_registration_whose_binary_is_gone() {
    let dir = common::state_dir();
    let l = layout(dir.path());
    let gone = dir
        .path()
        .join("cargo-target-pool/slot-0/debug/trusty-browser");
    let hosts = install_host::default_directory(&l.home).expect("dir");
    install_host::install(&l.state, &hosts, &gone).expect("stale host");
    let plist = plist_path(dir.path());
    fs::create_dir_all(plist.parent().expect("p")).expect("mkdir");
    let stale = launchd::launch_configuration(&gone, &l.state).expect("render");
    install_host::write_owned(&plist, &stale, 0o600).expect("stale plist");
    let ctl = FakeCtl::new(0, &format!("\tpath = {}\n", plist.display()));
    launchd::manage(&l, true, &ctl, &signed()).expect("install");
    // The old job runs the gone binary: boot it out and bootstrap the new plist.
    assert_eq!(ctl.verbs(), vec!["print", "bootout", "bootstrap"]);
    assert_eq!(
        fs::read_to_string(&plist).expect("plist"),
        launchd::launch_configuration(&l.exe, &l.state).expect("render")
    );
    for r in install_host::registration_files(&l.state, &hosts, &l.exe) {
        assert_eq!(fs::read_to_string(&r.path).expect("read"), r.content);
    }
}

/// Seed a full registration (launchers, manifests, plist) for `exe`.
#[cfg(target_os = "macos")]
fn register_for(l: &Layout, exe: &Path) {
    let hosts = install_host::default_directory(&l.home).expect("dir");
    install_host::install(&l.state, &hosts, exe).expect("host");
    let plist = plist_path(&l.home);
    fs::create_dir_all(plist.parent().expect("p")).expect("mkdir");
    let text = launchd::launch_configuration(exe, &l.state).expect("render");
    install_host::write_owned(&plist, &text, 0o600).expect("plist");
}

/// Review round of #11927: `B uninstall-service` with an installed S still matches B's registration.
#[cfg(target_os = "macos")]
#[test]
fn uninstall_from_a_build_binary_matches_its_own_registration() {
    use trusty_browser::host_exe::{ExeEnv, uninstall_exes};
    let dir = common::state_dir();
    let home = fs::canonicalize(dir.path()).expect("canon");
    let build = home.join("cargo-target-pool/slot-0/debug/trusty-browser");
    fs::create_dir_all(build.parent().expect("p")).expect("mkdir");
    fs::write(&build, b"exe").expect("exe");
    let stable = home.join(".cargo/bin/trusty-browser");
    fs::create_dir_all(stable.parent().expect("p")).expect("mkdir");
    fs::write(&stable, b"exe").expect("exe");
    let env = ExeEnv {
        home: home.clone(),
        ..ExeEnv::default()
    };
    let exes = uninstall_exes(&build, &env);
    let l = Layout {
        home: home.clone(),
        state: home.join(".trusty/browser"),
        exe: exes[0].clone(),
        uid: 501,
    };
    register_for(&l, &build);
    let plist = plist_path(&home);
    let ctl = FakeCtl::new(0, &format!("\tpath = {}\n", plist.display()));
    launchd::manage_with(&l, false, &exes[1..], &ctl, &signed()).expect("uninstall");
    assert_eq!(ctl.verbs(), vec!["print", "bootout"]);
    assert!(!plist.exists());
    assert!(!l.state.join("chrome-native-host.enroll").exists());
    assert_eq!(exes, vec![build, stable]);
}

/// The Architect's case: S uninstall-service takes over a registration whose build binary is gone.
#[cfg(target_os = "macos")]
#[test]
fn uninstall_service_takes_over_a_registration_whose_binary_is_gone() {
    use trusty_browser::host_exe::{ExeEnv, uninstall_exes};
    let dir = common::state_dir();
    let l = layout(dir.path());
    let gone = dir
        .path()
        .join("cargo-target-pool/slot-0/debug/trusty-browser");
    register_for(&l, &gone);
    let env = ExeEnv {
        home: l.home.clone(),
        ..ExeEnv::default()
    };
    let exes = uninstall_exes(&l.exe, &env);
    assert_eq!(exes, vec![l.exe.clone()]);
    let plist = plist_path(dir.path());
    let ctl = FakeCtl::new(0, &format!("\tpath = {}\n", plist.display()));
    launchd::manage_with(&l, false, &exes[1..], &ctl, &signed()).expect("uninstall");
    assert_eq!(ctl.verbs(), vec!["print", "bootout"]);
    assert!(!plist.exists());
    let hosts = install_host::default_directory(&l.home).expect("dir");
    for r in install_host::registration_files(&l.state, &hosts, &l.exe) {
        assert!(!r.path.exists(), "{}", r.path.display());
    }
}

/// Review round of #11927: our exact plist for a binary that is not gone stays foreign.
#[cfg(target_os = "macos")]
#[test]
fn install_service_refuses_our_plist_for_another_live_binary() {
    let dir = common::state_dir();
    let l = layout(dir.path());
    let other = dir.path().join("other/trusty-browser");
    fs::create_dir_all(other.parent().expect("p")).expect("mkdir");
    fs::write(&other, b"exe").expect("exe");
    let plist = plist_path(dir.path());
    fs::create_dir_all(plist.parent().expect("p")).expect("mkdir");
    let refused = format!(
        "Refusing to change an unrelated registration: {}",
        plist.display()
    );
    let seed = |exe: &Path| {
        let _ = fs::remove_file(&plist);
        let text = launchd::launch_configuration(exe, &l.state).expect("render");
        install_host::write_owned(&plist, &text, 0o600).expect("plist");
        text
    };
    let text = seed(&other);
    let err = launchd::manage(&l, true, &FakeCtl::new(113, ""), &signed()).expect_err("refused");
    assert_eq!(err.to_string(), refused);
    assert_eq!(fs::read_to_string(&plist).expect("plist"), text);
    // A binary that cannot be read is not gone either (NotFound only).
    let Some(locked) = unsearchable(dir.path()) else {
        return;
    };
    let text = seed(&locked.join("trusty-browser"));
    let result = launchd::manage(&l, true, &FakeCtl::new(113, ""), &signed());
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o700)).expect("unlock");
    assert_eq!(result.expect_err("refused").to_string(), refused);
    assert_eq!(fs::read_to_string(&plist).expect("plist"), text);
}

/// #11522: an already-loaded broker of ours is restarted, not left on its old binary.
#[cfg(target_os = "macos")]
#[test]
fn install_over_a_loaded_broker_restarts_it() {
    let dir = common::state_dir();
    let l = layout(dir.path());
    let plist = plist_path(dir.path());
    launchd::manage(&l, true, &FakeCtl::new(113, ""), &signed()).expect("first install");
    let ctl = FakeCtl::new(0, &format!("\tpath = {}\n", plist.display()));
    launchd::manage(&l, true, &ctl, &signed()).expect("reinstall");
    assert_eq!(ctl.verbs(), vec!["print", "kickstart"]);
    assert_eq!(
        ctl.calls.borrow()[1],
        vec!["kickstart", "-k", "gui/501/com.trusty.browser"]
    );
}

/// #11522: a failed restart is an error carrying the launchctl message.
#[cfg(target_os = "macos")]
#[test]
fn install_over_a_loaded_broker_reports_a_failed_restart() {
    let dir = common::state_dir();
    let l = layout(dir.path());
    let plist = plist_path(dir.path());
    launchd::manage(&l, true, &FakeCtl::new(113, ""), &signed()).expect("first install");
    let ctl = FakeCtl::new(0, &format!("\tpath = {}\n", plist.display()))
        .failing("kickstart", "Could not find service");
    let err = launchd::manage(&l, true, &ctl, &signed()).expect_err("restart fails");
    assert_eq!(err.to_string(), "launchctl failed: Could not find service");
    assert_eq!(ctl.verbs(), vec!["print", "kickstart"]);
}

/// A loaded Python broker is restarted on our plist, not left running.
#[cfg(target_os = "macos")]
#[test]
fn install_over_a_loaded_python_job_restarts_it() {
    let dir = common::state_dir();
    let l = layout(dir.path());
    python_registration(&l);
    let plist = plist_path(dir.path());
    let ctl = FakeCtl::new(0, &format!("\tpath = {}\n", plist.display()));
    launchd::manage(&l, true, &ctl, &signed()).expect("install");
    assert_eq!(ctl.verbs(), vec!["print", "bootout", "bootstrap"]);
    assert_eq!(
        ctl.calls.borrow()[2],
        vec![
            "bootstrap".to_owned(),
            "gui/501".to_owned(),
            plist.display().to_string()
        ]
    );
    assert_eq!(
        fs::read_to_string(&plist).expect("plist"),
        launchd::launch_configuration(&l.exe, &l.state).expect("render")
    );
}

/// Records every codesign call; `verify` answers from a queue (the last repeats).
struct FakeSign {
    verify: RefCell<Vec<bool>>,
    sign: Result<(), String>,
    listing: String,
    calls: RefCell<Vec<String>>,
}

impl FakeSign {
    fn new(verify: &[bool], sign: Result<(), String>, listing: &str) -> FakeSign {
        FakeSign {
            verify: RefCell::new(verify.to_vec()),
            sign,
            listing: listing.to_owned(),
            calls: RefCell::new(Vec::new()),
        }
    }
}

impl Codesign for FakeSign {
    fn verify(&self, path: &Path) -> io::Result<bool> {
        self.calls
            .borrow_mut()
            .push(format!("verify {}", path.display()));
        let mut q = self.verify.borrow_mut();
        Ok(if q.len() > 1 { q.remove(0) } else { q[0] })
    }
    fn sign(&self, path: &Path, identity: &str) -> io::Result<Result<(), String>> {
        self.calls
            .borrow_mut()
            .push(format!("sign {identity} {}", path.display()));
        Ok(self.sign.clone())
    }
    fn identities(&self) -> io::Result<String> {
        self.calls.borrow_mut().push("identities".to_owned());
        Ok(self.listing.clone())
    }
}

const ONE_ID: &str = "  1) 0123456789ABCDEF0123456789ABCDEF01234567 \"Developer ID Application: Test Owner (4JH68XUHC5)\"\n     1 valid identities found\n";
const ID: &str = "Developer ID Application: Test Owner (4JH68XUHC5)";

/// No plist, no manifest, no launcher, and no launchctl call beyond `print`.
#[cfg(target_os = "macos")]
fn assert_nothing_registered(l: &Layout, ctl: &FakeCtl) {
    assert!(!plist_path(&l.home).exists(), "plist written");
    let hosts = install_host::default_directory(&l.home).expect("dir");
    for r in install_host::registration_files(&l.state, &hosts, &l.exe) {
        assert!(!r.path.exists(), "{} written", r.path.display());
    }
    assert_eq!(ctl.verbs(), vec!["print"]);
}

#[test]
fn auto_detect_needs_exactly_one_team_identity() {
    assert_eq!(codesign::detect_identity(ONE_ID).as_deref(), Ok(ID));
    let other = "  1) AA \"Developer ID Application: X (ZZZZZZZZZZ)\"\n  2) BB \"Apple Development: Y (4JH68XUHC5)\"\n";
    assert!(
        codesign::detect_identity(other)
            .expect_err("none")
            .starts_with("No Developer ID Application identity for team 4JH68XUHC5")
    );
    let two = format!("{ONE_ID}  2) CC \"Developer ID Application: Other (4JH68XUHC5)\"\n");
    assert!(
        codesign::detect_identity(&two)
            .expect_err("two")
            .starts_with("More than one")
    );
}

#[cfg(target_os = "macos")]
#[test]
fn install_service_signs_an_unsigned_binary_before_writing() {
    let dir = common::state_dir();
    let l = layout(dir.path());
    let tool = FakeSign::new(&[false, true], Ok(()), ONE_ID);
    let signer = Signer {
        signing: Signing::Sign(None),
        tool: &tool,
    };
    launchd::manage(&l, true, &FakeCtl::new(113, ""), &signer).expect("install");
    let exe = l.exe.display();
    assert_eq!(
        *tool.calls.borrow(),
        vec![
            format!("verify {exe}"),
            "identities".to_owned(),
            format!("sign {ID} {exe}"),
            format!("verify {exe}"),
            format!("verify {}", codesign::mcp_sibling(&l.exe).display()),
        ]
    );
    assert!(plist_path(dir.path()).is_file());
}

#[cfg(target_os = "macos")]
#[test]
fn install_service_uses_the_given_identity_and_skips_a_signed_binary() {
    let dir = common::state_dir();
    let l = layout(dir.path());
    let tool = FakeSign::new(&[false, true], Ok(()), "");
    let signer = Signer {
        signing: Signing::Sign(Some("Developer ID Application: Given (4JH68XUHC5)".into())),
        tool: &tool,
    };
    launchd::manage(&l, true, &FakeCtl::new(113, ""), &signer).expect("install");
    assert_eq!(
        tool.calls.borrow()[1],
        format!(
            "sign Developer ID Application: Given (4JH68XUHC5) {}",
            l.exe.display()
        )
    );
    // Already satisfying the requirement: verified once, never re-signed.
    let tool = FakeSign::new(&[true], Err("must not sign".into()), "");
    let signer = Signer {
        signing: Signing::Sign(None),
        tool: &tool,
    };
    let ctl = FakeCtl::new(
        0,
        &format!("\tpath = {}\n", plist_path(dir.path()).display()),
    );
    launchd::manage(&l, true, &ctl, &signer).expect("reinstall");
    assert_eq!(
        *tool.calls.borrow(),
        vec![
            format!("verify {}", l.exe.display()),
            format!("verify {}", codesign::mcp_sibling(&l.exe).display()),
        ]
    );
}

#[cfg(target_os = "macos")]
#[test]
fn install_service_writes_nothing_when_signing_fails() {
    let dir = common::state_dir();
    let l = layout(dir.path());
    let tool = FakeSign::new(&[false], Err("errSecInternalComponent".into()), ONE_ID);
    let signer = Signer {
        signing: Signing::Sign(None),
        tool: &tool,
    };
    let ctl = FakeCtl::new(113, "");
    let err = launchd::manage(&l, true, &ctl, &signer).expect_err("refused");
    assert_eq!(
        err.to_string(),
        format!(
            "codesign failed for {}: errSecInternalComponent",
            l.exe.display()
        )
    );
    assert_nothing_registered(&l, &ctl);
}

#[cfg(target_os = "macos")]
#[test]
fn install_service_writes_nothing_when_verify_fails_after_signing() {
    let dir = common::state_dir();
    let l = layout(dir.path());
    let tool = FakeSign::new(&[false, false], Ok(()), ONE_ID);
    let signer = Signer {
        signing: Signing::Sign(None),
        tool: &tool,
    };
    let ctl = FakeCtl::new(113, "");
    let err = launchd::manage(&l, true, &ctl, &signer).expect_err("refused");
    assert!(
        err.to_string()
            .contains("does not satisfy the signing requirement"),
        "{err}"
    );
    assert_nothing_registered(&l, &ctl);
}

#[cfg(target_os = "macos")]
#[test]
fn install_service_refuses_without_an_identity() {
    let dir = common::state_dir();
    let l = layout(dir.path());
    let tool = FakeSign::new(&[false], Ok(()), "     0 valid identities found\n");
    let signer = Signer {
        signing: Signing::Sign(None),
        tool: &tool,
    };
    let ctl = FakeCtl::new(113, "");
    let err = launchd::manage(&l, true, &ctl, &signer).expect_err("refused");
    assert!(err.to_string().contains("use --no-sign"), "{err}");
    assert!(!tool.calls.borrow().iter().any(|c| c.starts_with("sign")));
    assert_nothing_registered(&l, &ctl);
}

#[cfg(target_os = "macos")]
#[test]
fn install_service_no_sign_registers_without_codesign() {
    let dir = common::state_dir();
    let l = layout(dir.path());
    let tool = FakeSign::new(&[false], Err("must not sign".into()), "");
    let signer = Signer {
        signing: Signing::Skip,
        tool: &tool,
    };
    launchd::manage(&l, true, &FakeCtl::new(113, ""), &signer).expect("install");
    assert!(tool.calls.borrow().is_empty());
    assert!(plist_path(dir.path()).is_file());
}

#[test]
fn install_host_writes_nothing_when_signing_fails() {
    let dir = common::state_dir();
    let state = dir.path().join("state");
    let manifests = dir.path().join("hosts");
    let (exe, _) = bin_pair(dir.path());
    let exe = exe.as_path();
    let tool = FakeSign::new(&[false, false], Ok(()), ONE_ID);
    let signer = Signer {
        signing: Signing::Sign(None),
        tool: &tool,
    };
    install_host::install_signed(&state, &manifests, exe, &signer).expect_err("refused");
    for r in install_host::registration_files(&state, &manifests, exe) {
        assert!(!r.path.exists(), "{} written", r.path.display());
    }
    let tool = FakeSign::new(&[false, true], Ok(()), ONE_ID);
    let signer = Signer {
        signing: Signing::Sign(None),
        tool: &tool,
    };
    install_host::install_signed(&state, &manifests, exe, &signer).expect("install");
    assert!(manifests.join("com.trusty.browser.json").is_file());
}

#[cfg(target_os = "macos")]
#[test]
fn install_service_signs_the_mcp_sibling() {
    let dir = common::state_dir();
    let l = layout(dir.path());
    let mcp = codesign::mcp_sibling(&l.exe);
    assert_eq!(mcp, dir.path().join("bin/trusty-browser-mcp"));
    let tool = FakeSign::new(&[false, true, false, true], Ok(()), ONE_ID);
    let signer = Signer {
        signing: Signing::Sign(None),
        tool: &tool,
    };
    launchd::manage(&l, true, &FakeCtl::new(113, ""), &signer).expect("install");
    let (exe, mcp) = (l.exe.display(), mcp.display());
    assert_eq!(
        *tool.calls.borrow(),
        vec![
            format!("verify {exe}"),
            "identities".to_owned(),
            format!("sign {ID} {exe}"),
            format!("verify {exe}"),
            format!("verify {mcp}"),
            "identities".to_owned(),
            format!("sign {ID} {mcp}"),
            format!("verify {mcp}"),
        ]
    );
    assert!(plist_path(dir.path()).is_file());
}

#[cfg(target_os = "macos")]
#[test]
fn install_service_writes_nothing_when_the_sibling_fails_to_sign() {
    let dir = common::state_dir();
    let l = layout(dir.path());
    // The main binary signs and verifies; the sibling never verifies.
    let tool = FakeSign::new(&[false, true, false, false], Ok(()), ONE_ID);
    let signer = Signer {
        signing: Signing::Sign(None),
        tool: &tool,
    };
    let ctl = FakeCtl::new(113, "");
    let err = launchd::manage(&l, true, &ctl, &signer).expect_err("refused");
    let mcp = codesign::mcp_sibling(&l.exe);
    assert!(
        err.to_string().starts_with(&format!(
            "{} does not satisfy the signing requirement",
            mcp.display()
        )),
        "{err}"
    );
    assert_nothing_registered(&l, &ctl);
}

#[cfg(target_os = "macos")]
#[test]
fn install_service_refuses_a_missing_mcp_sibling() {
    let dir = common::state_dir();
    let l = layout(dir.path());
    let mcp = codesign::mcp_sibling(&l.exe);
    fs::remove_file(&mcp).expect("rm");
    let tool = FakeSign::new(&[true], Ok(()), ONE_ID);
    let signer = Signer {
        signing: Signing::Sign(None),
        tool: &tool,
    };
    let ctl = FakeCtl::new(113, "");
    let err = launchd::manage(&l, true, &ctl, &signer).expect_err("refused");
    assert!(
        err.to_string()
            .starts_with(&format!("{} is missing", mcp.display())),
        "{err}"
    );
    assert!(tool.calls.borrow().is_empty());
    assert_nothing_registered(&l, &ctl);
    // --no-sign accepts the missing sibling.
    let tool = FakeSign::new(&[false], Err("must not sign".into()), "");
    let signer = Signer {
        signing: Signing::Skip,
        tool: &tool,
    };
    launchd::manage(&l, true, &FakeCtl::new(113, ""), &signer).expect("no-sign install");
    assert!(plist_path(dir.path()).is_file());
}

#[test]
fn install_host_signs_the_mcp_sibling_and_refuses_a_missing_one() {
    let dir = common::state_dir();
    let state = dir.path().join("state");
    let manifests = dir.path().join("hosts");
    let (exe, mcp) = bin_pair(dir.path());
    // The sibling's sign fails after the main binary passed.
    let tool = FakeSign::new(&[true, false, false], Ok(()), ONE_ID);
    let signer = Signer {
        signing: Signing::Sign(None),
        tool: &tool,
    };
    install_host::install_signed(&state, &manifests, &exe, &signer).expect_err("refused");
    assert!(
        tool.calls
            .borrow()
            .contains(&format!("sign {ID} {}", mcp.display()))
    );
    for r in install_host::registration_files(&state, &manifests, &exe) {
        assert!(!r.path.exists(), "{} written", r.path.display());
    }
    fs::remove_file(&mcp).expect("rm");
    let tool = FakeSign::new(&[true], Ok(()), ONE_ID);
    let signer = Signer {
        signing: Signing::Sign(None),
        tool: &tool,
    };
    let err = install_host::install_signed(&state, &manifests, &exe, &signer).expect_err("missing");
    assert!(
        err.to_string().contains("trusty-browser-mcp is missing"),
        "{err}"
    );
    assert!(!manifests.join("com.trusty.browser.json").exists());
}

/// Opt-in (`TRUSTY_BROWSER_SIGN_TEST=1`): really sign two throwaway copies
/// (`trusty-browser` and its `trusty-browser-mcp` sibling) and verify both
/// carry identifier `com.trusty.browser` and satisfy the one requirement.
///
/// Signing may raise a Keychain dialog asking to let codesign use the key.
#[cfg(target_os = "macos")]
#[test]
fn real_developer_id_sign_of_two_throwaway_copies() {
    if std::env::var("TRUSTY_BROWSER_SIGN_TEST").as_deref() != Ok("1") {
        eprintln!("skipped: set TRUSTY_BROWSER_SIGN_TEST=1");
        return;
    }
    let dir = tempfile::tempdir().expect("tmp");
    let bin = dir.path().join("trusty-browser");
    let mcp = codesign::mcp_sibling(&bin);
    fs::copy("/usr/bin/true", &bin).expect("copy");
    fs::copy("/usr/bin/false", &mcp).expect("copy");
    let tool = codesign::SystemCodesign;
    for p in [&bin, &mcp] {
        assert!(!tool.verify(p).expect("verify"), "copy already satisfies");
    }
    let signing = match std::env::var(codesign::IDENTITY_ENV) {
        Ok(id) if !id.is_empty() => Signing::Sign(Some(id)),
        _ => Signing::Sign(None),
    };
    codesign::ensure_install_signed(
        &bin,
        &Signer {
            signing,
            tool: &tool,
        },
    )
    .expect("sign");
    for p in [&bin, &mcp] {
        assert!(tool.verify(p).expect("verify"));
        let out = std::process::Command::new("/usr/bin/codesign")
            .arg("-dv")
            .arg(p)
            .output()
            .expect("codesign -dv");
        let text = String::from_utf8_lossy(&out.stderr);
        assert!(text.contains("Identifier=com.trusty.browser\n"), "{text}");
        assert!(text.contains("TeamIdentifier=4JH68XUHC5\n"), "{text}");
        eprintln!("signed and verified {}", p.display());
    }
}
