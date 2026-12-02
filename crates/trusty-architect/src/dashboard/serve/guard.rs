//! The DNS-rebinding and CSRF guard: `host_allowed`, `origin_allowed` and
//! the tailnet origins `/config.json` carries.
//!
//! Why: the server binds loopback only, but a browser can still be pointed
//! at it from another site; every request must name an allowed Host, and a
//! write that carries an Origin must name an allowed one.
//! What: local names need `:<port>`; a tailnet guard name also passes bare
//! or with `:443`. Writes accept `http://<local>:<port>` or
//! `https://<name>[:<port>|:443]`.
//! Test: `guard-*` cases in `tests/dashboard_serve_parity.rs`.

/// The loopback names the guard admits.
pub const LOCAL_NAMES: [&str; 2] = ["127.0.0.1", "localhost"];

/// The live dashboard's port; `/config.json`'s tailnet link always names it.
pub const DEFAULT_PORT: u16 = 7890;

/// `host_allowed(host, port, names)`.
pub fn host_allowed(host: &str, port: u16, names: &[String]) -> bool {
    if LOCAL_NAMES.iter().any(|h| host == format!("{h}:{port}")) {
        return true;
    }
    names
        .iter()
        .any(|n| host == n || host == format!("{n}:{port}") || host == format!("{n}:443"))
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
