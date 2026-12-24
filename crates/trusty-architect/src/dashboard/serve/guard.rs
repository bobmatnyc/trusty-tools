//! The CSRF guard: `origin_allowed` and the tailnet origins `/config.json`
//! carries.
//!
//! Why: a browser can be pointed at the dashboard from another site; every
//! write must carry an Origin that names an allowed one (#14001). The route table does not
//! run the Python `host_allowed` DNS-rebinding check on every request: no
//! socket is bound here, and the console's listener guard checks `Host`
//! (#12302). The write guard (`live_views::csrf`) does run it (#12717 PR3b).
//! What: writes accept `http://<local>:<port>` or
//! `https://<name>[:<port>|:443]`, `port` being [`super::ServeOptions::port`];
//! [`host_allowed`] accepts `<local>:<port>` or `<name>[:<port>|:443]`.
//! Test: `guard-origin-*` cases in `tests/dashboard_serve_parity.rs`,
//! `refusal_matches_the_python_order` (`live_views/csrf_tests.rs`).

/// The loopback names an allowed write `Origin` may carry.
pub const LOCAL_NAMES: [&str; 2] = ["127.0.0.1", "localhost"];

/// The live dashboard's port; `/config.json`'s tailnet link always names it.
pub const DEFAULT_PORT: u16 = 7890;

/// `host_allowed(host, port, names)`: local names need `:port`; tailnet
/// names also pass bare or with `:443`.
// #12717: PR3b, the write guard's Host check.
pub fn host_allowed(host: &str, port: u16, names: &[String]) -> bool {
    if LOCAL_NAMES.iter().any(|h| host == format!("{h}:{port}")) {
        return true;
    }
    names
        .iter()
        .any(|n| host == n.as_str() || host == format!("{n}:{port}") || host == format!("{n}:443"))
}

/// `origin_allowed(origin, port, names)`.
pub fn origin_allowed(origin: &str, port: u16, names: &[String]) -> bool {
    if LOCAL_NAMES
        .iter()
        .any(|h| origin == format!("http://{h}:{port}"))
    {
        return true;
    }
    names.iter().any(|n| {
        origin == format!("https://{n}")
            || origin == format!("https://{n}:{port}")
            || origin == format!("https://{n}:443")
    })
}

/// `tailnet_origin(names)`: `https://<smallest name>:7890/`, or `""`.
pub fn tailnet_origin(names: &[String]) -> String {
    names
        .iter()
        .min()
        .map_or_else(String::new, |n| format!("https://{n}:{DEFAULT_PORT}/"))
}

/// `console_origin(names)`: `https://<smallest name>/`, or `""`.
pub fn console_origin(names: &[String]) -> String {
    names
        .iter()
        .min()
        .map_or_else(String::new, |n| format!("https://{n}/"))
}

/// `allowed_names(extra, lookup)`: the `--allow-host` values plus the looked-up
/// MagicDNS name, stripped of a trailing dot and lower-cased, sorted.
pub fn allowed_names(extra: &[String], found: Option<&str>) -> Vec<String> {
    let norm = |n: &str| n.trim().trim_end_matches('.').to_lowercase();
    let mut names: Vec<String> = extra
        .iter()
        .filter(|n| !n.trim().is_empty())
        .map(|n| norm(n))
        .collect();
    if let Some(f) = found.filter(|f| !f.is_empty()) {
        names.push(f.to_owned());
    }
    names.sort();
    names.dedup();
    names
}
