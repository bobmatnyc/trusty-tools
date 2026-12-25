//! Host-glibc probing and glibc-aware asset selection for ONNX-Runtime crates.
//!
//! Why: `trusty-search`, `trusty-memory` and `trusty-summarizer` bundle ONNX
//! Runtime (`trusty-analyze` did too until #5067 removed its unused neural
//! embedder; #13712 added the other two). Their native
//! `x86_64-unknown-linux-gnu` release asset is built on the CI `ubuntu-latest`
//! runner and carries a high glibc floor (`GLIBC_2.39`), so it fails to even
//! execute on Debian 12, Ubuntu 22.04, RHEL 9, and Amazon Linux 2023 with
//! `GLIBC_2.39 not found` (issue #1992). The release pipeline (#2037) already
//! ships a portable `x86_64-linux-al2023` load-dynamic asset for exactly these
//! hosts, but the installer never selected it — so a low-glibc host silently
//! downloaded a binary that could not run. #2533 follow-up to PR #4822: the
//! `aarch64-unknown-linux-gnu` asset turns out to have the same 2.39 floor
//! (measured: exit 127 on AL2023 aarch64), so the same routing now applies on
//! arm64 via the new `aarch64-linux-al2023` asset.
//!
//! What: [`host_glibc_version`] probes the running host's glibc via
//! `ldd --version`. [`select_asset_suffix`] is a pure, hermetic decision:
//! given a crate, its host target triple, and the (mockable) host glibc, it
//! returns the release asset suffix to download plus whether that asset is a
//! load-dynamic ORT build (which requires `ORT_DYLIB_PATH` at runtime).
//! [`ort_dylib_instructions`] renders the actionable runtime-setup note.
//!
//! Test: `tests` covers `parse_glibc_version`, `select_asset_suffix` across the
//! ORT/non-ORT × low/high/unknown-glibc × x86_64/arm64 matrix, and the
//! instruction renderer. The live `host_glibc_version` probe is side-effecting
//! and covered by the integration flow.

use super::platform::{TARGET_LINUX_ARM64, TARGET_LINUX_X86_64};

/// Crates whose native `x86_64-unknown-linux-gnu` asset bundles ONNX Runtime and
/// therefore carries a high glibc floor.
///
/// Why: Only these crates ship a portable `x86_64-linux-al2023` fallback asset.
/// Most other crates' Linux assets are glibc-2.17-baseline zigbuilds (issue
/// #2037), but not all: #13712: trusty-memory and trusty-summarizer bundle ORT,
/// build natively on ubuntu-24.04 and need glibc 2.38/2.39 with no fallback
/// asset. `glibc_need` refuses such an asset on an older host before install.
///
/// Why (#13712): trusty-memory and trusty-summarizer bundle the same prebuilt
/// ORT archive, so their native Linux assets carry the 2.39 floor too and
/// failed on glibc 2.36. release.yml now builds their AL2023 load-dynamic
/// assets, so they route here exactly as trusty-search does.
///
/// Why (#5067): `trusty-analyze` was removed from this set. It bundled ONNX
/// Runtime only for a neural clustering embedder nobody selected; with that
/// embedder gone its default build links no ONNX Runtime, so its native Linux
/// asset is an ordinary zigbuild with no elevated glibc floor and the release
/// workflow no longer publishes an AL2023 variant for it. Routing a low-glibc
/// host to an asset that is not built would 404 the install.
///
/// What: The set of crate names that receive AL2023 asset selection.
///
/// Test: `tests::select_*` exercise the member and non-members, including
/// `select_analyze_is_no_longer_an_ort_crate` and
/// `select_memory_and_summarizer_route_like_search`.
// #13712: trusty-memory and trusty-summarizer added.
pub const ORT_CRATES: [&str; 3] = ["trusty-search", "trusty-memory", "trusty-summarizer"];

/// ORT crates whose native `aarch64-unknown-linux-gnu` asset is a load-dynamic
/// build.
///
/// Why (#13712): release.yml builds that asset with the load-dynamic feature
/// set only for crates whose block sets `AARCH64_GNU_LOAD_DYNAMIC="true"`;
/// trusty-memory and trusty-summarizer keep bundled ORT there. Flagging their
/// asset load-dynamic would print an `ORT_DYLIB_PATH` note the binary does not
/// need, and missing trusty-search's would leave a binary that fails to start.
/// What: the crate names whose arm64 gnu asset needs `ORT_DYLIB_PATH`.
/// Test: `tests::select_arm64_native_load_dynamic_is_per_crate`,
/// `summarizer_release_tests::release_yml_arm64_gnu_load_dynamic_matches_installer`.
pub(crate) const ARM64_GNU_LOAD_DYNAMIC_CRATES: [&str; 1] = ["trusty-search"];

/// Minimum glibc `(major, minor)` the native Linux ORT assets require.
///
/// Why: The native assets are built on GitHub's Ubuntu 24.04 runners — amd64 on
/// `ubuntu-latest`, arm64 on `ubuntu-24.04-arm` — both glibc 2.39; the bundled
/// static ONNX Runtime additionally needs glibc ≥ 2.38. The binding constraint
/// is the runner glibc, so 2.39 is the effective floor a host must meet to run
/// either native asset. #2533 follow-up: this floor was measured on arm64 too
/// (PR #4822 ran the arm64 gnu asset on `amazonlinux:2023`, glibc 2.34, and got
/// exit 127 on `libmvec.so.1`), so it is no longer x86_64-specific.
///
/// What: `(2, 39)` — hosts below this must use the AL2023 asset for their
/// architecture instead.
///
/// Test: `tests::select_prefers_al2023_below_floor` /
/// `tests::select_keeps_native_at_floor` /
/// `tests::select_arm64_prefers_al2023_below_floor`.
pub const NATIVE_LINUX_GLIBC_FLOOR: (u32, u32) = (2, 39);

/// Asset suffix for the portable amd64 AL2023 load-dynamic ORT build.
///
/// Why: Centralise the literal so the URL builders and the selection logic never
/// drift from the name the release workflow publishes.
///
/// What: `x86_64-linux-al2023` (matches `release.yml`'s `asset_suffix`).
///
/// Test: `tests::select_prefers_al2023_below_floor`.
pub const AL2023_ASSET_SUFFIX: &str = "x86_64-linux-al2023";

/// Asset suffix for the portable arm64 AL2023 load-dynamic ORT build.
///
/// Why: #2533 follow-up to PR #4822. Until that leg existed, a below-floor arm64
/// host (Graviton on Amazon Linux 2023 being the confirmed real one) had nowhere
/// to go: this selector handed it the native `aarch64-unknown-linux-gnu` asset,
/// which #4822 proved by execution cannot even load there. Producing the asset
/// in CI without teaching the selector its name would leave it downloaded by
/// nobody, so the two land together.
///
/// What: `aarch64-linux-al2023` (matches `release.yml`'s `asset_suffix`).
///
/// Test: `tests::select_arm64_prefers_al2023_below_floor`.
pub const AL2023_ARM64_ASSET_SUFFIX: &str = "aarch64-linux-al2023";

/// The chosen release asset for a crate on the running host.
///
/// Why: The caller needs both the asset suffix (to build the download URL) and
/// whether the asset is a load-dynamic ORT build so it can print the
/// `ORT_DYLIB_PATH` runtime-setup instructions after a successful install.
///
/// What: `suffix` is the `<crate>-<version>-<suffix>.tar.gz` infix; `load_dynamic`
/// is `true` when the asset dlopen()s `libonnxruntime.so` at startup.
///
/// Test: `tests::select_*`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AssetChoice {
    /// The asset suffix, e.g. `x86_64-linux-al2023` or `aarch64-apple-darwin`.
    pub suffix: String,
    /// `true` when the asset requires `ORT_DYLIB_PATH` at runtime.
    pub load_dynamic: bool,
}

/// Probe the running host's glibc version via `ldd --version`.
///
/// Why: Only the live host knows its glibc; we need it to decide whether the
/// native x86_64 ORT asset would even execute here.
///
/// What: Runs `ldd --version`, reads stdout, and delegates to the pure
/// [`parse_glibc_version`]. Returns `None` when `ldd` is absent or its output is
/// unparseable (e.g. musl hosts) — the caller then conservatively keeps the
/// native asset.
///
/// Test: Side-effecting; the parse half is covered by `tests::parse_*`.
pub fn host_glibc_version() -> Option<(u32, u32)> {
    let output = std::process::Command::new("ldd")
        .arg("--version")
        .output()
        .ok()?;
    // glibc's `ldd --version` prints to stdout; some libcs use stderr — try both.
    parse_glibc_version(&String::from_utf8_lossy(&output.stdout))
        .or_else(|| parse_glibc_version(&String::from_utf8_lossy(&output.stderr)))
}

/// Parse a `(major, minor)` glibc version from `ldd --version` output.
///
/// Why: The output format varies by distro — e.g. `ldd (Ubuntu GLIBC
/// 2.39-0ubuntu8.3) 2.39` or `ldd (GNU libc) 2.31` — so we scan for the trailing
/// bare `MAJOR.MINOR` token on the first line rather than a fixed column.
///
/// What: Takes the first line, finds the last whitespace-delimited token that
/// parses as `MAJOR.MINOR` (both non-negative integers), and returns it. Returns
/// `None` when no such token exists (non-glibc loaders like musl's).
///
/// Test: `tests::parse_ubuntu`, `tests::parse_gnu_libc`, `tests::parse_musl_none`.
pub(crate) fn parse_glibc_version(ldd_output: &str) -> Option<(u32, u32)> {
    let first_line = ldd_output.lines().next()?;
    // Scan tokens right-to-left: the bare `2.39` version is the last token on
    // glibc's banner line, after the parenthesised distro string.
    first_line
        .split_whitespace()
        .rev()
        .find_map(parse_major_minor)
}

/// Parse a single `MAJOR.MINOR` token into `(u32, u32)`.
///
/// Why: Extracted so the token scan in [`parse_glibc_version`] stays a one-liner
/// and the numeric parsing is unit-testable in isolation.
///
/// What: Splits on the first `.`; returns `Some` only when exactly two parts both
/// parse as `u32`. Trailing patch text (e.g. `2.39-0ubuntu8`) is rejected so the
/// scan falls through to the bare version token.
///
/// Test: Exercised via `tests::parse_*`.
fn parse_major_minor(token: &str) -> Option<(u32, u32)> {
    let (major, minor) = token.split_once('.')?;
    Some((major.parse().ok()?, minor.parse().ok()?))
}

/// Decide which release asset to download for `crate_name` on `target`.
///
/// Why: On a low-glibc x86_64 Linux host, the native ORT asset crashes with
/// `GLIBC_2.39 not found`; the portable AL2023 asset runs there instead.
/// trusty-search's arm64 Linux asset is a load-dynamic build (issue #2037), so
/// it needs the `ORT_DYLIB_PATH` note regardless of glibc (#13712: the other
/// ORT crates bundle ORT there). This function is pure — the
/// host glibc is injected — so the whole decision matrix is hermetically testable.
///
/// What: For an ORT crate (`ORT_CRATES`):
/// - on `x86_64-unknown-linux-gnu` with a probed glibc **below**
///   [`NATIVE_LINUX_GLIBC_FLOOR`], selects [`AL2023_ASSET_SUFFIX`]
///   (`load_dynamic = true`);
/// - on `aarch64-unknown-linux-gnu` with a probed glibc **below** the same
///   floor, selects [`AL2023_ARM64_ASSET_SUFFIX`] (#2533 follow-up);
/// - on `aarch64-unknown-linux-gnu` otherwise, keeps the arm64 suffix and flags
///   `load_dynamic` only for [`ARM64_GNU_LOAD_DYNAMIC_CRATES`];
/// - otherwise (macOS, or x86_64 with glibc ≥ floor, or unknown glibc) keeps the
///   native `target` suffix (`load_dynamic = false`).
///
/// For every non-ORT crate it always returns the native `target` suffix.
/// When the host glibc cannot be probed (`None`) on x86_64, it conservatively
/// keeps the native asset rather than forcing a load-dynamic path that needs
/// extra runtime setup.
///
/// Test: `tests::select_prefers_al2023_below_floor`,
/// `tests::select_keeps_native_at_floor`, `tests::select_unknown_glibc_keeps_native`,
/// `tests::select_arm64_ort_is_load_dynamic`,
/// `tests::select_arm64_prefers_al2023_below_floor`,
/// `tests::select_arm64_unknown_glibc_keeps_native`,
/// `tests::select_non_ort_never_switches`,
/// `tests::select_memory_and_summarizer_route_like_search`,
/// `tests::select_arm64_native_load_dynamic_is_per_crate`.
pub fn select_asset_suffix(
    crate_name: &str,
    target: &str,
    host_glibc: Option<(u32, u32)>,
) -> AssetChoice {
    let native = AssetChoice {
        suffix: target.to_owned(),
        load_dynamic: false,
    };

    if !ORT_CRATES.contains(&crate_name) {
        return native;
    }

    match target {
        TARGET_LINUX_X86_64 => match host_glibc {
            Some(glibc) if glibc < NATIVE_LINUX_GLIBC_FLOOR => AssetChoice {
                suffix: AL2023_ASSET_SUFFIX.to_owned(),
                load_dynamic: true,
            },
            _ => native,
        },
        // The arm64 AL2023 asset is a load-dynamic build. #13712: the native
        // arm64 asset is load-dynamic only for ARM64_GNU_LOAD_DYNAMIC_CRATES
        // (trusty-search, issue #2037); the others bundle ORT as on x86_64.
        //
        // #2533 follow-up to PR #4822: the native arm64 asset is built on
        // `ubuntu-24.04-arm` and carries that runner's glibc 2.39 floor plus an
        // OpenSSL 3 dependency. #4822 verified by running it that it exits 127
        // on `amazonlinux:2023` aarch64 — so a below-floor arm64 host must get
        // the AL2023 asset for its architecture, exactly as x86_64 does above.
        TARGET_LINUX_ARM64 => match host_glibc {
            Some(glibc) if glibc < NATIVE_LINUX_GLIBC_FLOOR => AssetChoice {
                suffix: AL2023_ARM64_ASSET_SUFFIX.to_owned(),
                load_dynamic: true,
            },
            _ => AssetChoice {
                suffix: TARGET_LINUX_ARM64.to_owned(),
                load_dynamic: ARM64_GNU_LOAD_DYNAMIC_CRATES.contains(&crate_name),
            },
        },
        _ => native,
    }
}

/// Render the actionable `ORT_DYLIB_PATH` runtime-setup note for a load-dynamic
/// ORT asset on `target`.
///
/// Why: The load-dynamic asset does not bundle `libonnxruntime.so`; the binary
/// dlopen()s it at startup and refuses to run without `ORT_DYLIB_PATH`.
/// Auto-downloading the ~200 MB ONNX Runtime and mutating the user's shell
/// profile is out of scope for a clean install step, so we hand the user the
/// exact commands instead of leaving a binary that silently fails to start.
///
/// What: Returns a multi-line string with the ONNX Runtime
/// `ORT_RUNTIME_VERSION` download URL and the `export ORT_DYLIB_PATH=…` line
/// for the host architecture (`aarch64` for arm64 targets, `x64` otherwise),
/// mirroring the `ORT-RUNTIME-NOTE.txt` the release workflow packages.
///
/// Test: `tests::instructions_mention_dylib_and_arch`,
/// `tests::ort_runtime_version_matches_al2023_build_workflow`.
pub fn ort_dylib_instructions(target: &str) -> String {
    let arch = if target.starts_with("aarch64") {
        "aarch64"
    } else {
        "x64"
    };
    // #8612: was a hardcoded 1.20.1, which ort rc.12 (api-24) refuses to load.
    let v = ORT_RUNTIME_VERSION;
    format!(
        "This portable ONNX-Runtime build loads libonnxruntime.so at runtime and \
         will not start until ORT_DYLIB_PATH is set. Install ONNX Runtime {v} (any \
         1.24.x works; older runtimes are refused) and export the path:\n  \
         curl -fsSL https://github.com/microsoft/onnxruntime/releases/download/v{v}/onnxruntime-linux-{arch}-{v}.tgz | tar xz -C /opt\n  \
         export ORT_DYLIB_PATH=/opt/onnxruntime-linux-{arch}-{v}/lib/libonnxruntime.so.{v}\n\
         (add the export line to your shell profile to persist it)."
    )
}

/// ONNX Runtime release the load-dynamic install note points at.
///
/// #8612: `ort` 2.0.0-rc.12 with `api-24` refuses any runtime below 1.24, so
/// the note named 1.20.1 sent users to a library that fails at startup. Keep
/// equal to `ORT_VERSION` in `.github/workflows/al2023-build.yml`, whose
/// runtime load check proves that version works.
const ORT_RUNTIME_VERSION: &str = "1.24.2";

#[cfg(test)]
mod tests {
    use super::*;

    /// Why: Ubuntu's banner embeds the version twice (`2.39-0ubuntu8.3` then a
    /// bare `2.39`); the bare trailing token is the authoritative version.
    /// What: Asserts the Ubuntu format parses to `(2, 39)`.
    /// Test: This is the test.
    #[test]
    fn parse_ubuntu() {
        let out = "ldd (Ubuntu GLIBC 2.39-0ubuntu8.3) 2.39\nCopyright (C) 2024 ...";
        assert_eq!(parse_glibc_version(out), Some((2, 39)));
    }

    /// Why: The plain GNU libc banner must parse too.
    /// What: Asserts `ldd (GNU libc) 2.31` → `(2, 31)`.
    /// Test: This is the test.
    #[test]
    fn parse_gnu_libc() {
        let out = "ldd (GNU libc) 2.31";
        assert_eq!(parse_glibc_version(out), Some((2, 31)));
    }

    /// Why: Debian 12 (glibc 2.36) is a primary #1992 target; it must parse below
    /// the floor.
    /// What: Asserts a Debian-style banner parses to `(2, 36)` and is `< floor`.
    /// Test: This is the test.
    #[test]
    fn parse_debian_below_floor() {
        let out = "ldd (Debian GLIBC 2.36-9+deb12u7) 2.36";
        let v = parse_glibc_version(out).expect("parses");
        assert_eq!(v, (2, 36));
        assert!(v < NATIVE_LINUX_GLIBC_FLOOR);
    }

    /// Why: A musl loader emits no `MAJOR.MINOR` glibc token; the probe must
    /// return `None` (→ caller keeps the native asset).
    /// What: Asserts musl-style output yields `None`.
    /// Test: This is the test.
    #[test]
    fn parse_musl_none() {
        let out = "musl libc (x86_64)\nVersion 1.2.4";
        // "1.2.4" is not MAJOR.MINOR (has a patch component) and there is no
        // bare MAJOR.MINOR token on the first line.
        assert_eq!(parse_glibc_version(out), None);
    }

    /// Why: Empty / garbage output must not panic and must return `None`.
    /// What: Asserts empty input yields `None`.
    /// Test: This is the test.
    #[test]
    fn parse_empty_none() {
        assert_eq!(parse_glibc_version(""), None);
    }

    /// Why: The core #1992 fix — an ORT crate on a below-floor x86_64 host must
    /// select the portable AL2023 asset, not the crashing native one.
    /// What: trusty-search on x86_64 Linux with glibc 2.35 → AL2023, load-dynamic.
    /// Test: This is the test.
    #[test]
    fn select_prefers_al2023_below_floor() {
        let choice = select_asset_suffix("trusty-search", TARGET_LINUX_X86_64, Some((2, 35)));
        assert_eq!(choice.suffix, AL2023_ASSET_SUFFIX);
        assert!(choice.load_dynamic);
    }

    /// Why: A host that meets the floor must keep the fast native static asset —
    /// no needless load-dynamic path.
    /// What: trusty-search on x86_64 Linux with glibc exactly 2.39 → native.
    /// Test: This is the test.
    #[test]
    fn select_keeps_native_at_floor() {
        let choice = select_asset_suffix("trusty-search", TARGET_LINUX_X86_64, Some((2, 39)));
        assert_eq!(choice.suffix, TARGET_LINUX_X86_64);
        assert!(!choice.load_dynamic);
    }

    /// Why: When glibc cannot be probed we must not gamble on load-dynamic setup;
    /// keeping native preserves prior behaviour.
    /// What: trusty-search on x86_64 Linux with `None` glibc → native.
    /// Test: This is the test.
    #[test]
    fn select_unknown_glibc_keeps_native() {
        let choice = select_asset_suffix("trusty-search", TARGET_LINUX_X86_64, None);
        assert_eq!(choice.suffix, TARGET_LINUX_X86_64);
        assert!(!choice.load_dynamic);
    }

    /// Why: The arm64 Linux ORT asset is load-dynamic regardless of glibc, so the
    /// ORT_DYLIB_PATH note must fire even when the suffix stays native.
    /// What: trusty-search on aarch64 Linux at the floor → native suffix,
    /// load_dynamic = true.
    /// Test: This is the test.
    #[test]
    fn select_arm64_ort_is_load_dynamic() {
        let choice = select_asset_suffix("trusty-search", TARGET_LINUX_ARM64, Some((2, 39)));
        assert_eq!(choice.suffix, TARGET_LINUX_ARM64);
        assert!(choice.load_dynamic);
    }

    /// Why: #2533 follow-up to PR #4822 — the native arm64 ORT asset carries a
    /// glibc 2.39 floor and was measured exiting 127 on AL2023 aarch64 (glibc
    /// 2.34). A below-floor arm64 host must therefore be routed to the arm64
    /// AL2023 asset, not handed a binary that cannot load.
    /// What: trusty-search on aarch64 Linux with glibc 2.34 → `aarch64-linux-al2023`.
    /// Test: This is the test.
    #[test]
    fn select_arm64_prefers_al2023_below_floor() {
        let choice = select_asset_suffix("trusty-search", TARGET_LINUX_ARM64, Some((2, 34)));
        assert_eq!(choice.suffix, AL2023_ARM64_ASSET_SUFFIX);
        assert!(choice.load_dynamic);
    }

    /// Why: An unprobeable glibc must not force the extra ORT_DYLIB_PATH setup of
    /// a different asset — same conservative rule the x86_64 branch follows.
    /// What: trusty-search on aarch64 Linux with `None` glibc → native suffix.
    /// Test: This is the test.
    #[test]
    fn select_arm64_unknown_glibc_keeps_native() {
        let choice = select_asset_suffix("trusty-search", TARGET_LINUX_ARM64, None);
        assert_eq!(choice.suffix, TARGET_LINUX_ARM64);
        assert!(choice.load_dynamic);
    }

    /// Read a workflow file under the repo's `.github/workflows/`.
    fn workflow(name: &str) -> String {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../.github/workflows")
            .join(name);
        std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
    }

    /// Why: The two AL2023 suffixes must never drift from what `release.yml`
    /// publishes; a typo here silently 404s every below-floor install.
    /// What: Reads `release.yml` and asserts its AL2023 matrix maps each Linux
    /// target triple to the suffix constant the selector downloads.
    /// Test: This is the test.
    #[test]
    fn al2023_suffixes_match_release_workflow() {
        let wf = workflow("release.yml");
        for (triple, suffix) in [
            (TARGET_LINUX_X86_64, AL2023_ASSET_SUFFIX),
            (TARGET_LINUX_ARM64, AL2023_ARM64_ASSET_SUFFIX),
        ] {
            let mapped = wf.lines().any(|l| {
                !l.trim_start().starts_with('#')
                    && l.contains(&format!("\"{triple}\":"))
                    && l.contains(&format!("\"{suffix}\""))
            });
            assert!(
                mapped,
                "release.yml maps no AL2023 leg for {triple} to asset suffix {suffix}"
            );
        }
    }

    /// Why: macOS ORT assets are static; no glibc routing applies there.
    /// What: trusty-search on macOS arm64 → native suffix, not load-dynamic.
    /// Test: This is the test.
    #[test]
    fn select_macos_ort_keeps_native() {
        let choice = select_asset_suffix("trusty-search", "aarch64-apple-darwin", Some((2, 30)));
        assert_eq!(choice.suffix, "aarch64-apple-darwin");
        assert!(!choice.load_dynamic);
    }

    /// Why (#5067): `trusty-analyze` stopped bundling ONNX Runtime when its
    /// unused neural embedder was removed, so the release workflow no longer
    /// publishes an AL2023 variant for it. A below-floor host that still got
    /// routed to `x86_64-linux-al2023` would 404 on an asset that is never
    /// built — worse than the native asset it was meant to replace.
    /// What: trusty-analyze on a below-floor x86_64 host → native suffix, no
    /// ORT_DYLIB_PATH note.
    /// Test: This is the test.
    #[test]
    fn select_analyze_is_no_longer_an_ort_crate() {
        assert!(!ORT_CRATES.contains(&"trusty-analyze"));
        let choice = select_asset_suffix("trusty-analyze", TARGET_LINUX_X86_64, Some((2, 35)));
        assert_eq!(choice.suffix, TARGET_LINUX_X86_64);
        assert!(!choice.load_dynamic);
    }

    /// Why: Non-ORT crates ship a glibc-2.17 baseline asset that runs everywhere;
    /// they must never be re-routed to AL2023.
    /// What: trusty-mpm on a below-floor x86_64 host → native suffix.
    /// Test: This is the test.
    #[test]
    fn select_non_ort_never_switches() {
        // #13712: was trusty-memory, which is an ORT crate now.
        let choice = select_asset_suffix("trusty-mpm", TARGET_LINUX_X86_64, Some((2, 28)));
        assert_eq!(choice.suffix, TARGET_LINUX_X86_64);
        assert!(!choice.load_dynamic);
    }

    /// Why (#13712): trusty-memory and trusty-summarizer failed on glibc 2.36
    /// because no low-glibc asset existed for them. Each must route exactly as
    /// trusty-search does below the floor: AL2023 on both architectures, and
    /// native at the floor on x86_64 (arm64 at the floor differs, see
    /// `select_arm64_native_load_dynamic_is_per_crate`).
    /// What: for both crates, glibc 2.36 and 2.34 hosts on x86_64 and arm64 get
    /// the AL2023 suffix with `load_dynamic`; a 2.39 x86_64 host keeps native.
    /// Test: This is the test.
    #[test]
    fn select_memory_and_summarizer_route_like_search() {
        for krate in ["trusty-memory", "trusty-summarizer"] {
            for (target, al2023) in [
                (TARGET_LINUX_X86_64, AL2023_ASSET_SUFFIX),
                (TARGET_LINUX_ARM64, AL2023_ARM64_ASSET_SUFFIX),
            ] {
                for glibc in [(2, 36), (2, 34)] {
                    let choice = select_asset_suffix(krate, target, Some(glibc));
                    assert_eq!(choice.suffix, al2023, "{krate} {target} {glibc:?}");
                    assert!(choice.load_dynamic, "{krate} {target} {glibc:?}");
                    assert_eq!(
                        choice,
                        select_asset_suffix("trusty-search", target, Some(glibc))
                    );
                }
            }
            let native = select_asset_suffix(krate, TARGET_LINUX_X86_64, Some((2, 39)));
            assert_eq!(native.suffix, TARGET_LINUX_X86_64, "{krate}");
            assert!(!native.load_dynamic, "{krate}");
        }
    }

    /// Why (#13712): the ORT_DYLIB_PATH note must fire exactly when the asset
    /// is load-dynamic. trusty-memory and trusty-summarizer ship a bundled-ORT
    /// arm64 gnu asset, so at or above the floor, or with glibc unknown, they
    /// get it with no note; below the floor they get the AL2023 asset with one.
    /// trusty-search's arm64 gnu asset stays load-dynamic.
    /// What: for both crates on both arches, glibc (2,38) → AL2023 suffix,
    /// load-dynamic; (2,39) and `None` → native suffix, not load-dynamic. For
    /// trusty-search the same cases keep their prior answers.
    /// Test: This is the test.
    #[test]
    fn select_arm64_native_load_dynamic_is_per_crate() {
        let cases = [
            (TARGET_LINUX_X86_64, AL2023_ASSET_SUFFIX),
            (TARGET_LINUX_ARM64, AL2023_ARM64_ASSET_SUFFIX),
        ];
        for krate in ["trusty-memory", "trusty-summarizer"] {
            for (target, al2023) in cases {
                let low = select_asset_suffix(krate, target, Some((2, 38)));
                assert_eq!(low.suffix, al2023, "{krate} {target} 2.38");
                assert!(low.load_dynamic, "{krate} {target} 2.38");
                for glibc in [Some((2, 39)), None] {
                    let c = select_asset_suffix(krate, target, glibc);
                    assert_eq!(c.suffix, target, "{krate} {target} {glibc:?}");
                    assert!(!c.load_dynamic, "{krate} {target} {glibc:?}");
                }
            }
        }
        for (target, al2023) in cases {
            let low = select_asset_suffix("trusty-search", target, Some((2, 38)));
            assert_eq!(low.suffix, al2023, "trusty-search {target}");
            assert!(low.load_dynamic, "trusty-search {target}");
            for glibc in [Some((2, 39)), None] {
                let c = select_asset_suffix("trusty-search", target, glibc);
                assert_eq!(c.suffix, target, "trusty-search {target} {glibc:?}");
                assert_eq!(
                    c.load_dynamic,
                    target == TARGET_LINUX_ARM64,
                    "trusty-search {target} {glibc:?}"
                );
            }
        }
    }

    /// Why (#13712): routing a crate to an AL2023 asset release.yml never builds
    /// 404s the install (the #5067 failure, reversed), and a wrong package
    /// qualifier on the feature fails the build.
    /// What: for each crate #13712 added to [`ORT_CRATES`], its release.yml
    /// block sets `AL2023_VARIANT="true"` and exactly its expected
    /// `AL2023_FEATURES` value.
    /// Test: This is the test.
    #[test]
    fn release_yml_builds_al2023_for_added_ort_crates() {
        use crate::download::summarizer_release_tests::ReleaseBlock;
        let yml = workflow("release.yml");
        // #13712: exact per crate; the summarizer build selects two packages.
        for (krate, features) in [
            ("trusty-memory", "load-dynamic"),
            // #13966: plus the worker's backends, off by default there.
            (
                "trusty-summarizer",
                "trusty-summarizer-convert/summarizer-backends,trusty-summarizer/load-dynamic",
            ),
        ] {
            assert!(ORT_CRATES.contains(&krate), "{krate}");
            let block = ReleaseBlock::of(&yml, krate);
            assert_eq!(block.value("AL2023_VARIANT"), "true", "{krate}");
            assert_eq!(block.value("AL2023_NO_DEFAULT"), "false", "{krate}");
            assert_eq!(block.value("AL2023_FEATURES"), features, "{krate}");
        }
    }

    /// Why (#13712): release.yml fails a standard Linux leg whose binary needs a
    /// glibc above `NATIVE_GLIBC_FLOOR`; if that floor drifts above the one the
    /// selector routes on, a host between the two gets a binary it cannot run.
    /// What: reads `NATIVE_GLIBC_FLOOR` from release.yml and asserts it equals
    /// [`NATIVE_LINUX_GLIBC_FLOOR`].
    /// Test: This is the test.
    #[test]
    fn release_workflow_native_glibc_floor_matches_selector() {
        let wf = workflow("release.yml");
        let floor = wf
            .lines()
            .find_map(|l| l.trim().strip_prefix("NATIVE_GLIBC_FLOOR="))
            .map(|v| v.trim_matches('"').to_owned())
            .expect("release.yml sets NATIVE_GLIBC_FLOOR");
        let (major, minor) = NATIVE_LINUX_GLIBC_FLOOR;
        assert_eq!(floor, format!("{major}.{minor}"));
    }

    /// Why: The runtime note must be actionable — it must name ORT_DYLIB_PATH and
    /// the correct arch download.
    /// What: Asserts the x64 note mentions `ORT_DYLIB_PATH` and `x64`, and the
    /// arm64 note mentions `aarch64`.
    /// Test: This is the test.
    #[test]
    fn instructions_mention_dylib_and_arch() {
        let x64 = ort_dylib_instructions(TARGET_LINUX_X86_64);
        assert!(x64.contains("ORT_DYLIB_PATH"));
        assert!(x64.contains("onnxruntime-linux-x64-1.24.2"));

        let arm = ort_dylib_instructions(TARGET_LINUX_ARM64);
        assert!(arm.contains("onnxruntime-linux-aarch64-1.24.2"));
    }

    /// Why (#8612): `ort` 2.0.0-rc.12 (`api-24`) refuses a runtime below 1.24;
    /// `al2023-build.yml`'s runtime load check is what proves a version works,
    /// so the note must point at that version and no other.
    /// What: Reads `ORT_VERSION` from `al2023-build.yml` and asserts it equals
    /// `ORT_RUNTIME_VERSION` and that each arch's note names it in both the
    /// download URL and the `libonnxruntime.so` path.
    /// Test: This is the test.
    #[test]
    fn ort_runtime_version_matches_al2023_build_workflow() {
        let wf = workflow("al2023-build.yml");
        let pinned = wf
            .lines()
            .find_map(|l| l.trim().strip_prefix("ORT_VERSION:"))
            .map(|v| v.trim().trim_matches('"').to_owned())
            .expect("al2023-build.yml sets ORT_VERSION");
        assert_eq!(ORT_RUNTIME_VERSION, pinned);
        for target in [TARGET_LINUX_X86_64, TARGET_LINUX_ARM64] {
            let note = ort_dylib_instructions(target);
            assert!(note.contains(&format!("/download/v{pinned}/")), "{note}");
            assert!(
                note.contains(&format!("libonnxruntime.so.{pinned}")),
                "{note}"
            );
        }
    }
}
