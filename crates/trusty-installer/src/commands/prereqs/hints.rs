//! Install-hint selection: package-manager detection and OS-specific commands.
//!
//! Why: Install guidance printed when a prereq is missing must be actionable and
//! OS-specific. Selecting the right package manager and command up front lets the
//! phase runner offer an actual, paste-able install command rather than a generic
//! URL that leaves the operator to work out the details themselves.
//!
//! What: `PlatformInfo` bundles the current OS and detected package manager;
//! `detect_platform` inspects the compile-time target and probes `PATH` for
//! known package managers; `install_hint_for` is a **pure** function that maps
//! `(binary, PlatformInfo)` to an `InstallHint` (auto-install command + manual
//! fallback note). The pure design makes `install_hint_for` testable with no
//! side effects.
//!
//! Test: `tests::hint_*` construct `PlatformInfo` directly and assert the
//! returned `InstallHint` fields without touching the real filesystem.

use super::privilege::{detect_privilege, privileged_argv, Privilege};

/// The host OS category used for install-hint selection.
///
/// Why: macOS and Linux have different package-manager ecosystems. An explicit
/// `Unknown` variant ensures any future platform gets a safe manual-only hint.
///
/// What: Three-variant enum; derived from `cfg!(target_os)` at runtime.
///
/// Test: Constructed directly in `tests::hint_*`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Os {
    /// Apple macOS.
    MacOs,
    /// Any Linux distribution.
    Linux,
    /// Any other platform (Windows, BSD, …).
    Unknown,
}

/// The detected system package manager.
///
/// Why: On macOS Homebrew dominates; on Linux distributions vary widely
/// (Debian/Ubuntu → `apt-get`, Fedora/RHEL → `dnf`, Arch → `pacman`).
/// Detecting upfront produces a ready-to-paste command rather than a generic
/// suggestion.
///
/// What: Each variant maps to a known package-manager binary and install idiom.
///
/// Test: Used as the `pkg_mgr` field of `PlatformInfo` in `tests::hint_*`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PkgMgr {
    /// Homebrew (`brew`) — the standard macOS package manager.
    Brew,
    /// Debian/Ubuntu APT (`apt-get`).
    Apt,
    /// Fedora/RHEL DNF (`dnf`).
    Dnf,
    /// Arch Linux Pacman (`pacman`).
    Pacman,
}

/// Platform context passed to `install_hint_for`.
///
/// Why: Keeping detection (side-effecting) separate from hint selection (pure)
/// makes `install_hint_for` unit-testable without mocking OS calls.
///
/// What: `os` + optional `pkg_mgr` + `npm_available` are all probed once by
/// `detect_platform` and then injected as a plain struct.
///
/// Test: `tests::hint_*` construct this directly.
#[derive(Debug, Clone)]
pub struct PlatformInfo {
    /// Host OS category.
    pub os: Os,
    /// Detected system package manager (None when none is found on PATH).
    pub pkg_mgr: Option<PkgMgr>,
    /// Whether `npm` is on PATH (drives the Claude Code install route).
    pub npm_available: bool,
    /// How a root-only package-manager install can run here (#13673).
    pub privilege: Privilege,
}

/// Detect the current platform and available package manager.
///
/// Why: The phase runner calls this once per `tctl install` invocation;
/// injecting the result into `install_hint_for` keeps that function pure.
///
/// What: Detects the OS from the compile-time `cfg!(target_os)` macro, then
/// probes PATH for `brew`, `apt-get`, `dnf`, and `pacman` (in that priority
/// order) and for `npm`, and reads the privilege route (effective uid and
/// `sudo` on PATH). Returns a `PlatformInfo` with all findings.
///
/// Test: Side-effecting (reads PATH); unit-tested indirectly via
/// `install_hint_for` which takes a `PlatformInfo` as input.
pub fn detect_platform() -> PlatformInfo {
    let os = if cfg!(target_os = "macos") {
        Os::MacOs
    } else if cfg!(target_os = "linux") {
        Os::Linux
    } else {
        Os::Unknown
    };

    let npm_available = which::which("npm").is_ok();

    let pkg_mgr = if which::which("brew").is_ok() {
        Some(PkgMgr::Brew)
    } else if which::which("apt-get").is_ok() {
        Some(PkgMgr::Apt)
    } else if which::which("dnf").is_ok() {
        Some(PkgMgr::Dnf)
    } else if which::which("pacman").is_ok() {
        Some(PkgMgr::Pacman)
    } else {
        None
    };

    PlatformInfo {
        os,
        pkg_mgr,
        npm_available,
        privilege: detect_privilege(),
    }
}

/// An actionable install hint for a specific binary on a specific platform.
///
/// Why: The phase runner needs both an automated command to run when the user
/// consents AND a human-readable fallback for the non-interactive path.
///
/// What: `auto_cmd` is the shell command to run on TTY consent (`None` when no
/// known auto-install exists for the platform); `manual_note` is always set and
/// is printed when auto-install is unavailable or declined.
///
/// Test: Returned by `install_hint_for` and asserted in `tests::hint_*`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallHint {
    /// Shell command to execute on user consent. `None` when no known
    /// package-manager path exists for this binary + platform.
    pub auto_cmd: Option<String>,
    /// Human-readable manual-install instruction, always available.
    pub manual_note: String,
    /// URL of the remote installer script `auto_cmd` downloads and pipes to a
    /// shell, or `None` for a package-manager command. A `Some` hint runs only
    /// on an explicit TTY `y`, never under `--yes`.
    // #12473: `--yes` must never fetch and run a remote script the user did not name.
    pub remote_script: Option<&'static str>,
}

/// Claude Code's native installer script.
pub const CLAUDE_INSTALL_SCRIPT_URL: &str = "https://claude.ai/install.sh";

/// Upper bound, in seconds, on any prereq network fetch tctl itself starts.
// #12473: a blocked network made the script fetch hang ~150s; cap it at 30s.
pub const PREREQ_FETCH_TIMEOUT_SECS: u64 = 30;

/// The command a user runs by hand to install Claude Code from its script.
///
/// Why: under `--yes` tctl prints this instead of running it (#12473).
/// What: the plain `curl -fsSL <url> | sh` form Claude Code documents.
/// Test: `yes_never_runs_remote_install_script`.
pub fn claude_manual_script_cmd() -> String {
    format!("curl -fsSL {CLAUDE_INSTALL_SCRIPT_URL} | sh")
}

/// The bounded, fail-closed command tctl runs after an interactive `y`.
///
/// Why: `curl … | sh` waits as long as curl does, and a failed curl hands `sh`
/// empty input, so the pipeline exits 0 and reads as success (#12473).
/// What: downloads the script into a variable with `--connect-timeout 10` and
/// `--max-time` [`PREREQ_FETCH_TIMEOUT_SECS`]; on a failed download it prints
/// one line naming the URL and exits 1; only a complete download reaches `sh`.
/// Test: `claude_script_fetch_fails_fast_and_closed_on_dead_network`.
fn claude_bounded_script_cmd() -> String {
    let url = CLAUDE_INSTALL_SCRIPT_URL;
    let t = PREREQ_FETCH_TIMEOUT_SECS;
    format!(
        "script=$(curl -fsSL --connect-timeout 10 --max-time {t} {url}) || \
         {{ echo \"could not download {url} within {t}s (network unreachable or blocked)\" >&2; exit 1; }}; \
         printf '%s\\n' \"$script\" | sh"
    )
}

/// Select the install hint for a binary on the given platform.
///
/// Why: A pure table-driven function means adding a new binary or package
/// manager requires only a new match arm — no control-flow changes.
///
/// What:
/// - `tmux`: macOS + Homebrew → `brew install tmux`; Linux + apt →
///   `apt-get install -y tmux`; Linux + dnf → `dnf install -y tmux`;
///   Linux + pacman → `pacman -S tmux`, each prefixed with `sudo` only when
///   `platform.privilege` is `Sudo`; with `Unavailable`, `auto_cmd = None` and
///   the manual note names the missing root privilege and the command (#13673);
///   otherwise `auto_cmd = None` with platform-appropriate manual note.
/// - `claude`: npm on PATH → `npm install -g @anthropic-ai/claude-code` with a
///   30s fetch bound; macOS/Linux without npm → the bounded fetch of
///   `https://claude.ai/install.sh`, flagged `remote_script` (#12473);
///   unknown platform without npm → `auto_cmd = None`. Manual note always
///   includes `https://claude.ai/download`.
/// - `rtk`: `auto_cmd = None` on every platform — detection only; the manual
///   note carries `brew install rtk` and the `rtk init` prohibition (#7311).
/// - Other binaries: `auto_cmd = None`, generic manual note.
///
/// Test: `tests::hint_tmux_brew`, `tests::hint_tmux_apt`, `tests::hint_tmux_dnf`,
/// `tests::hint_tmux_pacman`, `tests::hint_tmux_no_pkg_mgr`,
/// `tests::hint_tmux_apt_as_root_has_no_sudo`,
/// `tests::hint_tmux_apt_without_root_or_sudo_names_privilege`,
/// `tests::hint_claude_npm`, `tests::hint_claude_native_installer`,
/// `tests::hint_claude_unknown_platform`, `tests::hint_rtk_never_auto_installs`,
/// `tests::hint_rtk_forbids_rtk_init`.
pub fn install_hint_for(binary: &str, platform: &PlatformInfo) -> InstallHint {
    match binary {
        "tmux" => hint_tmux(platform),
        "claude" => hint_claude(platform),
        // #7311: rtk is an install dependency; never run rtk init.
        "rtk" => hint_rtk(),
        other => InstallHint {
            auto_cmd: None,
            manual_note: format!(
                "Install `{other}` via your system package manager or its official documentation."
            ),
            remote_script: None,
        },
    }
}

fn hint_tmux(platform: &PlatformInfo) -> InstallHint {
    // #13673: Linux package managers need root; `privileged_argv` alone decides
    // the `sudo` prefix, so root runs them bare and no-sudo gets a clear note.
    let root_cmd: &[&str] = match &platform.pkg_mgr {
        Some(PkgMgr::Brew) => &["brew", "install", "tmux"],
        Some(PkgMgr::Apt) => &["apt-get", "install", "-y", "tmux"],
        Some(PkgMgr::Dnf) => &["dnf", "install", "-y", "tmux"],
        Some(PkgMgr::Pacman) => &["pacman", "-S", "tmux"],
        None => &[],
    };
    let auto_cmd = match &platform.pkg_mgr {
        // Homebrew refuses to run as root, so it never takes a `sudo` prefix.
        Some(PkgMgr::Brew) => Some(root_cmd.join(" ")),
        Some(_) => match privileged_argv(platform.privilege, root_cmd) {
            Ok(argv) => Some(argv.join(" ")),
            Err(missing) => {
                return InstallHint {
                    auto_cmd: None,
                    manual_note: format!("tmux: {missing}"),
                    remote_script: None,
                };
            }
        },
        None => None,
    };
    let manual_note = match &platform.os {
        Os::MacOs => "Install tmux: `brew install tmux` \
             (Homebrew required — https://brew.sh)"
            .to_owned(),
        Os::Linux => "Install tmux via your package manager: \
             `apt-get install tmux`, `dnf install tmux`, or `pacman -S tmux`"
            .to_owned(),
        Os::Unknown => "Install tmux: see https://github.com/tmux/tmux/wiki/Installing".to_owned(),
    };
    InstallHint {
        auto_cmd,
        manual_note,
        remote_script: None,
    }
}

/// The rtk hint: detection only, never an auto-install.
///
/// Why: rtk ships through the Homebrew tap (`trusty-mpm`'s formula
/// `depends_on "rtk"`), so a `tctl` run that finds it missing is a
/// `cargo install` machine the operator installs it on by hand. tctl never runs
/// the install itself, because the follow-on step an operator is likely to
/// search for — `rtk init` / `rtk init -g` — installs a PreToolUse Bash hook
/// that competes with tm's own, and tm invokes rtk directly and needs none.
/// What: `auto_cmd: None` unconditionally (no platform branch), with the
/// remediation as the manual note.
/// Test: `tests::hint_rtk_never_auto_installs`,
/// `tests::hint_rtk_forbids_rtk_init`.
// #7311: rtk is an install dependency; never run rtk init.
fn hint_rtk() -> InstallHint {
    InstallHint {
        auto_cmd: None,
        manual_note: "install with `brew install rtk`; do not run `rtk init`, \
                      tm invokes rtk directly"
            .to_owned(),
        remote_script: None,
    }
}

fn hint_claude(platform: &PlatformInfo) -> InstallHint {
    let (auto_cmd, remote_script) = if platform.npm_available {
        // #12473: bound npm's registry fetch so a dead network fails in <=30s.
        let ms = PREREQ_FETCH_TIMEOUT_SECS * 1000;
        (
            Some(format!(
                "npm install -g --fetch-timeout={ms} --fetch-retries=0 @anthropic-ai/claude-code"
            )),
            None,
        )
    } else {
        match &platform.os {
            Os::MacOs | Os::Linux => (
                Some(claude_bounded_script_cmd()),
                Some(CLAUDE_INSTALL_SCRIPT_URL),
            ),
            Os::Unknown => (None, None),
        }
    };
    InstallHint {
        auto_cmd,
        manual_note: "Install Claude Code: https://claude.ai/download \
                      (or `npm install -g @anthropic-ai/claude-code`)"
            .to_owned(),
        remote_script,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn macos_brew() -> PlatformInfo {
        PlatformInfo {
            os: Os::MacOs,
            pkg_mgr: Some(PkgMgr::Brew),
            npm_available: false,
            privilege: Privilege::Sudo,
        }
    }

    fn linux_apt() -> PlatformInfo {
        PlatformInfo {
            os: Os::Linux,
            pkg_mgr: Some(PkgMgr::Apt),
            npm_available: false,
            privilege: Privilege::Sudo,
        }
    }

    fn linux_dnf() -> PlatformInfo {
        PlatformInfo {
            os: Os::Linux,
            pkg_mgr: Some(PkgMgr::Dnf),
            npm_available: false,
            privilege: Privilege::Sudo,
        }
    }

    fn linux_pacman() -> PlatformInfo {
        PlatformInfo {
            os: Os::Linux,
            pkg_mgr: Some(PkgMgr::Pacman),
            npm_available: false,
            privilege: Privilege::Sudo,
        }
    }

    fn macos_no_pkg_mgr() -> PlatformInfo {
        PlatformInfo {
            os: Os::MacOs,
            pkg_mgr: None,
            npm_available: false,
            privilege: Privilege::Sudo,
        }
    }

    fn macos_with_npm() -> PlatformInfo {
        PlatformInfo {
            os: Os::MacOs,
            pkg_mgr: Some(PkgMgr::Brew),
            npm_available: true,
            privilege: Privilege::Sudo,
        }
    }

    fn linux_no_npm() -> PlatformInfo {
        PlatformInfo {
            os: Os::Linux,
            pkg_mgr: None,
            npm_available: false,
            privilege: Privilege::Sudo,
        }
    }

    fn unknown_no_npm() -> PlatformInfo {
        PlatformInfo {
            os: Os::Unknown,
            pkg_mgr: None,
            npm_available: false,
            privilege: Privilege::Sudo,
        }
    }

    /// Why: macOS + Homebrew should produce a `brew install tmux` auto_cmd.
    /// What: Asserts auto_cmd == Some("brew install tmux").
    /// Test: This is the test.
    #[test]
    fn hint_tmux_brew() {
        let hint = install_hint_for("tmux", &macos_brew());
        assert_eq!(hint.auto_cmd, Some("brew install tmux".to_owned()));
        assert!(hint.manual_note.contains("brew.sh"));
    }

    /// Why: Linux + apt should produce a `sudo apt-get install -y tmux` auto_cmd.
    /// What: Asserts auto_cmd contains "apt-get".
    /// Test: This is the test.
    #[test]
    fn hint_tmux_apt() {
        let hint = install_hint_for("tmux", &linux_apt());
        assert_eq!(
            hint.auto_cmd,
            Some("sudo apt-get install -y tmux".to_owned())
        );
    }

    /// Why: Linux + dnf should produce a `sudo dnf install -y tmux` auto_cmd.
    /// What: Asserts auto_cmd contains "dnf".
    /// Test: This is the test.
    #[test]
    fn hint_tmux_dnf() {
        let hint = install_hint_for("tmux", &linux_dnf());
        assert_eq!(hint.auto_cmd, Some("sudo dnf install -y tmux".to_owned()));
    }

    /// Why: Linux + pacman should produce a `sudo pacman -S tmux` auto_cmd.
    /// What: Asserts auto_cmd == Some("sudo pacman -S tmux").
    /// Test: This is the test.
    #[test]
    fn hint_tmux_pacman() {
        let hint = install_hint_for("tmux", &linux_pacman());
        assert_eq!(hint.auto_cmd, Some("sudo pacman -S tmux".to_owned()));
    }

    /// Why: #13673 — as root in a container with no `sudo`, `sudo apt-get`
    /// exited 127.
    /// What: Linux + apt as root runs `apt-get` with no `sudo` prefix.
    /// Test: This is the test.
    #[test]
    fn hint_tmux_apt_as_root_has_no_sudo() {
        let root = PlatformInfo {
            privilege: Privilege::Root,
            ..linux_apt()
        };
        let hint = install_hint_for("tmux", &root);
        assert_eq!(hint.auto_cmd, Some("apt-get install -y tmux".to_owned()));
    }

    /// Why: #13673 — not root and no `sudo` must not exec `sudo`.
    /// What: no auto_cmd; the manual note names root and the exact command.
    /// Test: This is the test.
    #[test]
    fn hint_tmux_apt_without_root_or_sudo_names_privilege() {
        let bare = PlatformInfo {
            privilege: Privilege::Unavailable,
            ..linux_apt()
        };
        let hint = install_hint_for("tmux", &bare);
        assert_eq!(hint.auto_cmd, None);
        assert_eq!(
            hint.manual_note,
            "tmux: installing this needs root privileges, but tctl is not running \
             as root and `sudo` is not on PATH; run `apt-get install -y tmux` as root"
        );
    }

    /// Why: macOS without a detected package manager → no auto_cmd but the
    /// manual note must reference Homebrew.
    /// What: Asserts auto_cmd is None and manual_note mentions Homebrew.
    /// Test: This is the test.
    #[test]
    fn hint_tmux_no_pkg_mgr() {
        let hint = install_hint_for("tmux", &macos_no_pkg_mgr());
        assert!(hint.auto_cmd.is_none());
        assert!(hint.manual_note.contains("brew"));
    }

    /// Why: npm on PATH → claude should be installed via npm for reliability.
    /// What: Asserts auto_cmd is an `npm install -g @anthropic-ai/claude-code`.
    /// Test: This is the test.
    #[test]
    fn hint_claude_npm() {
        let hint = install_hint_for("claude", &macos_with_npm());
        let cmd = hint.auto_cmd.as_deref().unwrap_or("");
        assert!(cmd.starts_with("npm install -g "), "got: {cmd}");
        assert!(cmd.ends_with(" @anthropic-ai/claude-code"), "got: {cmd}");
        assert!(hint.remote_script.is_none());
        assert!(hint.manual_note.contains("claude.ai/download"));
    }

    /// Why: No npm + macOS/Linux → fall back to the native curl installer.
    /// What: Asserts auto_cmd contains "claude.ai/install.sh".
    /// Test: This is the test.
    #[test]
    fn hint_claude_native_installer() {
        let hint = install_hint_for("claude", &linux_no_npm());
        assert!(hint
            .auto_cmd
            .as_deref()
            .unwrap_or("")
            .contains("claude.ai/install.sh"));
        assert!(hint.manual_note.contains("claude.ai/download"));
    }

    /// Why: Unknown platform without npm → no auto_cmd is safe (we can't guess
    /// the right install mechanism).
    /// What: Asserts auto_cmd is None; manual_note still references the docs.
    /// Test: This is the test.
    #[test]
    fn hint_claude_unknown_platform() {
        let hint = install_hint_for("claude", &unknown_no_npm());
        assert!(hint.auto_cmd.is_none());
        assert!(hint.manual_note.contains("claude.ai/download"));
    }

    /// Why: rtk is detection-only — tctl must never offer or run an install for
    /// it on any platform, however capable the detected package manager is.
    /// What: asserts `auto_cmd` is None on macOS+brew, Linux+apt, and an
    /// unknown platform alike.
    /// Test: This is the test.
    // #7311: rtk is an install dependency; never run rtk init.
    #[test]
    fn hint_rtk_never_auto_installs() {
        for platform in [macos_brew(), linux_apt(), unknown_no_npm()] {
            let hint = install_hint_for("rtk", &platform);
            assert!(
                hint.auto_cmd.is_none(),
                "rtk must never auto-install: {hint:?}"
            );
            assert!(
                hint.manual_note.contains("brew install rtk"),
                "manual note must name the install command: {}",
                hint.manual_note
            );
        }
    }

    /// Why: `rtk init` / `rtk init -g` install a competing PreToolUse Bash hook;
    /// tm invokes rtk directly, so the note must forbid them explicitly rather
    /// than leave an operator to find `rtk init` on their own.
    /// What: asserts the manual note carries the prohibition and no auto command
    /// mentions `init`.
    /// Test: This is the test.
    // #7311: rtk is an install dependency; never run rtk init.
    #[test]
    fn hint_rtk_forbids_rtk_init() {
        let hint = install_hint_for("rtk", &macos_brew());
        assert!(
            hint.manual_note.contains("do not run `rtk init`"),
            "manual note must forbid `rtk init`: {}",
            hint.manual_note
        );
        assert_eq!(
            hint.manual_note.matches("rtk init").count(),
            1,
            "only the prohibition may name `rtk init`: {}",
            hint.manual_note
        );
    }

    /// Why: An unknown binary must return a safe default with no auto_cmd.
    /// What: Asserts auto_cmd is None for a fictional binary name.
    /// Test: This is the test.
    #[test]
    fn hint_unknown_binary() {
        let hint = install_hint_for("nonexistent-tool-xyz", &macos_brew());
        assert!(hint.auto_cmd.is_none());
    }
}
