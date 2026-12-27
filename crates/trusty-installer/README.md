# trusty-installer

The installer is the first step of a trusty setup. It sets up the harness
(`trusty-mpm` and the services it needs) and the Architect's files. It then
hands off to the Architect, which configures everything else. Run it once:

```bash
curl -sSf https://raw.githubusercontent.com/bobmatnyc/trusty-tools/main/install.sh | sh
```

After it places the binaries and the content update, `tctl install` runs
`tm install`, then `tm fleet init --no-launch`. It prints one line for each
command and never starts a session. A re-run reports that `tm fleet init`
changed nothing. When it finishes, it prints the next step: run `tm architect`.
The Architect configures the rest.

Under `--no-service` or `TCTL_NO_SERVICE_BOOTSTRAP`, as in CI, the installer
skips this setup. It prints the command to run later:

```bash
tm install && tm fleet init --no-launch
```

A fresh install runs `tm content update`, which reaches GitHub. Until it has run, the content checks in `tm doctor` fail. Offline, run `gh release download <content-vX.Y.Z tag> --repo bobmatnyc/trusty-tools` (the `.sha256` sidecar must sit beside the bundle), then `tm content install --from <dir>/<content-vX.Y.Z tag>.tar.gz`.

Beyond the first install, this crate is the install, upgrade, health,
lifecycle, configuration, and signing control plane for the Trusty tool stack.
The package installs two equivalent binaries: `trusty-installer` is the
canonical name and `tctl` is the transitional alias. The commands below are
the direct route, for reference. Ask the Architect to run them for you.

The current implementation manages the application set declared in
[`src/commands/stable_set.rs`](src/commands/stable_set.rs): trusty-search,
trusty-memory, trusty-analyze, trusty-review, tga, trusty-console,
trusty-architect, trusty-summarizer, and trusty-mpm. It also installs and
updates itself. Required/optional status, daemon strategy, binary bundles, and
dependency expansion are code-owned rather than copied into this README.

## Prerequisites and network

- `claude`, `git` and `tmux`, which the installer checks; and `rtk`, which `tm compress` uses (`brew install rtk` on macOS; on Linux see https://github.com/rtk-ai/rtk, and do not run `rtk init`).
- `cargo` and, for `trusty-mpm`, `uv` on `PATH`: `tctl install --help` states that the install requires them.
- Network access. The install downloads from GitHub Releases and falls back to `cargo install`. When a build is already installed and the crates.io version lookup fails, `tctl install` refuses to replace it and changes nothing.

## Installation

The bootstrap script installs the latest supported release to `~/.cargo/bin`
(or `$CARGO_HOME/bin`) and then runs `trusty-installer install`:

```bash
curl -sSf https://raw.githubusercontent.com/bobmatnyc/trusty-tools/main/install.sh | sh
```

For a source build:

```bash
cargo install --git https://github.com/bobmatnyc/trusty-tools trusty-installer --locked
```

Verify either binary name:

```bash
tctl version
trusty-installer version --json
```

## Common operations

```bash
tctl up
tctl install
tctl install trusty-search --dry-run
tctl status
tctl doctor --self-check trusty-search
tctl stack health
tctl stack doctor
tctl updates
tctl upgrade --check
tctl ensure --wait
tctl restart trusty-search
tctl uninstall trusty-review --dry-run
```

`install` takes `--dry-run`, `--no-service` and `--no-verify` (plus `--force`); `tctl` has no `--no-launch`, which belongs to `tm fleet init`. `tctl status` prints one row per stable-set member (11 today), and is authoritative for the rows. `doctor --self-check <member>` runs the DOC-1 conformance check on one member.

`up` boots the core stack in dependency order and can include trusty-mpm.
`install` and `upgrade` select named members or the full stable set, expand
required dependencies, verify downloaded artifacts, and run a post-operation
health tail. `ensure` patches project MCP configuration and establishes the
project's search and memory resources.
Outside a project folder, `install` and `ensure`
skip the `.mcp.json` patch and the search-index and memory-palace stages, name
them in the output, and exit 0. They write no `.mcp.json` or `.mcp.json.bak`
there. Run `tctl ensure` inside a project to finish them.
When the folder cannot be examined, both also leave `.mcp.json` alone, report
the `mcp-json` stage as failed with the reason, and exit 2.

`ensure` reaches trusty-search over its Unix socket only and reads no stale
`http_addr` file. It writes the trusty-mpm `.mcp.json` entry as `tm serve
--stdio`; an existing `trusty-mpm` entry keeps working and is rewritten on the
next `tctl ensure`. `install` and `upgrade` run `tm content update` after every
member finishes whenever trusty-mpm was installed or upgraded, and a failure
there exits non-zero with `tm content update` as the remedy.

`uninstall trusty-review` removes the one member tctl installs only on request; it keeps
its data, logs and credentials (`--dry-run` lists every step).

Other supported surfaces include `start`, `stop`, `config`, `config keys`,
`port`, `doctor`, `ui`, `self-update`, and macOS `sign`. Run `tctl <command>
--help` for the authoritative flags. tctl does not forward member commands:
`tctl <member> <verb>` exits 2 and names the command to run instead, such as
`<member> doctor` or `tctl doctor --self-check <member>`. `tctl version`
reports the stack release, `STACK_VERSION` in `src/commands/stable_set.rs`.

## Configuration and output

Global options include `--json`, `--yes`, `--timeout`, `--manifest`,
`--scope`, and `--verbose`. Machine-readable mode writes data to stdout;
diagnostics stay on stderr.

On first use, the installer can migrate the former
`~/.trusty-tools/trusty-controller/` directory to
`~/.trusty-tools/trusty-installer/`. The migration is idempotent and
non-destructive.

The behavior contract is [SPEC-INSTALLER-01](../../docs/specs/SPEC-INSTALLER-01.md).

## Development

```bash
cargo check -p trusty-installer
cargo test -p trusty-installer --no-fail-fast
cargo clippy -p trusty-installer --all-targets --all-features -- -D warnings
cargo run -p trusty-installer --bin tctl -- --help
```

Licensed under the [MIT License](../../LICENSE).
