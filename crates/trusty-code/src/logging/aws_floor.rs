//! Keep AWS SDK tracing targets at `warn` or quieter (#12726).
//!
//! Why: with `RUST_LOG=info`, `aws_config::profile::credentials` logs the AWS
//! access key ID (AKIA/ASIA…) at INFO, and the SigV4 signer and smithy
//! runtime log request detail carrying the same identifier at DEBUG. A
//! verbose `RUST_LOG` set to debug tcode itself must not copy that into the
//! stderr or file log.
//! What: [`filter_for_spec`] builds tcode's `EnvFilter` from a `RUST_LOG`
//! value and adds a `<target>=<level>` directive for each
//! [`AWS_QUIET_TARGETS`] entry, where the level is the quieter of `warn` and
//! the level the spec would otherwise give that target, so the floor never
//! turns on output the spec left off.
//!
//! Override choice: a `RUST_LOG` directive naming one of these targets
//! exactly (`aws_config=debug`), or naming a deeper target under it
//! (`aws_config::profile=info`), wins. That is an operator asking for the SDK's
//! own diagnostics on purpose; a broad `info` or `debug` is not. When such a
//! directive sets a floored target more verbose than `warn`, [`filter_for_spec`]
//! writes one warning to stderr with `eprintln!` (tracing is not installed
//! yet) naming the target(s), so the override is never silent. The warning
//! names targets only, never credential text.
//! Test: `info_filter_suppresses_aws_config_info_and_key_id`,
//! `debug_filter_keeps_every_aws_target_at_warn`,
//! `floor_never_raises_a_quieter_spec`, `explicit_target_directive_lowers_the_floor`,
//! `spec_table_floor_and_override_warning`.

use std::str::FromStr as _;

use tracing_subscriber::EnvFilter;
use tracing_subscriber::filter::{Directive, LevelFilter};

/// AWS SDK target prefixes held at `warn` or quieter. `EnvFilter` matches a
/// directive target as a string prefix, so `aws_sdk` covers every
/// `aws_sdk_*` crate and `aws_smithy` every `aws_smithy_*` crate.
pub(crate) const AWS_QUIET_TARGETS: &[&str] = &[
    "aws_config",
    "aws_credential_types",
    "aws_runtime",
    "aws_sigv4",
    "aws_sdk",
    "aws_smithy",
];

/// Build tcode's tracing filter from a `RUST_LOG` value (`None` when unset).
///
/// Why: one builder for every entry point, so `serve`, `run-task` and every
/// other subcommand get the same AWS floor.
/// What: parses `spec`, falling back to [`super::DEFAULT_LOG_LEVEL`] when it
/// is absent or malformed, then adds the AWS floor directives (module doc).
/// Test: `info_filter_suppresses_aws_config_info_and_key_id`.
pub(crate) fn filter_for_spec(spec: Option<&str>) -> EnvFilter {
    let (filter, warning) = build_filter(spec);
    if let Some(warning) = warning {
        // #12726: an operator override of the AWS floor must be visible.
        eprintln!("{warning}");
    }
    filter
}

/// [`filter_for_spec`] without the side effect: the filter plus the override
/// warning, if any operator directive lowers a floored target below `warn`.
/// Test: `spec_table_floor_and_override_warning`.
pub(crate) fn build_filter(spec: Option<&str>) -> (EnvFilter, Option<String>) {
    let parsed = spec.and_then(|s| EnvFilter::try_new(s).ok().map(|f| (f, s)));
    let (mut filter, effective_spec) = parsed.unwrap_or_else(|| {
        (
            EnvFilter::new(super::DEFAULT_LOG_LEVEL),
            super::DEFAULT_LOG_LEVEL,
        )
    });
    let mut overridden = Vec::new();
    for target in AWS_QUIET_TARGETS {
        let level = match floor_level(effective_spec, target) {
            Floor::Pin(level) => level,
            Floor::Explicit(level) => {
                if level > LevelFilter::WARN {
                    overridden.push(*target);
                }
                continue;
            }
        };
        match Directive::from_str(&format!("{target}={level}")) {
            Ok(directive) => filter = filter.add_directive(directive),
            Err(e) => {
                // #12726: the directive text is built from constants, so a parse failure is a bug.
                debug_assert!(false, "invalid AWS log floor directive for {target}: {e}");
                eprintln!("tcode: invalid AWS log floor directive for {target}: {e}");
            }
        }
    }
    let warning = (!overridden.is_empty()).then(|| {
        format!(
            "tcode: warning: RUST_LOG sets AWS SDK target(s) {} below warn; \
             their log output can include AWS access key IDs",
            overridden.join(", ")
        )
    });
    (filter, warning)
}

/// What [`floor_level`] decided for one floored target.
#[derive(Debug, PartialEq, Eq)]
enum Floor {
    /// Add a `<target>=<level>` directive at this level.
    Pin(LevelFilter),
    /// The spec names the target (or a module under it); its most verbose
    /// level there stands.
    Explicit(LevelFilter),
}

/// The level to pin `target` at, or [`Floor::Explicit`] when the spec names it.
///
/// What: finds the most specific plain directive (no span or field filter)
/// whose target is a prefix of `target`, else the bare default level, else
/// `off` (an `EnvFilter` with no matching directive disables the event), and
/// returns the quieter of that and `warn`. A directive whose target equals
/// `target` or sits under it makes the result [`Floor::Explicit`]: the
/// operator's choice stands.
fn floor_level(spec: &str, target: &str) -> Floor {
    let mut default = LevelFilter::OFF;
    let mut best: Option<(usize, LevelFilter)> = None;
    let mut explicit: Option<LevelFilter> = None;
    for raw in spec.split(',').map(str::trim).filter(|d| !d.is_empty()) {
        if raw.contains('[') {
            continue;
        }
        let (dir_target, level) = match raw.split_once('=') {
            Some((t, l)) => match LevelFilter::from_str(l.trim()) {
                Ok(level) => (Some(t.trim()), level),
                Err(_) => continue,
            },
            None => match LevelFilter::from_str(raw) {
                Ok(level) => (None, level),
                Err(_) => (Some(raw), LevelFilter::TRACE),
            },
        };
        match dir_target {
            None => default = level,
            Some(t) if t == target || t.starts_with(&format!("{target}::")) => {
                explicit = Some(explicit.map_or(level, |prev| prev.max(level)));
            }
            Some(t) if target.starts_with(t) => {
                if best.is_none_or(|(len, _)| t.len() >= len) {
                    best = Some((t.len(), level));
                }
            }
            Some(_) => {}
        }
    }
    if let Some(level) = explicit {
        return Floor::Explicit(level);
    }
    let inherited = best.map_or(default, |(_, level)| level);
    Floor::Pin(inherited.min(LevelFilter::WARN))
}

#[cfg(test)]
#[path = "aws_floor_tests.rs"]
mod tests;
