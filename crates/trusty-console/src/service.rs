//! Handler for `trusty-console service` (macOS launchd integration).
//!
//! Why: `stable_set()` in trusty-installer marks trusty-console
//! `ManageStrategy::Launchd`, so `tctl start trusty-console` calls
//! `launchctl bootstrap … com.trusty.trusty-console.plist` — but no code path
//! in the repository ever WROTE that plist, so a fresh-machine `tctl start`
//! hard-failed for the console daemon (#2557). This subcommand supplies the
//! missing launchd install/uninstall/status/logs mechanics, mirroring the
//! `trusty-search` / `trusty-analyze` `service` pattern.
//!
//! Note (design decision, umbrella #2555 open question): whether the console
//! SHOULD be launchd-managed or process-managed (like trusty-mpm's own
//! `start`/`stop` verbs) is an owner decision left open. The console exposes a
//! real long-lived HTTP daemon (`trusty-console serve`, graceful SIGTERM
//! shutdown), which launchd supervises correctly, and `stable_set()` already
//! classifies it `Launchd`; this module makes that existing classification
//! FUNCTION rather than deciding it is the right lifecycle model. If the owner
//! later chooses process-management, the console would need its own
//! `start`/`stop` verbs and the stable-set strategy would flip to `OwnVerb`.
//!
//! What: on macOS routes `ServiceAction` to a single launchd operation via the
//! shared `trusty_common::launchd` module; the agent runs `trusty-console
//! serve` (the dashboard HTTP daemon). On non-macOS the entry point returns a
//! clear error.
//! Test: `service_label_matches_tctl_convention` and `serve_args_are_serve`
//! (macOS-only, pure) pin the load-bearing label + args; install/uninstall are
//! side-effecting `launchctl` calls exercised manually (never in tests).

use anyhow::Result;
use clap::Subcommand;

// #13330: tested on every platform, used on macOS only.
#[cfg(any(test, target_os = "macos"))]
mod assistants_root;

/// Subcommand actions for `trusty-console service`.
///
/// Why: launchd keeps the long-lived console dashboard daemon alive on macOS;
/// wrapping the plist mechanics in `service` subcommands gives `tctl` a stable
/// `trusty-console service install` hook and spares operators hand-editing XML.
/// What: each variant maps to one launchd operation (or `tail -F` for Logs).
/// Test: `cargo run -p trusty-console -- service --help` lists the four
/// actions; on Linux any action returns Err with the platform message.
#[derive(Debug, Clone, Subcommand)]
pub enum ServiceAction {
    /// Install the LaunchAgent plist and load it.
    Install,
    /// Unload the LaunchAgent and remove the plist.
    Uninstall,
    /// Show launchd status for the agent.
    Status,
    /// Tail the launchd stdout / stderr logs.
    Logs,
}

/// Reverse-DNS label for the LaunchAgent.
///
/// Why: this MUST equal the label `tctl start`/`tctl stop` targets, or those
/// commands drive a launchd job that `service install` never created. Making
/// both read the same registry constant is what turns "must equal" from a
/// comment into a fact.
///
/// #4868: was the literal `"com.trusty.trusty-console"` while the unit launchd
/// actually has loaded is `com.trusty.console`, so `service status` queried a
/// label that does not exist — the same divergence that broke trusty-search.
/// What: the `Label` key value and the `<label>.plist` base name.
/// Test: `service_label_matches_tctl_convention`.
#[cfg(target_os = "macos")]
pub const LAUNCHD_LABEL: &str = trusty_common::launchd_labels::CONSOLE;

/// Dispatch a `trusty-console service <action>` invocation.
///
/// Why: launchd is macOS-specific; on other platforms we return a clear error.
/// What: macOS routes to install / uninstall / status / logs. Non-macOS bails.
/// Test: on Linux every action returns Err; the macOS paths are side-effecting
/// and validated manually.
pub fn run_service_action(action: &ServiceAction) -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        match action {
            ServiceAction::Install => service_install(),
            ServiceAction::Uninstall => service_uninstall(),
            ServiceAction::Status => service_status(),
            ServiceAction::Logs => service_logs(),
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = action;
        anyhow::bail!(
            "`trusty-console service` is only supported on macOS — \
             use your distro's service manager (systemd, OpenRC, etc.) directly."
        );
    }
}

/// The daemon serve args embedded in the launchd plist.
///
/// Why: the launchd agent must start the dashboard HTTP daemon, which is
/// `trusty-console serve`.
/// What: returns `["serve"]`.
/// Test: `serve_args_are_serve`.
#[cfg(target_os = "macos")]
fn serve_args() -> Vec<String> {
    vec!["serve".to_string()]
}

/// The `ProgramArguments` strings of plist XML, unescaped.
///
/// What: the `<string>` items of the `<array>` after `<key>ProgramArguments</key>`;
/// `None` when the key or its array is absent or malformed.
/// Test: `preserved_serve_args_keep_a_hand_edit_12849`.
#[cfg(target_os = "macos")]
fn program_arguments(xml: &str) -> Option<Vec<String>> {
    let after = xml.split_once("<key>ProgramArguments</key>")?.1;
    let array = after.trim_start().strip_prefix("<array>")?;
    let mut rest = &array[..array.find("</array>")?];
    let mut out = Vec::new();
    while let Some(open) = rest.find("<string>") {
        let from = open + "<string>".len();
        let close = rest[from..].find("</string>")? + from;
        out.push(assistants_root::unescape(&rest[from..close]));
        rest = &rest[close + "</string>".len()..];
    }
    Some(out)
}

/// The serve arguments `service install` writes, given the plist it replaces.
///
/// Why (#12849): an operator's hand-set arguments (`serve --tailscale --http
/// 127.0.0.1:7788` on the Studio) were dropped by a reinstall, which writes
/// [`serve_args`].
/// What: no existing plist → [`serve_args`]. Otherwise the existing
/// `ProgramArguments` from `serve` on; when they hold no `serve`, the default.
/// A plist whose `ProgramArguments` cannot be read is an `Err`, so a reinstall
/// never drops arguments it could not see.
/// Test: `preserved_serve_args_keep_a_hand_edit_12849`,
/// `preserved_serve_args_default_without_a_plist_12849`,
/// `preserved_serve_args_refuse_an_unreadable_plist_12849`.
#[cfg(target_os = "macos")]
fn preserved_serve_args(existing: Option<&str>) -> Result<Vec<String>> {
    let Some(xml) = existing else {
        return Ok(serve_args());
    };
    let args = program_arguments(xml).ok_or_else(|| {
        anyhow::anyhow!(
            "cannot read ProgramArguments from the existing plist, so its serve arguments \
             would be lost; run `trusty-console service uninstall` first to write a default one"
        )
    })?;
    Ok(match args.iter().position(|a| a == "serve") {
        Some(i) => args[i..].to_vec(),
        None => serve_args(),
    })
}

/// Resolve the log directory for the console launchd agent.
///
/// Why: align with the other trusty-* daemons (`~/.trusty-<name>/logs`).
/// What: returns `~/.trusty-console/logs`, creating it on demand.
/// Test: side-effecting; exercised transitively by `service install`.
#[cfg(target_os = "macos")]
fn launchd_log_dir() -> Result<std::path::PathBuf> {
    let home = dirs::home_dir().ok_or_else(|| anyhow::anyhow!("could not resolve $HOME"))?;
    let dir = home.join(".trusty-console").join("logs");
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// The console agent's launchd restart policy (#12849).
///
/// Why: `serve` exits 0 when a live console already holds its port, and on a
/// graceful stop. `KeepAlive: true` relaunched those clean exits every 10 s;
/// `SuccessfulExit=false` relaunches only a crash or a failed start.
/// Test: `launchd_keep_alive_relaunches_on_failure_only_12849`.
#[cfg(target_os = "macos")]
const LAUNCHD_KEEP_ALIVE: trusty_common::launchd::KeepAlive =
    trusty_common::launchd::KeepAlive::OnSuccess;

/// Build the shared `LaunchdConfig` for the console daemon.
///
/// Why: install / uninstall / status all need the same label, exe path, args,
/// and log directory; building it once keeps them in agreement.
/// What: resolves the current executable and log dir and returns a
/// `LaunchdConfig` that runs `trusty-console serve`, relaunched on a non-zero
/// exit only ([`LAUNCHD_KEEP_ALIVE`]) with a 10-second restart throttle and a
/// seeded daemon `PATH`. #14449: [`LAUNCHD_LABEL`] also makes the rendered
/// plist declare `ProcessType` `Interactive`
/// (`trusty_common::launchd_labels::process_type_for_label`).
/// Test: `launchd_plist_is_interactive_14449`; side-effecting resolution; exercised transitively by every macOS
/// `service` subcommand.
#[cfg(target_os = "macos")]
fn launchd_config() -> Result<trusty_common::launchd::LaunchdConfig> {
    use trusty_common::launchd::LaunchdConfig;

    let exe = std::env::current_exe()
        .map_err(|e| anyhow::anyhow!("could not resolve current exe: {e}"))?;
    let log_dir = launchd_log_dir()?;
    Ok(LaunchdConfig {
        label: LAUNCHD_LABEL.to_string(),
        exe_path: exe,
        args: serve_args(),
        log_dir,
        keep_alive: LAUNCHD_KEEP_ALIVE,
        throttle_interval: 10,
        env_vars: Vec::new(),
        fd_limit: None,
        working_directory: None,
    }
    .with_daemon_path())
}

/// Carry into `cfg` what the plist at `plist_path` and the ask agents' plists
/// beside it decide.
///
/// What: the serve arguments of the existing plist (#12849) and the assistants
/// root ([`assistants_root::carry_root`], #13330). Every other variable of the
/// existing plist is dropped and named on stderr, without its value. An `Err`
/// comes before anything is written or loaded.
/// Test: `assistants_root::tests::the_rendered_console_plist_carries_the_root`.
#[cfg(target_os = "macos")]
fn carry_over(
    cfg: &mut trusty_common::launchd::LaunchdConfig,
    plist_path: &std::path::Path,
) -> Result<()> {
    // #12849: a reinstall keeps the existing plist's serve arguments.
    let existing = match std::fs::read(plist_path) {
        Ok(bytes) => Some(String::from_utf8(bytes).map_err(|_| {
            anyhow::anyhow!(
                "{} is not an XML plist; run `trusty-console service uninstall` first",
                plist_path.display()
            )
        })?),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => anyhow::bail!("read {}: {e}", plist_path.display()),
    };
    cfg.args = preserved_serve_args(existing.as_deref())
        .map_err(|e| anyhow::anyhow!("{}: {e}", plist_path.display()))?;
    if existing.is_some() && cfg.args != serve_args() {
        println!("[ok] Kept the serve arguments of the existing plist.");
    }
    // #13330: the console must read the assistants root the ask daemons use.
    let agents_dir = plist_path.parent().unwrap_or(plist_path);
    let note = assistants_root::carry_root(&mut cfg.env_vars, existing.as_deref(), agents_dir)
        .map_err(|e| anyhow::anyhow!("{}: {e}", plist_path.display()))?;
    if let Some(note) = note {
        eprintln!("[warn] {note}");
    }
    if let Some(xml) = &existing {
        let dropped = assistants_root::dropped_names(xml)
            .map_err(|e| anyhow::anyhow!("{}: {e}", plist_path.display()))?;
        if !dropped.is_empty() {
            eprintln!(
                "[warn] The new plist does not carry these variables of the existing one: {}.",
                dropped.join(", ")
            );
        }
    }
    Ok(())
}

/// Install the LaunchAgent and load it.
///
/// #4868: console's label genuinely CHANGES with this fix
/// (`com.trusty.trusty-console` → `com.trusty.console`), which makes eviction
/// mandatory rather than tidy. A bare `install()` + `bootstrap()` on a host that
/// ran the older installer would leave the old unit loaded AND add the new one —
/// two console daemons on one port, the exact #2938 condition. Routing through
/// `install_and_activate` boots the old label out first, skips the reload when
/// nothing changed, and rolls back rather than leaving the dashboard down.
#[cfg(target_os = "macos")]
fn service_install() -> Result<()> {
    let mut cfg = launchd_config()?;
    let plist_path = cfg.plist_path()?;
    carry_over(&mut cfg, &plist_path)?;
    let outcome = cfg
        .install_and_activate(trusty_common::launchd_labels::legacy_labels_for(
            LAUNCHD_LABEL,
        ))
        .map_err(|e| anyhow::anyhow!("install LaunchAgent: {e}"))?;
    for label in outcome.evicted() {
        println!(
            "[warn] Evicted the stale LaunchAgent {label} — it named this daemon under an old label."
        );
    }
    let domain = format!("gui/{}", trusty_common::launchd::current_uid());
    if matches!(
        outcome,
        trusty_common::launchd_activate::Activation::AlreadyCurrent { .. }
    ) {
        println!(
            "[ok] {LAUNCHD_LABEL} is already loaded in {domain} with this exact unit — left running."
        );
        println!(
            "  Logs:    {}\n  Status:  trusty-console service status",
            cfg.log_dir.display()
        );
        return Ok(());
    }
    println!("[ok] Wrote LaunchAgent plist: {}", plist_path.display());
    println!(
        "[ok] trusty-console service installed and started ({LAUNCHD_LABEL} loaded into {domain})."
    );
    println!(
        "  Logs:    {}\n  Status:  trusty-console service status",
        cfg.log_dir.display()
    );
    Ok(())
}

#[cfg(target_os = "macos")]
fn service_uninstall() -> Result<()> {
    let cfg = launchd_config()?;
    let plist_path = cfg.plist_path()?;
    // #4868: a host that never ran the migrating install still has the unit
    // under its old label. Removing only the canonical plist printed "nothing
    // to do" while leaving that one loaded.
    // #6290: `evict_legacy` reports only the labels that WERE evicted, so a
    // failed bootout or plist deletion vanished silently here. An uninstall
    // installs nothing, so the fail-soft justification that covers an install's
    // legacy eviction does not apply — the operator has to be told.
    for e in cfg.evict_legacy_detailed(trusty_common::launchd_labels::legacy_labels_for(
        LAUNCHD_LABEL,
    )) {
        use trusty_common::launchd_labels::EvictionOutcome;
        match &e.outcome {
            EvictionOutcome::Evicted => {
                println!(
                    "[ok] Unloaded and removed the stale LaunchAgent {}",
                    e.label
                );
            }
            EvictionOutcome::Failed(why) => {
                eprintln!(
                    "[!!] Could not clear the stale LaunchAgent {}: {why}",
                    e.label
                );
            }
            // `EvictionOutcome` is `#[non_exhaustive]`; Absent and any future
            // outcome are silent here — only a failure needs the operator.
            _ => {}
        }
    }
    if plist_path.exists() {
        let _ = cfg.bootout();
        std::fs::remove_file(&plist_path)
            .map_err(|e| anyhow::anyhow!("remove {}: {e}", plist_path.display()))?;
        println!(
            "[ok] trusty-console service uninstalled ({} removed).",
            plist_path.display()
        );
    } else {
        println!(
            "[skip] {} not installed — nothing to do",
            plist_path.display()
        );
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn service_status() -> Result<()> {
    let uid = trusty_common::launchd::current_uid();
    let target = format!("gui/{uid}/{LAUNCHD_LABEL}");
    let output = std::process::Command::new("launchctl")
        .args(["print", &target])
        .output()
        .map_err(|e| anyhow::anyhow!("launchctl print failed: {e}"))?;
    if output.status.success() {
        println!("{}", String::from_utf8_lossy(&output.stdout));
        Ok(())
    } else {
        eprintln!("  Install with: trusty-console service install");
        anyhow::bail!(
            "{target} is not loaded ({})",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
}

#[cfg(target_os = "macos")]
fn service_logs() -> Result<()> {
    let log_dir = launchd_log_dir()?;
    let stdout_log = log_dir.join("stdout.log");
    let stderr_log = log_dir.join("stderr.log");
    if !stdout_log.exists() && !stderr_log.exists() {
        eprintln!(
            "[skip] No logs at {} yet — start the service first.",
            log_dir.display()
        );
        return Ok(());
    }
    let status = std::process::Command::new("tail")
        .arg("-F")
        .arg(&stdout_log)
        .arg(&stderr_log)
        .status()
        .map_err(|e| anyhow::anyhow!("tail failed: {e}"))?;
    if !status.success() {
        anyhow::bail!("tail exited with {status}");
    }
    Ok(())
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    /// Why: the label is a cross-crate contract — `tctl` resolves it through
    /// `plist_label_for` and bootstraps THAT plist, so drift silently breaks
    /// `tctl start trusty-console`. #4868: asserting against a re-typed literal
    /// is what made the old version of this test agree with the wrong answer
    /// (`com.trusty.trusty-console`, while launchd has `com.trusty.console`);
    /// it now asserts against the registry both sides read.
    /// What: the constant equals the canonical registry label, and is NOT the
    /// pre-#4868 full-name form.
    /// Test: this is the test.
    #[test]
    fn service_label_matches_tctl_convention() {
        assert_eq!(LAUNCHD_LABEL, trusty_common::launchd_labels::CONSOLE);
        assert_ne!(
            LAUNCHD_LABEL, "com.trusty.trusty-console",
            "the full-name form is a legacy alias, not a unit launchd has"
        );
    }

    /// Why: the launchd agent must start the dashboard HTTP daemon, i.e.
    /// `trusty-console serve`.
    /// What: parses the embedded args with the console's own CLI and asserts
    /// they select the `serve` subcommand (#11268: it used to compare them to
    /// their own literal).
    /// Test: this is the test.
    #[test]
    fn serve_args_are_serve() {
        use clap::Parser as _;
        let argv = std::iter::once("trusty-console".to_string()).chain(serve_args());
        let cli = crate::Cli::try_parse_from(argv).expect("the launchd args must parse");
        assert!(
            matches!(cli.command, crate::Commands::Serve(_)),
            "the launchd agent must start `serve`, got {:?}",
            cli.command
        );
    }

    /// Why: #12849 — a clean exit (another console holds the port) must not
    /// be relaunched, a crash must.
    /// What: renders a plist with the agent's policy and asserts the
    /// `SuccessfulExit` dictionary with `false`, not `KeepAlive: true`.
    /// Test: this is the test.
    #[test]
    fn launchd_keep_alive_relaunches_on_failure_only_12849() {
        let cfg = trusty_common::launchd::LaunchdConfig {
            label: LAUNCHD_LABEL.to_string(),
            exe_path: std::path::PathBuf::from("/usr/local/bin/trusty-console"),
            args: serve_args(),
            log_dir: std::path::PathBuf::from("/tmp/trusty-console-logs"),
            keep_alive: LAUNCHD_KEEP_ALIVE,
            throttle_interval: 10,
            env_vars: Vec::new(),
            fd_limit: None,
            working_directory: None,
        };
        let xml = cfg.render_plist().expect("render");
        let keep_alive = xml
            .split("<key>KeepAlive</key>")
            .nth(1)
            .expect("KeepAlive key");
        assert!(
            keep_alive.trim_start().starts_with("<dict>")
                && keep_alive.contains("<key>SuccessfulExit</key>"),
            "{xml}"
        );
    }

    /// Why: #14449 — without `ProcessType` macOS throttles the disk reads of
    /// the console and of each `ta` child it starts.
    /// What: renders a plist with the agent's label and asserts `Interactive`.
    /// Test: this is the test.
    #[test]
    fn launchd_plist_is_interactive_14449() {
        let cfg = trusty_common::launchd::LaunchdConfig {
            label: LAUNCHD_LABEL.to_string(),
            exe_path: std::path::PathBuf::from("/usr/local/bin/trusty-console"),
            args: serve_args(),
            log_dir: std::path::PathBuf::from("/tmp/trusty-console-logs"),
            keep_alive: LAUNCHD_KEEP_ALIVE,
            throttle_interval: 10,
            env_vars: Vec::new(),
            fd_limit: None,
            working_directory: None,
        };
        let xml = cfg.render_plist().expect("render");
        assert!(
            xml.contains("<key>ProcessType</key>\n  <string>Interactive</string>"),
            "{xml}"
        );
    }

    /// The plist a hand edit left on the Studio (#12849).
    const HAND_EDITED: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>
<plist version=\"1.0\">
<dict>
  <key>Label</key>
  <string>com.trusty.console</string>
  <key>ProgramArguments</key>
  <array>
    <string>/Users/someone/.cargo/bin/trusty-console</string>
    <string>serve</string>
    <string>--tailscale</string>
    <string>--http</string>
    <string>127.0.0.1:7788</string>
  </array>
</dict>
</plist>
";

    /// REGRESSION (#12849): a reinstall over a hand-edited plist keeps its
    /// serve arguments, and a rendered plist round-trips through the reader.
    /// Test: this is the test.
    #[test]
    fn preserved_serve_args_keep_a_hand_edit_12849() {
        let kept = preserved_serve_args(Some(HAND_EDITED)).expect("readable");
        assert_eq!(kept, ["serve", "--tailscale", "--http", "127.0.0.1:7788"]);

        let cfg = trusty_common::launchd::LaunchdConfig {
            label: LAUNCHD_LABEL.to_string(),
            exe_path: std::path::PathBuf::from("/usr/local/bin/trusty-console"),
            args: vec![
                "serve".into(),
                "--http".into(),
                "127.0.0.1:7788&x<y>".into(),
            ],
            log_dir: std::path::PathBuf::from("/tmp/trusty-console-logs"),
            keep_alive: LAUNCHD_KEEP_ALIVE,
            throttle_interval: 10,
            env_vars: Vec::new(),
            fd_limit: None,
            working_directory: None,
        };
        let xml = cfg.render_plist().expect("render");
        assert_eq!(
            preserved_serve_args(Some(&xml)).expect("readable"),
            cfg.args
        );
    }

    /// #12849: no plist, or one without `serve`, gets the default arguments.
    /// Test: this is the test.
    #[test]
    fn preserved_serve_args_default_without_a_plist_12849() {
        assert_eq!(preserved_serve_args(None).expect("default"), serve_args());
        let wrapper = HAND_EDITED.replace("<string>serve</string>", "<string>run</string>");
        assert_eq!(
            preserved_serve_args(Some(&wrapper)).expect("readable"),
            serve_args()
        );
    }

    /// #12849: a plist whose arguments cannot be read is refused, never
    /// overwritten with the default.
    /// Test: this is the test.
    #[test]
    fn preserved_serve_args_refuse_an_unreadable_plist_12849() {
        let no_key = HAND_EDITED.replace("ProgramArguments", "Program");
        let err = preserved_serve_args(Some(&no_key)).expect_err("unreadable");
        assert!(err.to_string().contains("service uninstall"), "{err}");
    }

    /// Cross-crate port-uniqueness contract (#2566, extended by #2573).
    ///
    /// Why: trusty-review's original `DEFAULT_PORT` (7880) silently collided
    /// with trusty-mpm's then-live `DEFAULT_DAEMON_ADDR` (removed by #6288
    /// S3a), crash-looping a launchd agent on install. This mirrors that fix's guard for the console's own
    /// default (`crate::DEFAULT_PORT`), pointer-commented to each sibling's
    /// real source constant, so a future edit here that reintroduces a
    /// collision fails this test instead of shipping a crash-loop. #2573
    /// extended this table to cover trusty-embedderd's `--http` mode default
    /// too; #6289 removed that row again when ADR-0032 retired the listener,
    /// and #6637 removed trusty-code's for the same reason.
    /// What: asserts `crate::DEFAULT_PORT` is absent from the known-sibling
    /// ports list.
    /// Test: this is the test.
    #[test]
    fn default_port_does_not_collide_with_known_siblings() {
        // (binary, port, source-of-truth pointer)
        //
        // #6277 / #6287 / #6286 / #9214: trusty-review, trusty-analyze,
        // trusty-memory and trusty-search have NO ROW. None binds a TCP port
        // any more — all four serve a Unix socket (ADR-0032), so 7891, 7879,
        // 7070 and 7878 are not reserved by anything and listing them would
        // forbid a future daemon a free port.
        let known_siblings: &[(&str, u16, &str)] = &[
            // #6288 S3a: the daemon binds no TCP port and
            // `DEFAULT_DAEMON_ADDR` is gone. The row stays as collision
            // history (#2566): pre-S3a launchd plists still pass
            // `--addr 127.0.0.1:7880`, so the console must not take 7880.
            (
                "trusty-mpm",
                7880,
                "retired trusty-mpm daemon port (#2566, #6288 S3a; docs/architecture/port-assignments.md)",
            ),
            // #6289: no trusty-embedderd row. Its `--http` mode is retired
            // (ADR-0032); it serves stdio and a Unix socket only, so 7890 is
            // free and a guard naming it would refuse a value nothing holds.
            // #11632: trusty-agents has NO ROW. Its HTTP API (`--port`,
            // default 8080, #3331) was cut; it binds no TCP port.
            // #6288: trusty-mpm's supervisor has NO ROW. It stopped binding
            // 7881 for a `/metrics` + `/health` listener nothing read and
            // publishes to `~/.trusty-mpm/supervisor-metrics.json` instead, so
            // 7881 is not reserved by anything and listing it would forbid a
            // future daemon a free port. #3364 is why the row existed.
            //
            // #6637: trusty-code has NO ROW. `tcode serve` binds no TCP port
            // and `DEFAULT_HTTP_PORT` is gone. trusty-code-gui's webview
            // bridge binds `127.0.0.1:0`, an ephemeral port, so there is no
            // fixed port to reserve (#10166 tracks that listener).
        ];
        for (binary, port, source) in known_siblings {
            assert_ne!(
                crate::DEFAULT_PORT,
                *port,
                "trusty-console DEFAULT_PORT {} collides with {binary}'s {port} ({source})",
                crate::DEFAULT_PORT
            );
        }
    }
}
