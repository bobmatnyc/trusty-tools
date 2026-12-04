//! `trusty-secrets serve`: the on-demand `secrets.*` socket (S2, #9065).
//!
//! Why: owner rulings 24, 28 and 31 — a client spawns this binary on first
//! call, it serves until 60 s pass with no answered request, then removes its
//! socket and exits. No launchd job runs it.
//! What: parses `serve [--socket P] [--index-dir P] [--machine-config P]
//! [--audit-log P] [--idle-timeout-secs N] [--cache-max-age-secs N]` (env:
//! `TRUSTY_SECRETS_SOCKET`, `TRUSTY_SECRETS_INDEX_DIR` off the default
//! socket only (#7524), `TRUSTY_SECRETS_IDLE_TIMEOUT_SECS`,
//! `TRUSTY_SECRETS_CACHE_MAX_AGE_SECS` to shorten only (#7520); the audit
//! log has no environment override), serves
//! with the real backends, and exits 0 on idle or SIGTERM/SIGINT, within
//! `EXIT_GRACE` of either however many backend calls are stuck (#9572). A refused
//! bind — a live instance already serving — exits 1 without touching it.
//! #7520 S2: it first sets `RLIMIT_CORE` to 0, soft and hard, and exits 1
//! when it cannot.
//! The git redirect variables are removed from its environment at start.
//! #7519: on a `cli-backends` build, so is every `OP_*` variable but an
//! `op signin` session; the service-account token is kept for the 1Password
//! backend's overlay. `PATH` is read once at start for doctor's tool
//! detection only; the 1Password backend never searches it (#7524 P2-M2).
//! #7519 P4: `secrets.doctor` reports whether the token was present, never
//! the token.
//! #12479: `acl-check` runs the read-only stored-ACL check and exits.
//! Test: `tests/on_demand_server.rs`.

use std::process::ExitCode;

/// trusty-common's UDS stack is Unix-only.
#[cfg(not(unix))]
fn main() -> ExitCode {
    eprintln!("trusty-secrets: the secrets socket needs a Unix platform");
    ExitCode::FAILURE
}

#[cfg(unix)]
fn main() -> ExitCode {
    // #7520 S2 (ruling Dd8): no core file, set before the first secret (the
    // 1Password token below) is read. Fail closed: DOC-74 names no fallback.
    if let Err(e) = trusty_secrets::server::disable_core_dumps() {
        eprintln!("trusty-secrets: cannot disable core dumps: {e}");
        return ExitCode::FAILURE;
    }
    // #9065: a detached server keeps its first spawner's environment for its
    // whole life. Drop the git redirect variables before any thread exists;
    // every git call also scrubs them itself.
    for var in trusty_secrets::store::git_redirect_vars(std::env::vars_os().map(|(k, _)| k)) {
        // SAFETY: no other thread exists yet — the runtime starts below.
        unsafe { std::env::remove_var(var) };
    }
    // #11464: the ssh forced-command front relays to the GUI-session server
    // and never serves or spawns one.
    if std::env::args_os().nth(1).as_deref()
        == Some(trusty_secrets::server::GATE_SUBCOMMAND.as_ref())
    {
        return remote_gate();
    }
    // #12479: the read-only stored-ACL check; serves nothing, spawns nothing.
    if std::env::args_os().nth(1).as_deref() == Some("acl-check".as_ref()) {
        return acl_check();
    }
    let onepassword_token = take_onepassword_env();
    // #7524 P2-M2: doctor's tool detection only; never the 1Password `op`.
    let search_path = std::env::var_os("PATH");
    // #9793: the one read of the sandbox variables; the library never reads them.
    let sandbox = trusty_secrets::server::SandboxEnv::new(
        std::env::var_os(trusty_common::credentials::SANDBOX_ENV_VAR),
        std::env::var_os(trusty_common::DATA_DIR_OVERRIDE_ENV),
        std::env::var_os("HOME"),
    );
    match tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
    {
        // #9572: the runtime's shutdown is the crate's, so a test drives it.
        Ok(runtime) => trusty_secrets::server::run_to_exit(
            runtime,
            run(onepassword_token, search_path, sandbox),
        ),
        Err(e) => {
            eprintln!("trusty-secrets: cannot start the runtime: {e}");
            ExitCode::FAILURE
        }
    }
}

/// Run `remote-gate` on a single-threaded runtime (#11464).
///
/// What: the exit status is the gate's; a runtime that will not start is
/// [`trusty_secrets::server::EXIT_UNAVAILABLE`], with no value read.
#[cfg(unix)]
fn remote_gate() -> ExitCode {
    use trusty_secrets::server::{EXIT_UNAVAILABLE, run_remote_gate_from_args};
    match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => {
            let status = runtime.block_on(run_remote_gate_from_args(std::env::args_os().skip(1)));
            // The frame reader may still block on stdin; do not join it.
            runtime.shutdown_background();
            ExitCode::from(status)
        }
        Err(_) => ExitCode::from(EXIT_UNAVAILABLE),
    }
}

/// `trusty-secrets acl-check [--binary P] [--keychain P]` (#12479 AC1, AC3).
///
/// What: prints the [`trusty_secrets::store::acl_check::AclReport`] as one
/// JSON line; a non-zero `not_matching` count also prints the fix command on
/// stderr. The binary defaults to this executable, the keychain to the
/// default one. Exit 0 with a report (even "could not check"), 2 on bad
/// arguments. Read-only. #12479 (ruling Dpe): compares paths, not
/// code-signing identity.
#[cfg(unix)]
fn acl_check() -> ExitCode {
    use std::path::PathBuf;
    use trusty_secrets::store::acl_check::{FIX_COMMAND, check_stored_acls};
    let mut binary: Option<PathBuf> = None;
    let mut keychain: Option<PathBuf> = None;
    let mut args = std::env::args_os().skip(2);
    while let Some(flag) = args.next() {
        let slot = match flag.to_str() {
            Some("--binary") => &mut binary,
            Some("--keychain") => &mut keychain,
            _ => {
                eprintln!("trusty-secrets acl-check: unknown argument {flag:?}");
                return ExitCode::from(2);
            }
        };
        let Some(value) = args.next() else {
            eprintln!("trusty-secrets acl-check: {flag:?} needs a path");
            return ExitCode::from(2);
        };
        *slot = Some(PathBuf::from(value));
    }
    let binary = match binary.map_or_else(std::env::current_exe, Ok) {
        Ok(binary) => binary,
        Err(e) => {
            eprintln!("trusty-secrets acl-check: cannot name this executable: {e}");
            return ExitCode::from(2);
        }
    };
    let report = check_stored_acls(&binary, keychain.as_deref());
    match serde_json::to_string(&report) {
        Ok(line) => println!("{line}"),
        Err(e) => {
            eprintln!("trusty-secrets acl-check: cannot encode the report: {e}");
            return ExitCode::FAILURE;
        }
    }
    if report.counts.not_matching > 0 {
        eprintln!(
            "{} trusty-secrets Keychain item(s) do not name {}; run `{FIX_COMMAND}`",
            report.counts.not_matching,
            binary.display()
        );
    }
    ExitCode::SUCCESS
}

/// Take the 1Password token out of this process's environment, and drop
/// every other inherited `OP_*` variable but an `op signin` session.
///
/// Why: #7519 A4/A10 — the token reaches `op` only through the runner's
/// overlay, and a caller's `OP_ACCOUNT`, `OP_CONFIG_DIR` or
/// `OP_CONNECT_HOST` must not steer `op`; only the machine config may.
/// What: must run before any thread exists, like the git scrub above.
#[cfg(all(unix, feature = "cli-backends"))]
fn take_onepassword_env() -> Option<trusty_secrets::api::SecretValue> {
    use trusty_secrets::store::onepassword::{inherited_op_vars, token_from};
    let token = token_from(|name| std::env::var(name).ok());
    for var in inherited_op_vars(std::env::vars_os().map(|(k, _)| k)) {
        // SAFETY: no other thread exists yet — the runtime starts after this.
        unsafe { std::env::remove_var(var) };
    }
    token
}

/// No 1Password backend in this build, so nothing to take.
#[cfg(all(unix, not(feature = "cli-backends")))]
fn take_onepassword_env() -> Option<trusty_secrets::api::SecretValue> {
    None
}

/// Parse the command line and serve until idle or a signal.
#[cfg(unix)]
async fn run(
    onepassword_token: Option<trusty_secrets::api::SecretValue>,
    search_path: Option<std::ffi::OsString>,
    sandbox: trusty_secrets::server::SandboxEnv,
) -> ExitCode {
    use trusty_secrets::server::{ServerSettings, StartEnv, backends_for, serve_with};

    let settings = match ServerSettings::from_args(std::env::args_os().skip(1), |name| {
        std::env::var(name).ok()
    }) {
        Ok(settings) => settings,
        Err(e) => {
            eprintln!("trusty-secrets: {e}");
            return ExitCode::from(2);
        }
    };
    let socket = settings.socket.clone();
    let idle = settings.idle_timeout;
    // #11215: start and exit lines carry a UTC timestamp.
    eprintln!(
        "{} trusty-secrets: serving on {} (exits after {}s idle)",
        now(),
        socket.display(),
        idle.as_secs()
    );
    // #7519 P4: presence only; the token itself goes to the factory below.
    let start = StartEnv::default()
        .with_onepassword_token(onepassword_token.is_some())
        .with_search_path(search_path)
        .with_sandbox(sandbox.clone());
    // #7519: CLI backends read the account's own machine config (ruling
    // 74) and the template directory these settings name, and take the
    // token captured at start. #7524 P2-M2: no `PATH`. #9793: the same
    // sandbox variables the server gets in `start`.
    let backends = backends_for(&settings, &sandbox, onepassword_token);
    match serve_with(settings, backends, start, trusty_common::shutdown_signal()).await {
        Ok(exit) => {
            eprintln!("{} trusty-secrets: {exit:?}; exiting", now());
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("{} trusty-secrets: {e}; exiting", now());
            ExitCode::FAILURE
        }
    }
}

/// The current time for a log line (#11215).
#[cfg(unix)]
fn now() -> String {
    trusty_secrets::server::log_stamp(std::time::SystemTime::now())
}
