# trusty-cloud node image (#14140)

The trusty-cloud node is always this container. It runs `tcode` built from a
pinned trusty-tools SHA, and it starts nothing unless Landlock ABI 3 or newer
is available inside the container. It builds and runs on the node under rootless
Docker now, and later on an AWS m7i.2xlarge or EKS. No container runs on the
Mac.

| File | Role |
|---|---|
| `Dockerfile` | toolchain, build, rootfs and final stages; final stage is `FROM scratch` |
| `start.sh` | entrypoint `/opt/trusty-cloud/start.sh` |
| `landlock-check.c` | the Landlock ABI check, compiled in the build stage |
| `scan_image.py` | secret, toolchain and sudo scan of the build context and image |
| `gate.sh` | the node gate, steps (a) to (h) |

## What the final image holds

Only `tcode`, the content bundle, git, a POSIX sh (bash), coreutils, the
libraries tcode links, `/opt/trusty-cloud/{start.sh,landlock-check,BUILD_SHA}`
and the CA bundle. The rootfs is a `dnf --installroot` of named
`amazonlinux:2023` packages, so dnf, rpm tools and python3 stay out. No cargo,
rustc, gcc, cc, make, test runner, search index, sudo or ssh client; `gate.sh`
step (e) fails on any of the first five, sudo or ssh.

The node clones over https; any tunnel lives on the host. `git-core` in AL2023
hard-requires `openssh-clients`: the first node build installed it with
`install_weak_deps=False`, so it is not a weak dependency. The rootfs stage
removes `openssh-clients` and `openssh` with `rpm -e --nodeps` after the
install. It installs `libcurl-minimal`, because full `libcurl` links `libssh`.
The build then checks with `ldd` that `tcode` and `git-remote-https` resolve
every library. Builds and tests of edited trees run
outside this image, on the node, in a separate step.

- User `tc`, uid/gid 1000:1000 (`USER 1000:1000`), no sudo, home
  `/home/agent` (0700), workdir `/work`.
- Content: the ADR-0064 bundle is built from the SHA's `content/` tree by
  `scripts/package_content.sh` and installed where the resolver looks when
  there is no checkout: `$HOME/.trusty-mpm/content/content-lock.toml` plus
  `content-v<version>.tar.gz` (`default_cache_dir` in
  `crates/trusty-common/src/content/mod.rs`; tcode reaches it through
  `crates/trusty-code/src/assets/content.rs` `resolve_for_process`). No
  variable is set. A trusty-tools checkout mounted at `/work` would win over
  the bundle (the dev override); a target repo of any other project does not.
- SHA: `tcode --version` prints `<semver> (<short sha> <commit date>)`. The
  build context carries a real `.git` at the SHA so tcode's `build.rs` embeds
  it. The full SHA is also in the label `org.opencontainers.image.revision`
  and in `/opt/trusty-cloud/BUILD_SHA`.

## Build

`gate.sh` builds the image; run it on the node from a trusty-tools checkout that
holds the SHA:

```bash
bash scripts/trusty-cloud/container/gate.sh <40-hex sha>
```

The source comes in through the build context, as a depth-1 clone of the SHA
taken from the local checkout (`git fetch --depth 1 file://<checkout> <sha>`),
never the live working tree. So no untracked file (`./.env.local`, a stray key)
can enter the build, and the source fetch makes no network call. The context
is `src/` (the clone) and `node/` (`start.sh`, `landlock-check.c`). The build
by hand, after making that context in `$CTX`:

```bash
docker --context rootless build \
  --build-arg TRUSTY_SHA=<sha> --build-arg CARGO_JOBS=4 \
  -t trusty-cloud-node:<sha12> \
  -f scripts/trusty-cloud/container/Dockerfile "$CTX"
```

`CARGO_JOBS` defaults to 4. `RUST_TOOLCHAIN` defaults to 1.98.1 (CI's clippy
pin). BuildKit cache mounts keep the crate registry and `target/` between
builds. The build stage refuses a context whose HEAD is not `TRUSTY_SHA` or
whose tree is dirty.

## Run

```bash
docker --context rootless run --rm -i --cpus 2 --memory 2g \
  -e AWS_REGION=us-east-1 \
  -e AWS_ENDPOINT_URL_BEDROCK_RUNTIME=http://<signer-host>:<port> \
  -e AWS_ACCESS_KEY_ID=dummy -e AWS_SECRET_ACCESS_KEY=dummy \
  -v <workdir>:/work \
  trusty-cloud-node:<sha12>                 # runs: tcode serve --stdio
docker --context rootless run --rm trusty-cloud-node:<sha12> tcode --version
```

With no command the entrypoint runs `tcode serve --stdio`; with a command it
runs that command instead. `exec` replaces the entrypoint shell, so no other
process runs. `--cpus` and `--memory` are run-time choices; the gate proves
they land in the container's cgroup (`cpu.max`, `memory.max`).

### Model endpoint (Bedrock through a signer outside the container)

The container never holds a real credential. A model-request signer runs on
the node host or in its own container; the node gets only the signer URL and
dummy keys. tcode honours the URL with no code change:

- tcode's Bedrock client is `aws_config::defaults(BehaviorVersion::latest())`
  `.region(..).load()` then `BedrockRuntimeClient::new(&config)`
  (`crates/trusty-common/src/inference/bedrock/mod.rs:233-238`).
- `aws-sdk-bedrockruntime` 1.132.0 (`Cargo.lock`) reads the endpoint through
  `service_config_key("Bedrock Runtime", "AWS_ENDPOINT_URL", "endpoint_url")`
  (`src/config.rs:1515`), before the global `AWS_ENDPOINT_URL`.
- `aws-runtime` 1.7.4 turns that into `AWS_ENDPOINT_URL_BEDROCK_RUNTIME`:
  `format!("{env_var}_{env_case_service_id}")` with the service id upper-cased
  and spaces replaced by `_` (`src/env_config.rs:319,351-352`).

Leave `AWS_IGNORE_CONFIGURED_ENDPOINT_URLS` unset; it disables the variable.
The image sets `AWS_EC2_METADATA_DISABLED=true`, so on EC2 the SDK chain can
never fall through to the instance role. This is read from code; no model call
has been made through a signer yet.

## The Landlock check

`start.sh` first runs `/opt/trusty-cloud/landlock-check`: syscall 444
`landlock_create_ruleset(NULL, 0, LANDLOCK_CREATE_RULESET_VERSION)`, whose
return value is the ABI. It prints exactly one line, on **stderr** because
stdout is the JSON-RPC channel of `tcode serve --stdio`:

```text
landlock: abi=<n> ok
landlock: abi=<n> REFUSED (need >= 3)
landlock: abi=unavailable REFUSED (need >= 3)
```

On a refusal the entrypoint exits 78 and starts nothing. It is fail-closed:
any failed call is a refusal, including ENOSYS (no Landlock), EPERM (a
seccomp profile blocked syscall 444) and EOPNOTSUPP (Landlock off at boot).
tcode's own probe (`crates/trusty-code/src/tools/bash/sandbox/linux.rs`, the
`ABI::V3` `HardRequirement` ruleset) runs per bash command and is not a tcode
subcommand, so the image carries its own check at the same floor.

### Test hook: `TRUSTY_CLOUD_FAKE_LANDLOCK_ABI` (test only)

`TRUSTY_CLOUD_FAKE_LANDLOCK_ABI=<n>` makes the check report `min(n, real
ABI)` and append ` (fake)`. The syscall still runs, so the hook can only lower
the ABI: with no real Landlock, or a real ABI below 3, the check refuses
whatever `n` says. A value that is not a decimal 1 to 999 is a refusal.
`start.sh` unsets the variable before it starts the command. Production runs
never set it.

```bash
docker --context rootless run --rm -e TRUSTY_CLOUD_FAKE_LANDLOCK_ABI=2 \
  trusty-cloud-node:<sha12> sh -c 'echo STARTED'
# landlock: abi=2 REFUSED (need >= 3) (fake)      exit 78, no STARTED
docker --context rootless run --rm -e TRUSTY_CLOUD_FAKE_LANDLOCK_ABI=99 \
  trusty-cloud-node:<sha12> true
# landlock: abi=<real n> ok (fake)                exit 0; 99 is not reported
```

## Seccomp: syscall 444 under Docker 29.x

Docker's default seccomp profile allows all three Landlock syscalls without a
condition, so no custom profile is needed:

- Docker 29.10.2 (`docker-v29.10.2`) vendors `github.com/moby/profiles/seccomp
  v0.3.0` (`vendor/modules.txt:1361`).
- In that profile's `vendor/github.com/moby/profiles/seccomp/default.json`,
  lines 198-200 list `landlock_add_rule`, `landlock_create_ruleset` and
  `landlock_restrict_self` in the first rule, `SCMP_ACT_ALLOW` with no
  `includes`, `excludes` or `args` (`default_linux.go:380-382` holds the same
  list).
- They were added by moby PR #43199 ("seccomp: add support for Landlock
  syscalls in default policy", merged 2022-05-13), so every Docker from 23.0
  allows them.

Rootless Docker applies the same built-in profile. The profile's default
action is `SCMP_ACT_ERRNO` with errno 1, so a profile without the rule would
show as EPERM, which the check refuses. `gate.sh` asserts the daemon runs
`name=seccomp,profile=builtin` and passes no `--security-opt`, so a passing
step (b) is direct proof on the node. If a host ever runs a profile without the
rule, the narrowest fix is a copy of moby's `default.json` with the three
`landlock_*` names added to the first `SCMP_ACT_ALLOW` rule, passed as
`--security-opt seccomp=<file>`. Never `--privileged` or
`seccomp=unconfined`.

## Secrets

`scan_image.py` fails the gate, with no path exempt, on a secret-named path (`.env`, `.env.*`,
`.netrc`, `.git-credentials`, SSH key file names, any `.aws`, `.ssh`, `.gnupg`
or `.docker` directory) or a match of the AWS key id, AWS secret key, private
key block, GitHub, Slack or Anthropic token patterns. The private-key rule
matches a whole block: the BEGIN line, optional PEM headers, at least two
base64 lines and the matching END line, with real or JSON-escaped newlines.
The bare BEGIN/END pair that OpenSSH binaries embed is not a key; the first
image scan on the node flagged `ssh`, `ssh-add`, `ssh-keygen`, `ssh-keysign` and
`libssh.so` for it. It prints the path and
the rule name, never the value. The image scan reads every regular file of
`docker export`. The context scan also fails on any file the clone does not
track at the SHA. Its self-test scans image-like tars: a planted private key
file and an `usr/bin/ssh` must each fail the scan. A binary that holds only
the BEGIN/END pair, and a clean tree, must pass. Step (d) also asserts that
`command -v ssh` finds nothing in the image.
It pattern-scans `node/` and `src/.git` but not tracked
source, because the repository carries redaction test fixtures that look like
keys, and no source file reaches the final image. `gate.sh` also fails when
the image config sets a credential-named variable.

## Gate output

`gate.sh` prints one `== <step>` header per step, the raw check lines, and
these measurement lines, then `GATE PASS` or `GATE FAIL: <reason>`:

```text
build: wall=<s>s crates_compiled=<n> trusty_code_compiled=<0|1>
build cargo-step sha: <sha>
build cargo-step time: User time (seconds): <s>          (also System time, Percent of CPU, Elapsed, Maximum resident set size)
build cargo-step memory.peak: <bytes>
build cargo-step cpu.stat: usage_usec <n> ... nr_throttled <n> throttled_usec <n>
image: trusty-cloud-node:<sha12> id=sha256:<digest> size_bytes=<n> size_mib=<n>
run check: wall=<s>s mem_peak_bytes=<n> cpu_usage_usec=<n> nr_throttled=<n> throttled_usec=<n>
run version: wall=<s>s mem_peak_bytes=<n> cpu_usage_usec=<n> nr_throttled=<n> throttled_usec=<n>
```

Build figures are measured inside the cargo step (`/usr/bin/time -v` and the
step's own cgroup files). Rootless BuildKit runs RUN containers in their own
systemd scopes, outside the daemon's cgroup, so the daemon's figures miss the
compile. A cargo layer reused from the BuildKit cache runs nothing and prints
no figures; the gate says so. Run figures come from the container's own cgroup, read
inside the container just before it exits. `TC_GATE_CPUS` (default 2) and
`TC_GATE_MEMORY` (default `2g`) set the run size. The full build log is kept
in `TC_GATE_LOG_DIR` (default `~/.cache/trusty-cloud-gate`).
