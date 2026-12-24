---
spec_refs:
  - id: SPEC-CREDAUTH-11~draft
    path: docs/specs/DOC-45-credential-authority-model.md
    anchor: SPEC-CREDAUTH-11~draft
  - id: SPEC-CREDAUTH-08~draft
    path: docs/specs/DOC-45-credential-authority-model.md
    anchor: SPEC-CREDAUTH-08~draft
  - id: SPEC-CREDPANEL-01~draft
    path: docs/specs/DOC-64-credentials-panel.md
    anchor: SPEC-CREDPANEL-01~draft
---

# DOC-74 — Secrets Integration: External Vaults (1Password, Keeper) and the OS Keychain Behind `tm secrets`

**Status:** Accepted
**Cross-ref:** Implementation progress — S1 and S2 have shipped in `trusty-secrets`; S8 is in progress under [#9070](https://github.com/bobmatnyc/trusty-tools/issues/9070) (its wire methods `secrets.grant`, `secrets.resolve` and `secrets.revoke` are slice 2); `tm secrets exec` tier 1 is [#9621](https://github.com/bobmatnyc/trusty-tools/issues/9621) (§10.5). §15.9 lists every slice. Section IDs stay `~draft` until each section is frozen (DOC-38 §4.4).
**Spec ID:** `SPEC-SECRETS-01~draft` … `SPEC-SECRETS-15~draft` (DOC-74); `SPEC-SECRETS-15~draft` is §15.11, added 2026-10-24 (owner ruling D3b, [#10237](https://github.com/bobmatnyc/trusty-tools/issues/10237))
**Subsystem:** `trusty-secrets` (new crate, §15.2) — backend trait, scopes, masking, lazy resolution, exec grants; `trusty-mpm` — the tm daemon and the `tm secrets` CLI group are clients of the trusty-secrets socket that serves the `secrets.*` methods (owner ruling 24, 2026-10-02), plus the `secrets_get_ref` / `secrets_list` MCP tools; `trusty-console` — the `secrets_uds` bridge and the `/tools/secrets/` page (§15.6); `trusty-common` — the shared CLI runner and UDS seams; `trusty-agents`, `trusty-code` — consumers that resolve a `secret://` reference. Amended 2026-10-01 (§15): the 2026-09-11 placement of the module in `trusty-common`, the `SessionStart` preload hook, and the `!tm secrets add` entry are superseded.
**Owner:** Engineering (trusty-common) / Bob Matsuoka
**Last-updated:** 2026-10-24
**PRD:** [PRD-SECRETS-01](../prd/PRD-SECRETS-01-console-secrets.md) — the WHAT and WHY of the console secrets service. This document is the HOW.
**DOC-N claim:** `DOC-74`, scan-before-claim per [DOC-38 §4.1](./spec-linked-documentation.md). Verified free: `docs/specs/README.md`'s own catalog note (line 97, "Next free `DOC-N` = `DOC-74`", recorded 2026-09-02 after `DOC-73` was claimed) is current — no file under `docs/specs/**` claims `DOC-74` by filename or self-label, and no currently open PR (#7511, #7507, #7506, #7396) is a spec.
**Builds on:** [DOC-45](./DOC-45-credential-authority-model.md) — the authority (principal, `CredentialRef`, `Secret<T>`, default-deny, audit, delivery, at-rest storage). [DOC-64](./DOC-64-credentials-panel.md) — the per-assistant credential-set panel, a client of the same authority. [ADR-0026](../adr/0026-credential-grants-do-not-survive-delegation.md) — a grant does not survive delegation. [ADR-0072](../adr/0072-probes-run-inside-the-secrets-server-and-a-type-is-index-metadata.md) — probes run inside the secrets server; a type is index metadata (§15.11).
**Related issues:** epic [#7517](https://github.com/bobmatnyc/trusty-tools/issues/7517); tailnet gap [#9035](https://github.com/bobmatnyc/trusty-tools/issues/9035); children listed in §15.10; typed secrets epic [#10237](https://github.com/bobmatnyc/trusty-tools/issues/10237) (§15.11).

---

## 1. Relationship to DOC-45 and DOC-64 — why this is a fourth document, not an edit to either

DOC-45 answers *who may read which credential* (principal, scope, grant, audit).
DOC-64 answers *how a user manages one assistant's credential set in a GUI panel*.
Neither answers *where the encrypted bytes physically live* beyond "keyring by
default, `0600` file as the fallback" (DOC-45 §11) — a single-tier, single-vault,
single-machine model with one `KeyStore` per process.

This document is about a different axis: **project-scoped, multi-backend,
externally-managed vaults** — 1Password, Keeper, or the OS keychain, chosen
*per project*, holding a *namespace* of variables imported from `.env` files,
loaded once per session, and reachable by every trusty-* consumer (`tm`,
`trusty-code`, `trusty-agents`) through the existing `trusty_common::credentials`
resolution surface rather than a parallel one. It extends the `KeyStore` family
DOC-45 already defines (§9 of this document); it does not renegotiate DOC-45's
principal/grant/audit model, and any consumer that needs an ACL check on a
resolved value still goes through `authority::resolve` (DOC-45 §5) once that
lands — this document's `SessionSecretCache` sits *behind* that call, not
around it.

**Non-goals carried over from DOC-45:** this document grants no new reach, adds
no principal kind, and does not change who may call `resolve`. It is scoped to
*storage backend selection, import, and session-scoped delivery* only.

---

## 2. Problem Statement

Verified on `origin/main` (`edbb9dd9`):

| Claim | Verified |
|---|---|
| The only storage tiers today are file and OS keychain, chosen automatically, never per project | `resolver::default_store()` (`crates/trusty-common/src/credentials/resolver.rs:91-103`) probes `KeyringStore` then falls back to `FileKeyStore`; there is no project dimension and no external-vault backend. |
| `KeyringStore` compiles only behind a feature nobody turns on by default | `crates/trusty-common/src/credentials/mod.rs:74` gates `keyring_store` behind `#[cfg(feature = "keyring-store")]`; DOC-45 §1.3 already recorded that `default = []` leaves it uncompiled workspace-wide as of that document's writing. |
| Every credential is a single flat value, not a namespaced set of project variables | `KeyStore::get/set/unset` (`mod.rs:160-173`) take one `provider: &str` key; there is no concept of "every variable a project needs," and no bulk import path from a `.env` file into the store. |
| `.env.local` is read into the **process environment**, not into a project vault | `dotenv::load_env_local_once` (cited by `resolver.rs:7-22`) populates `std::env`, which is inherited by every child process and readable by anything in-process — the opposite of "loaded once, referenced by key, value never exposed." |
| No consumer can name "GitHub CLI login" as a subprocess-env injection without the value passing through argv or a shell string the caller composed | `GhCommand::env` (`crates/trusty-common/src/gh.rs:265-282`) takes a caller-supplied `value: impl AsRef<OsStr>` — the caller already had the plaintext in hand to pass it. There is no "resolve this reference and inject the value into the child's env without the caller ever holding it" path. |
| Subprocess output redaction against a **known secret set** already exists and works | `crates/trusty-agents/src/api/server/task_runner.rs:94,249,299` resolves `trusty_common::credentials::resolved_secret_values()` once per spawn and passes every captured line through `trusty_common::credentials::scrub_secrets` before it reaches a chat bubble or `tasks.json` — the exact mechanism this document's `tm secrets exec` needs, already proven for a different set of secrets. |
| Reading a secret-shaped file's bytes is already denied by a Bash/Read/Grep guard, independent of verb | `crates/trusty-mpm/src/bin/tm/commands/pm_guard_secret_read.rs:1-30` (issue #7266) denies any Bash segment or `Read`/`Grep` call naming a file matching `*credentials*`/`*secrets*`/`token*`/`.env`/`.env.*`/etc., regardless of the verb used on it. A `tm secrets` implementation must not create a *second*, weaker path to the same bytes (§8.4). |
| There is no per-project config surface distinct from the machine-wide `~/.trusty-tools/<crate>/config.yaml` convention | `crates/trusty-common/src/crate_config.rs:1-30` resolves exactly one config file per crate, under `$HOME`, with no per-project override. `tm secrets` needs both a machine default and a project override (§6, owner amendment 2026-09-11). |

**The gap:** an operator with 1Password or Keeper Commander installed cannot
point a trusty-tools project at it; every project on a machine shares whatever
`default_store()` picks; there is no bulk import from `.env`/`.env.local`; and
nothing scrubs a resolved value out of a subprocess's own stdout/stderr except
the one hand-rolled case in `trusty-agents`' task runner.

---

## 3. Goals

1. **G-1** One trusty-common module (`credentials::secrets` or a sibling
   `secrets` module — placement decided in §9.1) that every consumer (`tm`,
   `trusty-code`, `trusty-agents`) reaches through the existing
   `trusty_common::credentials` re-export surface, per this repo's
   common-entry-point rule.
2. **G-2** A project picks its own backend — 1Password, Keeper, or the OS
   keychain — independently of every other project on the machine; a project
   with no explicit choice uses the **machine's OS keychain** (owner ruling,
   verbatim: *"By default the store should be the machine's encrypted
   store"*).
3. **G-3** Values move between backends on command (`tm secrets copy`),
   never printed in the process.
4. **G-4** A project's variables live in one **namespaced vault** per backend
   (`trusty/<owner>/<repo>` — §6.3), importable in bulk from `.env`/`.env.local`,
   settable one at a time from the console page (§15.6) or with
   `tm secrets set KEY` (§9). Amended 2026-10-01
   ([#7517](https://github.com/bobmatnyc/trusty-tools/issues/7517#issuecomment-5941463665)):
   an owner vault `trusty/<owner>` sits under every project vault (§15.3).
5. **G-5** A session unlocks its backend **at most once** — biometric/password
   prompts do not repeat mid-session.
6. **G-6** A resolved value reaches a subprocess's environment or stdin, or an
   in-process HTTP client, and **never** reaches: the LLM context, a hook
   payload, a `tm` log line, argv visible to `ps`, or captured child
   output that gets echoed back to a caller. Captured output is output that
   does not go to a terminal (owner amendment 3, 2026-09-11: "echoed values
   are scrubbed from **captured** output"): `tm secrets exec` scrubs the
   command's stdout and stderr only when its stdout is not a terminal, and
   passes terminal output through unchanged (§10.5).
   Amended 2026-10-24 (owner ruling D3b,
   [#10237](https://github.com/bobmatnyc/trusty-tools/issues/10237)): a value
   may also reach an in-process HTTP or postgres client inside the
   trusty-secrets server that runs a read-only probe (§15.11). The probe
   returns a verdict; the value stays in the server.
7. **G-7** `tm secrets doctor` / first `configure` reports, without unlocking
   anything, which secret-management tools are actually present on the
   machine, so a user is offered real choices instead of guessing.

## 3.1 Non-Goals

- Renegotiating DOC-45's principal/grant/ACL model (§1).
- A machine-wide secret scope. Scope is project or owner only (owner answer
  2026-10-01, §15.3). The machine-level `default_backend` (§6.1) chooses a
  store, not a scope.
- Any surface that shows a stored value. The console shows length and
  last-updated only (§15.6).
- Shipping a new encryption-at-rest format — 1Password/Keeper own their own
  encryption; the keychain path reuses `KeyringStore` (DOC-45 §11) unchanged.
- Rotating or generating secrets. This document only stores, retrieves, and
  moves values a human already has.
- Deleting or managing the source `.env` files. A source file is never
  deleted after import (owner ruling 2026-09-11, §13 Q2).

The 2026-09-11 draft listed "a GUI panel" as a non-goal. Owner direction of
2026-10-01 drops it
([#7517](https://github.com/bobmatnyc/trusty-tools/issues/7517#issuecomment-5941362214)):
the console page (§15.6) is now the primary value-entry path.

---

## 4. Trust Model

**T-1. A raw secret value is created in exactly two places:** inside the
external vault process (`op`, `keeper`, the OS keychain daemon) or inside the
trusty-common process that just asked one of them for it. It is never
constructed by string concatenation, never round-tripped through JSON that a
tool-call result serializes, and never assigned to a `String` field that
outlives the call that resolved it — the same discipline `Secret<T>`
(`crates/trusty-common/src/credentials/secret.rs:71`) already enforces for the
existing single-value credentials, extended to cover an entire project's
namespace (§9.3, `SessionSecretCache`).

**T-2. The LLM never sees a value, only a reference.** A config row, a tool
schema, and a chat transcript may all hold `secret://<project>/<KEY>` freely —
it is exactly as non-secret as `CredentialRef` is today (`handle.rs`, DOC-45
§4). The MCP tool this document adds (`secrets_get_ref`, §10.2) returns
references and metadata (last-import time, backend, whether a value is
present) — **never** a value — mirroring DOC-64's "never displays a secret
value" rule for the panel.

**Console path (amended 2026-10-01, §15.6).** A developer types a value into
the console's `/tools/secrets/` page. The value travels browser → console
`secrets_uds` bridge → trusty-secrets socket → store, in one direction. No
`secrets.*` method returns a value to the console, and no response, error or
log line on that path carries one. The value never passes through an agent,
a terminal or a transcript, so T-2 holds without relying on the model to
behave.

**T-3. Redaction points**, all reusing or extending existing machinery:

| Point | Mechanism | Precedent |
|---|---|---|
| Subprocess stdout/stderr captured and echoed to a caller (`tm secrets exec`, §10.5) | Every value the command was given, 8 characters or more, removed from stdout and stderr as bytes, with a value split across reads still caught — **only when stdout is not a terminal**; terminal output is not captured and passes through | `tm secrets exec` (#9621), the same rule as `scrub_secrets`, `task_runner.rs:249,299` |
| A hook's `tool_input`/`tool_output` payload | The `PreToolUse`/`PostToolUse` hook body is JSON the daemon logs and may forward; it is scrubbed with the same `scrub_secrets` call before it is written anywhere, and `tm secrets exec`'s injected values are never placed in `tool_input.command` text in the first place (§10.5 — env/stdin only) | New; extends the redaction discipline `pm_guard_secret_read.rs` already applies to file reads |
| `Debug`/`Display` of any in-memory type holding a value | Every type in this module implements `Debug` the way `Secret<T>` and `KeyringStore` do: either a constant redacted string or (for `KeyringStore`, stateless) nothing to leak | `secret.rs:105-126`, `keyring_store.rs:48` (`derive(Debug)` is safe only because the struct is stateless) |
| A `tm` log line | Never logs a resolved value; logs only the reference and the backend name | Same posture as `resolve_key`'s existing "never logs the (absent) value" contract (`mod.rs:163`) |
| argv of a spawned process | `tm secrets exec` never places a resolved value in argv — only in the child's environment (`--env NAME=KEY`) or its stdin (`--stdin KEY`) | New; see §10.5 and the negative test in §12 |
| A console response (amended 2026-10-01) | `secrets.list` returns names, length and `updated_at` only; `secrets.set` returns, once, through `mask_secret` (§15.6): the first 4 and last 5 characters and the length for 16 characters or more, the last 5 and the length for 10 to 15, the length alone under 10 | New; ruling 2026-10-01, mask amended 2026-10-28 (#10394) |
| A UDS decode error on a `secrets.*` method (amended 2026-10-01) | Fixed error text; the generic router's `params do not decode: {e}` text is not used for `secrets.*` (§15.6) | The generic echo at [`router.rs:144`](https://github.com/bobmatnyc/trusty-tools/blob/51d28c2562f66db27fb5fa91a1be2021cc230e72/crates/trusty-common/src/uds/server/router.rs#L144) |
| A file on disk | The session cache is in-memory only (§9.3); nothing this document adds writes a decrypted value to disk. `FileKeyStore`'s existing `0600` file remains a distinct, pre-existing tier (DOC-45 §11), untouched by this document except as a migration source (§11) |

**T-4. Reading the backing store's own files/sockets directly is still
guarded.** `pm_guard_secret_read.rs` already denies naming `.env`, `.env.*`,
or any `*credentials*`/`*secrets*` path in a Bash/Read/Grep call. `tm secrets`
must not become a documented bypass of that guard: its `import`/`add`/`exec`
verbs read such files only through `dotenvy`-style parsing *inside the `tm`
binary's own Rust code* (which the guard does not and cannot intercept — it
gates the agent's tool calls, not `tm`'s own process), never by shelling out
to `cat`/`grep` on them. This mirrors how `resolver::resolve_key` already
reads `.env.local` today (`dotenv.rs`) without ever exposing its path to a
Bash call.

**T-5. Honesty clause, matching DOC-45's own.** Until DOC-45 §5's grant check
(`authority::resolve`, #4566) lands, any code that can call this module's
resolution functions gets any value in the session cache, exactly as today's
`resolve_key` gives any caller any value in the flat store (DOC-45 §1.3,
`authority.rs:37-46`). This document does not claim otherwise, and does not
block on #4566 — it is additive to the existing honesty gap, not a
regression of it.

---

## 5. Terminology

| Term | Meaning |
|---|---|
| **Backend** | An implementation that can list, read, and write a namespaced set of key/value pairs: `onepassword`, `keeper`, or `keychain`. |
| **Project vault** | The namespaced collection of variables one project stores in one backend — `trusty/<owner>/<repo>` (§6.3). |
| **Owner vault** | The namespaced collection one GitHub owner stores for all of its projects — `trusty/<owner>` (§15.3, amended 2026-10-01). |
| **Reference key** | `secret://KEY` (project, then owner) or the explicit `secret://<owner>[/<repo>]/KEY` — non-secret, freely printable (§4 T-2, §15.3; amended 2026-10-01). |
| **Session cache** | The in-process cache of resolved values, kept only for CLI-backed sources and filled on first use (§8.4, amended 2026-10-01). |
| **Sync target** | A write-only destination such as Vercel or GitHub Actions; it cannot be read back (§15.4). |
| **Exec grant** | A token `tm secrets exec` registers on the trusty-secrets socket, next to `secrets.resolve`, by calling `secrets.grant` as a client (S8, #9070; the method name is final per S8; ruling 34, 2026-10-05), naming the child pid, the allowed keys and an expiry (§15.8). |
| **Detection** | A read-only probe of what secrets tooling exists on the machine — installed, running, configured — never an unlock (§7). |

---

## 6. Configuration

### 6.1 Two levels, one precedence rule

**Machine level** — `~/.trusty-tools/trusty-common/config.yaml`, following the
existing `crate_config` convention (`crate_config.rs:1-30`) exactly:

```yaml
secrets:
  default_backend: keychain   # owner ruling: this is the shipped default
  onepassword: {}             # enables the 1Password CLI backend (see below); never set by a tracked file
```

**Project level** — inside the project's own tracked config, alongside where
`trusty-tools-config`/`agents.ticketing` already lives per this repo's own
`trusty_tools_config.rs` convention (cited by `commands/issue/mod.rs:39-42`):

```yaml
secrets:
  backend: keychain            # overrides the machine default for this project only
  vault: trusty/bobmatnyc/trusty-tools   # optional explicit override of §6.3's derived name
```

**Precedence: project config, when present, wins outright; otherwise the
machine default; otherwise `keychain`** (three-tier fallback, never a merge —
a project either names a backend or it doesn't). A project with zero
`secrets:` config and a machine with zero `secrets:` config both resolve to
`keychain` with no CLI installed and no prompt — this is what makes
`keychain` a true zero-configuration default (owner ruling, §3 G-2).

**CLI backends are enabled by the machine config alone
([#7519](https://github.com/bobmatnyc/trusty-tools/issues/7519); owner ruling
2026-10-07, "Accept gate, amend §6.1").** A CLI backend such as 1Password opens
only when the untracked machine config enables it, through a
`secrets.onepassword:` section (`{}` is enough) or
`secrets.default_backend: onepassword`. A tracked project config that names
`backend: onepassword` does not enable it. Without machine enablement the
request fails with `backend_not_enabled` (-32078). A repository must not be
able to steer the server to a CLI backend, and enablement makes the delete
sweep complete, because the sweep visits every enabled backend. The `program`,
`account` and `config_path` settings are machine-config only; a tracked file
that sets one is refused. `program` must be an absolute path; otherwise `op` is
looked up in a fixed list of system directories (§6.2), never on a `PATH`
(#7524 P2-M2).

**Sandbox ([#9793](https://github.com/bobmatnyc/trusty-tools/issues/9793),
Architect rulings 2026-10-12).** `file` consent and CLI enablement come from
the account's own machine config, which ignores `$HOME` (ruling 74). One
exception: when `TRUSTY_SANDBOX` is exactly `1`, `TRUSTY_DATA_DIR_OVERRIDE`
is an absolute, existing directory, and `$HOME` is not the account's home,
the file at `$HOME/.trusty-tools/trusty-common/config.yaml` stands in for it.
Under the flag, with any `$HOME`, only `file` opens: the Keychain and every
CLI backend answer `backend_not_enabled`. `scripts/sandbox_secrets_console.sh`
sets these variables.

This precedence picks a **backend**. It is a separate axis from the secret
**scope** (project or owner, §15.3), which has no machine level (owner answer
2026-10-01).

**Vault override narrowing — owner ruling 06, 2026-10-06
([#9328](https://github.com/bobmatnyc/trusty-tools/issues/9328)), R2 "Owner's
vaults only".** The project file is tracked, so anyone who can land a change
in the repository can edit it. Its `secrets.vault` may name only a project
vault under the owner derived from the git remote: `trusty/<owner>/<name>`.
Any other value — another owner's vault, or the owner vault `trusty/<owner>`
itself — is refused with `vault_out_of_scope`. The refusal never falls back
to the derived vault. A wider override is honoured only from the untracked
machine config, keyed by the remote's `<owner>/<repo>` (keys compare
case-insensitively):

```yaml
secrets:
  project_vaults:
    acme/web: trusty/acme-platform/shared   # machine-only; may name any vault
```

A machine `project_vaults` entry for the checkout's `<owner>/<repo>` wins over
the project file's `secrets.vault`. A checkout with no `origin` remote takes
its `<owner>/<repo>` from `git config --local trusty.secrets.repo` (#11346);
only `.git/config` is read, the same file as the remote. With neither there
is no owner to check an override against, so its scope is undetermined
whatever either file says, and the error names the key.

**Header sites (amendment 2026-12-24,
[#14196](https://github.com/bobmatnyc/trusty-tools/issues/14196)).** The
machine config lists, per project and key, the exact sites a key's value may
be sent to as a request header:

```yaml
secrets:
  header_sites:
    acme/web:
      PREVIEW_BYPASS: ["https://preview.example.com"]
```

- The list is read from the account's own
  `~/.trusty-tools/trusty-common/config.yaml`, never from the file
  `--machine-config` or `$HOME` names, and never from a tracked file. In a
  sandbox (#9793) the sandbox home's file stands in.
- Project names compare without case, as `remote_hosts` names do. Key names
  and origins compare exactly. A key kept in the shared owner vault is listed
  under each project that may send it.
- An origin is `https://host[:port]`, or `http://` for `127.0.0.1` and
  `localhost` only: lowercase, no default port, no trailing slash or dot, no
  path. There is no wildcard. Any other spelling matches nothing.
- A malformed section, project or key entry lists nothing. The rest of the
  machine config still loads.
- The file is read on each call, so an edit counts at the next grant or
  resolve, with no server restart.

§15.8 "Destination" is the check that uses the list. Known limit:
any process of the same user can edit this file.

### 6.2 Backend-specific settings

```yaml
secrets:
  onepassword:
    account: my.1password.com   # `op` account shorthand, passed to `op --account`
    program: /opt/homebrew/bin/op   # optional; absolute path to `op`
  keeper:
    program: /usr/local/bin/keeper           # required; absolute path to Keeper Commander
    config_path: /Users/me/.keeper/config.json   # required; Commander's config file, absolute, mode 0600
```

**Where `op` comes from (#7524 P2-M2, Architect Decision A).** The machine
config's `secrets.onepassword.program`, when set, is the program and
overrides everything else. Without it, the backend takes the first executable
`op` in this fixed list, in order:

| OS | Directories searched |
|---|---|
| macOS | `/opt/homebrew/bin`, `/usr/local/bin`, `/usr/bin` |
| Linux and other Unix | `/usr/local/bin`, `/usr/bin` |

The `PATH` of whichever process spawned the server is never consulted: any
directory on it is the spawner's choice, and a planted `op` there would
receive item templates, values inside. With no pin and no `op` in the list,
the backend fails with `cli_not_installed`, and the message names the
`secrets.onepassword.program` setting. Keeper has no list: its `program` pin
is required.

These sections belong to the untracked machine config only (§6.1,
[#7519](https://github.com/bobmatnyc/trusty-tools/issues/7519)). Neither
section ever holds a token or password — only the shape needed to
invoke the CLI (account name, config path). A service-account token
(`OP_SERVICE_ACCOUNT_TOKEN`) is read from the external tool's own documented
environment/config location, never copied into trusty-tools' own config file
(T-1). Keeper's credential is the persistent-login device token inside the
Commander config file that `config_path` names; the file itself is never read
by trusty-secrets, only checked to be a regular 0600 file the account owns
([#7519](https://github.com/bobmatnyc/trusty-tools/issues/7519) P3, ruling 7).

### 6.3 Vault naming

Default vault name is derived, never chosen ad hoc: `trusty/<owner>/<repo>`,
where `<owner>/<repo>` comes from the same git-remote-derived identity `tm`
already resolves for GitHub account selection (memory: "tm GitHub account
selection" — owner ruling that a managed session picks the right account from
the remote). A project may override it explicitly (§6.1). The tracked
project file's `secrets.vault` shares a vault only among one owner's repos
(`trusty/<owner>/<name>`); the machine config's `secrets.project_vaults` map
(§6.1) may share one across owners or match an existing 1Password vault name.

---

## 7. Backend Detection (`detect_backends`)

> **Amended 2026-10-07 (#7519 P4).** No `detect_backends` was built in
> trusty-common, and none will be: owner ruling 2026-10-07, "Secrets should
> have no common dependencies." Detection lives in the `secrets.doctor`
> method of the trusty-secrets server (`crates/trusty-secrets/src/server/doctor.rs`),
> and `tm secrets doctor` renders its reply. The API sketch below is the
> original design; what ships is:
>
> - One row per backend (`keychain`, `file`, `onepassword`, `keeper`, on every
>   build) with `available`, and, when unavailable, a typed `reason`
>   (`not_compiled`, `not_enabled`, `cli_not_installed`, `config_invalid`,
>   `tracked_setting_refused`) and a `detail` naming the fix. The fields are
>   additive (`#[serde(default)]`), so an older client decodes a newer reply.
> - `available` means the server opens the backend now. Opening reads no
>   secret and spawns nothing, so doctor never runs `op` or `keeper` (A9) and
>   never knows whether either is unlocked. The `KeyringStore` probe in the
>   table below is not used: off macOS the build links no Keychain and the
>   row is `not_compiled`.
> - CLI-backend enablement is read from the account's own machine config
>   (ruling 74); the selected backend from the machine config every request
>   reads. Both paths are reported.
> - Headless readiness is one yes/no: whether `OP_SERVICE_ACCOUNT_TOKEN` was
>   set when the server started (§13 Q4). Keeper device approval and
>   persistent login are not detected (#7519 P3 ruling 6).
> - The unsupported tools in the table below (`bw`, `vault`, `pass`,
>   `gopass`, `doppler`, `infisical`) are reported as `tools`: installed or
>   not, and where, from the absolute entries of the `PATH` the server read
>   at start. Nothing is run, so nothing can prompt or unlock. `ksm` and the
>   Running/Configured columns are not probed.

**API** (trusty-common, original design, not built):

```rust
pub enum ToolStatus {
    Unsupported,          // trusty-tools has no adapter for this tool at all
    NotInstalled,         // adapter exists; binary/app not found
    Installed,            // binary on PATH (or app bundle present), not confirmed running/configured
    Running,              // desktop app / daemon process or its IPC socket is present
    Configured,           // account/vault config found (e.g. `op account list` has an entry, KSM config exists)
}

pub struct DetectedBackend {
    pub id: &'static str,       // "onepassword", "keeper", "keychain", "bitwarden", "vault", "pass", "gopass", "doppler", "infisical"
    pub status: ToolStatus,
    pub detail: Option<String>, // e.g. "op 2.28.0 on PATH", "~/.keeper/config.json found"
}

pub fn detect_backends() -> Vec<DetectedBackend>;
```

**What it probes, deterministically, with no unlock and no network call:**

| Tool | Installed | Running/Configured |
|---|---|---|
| 1Password CLI (`op`) | PATH lookup via the existing `bin_resolve::resolve_binary` (`crates/trusty-common/src/bin_resolve.rs:121`) — the same helper `locate_uv` already uses, reused rather than a second `which`-alike | `op account list` config file present (`~/.config/op/config`), or the desktop-app integration socket present |
| Keeper Commander / KSM (`keeper`, `ksm`) | PATH lookup, same helper | `~/.keeper/config.json` (Commander) or a KSM config file present |
| OS keychain | Always "installed" on macOS/Windows/Linux-with-Secret-Service | `KeyringStore::probe_available()` (`keyring_store.rs:64`) reused verbatim — it already does exactly this probe, cached process-wide |
| Bitwarden CLI (`bw`) | PATH lookup | listed as **detected, not yet supported** — `Unsupported` status regardless of PATH result, `detail` still reports the binary if found |
| HashiCorp Vault (`vault`) | PATH lookup | `Unsupported`, same as above |
| `pass` / `gopass` | PATH lookup | `Unsupported`, same as above |
| Doppler (`doppler`) | PATH lookup | `Unsupported`, same as above |
| Infisical (`infisical`) | PATH lookup | `Unsupported`, same as above |

Detection is pure PATH/file/socket inspection — no `op read`, no `keeper get`,
no keychain `get_password` beyond the existing sentinel-account probe that
never touches a real credential. `tm secrets doctor` renders the result as a
table; `tm secrets configure` runs the same detection first and offers only
the backends that are not `Unsupported` as choices, defaulting the prompt to
whichever already reports `Configured` (or `keychain` when none does).

**When detection runs (amended 2026-10-01).** Only on demand, through the
`secrets.doctor` method (§15.2) — which `tm secrets doctor`, `tm secrets
configure` and the console page call. Nothing runs detection at daemon start,
session start, or on a timer. This keeps the host free of startup work
(owner ruling "Should be lightweight and fast", 2026-10-01).

---

## 8. The `trusty-common` API

### 8.1 `SecretsBackend` — extends, does not replace, `KeyStore`

> **Amended 2026-10-01.** The trait moves into the new `trusty-secrets` crate
> as `SecretBackend`, with capability flags, sync targets and the owner
> scope (§15.4). The sketch below is the 2026-09-11 draft, kept for the
> `KeyStore` relationship it records.

```rust
/// One backend that can hold a project's whole namespaced variable set.
/// Where `KeyStore` (mod.rs:160) is "one flat provider→value table," this
/// trait is "one namespaced vault," and every `SecretsBackend` impl can be
/// adapted to `KeyStore` for a single project's namespace when an existing
/// `KeyStore` consumer needs one (adapter in §11).
pub trait SecretsBackend: Send + Sync {
    fn list(&self, vault: &ProjectVault) -> Result<Vec<String>, SecretsError>; // names only, never values — mirrors KeyStore::list's contract
    fn get(&self, vault: &ProjectVault, key: &str) -> Result<Option<Secret<String>>, SecretsError>;
    fn set(&self, vault: &ProjectVault, key: &str, value: &str) -> Result<(), SecretsError>;
    fn remove(&self, vault: &ProjectVault, key: &str) -> Result<(), SecretsError>;
    fn backend_id(&self) -> &'static str;
}
```

Three implementations: `OnePasswordBackend`, `KeeperBackend` (both subprocess-
backed, §8.2), and `KeychainBackend` (a thin namespacing adapter over the
existing `KeyringStore`, storing `"<vault>/<key>"` as the keyring account —
`KeyringStore` already has no enumeration API (`keyring_store.rs:126-132`), so
`KeychainBackend::list` keeps its own small index file, `0600`, under
`~/.trusty-tools/trusty-common/secrets-index/<vault>.json`, holding **key
names only, never values** — the one piece of local bookkeeping the keychain
itself cannot provide).

### 8.2 Subprocess delivery for `op` and `keeper`

Both external CLIs are subprocesses, so both route through the same shared
entry point `gh.rs` already established for `gh` — a sibling `OpCommand` /
`KeeperCommand` (or a generalization of `GhCommand` into a `ExternalCliCommand`
the three share) built the same way: a typed builder, `.env()`/`.env_remove()`
for the parent's env, `.to_std_command()` for a caller that needs a raw
`Command`, `.output_blocking()` / an async `.output()` for the common case.
This satisfies this repo's common-entry-point rule (CLAUDE.md: "every
capability shared across two or more crates … MUST have exactly one
implementation") for a third and fourth CLI subprocess family, rather than a
third and fourth hand-rolled `Command::new`.

```rust
// op read "op://<vault>/<item>/<field>"  →  one value, stdout only, never argv-visible on the value side
// op item create -  (JSON item template, value inside, on stdin — #7519)
// op item edit <id> --template <0600 file>  (template file removed after the call — #7519)
// keeper --config <file> --batch-mode get --format json -- <record-uid>  (value on stdout — #7519 P3)
// keeper --config <file> --batch-mode -  (stdin: one `record-add`/`record-update` line, value as $BASE64: — #7519 P3)
```

**Delivery of the value out of the subprocess never touches argv.** `op read`
takes a reference in argv (not a secret), and returns the secret on stdout —
safe. Writing a *new* value (`tm secrets add`) pipes the value to the CLI's
stdin (`op item create -` with a JSON template on stdin; `op item edit <id>
--template <0600 file>` for an existing item, per
[#7519](https://github.com/bobmatnyc/trusty-tools/issues/7519); for Keeper,
Commander's batch mode reading commands from stdin, `keeper --batch-mode -`,
with the value inside the command as `$BASE64:<text>`. Commander has no
`--from-file -`; an earlier draft of this section cited one in error)
rather than composing it into the argv this document's own `ExternalCliCommand`
would otherwise render into a log line (see `GhCommand::argv_display`,
`gh.rs:289`, which exists precisely so a command can be logged — the new
commands must never call the equivalent for a value-carrying argument).

**1Password (#7519 P2; #7524 part 2).**

- *Program.* `op` runs by absolute path: the machine `program` pin, or the
  first `op` in the system directories of §6.2. No `PATH` is read.
- *Lookup.* Every operation first runs `op item list --vault <vault>`. `op`
  answers "isn't a vault" both for a vault the account lacks and for one the
  current identity cannot see, so that answer never proves a key absent.
- *Missing vault.* For `get` it is a miss (`Ok(None)`); for `set` it is an
  error naming the vault. For `delete` it is `vault_not_visible` (-32080),
  never a miss, so the delete sweep keeps the key's index row (#7524 P2-M3,
  Architect Decision B). A missing item in a listed vault stays a miss for
  every operation.
- *Stuck delete (#7524 P2-M3, Architect ruling 2026-10-07 23:54Z).* The
  names-only index does not record which backend holds a key, so a delete
  sweeps 1Password whenever the machine config enables it. A project that
  keeps its keys in the Keychain or `file` usually has no 1Password vault of
  its name, so every delete of its keys clears the local backend, keeps the
  index row and fails with `vault_not_visible`. Its text names the two ways
  out: create the vault in 1Password, or stop enabling 1Password by removing
  the `secrets.onepassword` section (and any `secrets.default_backend:
  onepassword`) from the machine config
  `~/.trusty-tools/trusty-common/config.yaml`. A later delete then succeeds.
- *Copy past the deadline.* A `copy` into 1Password lists in `failed` both
  the keys it did not start and a key whose `op` write the request deadline
  cut short (§15.2). That write may have landed, so check the vault before
  retrying a failed key.

**Keeper (#7519 P3, Architect rulings 2026-10-07 17:11Z) — shims only, and
provisional.** No test has run against a real Keeper account; every ruling
below is revisited when the first Keeper user exists, and the command output
shapes and message phrases the backend reads are unconfirmed.

- *CLI.* Keeper Commander (`keeper`) only. `ksm` is not used: its set command
  takes the value in argv. `--password` is never passed.
- *Write path.* One `record-add` or `record-update` line on stdin, the value as
  `$BASE64:`. A 0600 batch file read with `run-batch` is the fallback should
  the live check show stdin batch mode is unreliable; it is not built.
- *Configuration.* `program` and `config_path` come only from the account's
  own machine config (§6.1, ruling 74); both are absolute, and the config file
  is a regular file with mode 0600 owned by the account. No `PATH` search, and
  Commander's own config search (the working directory first) is never used.
- *Layout.* One Keeper folder per trusty vault, at the vault's path (e.g.
  `trusty/acme/web`), mirroring the 1Password vault-per-vault layout; one
  `login` record per key, titled with the key, the value in `password`.
- *Fail closed.* Anything other than a confirmed success is a failure. Every
  write is read back and compared; every delete is checked by a new listing.
  Exit 0 with text that is not the expected answer is a failure. A key is
  missing only when a successful listing of its confirmed folder does not
  show it, and a folder only when a successful listing of its parent shows
  no folder of exactly that name — never because of stderr text. A folder
  exists only when the listings from the root down show exactly one folder
  of exactly each segment's name; nothing is read, written or removed
  before that. A successful `ls` of the folder's own path proves nothing.
- *Live check.* The first run against a real account pins whether
  Commander's `ls` of a missing path exits 0 with the parent's entries that
  match the last segment as a case-insensitive pattern (the shims assume it
  may), and whether path resolution folds case when two sibling folders
  differ only in case. The backend matches folder names exactly.
- *Delete.* `rm` moves a record to Keeper's trash; that satisfies the delete
  sweep, which includes Keeper wherever it includes 1Password.
- *Headless limitation.* Commander works headless only after a person has
  logged in once with that config file, approved the device, and turned on
  persistent login (`this-device register`, `this-device persistent-login
  on`). Until then, and after an idle timeout, every call is `backend_locked`,
  and the error names that step. There is no service-account token for
  Keeper.

**Prerequisite (amended 2026-10-01).** A CLI runner that writes to the
child's stdin must exist before any CLI-backed integration lands.
[`GhCommand`](https://github.com/bobmatnyc/trusty-tools/blob/51d28c2562f66db27fb5fa91a1be2021cc230e72/crates/trusty-common/src/gh.rs#L206)
has `.env()` and `.env_remove()` but no stdin input, so it cannot carry a
value to a vendor CLI today. The shared
runner gains stdin first; every integration in §15.4 uses it.

### 8.3 `ProjectVault`

```rust
pub struct ProjectVault {
    id: String,      // "trusty/bobmatnyc/trusty-tools", derived per §6.3 or overridden
}
```

Deliberately as thin and non-secret as `CredentialRef` (`handle.rs:109-113`)
— a vault identifier is a name, not a secret, and is safe to log, print, and
put in an error message.

### 8.4 `SessionSecretCache` — single unlock per session

> **Amended 2026-10-01.** The cache holds values only for **CLI-backed
> sources** — 1Password, Keeper, Doppler, AWS Secrets Manager — where each
> call can cost an unlock prompt. Keychain reads go to the native API on every
> use and are not cached. There is no `preload`: every entry is filled lazily,
> on first use (§10.1, §15.5). The sketch below is the 2026-09-11 draft;
> `preload` is withdrawn from it.

> **Amended 2026-10-10 (#7520 S1).** The cache is server-side, not a client
> type. The client-side `SessionSecretCache` sketch below, with `preload`,
> `resolve` and `known_values`, is superseded and kept for the record. What
> ships:
>
> - `SecretCache` (`crates/trusty-secrets/src/store/cache.rs`), crate-private,
>   one per trusty-secrets server process, held in the server's `State`
>   beside the grant registry. It dies with the server. No wire or public
>   API changed.
> - Entries are keyed by (backend id, vault, key), so a value never answers
>   a lookup in another vault or from another backend. Only `onepassword`
>   and `keeper` reads are kept; `keychain` and `file` reads go to the
>   backend every time.
> - It fills lazily on a successful read inside `SecretStore::read_located`,
>   which runs after the grant check, the ancestry check, the write-ahead
>   audit record and the agents-flag gate. Those still run on every
>   `secrets.resolve`; a hit skips only the backend read.
> - A failed read is not cached, so a declined unlock is asked again on the
>   next call. This replaces the "one prompt, one outcome" paragraph below.
> - `secrets.set`, `secrets.delete` and `secrets.copy` evict the (vault, key)
>   they write, under every backend, after the write. An eviction also stops
>   a read already in flight from storing the old value.
> - `Debug` shows the entry count and the max age (S2); values stay
>   `SecretValue`.
> - A poisoned lock is a miss and stores nothing.
> - Each backend's entries belong to the settings its section of the
>   account machine config held when they were filled. A read under other
>   settings drops them, and a resolve whose settings change while the
>   backend opens stores nothing.
>
> **Amended 2026-10-10 (#7520 S2).**
>
> - Max age: an entry is never served once it is as old as the max age,
>   counted from the start of the read that filled it, even while the
>   server stays busy and never reaches its idle exit. The next resolve
>   reads the backend again. Age is counted on both the monotonic clock and
>   the wall clock, and the entry is a miss when either reaches the max age:
>   the monotonic clock does not advance while the machine sleeps (macOS
>   `CLOCK_UPTIME_RAW`, Linux `CLOCK_MONOTONIC`), so after a lid-close the
>   wall clock bounds it. A wall clock now earlier than the fill (stepped
>   back) is also a miss. The default is 600 s (provisional, plan §6
>   point 1). `trusty-secrets serve --cache-max-age-secs N` sets it;
>   `TRUSTY_SECRETS_CACHE_MAX_AGE_SECS` may only shorten it, because the
>   on-demand client passes the first spawner's environment to the shared
>   server.
> - Writes made outside the server: a value changed by `op`, the 1Password
>   app, Keeper or another machine is not seen by a running server while
>   its entry is cached. The old value answers until the entry reaches the
>   max age or the server exits, whichever comes first. Writes through
>   `secrets.set`, `secrets.delete` and `secrets.copy` evict at once.
> - Account file fingerprint: the settings an entry belongs to include a
>   stat fingerprint of the account machine config (device, inode, length,
>   mtime and ctime, of the path and of its symlink target). Any change to
>   that file drops the backend's entries, and a file replaced and replaced
>   back while the backend opens (A→B→A) counts as a change, so nothing read
>   in that window is stored. A filesystem with coarse timestamps can miss
>   an in-place rewrite of the same length within one timestamp tick; a
>   rename, which editors use to save, always changes the inode or ctime.
>   Off unix there is no fingerprint and nothing is cached.
> - Failures are still not cached. The idle exit is unchanged and is not
>   deferred while the cache holds values; the cache dies with the server.
> - Zeroize-on-drop (owner ruling Dd8, 2026-10-11): the cache keeps its own
>   copy of each value in a buffer that is overwritten with zeros when the
>   entry is dropped — by max age, by an eviction, by a settings or
>   fingerprint change, by a replacing insert, and with the whole cache when
>   the server exits. This covers the cache's copies only. A value still
>   passes through the backend CLI's output, the `SecretValue` a resolve
>   returns, and the response buffer, and those are not zeroed.
> - Core dumps (ruling Dd8): the server sets `RLIMIT_CORE` to 0, soft and
>   hard, first thing at start, before it reads the 1Password token or any
>   secret, on every unix build. It fails closed: if the limit cannot be
>   set, or reads back other than (0, 0), the binary exits 1 without
>   serving. Lowering a limit needs no privilege, so this does not fail on
>   a working system.

```rust
/// Populated once per `tm` session (daemon-side) or once per process (a bare
/// `tm secrets` CLI invocation with no daemon), from exactly one backend
/// call per key on first need — never re-probed, never re-prompted.
pub struct SessionSecretCache { /* vault -> key -> Secret<String>, process-lifetime */ }

impl SessionSecretCache {
    pub fn preload(&self, backend: &dyn SecretsBackend, vault: &ProjectVault) -> Result<usize, SecretsError>; // called at SessionStart (§10.4)
    pub fn resolve(&self, reference: &SecretRef) -> Result<Secret<String>, SecretsError>; // fills on first use if `preload` was skipped
    pub fn known_values(&self) -> Vec<String>; // for scrub_secrets — mirrors `resolved_secret_values()` (mod.rs:95) exactly, extended to this cache
}
```

Backed by a `OnceCell`-per-vault the same way `KeyringStore`'s
`PROBE_RESULT` (`keyring_store.rs:41`) is a process-wide, once-only cache —
same pattern, same rationale (§9's "populate once, never re-probe" contract),
scaled from one boolean to one map. A locked backend (denied biometric,
expired `op` session) surfaces as `SecretsError::BackendLocked` on the
*first* call in the session and is not silently retried per key — one prompt,
one outcome, for the whole session, matching the owner's "biometric/passwords
only requested once" requirement verbatim.

### 8.5 `SecretsError`

```rust
pub enum SecretsError {
    BackendUnavailable { backend: &'static str, detail: String }, // CLI not on PATH, keychain probe failed
    BackendLocked { backend: &'static str },                       // unlock declined/expired — surfaces once per session (§8.4)
    NotFound { vault: String, key: String },
    Io { detail: String },       // subprocess spawn/exit failure, never carries stdout/stderr verbatim (could hold a value)
    Parse { detail: String },    // CLI output shape changed
}
```

Every variant is `Debug`/`Display`-safe by construction — none carries a
`String` sourced from a resolved value; `Io`'s `detail` is a fixed message
plus exit code, never the child's captured output (which is exactly the
surface T-3 already scrubs before it becomes visible anywhere).

---

## 9. `tm secrets` Command Grammar

```
tm secrets configure                          # detect backends (§7), prompt for machine or project-level choice, write §6 config
tm secrets import <path> [group]               # bulk-load a dotenv file's KEY=VALUE pairs into the project scope; never deletes the source file (§13 Q2)
                                               # prints key names only, no value and no mask; skips and names each secret:// reference
                                               # a syntax error names the line number, never its text, and stores nothing
                                               # a key that fails is named and the rest continue; any failure exits non-zero
tm secrets set KEY [group] [--value -]         # upsert one key; value from the clipboard by default, or stdin with `--value -`; never argv
                                               # an empty clipboard is an error: non-zero exit, nothing stored
                                               # the paste tool runs from fixed system directories, never PATH; past 5 s
                                               # it and its process group are killed, and text over 1 MiB is refused (#7524)
                                               # confirms "(new)" or "(updated)", KEY and mask_secret (§15.6, #10394): first 4 + last 5
                                               # characters and the length at 16+; last 5 and the length at 10-15; length only under 10
tm secrets list                                # key NAMES, length and updated_at per scope — never values (mirrors KeyStore::list, mod.rs:171)
tm secrets remove KEY [group]                  # delete one project-scope key; a key the scope does not hold is named and exits non-zero
tm secrets copy --from <backend> --to <backend> [KEY...]
                                               # copies the named keys (or the whole project scope, if none named) from one backend to another
                                               # for the ACTIVE project; reads each value in-process and writes it to the destination
                                               # backend without ever printing it — the owner's "copy vars between stores" requirement
                                               # a key not copied (absent from the source, refused by the destination) is named; exits non-zero
tm secrets copy --from keychain --from-service <S> --from-account <A> --to <backend> KEY
tm secrets copy --from <backend> --from-vault <VAULT> --from-key <K> --to <backend> KEY
                                               # #10998: copies ONE value from a named source into the project scope as KEY:
                                               # any Keychain item (service S, account A), or key K of any trusty vault on
                                               # --from (the owner vault, another project's vault). The value moves inside
                                               # the server only; tm sends and prints names. A Keychain service starting
                                               # `trusty` is refused — name a trusty key with --from-vault, so its agent deny
                                               # is checked. Unknown or unreadable source: a typed error, exit non-zero
tm secrets doctor                              # calls secrets.doctor (§7), renders the table with each unavailable backend's reason and fix
                                               # exits non-zero when the selected backend is unavailable; when the server refused the
                                               # project (the machine default's report is still printed); and, under CI=true (or CI=1),
                                               # when the selected backend is 1Password with no OP_SERVICE_ACCOUNT_TOKEN at server start
tm secrets exec [--env NAME=KEY]... [--stdin KEY] -- <command...>
                                               # resolves each named KEY from the active vault and injects the VALUE into the child's
                                               # environment (--env) or stdin (--stdin) only — never into <command...>'s own argv, never
                                               # echoed by tm itself. Example: `tm secrets exec --stdin GH_TOKEN -- gh auth login --with-token`
                                               # Example: `tm secrets exec --env GH_TOKEN=GH_TOKEN -- gh pr list`
tm secrets exec --dotenv .env -- <command...>  # parses .env, resolves each secret:// value, injects only the resolved values (§15.8 tier 2)
```

**Typed secrets (amended 2026-10-24, owner ruling D3b,
[#10237](https://github.com/bobmatnyc/trusty-tools/issues/10237); S15).** The
type, its probes and their contract are §15.11. The grammar gains:

```
tm secrets set KEY [group] [--value -] [--type ID]
                                               # ID is a v1 type id (§15.11.3); an unknown id is refused, nothing stored
                                               # without --type: propose a type and confirm on a TTY, else leave the key untyped
tm secrets import <path> [group] [--type ID]   # applies ID to every imported key; same inference rule without it
tm secrets list [--type ID] [--untyped]        # adds a TYPE column: the type id, or `-` when untyped
tm secrets set-type KEY TYPE [group]           # changes the type, never the value (secrets.set_type)
tm secrets type --suggest                      # proposes types from key NAMES only, reads no value; applies each on confirmation
tm secrets test KEY [group] [--probe NAME] [--json]
                                               # runs the type's default probes (reach, auth, then whoami or server_info), or one
                                               # NAME: reach | auth | whoami | whereis | server_info
                                               # one line per probe: probe, status, elapsed, facts; never a value, and no --show
                                               # exit 0 all ok, 1 a probe ran and failed, 2 usage error or refusal, 3 internal fault
tm secrets query KEY [group] [--sql -|--sql "<text>"] [--limit N] [--json|--tsv]
                                               # postgres_url keys only; one guarded read-only statement (§15.11.3)
                                               # SQL from stdin by default (SQL is not secret); --limit at most 200; --tsv is the default
                                               # same exit codes as `test`
```

`test`, `query` and `set-type` take `--project-path` and `--scope
project|owner` like the other verbs. No `check` alias is added (Q7).

**`add` → `set` (amended 2026-10-01, from the 2026-09-17 rulings).** The
owner ruled "let's just use 'set', remove 'add'" and "make --paste the
default, throw an error if there is no value in the clipboard". `set` is the
one write verb and upserts. The optional positional `group` label namespaces
the key: the entry key is `<group>.<KEY>`, and a group is 1–16 characters of
`[A-Za-z0-9_-]`. A group holds no `.`, so the same KEY and group always
resolve to the same entry. `set`, `remove`, `import` and `copy` write the
project scope only; the owner scope is set from the console (§15.3). Every
CLI verb is a thin layer over the `trusty-secrets` crate (§15.2,
[#7521](https://github.com/bobmatnyc/trusty-tools/issues/7521)).

**The `!tm secrets add` bang command is retired.** A value typed after `!`
lands in the transcript and reaches the model API — the leak this service
exists to close. Value entry goes through the console page (§15.6) or the
clipboard, never a session prompt.

**`tm secrets exec` is the "integrate with `gh` without exposing the
password" seam the owner asked for.** It is the CLI-level sibling of §9.5's
daemon-side `secret://` env-map resolution: the CLI form is for an
interactive or scripted shell; the daemon form is for a spawn issued
programmatically (a workflow step, an MCP tool). Amended 2026-10-10
([#9621](https://github.com/bobmatnyc/trusty-tools/issues/9621)): `exec` does
not resolve in-process. It is grant-by-pid: tm spawns a helper, calls
`secrets.grant` for the helper's pid, and the helper reads each value with
`secrets.resolve` and then execs the command in place (§10.5, §15.8). Under a
Claude Code parent the server grants any in-scope key not denied to agents
(§15.8, #10386).

### 9.5 Daemon-side: `secret://` in a subprocess env map

The shared subprocess helper `gh.rs` extends (§8.2) generalizes to every
trusty-* consumer that spawns a child with an explicit env map — `git`, `gh`,
future `op`/`keeper` calls themselves. Any value in that map of the shape
`secret://<project>/<KEY>` is resolved through `SessionSecretCache` **at
spawn time**, substituted into the literal `Command::env()` call, and never
otherwise materialized — the caller that built the env map holds only the
reference string, satisfying the same use-time-resolution discipline DOC-45
`C-8.4` already requires of `authority::resolve` (`authority.rs:8-13`).
Redaction: the helper collects `SessionSecretCache::known_values()` before
spawning and applies `scrub_secrets` to every line of captured stdout/stderr
before it is returned to *any* caller — daemon-side workflow output included,
not just `tm secrets exec`'s — closing the same leak class `task_runner.rs`
already closed for the flat credential store.

The CLI form does not resolve this way (amended 2026-10-10, #9621). It is
grant-by-pid: the grant names the pid of the process that becomes the
command, the server checks every `secrets.resolve` against that pid and its
descendants, and tm revokes the grant when the command exits (§10.5).

---

## 10. Daemon Integration

### 10.1 Session-start preload — withdrawn 2026-10-01

> **Amended 2026-10-01.** There is no session-start preload. The tm daemon
> does no secrets work at start, at `SessionStart`, or in the background.
> Values resolve lazily, on use (§15.5), and only CLI-backed sources cache
> (§8.4). The reason is the owner ruling "Should be lightweight and fast"
> ([#7517](https://github.com/bobmatnyc/trusty-tools/issues/7517#issuecomment-5941463665));
> [#7522](https://github.com/bobmatnyc/trusty-tools/issues/7522) drops the
> preload from its scope (§15.10). The 2026-09-11 text follows for the record.

`tm hook`'s existing `event == "SessionStart"` branch (`misc.rs:547`) gains a
second one-time action alongside the #7245 savings-row emission already
there: resolve the active project (the same git-remote-derived identity
§6.3 already uses), read its `secrets.backend` (§6.1), and call
`SessionSecretCache::preload`. A locked/unavailable backend logs a single
warning naming the backend and proceeds with an empty cache — never blocks
session start, matching the resolver's existing "degrade, don't break"
posture (`resolver.rs:74-81`, `default_store`'s own fallback chain).

### 10.2 `tm secrets` and MCP: a reference-returning tool, not a value-returning one

A new tool, `secrets_get_ref`, joins the daemon's MCP catalog
(`crates/trusty-mpm/src/mcp/tools/mod.rs` — the pattern is `mod.rs`'s thin
facade plus a new `secrets.rs` leaf, matching how `disk.rs` was added for
Disk in #6927) alongside `secrets_list`. `secrets_get_ref` stays in the tm daemon's MCP catalog as a client of the trusty-secrets socket and returns references, never values (ruling 34, 2026-10-05). Both return only names/references
and metadata (`backend`, `imported_at`, `present: bool`) — never a value —
the same non-goal DOC-64 states for its panel. A tool that resolves an actual
*value* into a subprocess environment (the MCP equivalent of `tm secrets
exec`) is deliberately **not** exposed to the model at all: value resolution
happens only in Rust code that builds a subprocess env map or an HTTP client
(§9.5), never through a tool call whose `ToolResult` an LLM turn could echo.
Amended 2026-10-01: the value-returning `secrets.resolve` UDS method (§15.8
tier 3) has no MCP tool and no console route.

**`secrets_get_ref` as built (#7522).** Arguments: `project`, an absolute
path to the checkout, and `key`, a key name or a `secret://` reference.
The tool calls `secrets.scopes`, then `secrets.list` on each candidate vault
(project first, then owner, per §15.3), then `secrets.doctor`. Its answer
is `{reference, key, present, scope, vault, backend, imported_at}`.
`backend` is the backend the project's config selects, because the
names-only index records no per-key backend. `imported_at` is the index
row's `updated_at`. The tool drops the row's length and its "agents may
use" flag. An unknown key is `present: false`, not an error. Nothing calls
the socket at session start. `secrets_list` is not built yet.

**`secrets_test` and `secrets_query` (amended 2026-10-24, owner ruling D3b,
[#10237](https://github.com/bobmatnyc/trusty-tools/issues/10237); S15).** Two
tools join `secrets_get_ref`. Each returns a verdict, never a value, so the
rule above holds: neither has a parameter or an output field that carries a
value.

- `secrets_test` `{project, key, probe?}` returns a `ProbeResult`
  (§15.11.5). Closed schema.
- `secrets_query` `{project, key, sql, limit?}` returns a `ProbeResult` with
  `rows`. Closed schema. A key whose type is not `postgres_url` is
  `type_mismatch`.
- `secrets_get_ref` adds `type` to its answer (`RefAnswer`,
  `crates/trusty-mpm/src/secrets_client/get_ref.rs:66`).

Both tools call `secrets.test` with `agent_caller: true`, so the
agent deny gate (#10386) applies on the stdio and the loopback `POST /rpc` paths
alike (§15.11.5, "Agent gate").

### 10.3 Where session state lives

`SessionSecretCache` is per-daemon-session state, held the same place a
managed session's other per-session state lives (the session record
`session_manager` already tracks, cited at `crates/trusty-mpm/src/session_manager/hook_sync.rs:25-56`
for the analogous `SessionStart`→session-record binding) — not persisted to
disk, dropped when the session ends, and never serialized into a session
snapshot (`.trusty-mpm/sessions/*.md` files were tracked in git when this was
written; the owner ruling of 2026-09-13 gitignores them instead, and a cache
entry must never reach one either way).

### 10.5 `tm secrets exec`: grant-by-pid, scrubbing and revoke

Amended 2026-10-10 ([#9621](https://github.com/bobmatnyc/trusty-tools/issues/9621),
Architect rulings Q1–Q4). This PR ships tier 1 of §15.8 — `--env NAME=KEY` and
`--stdin KEY`; `--dotenv` (tier 2) is a later slice.

**Steps.**

1. tm spawns itself as a hidden helper, `tm secrets __exec-stub`, in a new
   process group. The helper inherits two pipes by fd number: the token pipe
   and the report pipe. Its argv holds names and fd numbers only.
2. tm calls `secrets.grant` with the project, the helper's pid (never tm's
   own), every named key and a TTL of 3600 s.
3. tm writes the token to the token pipe and closes it. The helper waits on
   that pipe, so it cannot resolve or exec before the grant exists.
4. The helper calls `secrets.resolve` once per key; its socket peer pid is
   the granted pid. It sends every value back to tm on the report pipe (for
   the scrubber), hands the token on as a read-only fd on an unlinked file
   (below), puts that fd's number in `TRUSTY_SECRETS_TOKEN_FD`, and execs
   the command in place with each `--env` value set. The pid, and so the
   grant, does not change.
5. tm writes the `--stdin` value to the command's stdin and closes it, then
   waits for the command.
6. tm calls `secrets.revoke` and exits with the command's status, or 128 +
   the signal that ended it.

Each key is resolved once and leaves one audit record.

**Token hand-down** (#9071 S10, Option B; Bob D64 and Architect rulings,
2026-10-13). The tm-to-helper hop stays a pipe, because the token does not
exist until the helper's pid is granted. The helper-to-command hop is a file:

1. The helper creates `<temp dir>/tm-grant-<random>/`, mode 0700, and in it
   an empty file, `O_EXCL`, mode 0600.
2. It opens the file a second time, read-only, then unlinks it. Only after
   the name is gone does it write the 64-byte token through the first fd and
   close that fd.
3. It removes the directory, moves the read-only fd to the lowest free
   number above 2 (a POSIX shell's `<&N` takes one digit), and clears
   close-on-exec on it.
   Any failed step ends the helper with exit 1 before exec; it never falls
   back to a pipe.

A client reads the token with `pread` at offset 0, which consumes nothing,
so the command, its siblings and its descendants all resolve on the one
grant: in `sh -c 'migrate && serve'`, both commands resolve. A descendant
holds a read-only fd, so it cannot rewrite the token for the others. A
client refuses an fd that is not read-only, not a regular file, still named
by a path, or not exactly 64 bytes. The grant stays reusable, as before:
the server spends only a one-shot grant, and tm asks for none.

A helper killed between create and unlink leaves its directory: a 0600 file
in a 0700 directory, holding a token that is already dead (tm revokes on
the helper's exit, and the server refuses a pid that is gone). Before it
spawns the helper, `tm secrets exec` removes this user's `tm-grant-*`
directories in the temp dir that are mode 0700 and older than the 3600 s
grant TTL, by `lstat`, never following a link.

**Fails closed.** A refused grant (including `agent_use_refused`), a missing
or malformed token, a helper that dies before exec, and any key that does
not resolve all end the same way: tm kills the helper's process group, runs
nothing, revokes a grant that exists, and exits 1 with fixed text that names
at most a key, never a value.

**Revoke.** tm revokes on a normal exit, when the command is killed by a
signal, when the helper dies before exec, and when tm itself gets SIGINT,
SIGTERM or SIGHUP. tm forwards such a signal to the command's group, waits,
and sends SIGKILL to the group on a second signal or after 5 s. When tm owns
the terminal it hands it to the command's group, so terminal keys reach the
command, and takes it back afterwards.

**Scrubbing.** When stdout is not a terminal, tm pipes the command's stdout
and stderr and removes every injected value of 8 characters or more, as
`[REDACTED]`. It works on bytes and holds back a tail that could still grow
into a value, so a value split across two reads is still removed. When
stdout is a terminal, both streams are inherited and nothing is scrubbed:
terminal output is not captured (§3 G-6).

**Known limits.**

- Tier 1 puts values in the command's environment by design. Any process of
  the same user can read it, through `ps eww` on macOS or
  `/proc/<pid>/environ` on Linux, for as long as the command runs.
- Output on a terminal is not scrubbed, and a value under 8 characters is
  never scrubbed.
- The grant lasts at most 3600 s (the server's cap) and is not renewed. Its
  expiry affects only tier-3 resolves the command makes after exec; values
  already in its environment stay.
- When tm is killed with SIGKILL, it cannot revoke. The server's dead-child
  prune ([#9645](https://github.com/bobmatnyc/trusty-tools/pull/9645)) and
  the TTL remove the grant. The same holds for a grant that completes on the
  server after tm was stopped mid-grant.
- The token fd is inherited by every descendant of the command, siblings
  included, within the same keys, until revoke or the TTL. A process that
  is no longer a descendant (daemonized, reparented) is refused by the
  server's ancestry check, whatever token it holds. A program that closes
  inherited fds before it spawns a child (Python's `subprocess` default)
  must pass the fd on for that child to resolve.
- Ctrl-Z stops the command, not tm.
- tm waits for end of stream on the scrubbed pipes, so a background process
  that keeps them open keeps tm waiting. The grant is revoked before that
  wait, and tm takes the terminal back from the command's group once the
  command exits, so a terminal Ctrl-C reaches tm. SIGINT (a terminal Ctrl-C
  included), SIGTERM or SIGHUP still ends tm during the wait: tm sends the
  signal to the command's process group and exits with 128 + the signal.

---

## 11. Consumers and Migration

> **Amended 2026-10-01.** Consumers depend on the `trusty-secrets` crate
> (§15.2): `api` for names and types, `store` for in-process resolution.
> UDS resolution inside an exec grant (§15.8) needs no feature; the caller
> links its own UDS client over the `api` types (owner ruling Df0, #9066).

- **`tm`** reaches the cache directly (in-process, same binary).
- **`trusty-agents`** and **`trusty-code`** reach it exactly the way they
  reach today's flat credential store: through `trusty_common::credentials`
  re-exports (`resolve`, `resolve_key`, and this document's new
  `secrets::resolve_from_vault` alongside them) — no new dependency edge, no
  second entry point, per this repo's common-entry-point rule and DOC-45
  `C-3.3`.
- **Migration from `FileKeyStore`.** `FileKeyStore` remains the fallback
  tier DOC-45 §11 already specifies for the flat, non-project-scoped
  credential store (inference provider keys, channel tokens); it is not
  superseded. A project that opts into `tm secrets` for *project* variables
  is layering a second, namespaced concern on top, not replacing the first —
  `resolve_key`'s 3-tier precedence (env > `.env.local` > flat store) is
  untouched. `tm secrets import` is additive: it moves rows from a
  `.env`/`.env.local` file into a project vault; it does not read or migrate
  `FileKeyStore`'s existing rows (a future `tm secrets copy --from file
  --to keychain` could, but is out of scope here — §13).

---

## 12. Test Plan

Per the workspace's [Rust Test Ladder](../../CLAUDE.md#rust-test-ladder--how-much-testing-this-change-needs),
a new cross-crate security-sensitive surface is **rung 5**: rung-4 dependent
coverage plus failure-path/concurrency tests and a `code-critic` round.

| Area | Test | Mirrors |
|---|---|---|
| `Secret`-shape safety for the whole vault cache | Compile-time `AmbiguousIfImpl` assertions that `SessionSecretCache` cannot be `Serialize`/`Clone` as a whole, and that a resolved value is only ever `Secret<String>` | `secret.rs:148-183`'s `not_serialize_not_clone` |
| Redaction completeness | Property test: for every specimen value the cache holds, `scrub_secrets` output contains no substring ≥3 chars of any of them, across resolved-value permutations | `secret.rs:267-291`, `push_stderr_tail`'s existing redaction tests (`task_runner.rs` test list) |
| `tm secrets exec` argv isolation | Spawn a child with `tm secrets exec --env FOO=BAR -- printenv`, capture the **parent's** view of `/proc/<pid>/cmdline` (or `ps -o command` on macOS) for the child, assert the resolved value is absent from it while `printenv` (reading its own env) still sees it | New — the owner's explicit "absent from argv" requirement |
| Hook payload scrub | Construct a `PreToolUse` payload whose `tool_input.command` is exactly a `tm secrets exec` invocation, assert the daemon's logged/forwarded copy of that payload never contains a resolved value (only ever the `KEY` name, since the value was never placed in `command` text — §9.5) | New — the owner's "absent from the hook's tool_input" requirement |
| Captured output scrub | Run a fixture child that deliberately echoes an injected env value to stdout via `tm secrets exec`, assert the value returned to the caller/logged is redacted | New, generalizing `stderr_tail_redacts_a_known_credential`'s pattern to this cache |
| Single-unlock-per-session | `MemoryBackend` test double that panics on a second unlock call; two `resolve` calls in the same session must not trigger it twice | New; parallels `KeyringStore`'s existing `probe_is_cached_across_instances` (`keyring_store.rs:155-160`) |
| Backend detection | Fixture `PATH` containing a fake `op`/`keeper` shim and a fake socket path, assert `detect_backends()` reports `Installed`/`Running` correctly per tool and `Unsupported` for the listed-but-unimplemented tools (`bw`, `vault`, `pass`, `gopass`, `doppler`, `infisical`) without any real network or unlock call | New, in the spirit of `keyring_store.rs`'s "probe never touches a real keychain in tests" discipline |
| Precedence: project config over machine default | `MemoryKeyStore`-style hermetic config resolution test: project config present → its backend wins; absent → machine default; both absent → `keychain` | Parallels `resolver_tests::env_beats_store` et al. (`resolver.rs:172-243`) |
| `copy` never observes the destination write partially applied | Interrupt (simulated backend error) mid-copy of N keys; assert already-written keys are reported and no value appears in the error text. Exception: a destination entry whose index publish and compensating delete both fail aborts the copy with `orphaned_backend_entry` and no copied list; keys copied before it stay visible through `secrets.list`. See [#9065](https://github.com/bobmatnyc/trusty-tools/issues/9065) | New — DOC-45-style honesty about partial-failure states |
| No value reaches the console (2026-10-01) | Drive every `secrets.*` method through the `secrets_uds` bridge with a specimen value; assert no response body, error body or log line contains it | New — PRD-SECRETS-10 |
| Fixed error text (2026-10-01) | Send a malformed `secrets.set` whose bad field holds a specimen value; assert the error text is the fixed string and omits the specimen | New — the echo at `router.rs:144` |
| `mask_secret` (2026-10-28, #10394) | Table test at lengths 0, 9, 10, 15, 16 and a multi-byte value: under 10 characters yields the length only; 10 to 15 yields the last 5 and the length; 16 or more yields the first 4, the last 5 and the length; `redact_secret`'s 4-character output is unchanged | New; `redact_secret_short_inputs_table` stays green |
| Browser hardening (2026-10-01) | Requests with a foreign Origin, no Origin, a foreign Host, or a missing/stale anti-CSRF header get 403 on every secrets route | New — S3a |
| Tailnet gate (2026-10-01) | A `tailscale whois` stub returns another login, a tagged node, and the same login; only the same login passes. A loopback request carrying a `Tailscale-*` header gets 403 | New — S3b, [#9035](https://github.com/bobmatnyc/trusty-tools/issues/9035) |
| Exec grant (2026-10-01) | `secrets.resolve` refuses an unknown token, an expired token, a key outside the grant, and a caller pid outside the granted tree; accepts the child and a grandchild | New — S8 |
| Agents-may-use flag (2026-10-01) | Under a fake Claude Code ancestor, `exec` refuses an unflagged key and injects a flagged one; setting a Claude Code env marker alone changes no decision | New — S4 + S8 |
| Consumer rung-4 coverage | `cargo check --workspace`, then `cargo test -p trusty-agents --no-fail-fast` and `cargo test -p trusty-code --no-fail-fast` (or feature-scoped equivalents) once either consumer calls the new resolution path | This repo's cross-crate rung 4 |

---

## 13. Open Questions for the Owner

> **Status 2026-10-01.** All six questions below are resolved; the dated
> answer follows each one. Questions still open after the 2026-10-01
> amendment live in [PRD-SECRETS-01](../prd/PRD-SECRETS-01-console-secrets.md#open-questions).

1. **First backend to implement.** This document specifies all three
   (`keychain`, `onepassword`, `keeper`) at the API/CLI-grammar level, but
   `keychain` is the only one with zero new subprocess surface (it reuses
   `KeyringStore` verbatim) and is already the shipped default (§6.1) —
   recommend it ships first, with `onepassword`/`keeper` as the next two
   PRs. Confirm or reorder.
   **Resolved 2026-10-01** ([#7517](https://github.com/bobmatnyc/trusty-tools/issues/7517#issuecomment-5941463665)):
   Keychain first through the console page, then one PR per integration —
   1Password, Vercel, GitHub Actions, Keeper (§15.9).
2. **`.env`/`.env.local` deletion after import.** §9's `tm secrets import`
   is specified as non-destructive (never deletes the source file). Should
   it offer `--delete-after` once every imported key round-trips
   successfully, or is leaving the plaintext file in place (git-ignored, per
   existing convention) always the right default?
   **Resolved 2026-09-11** ([#7517](https://github.com/bobmatnyc/trusty-tools/issues/7517#issuecomment-5641469215)):
   a source file is never deleted after import.
3. **Reference syntax.** `secret://<project>/<KEY>` (used throughout this
   document, parallel to `CredentialRef`'s `provider/qualifier` shape) versus
   `${tm:KEY}` (shorter, shell-familiar, ambiguous with actual shell
   expansion when pasted into a script). Pick one canonical form; the other
   can remain a display alias at most.
   **Resolved by the 2026-10-01 design** (§15.3): `secret://KEY` and the
   explicit `secret://<owner>[/<repo>]/KEY`. `${tm:KEY}` is not used.
4. **Headless/CI behaviour.** `OP_SERVICE_ACCOUNT_TOKEN` and a Keeper KSM
   config both work headlessly by the external tool's own design (§7). Should
   `tm secrets doctor` in a detected-CI environment (`CI=true`) fail loudly
   when a project's configured backend has no headless credential present,
   rather than silently degrading to an empty cache (§10.1)?
   **Resolved 2026-09-12** ([#7517](https://github.com/bobmatnyc/trusty-tools/issues/7517#issuecomment-5643081215)):
   accept a service-account token from an environment variable for
   1Password and Keeper; with no token, fail closed with a clear error.
   **Amended for Keeper by #7519 P3** (§8.2): Keeper has no token path;
   headless use needs a prior human device approval and persistent login,
   and without them every call fails closed as `backend_locked`.
   **Doctor exit status, owner ruling 2026-10-07 (#7519 P4, d4):** under
   `CI=true`, `tm secrets doctor` exits non-zero when the selected backend is
   1Password and `OP_SERVICE_ACCOUNT_TOKEN` was not set when the secrets
   server started. Keeper and the Keychain are not judged, because doctor
   cannot detect device approval or an unlocked Keychain without a spawn.
   A project the server refuses (no checkout, no remote, a remote off
   github.com) also exits non-zero, after the machine default's report.
5. **Cross-project vault sharing.** §6.3's default vault name is per-repo. Is
   an explicit `secrets.vault:` override (already in §6.1's example) the only
   sanctioned way to share one vault across repos, or should a monorepo-style
   `trusty/<owner>/<org-wide-name>` convention exist too?
   **Resolved 2026-09-23** ([#7517](https://github.com/bobmatnyc/trusty-tools/issues/7517#issuecomment-5802789914)):
   explicit `secrets.vault` override only. The 2026-10-01 owner vault
   (§15.3) covers sharing across one owner's repos.
   **Narrowed 2026-10-06 by owner ruling 06 R2
   ([#9328](https://github.com/bobmatnyc/trusty-tools/issues/9328)):** the
   override in the tracked project file may share a vault only among one
   owner's repos (`trusty/<owner>/<name>`). Sharing across owners needs the
   machine config's `secrets.project_vaults` (§6.1).
6. **`tm secrets copy`'s scope.** Confirmed in-scope: moving a project's own
   vault contents between backends. Out of scope unless the owner says
   otherwise: copying between two *different* projects' vaults, which is a
   distinct, more sensitive operation (crosses the DOC-45 §12
   project-trust boundary) and is not requested here.
   **Resolved 2026-09-23** ([#7517](https://github.com/bobmatnyc/trusty-tools/issues/7517#issuecomment-5802789914)):
   `copy` stays in-project.
   **Relaxed 2026-11-10 for the source side** (owner ruling 22:22Z,
   [#10998](https://github.com/bobmatnyc/trusty-tools/issues/10998)): "We're
   operating on the assumption of unitary machine. A user has access to all
   the secrets on their machine. So copying a secret between one another is a
   user allowable action, does not require agents to look at the secret."
   The destination stays the caller's own project vault. A `secrets.copy`
   with `source` reads one key from any Keychain item (service, account) or
   any trusty vault key — the owner vault or another project's — and writes
   it under the one destination key named. v1 is a copy, never a reference:
   a `secret://` reference to a foreign store in a tracked file would reopen
   ruling 06 R1, and the `secret://` grammar is unchanged. The per-key agent
   deny (§15.8) still binds agent callers on both sides. A named copy to a
   sync target is `unsupported` in v1: copy into the project vault, then
   push.

---

## 14. Summary of Owner Amendments Folded In (2026-09-11)

For traceability, every clause below responds to a verbatim owner instruction
received while this document was drafted:

- "Each project can pick its own preferred store, and also copy vars between
  stores" → §6.1 (per-project backend), §9 `tm secrets copy` (§3 G-3).
- "By default the store should be the machine's encrypted store" → §6.1's
  three-tier precedence, `keychain` as the shipped default (§3 G-2).
- "Let's make the store accessible to integration tools like gh so we can
  login without exposing pw (through bash calls)" → §9 `tm secrets exec`,
  §9.5 daemon-side `secret://` env-map resolution, §4 T-3's redaction table,
  §12's argv/hook-payload/output negative tests.
- "The secrets manager should also auto-detect any secrets management tools
  running locally" → §7 `detect_backends`, §9 `tm secrets doctor`, §12's
  detection fixture test.

---

## 15. Console Secrets Service (amendment 2026-10-01)

Product requirements: [PRD-SECRETS-01](../prd/PRD-SECRETS-01-console-secrets.md).
Design record: [#7517, 2026-10-01 design and owner answers](https://github.com/bobmatnyc/trusty-tools/issues/7517#issuecomment-5941463665).
Source citations below are pinned to commit `51d28c2562`.

**Daemon, defined.** "Daemon" here means a resident, supervised process started at login or by launchd. An on-demand trusty-secrets socket that spawns on the first call, holds no background task and exits when idle is not a daemon (owner ruling 28, 2026-10-02; ADR-0034 pattern).
Owner ruling 24 (2026-10-02) moves hosting of the `secrets.*` methods from the tm daemon to the trusty-secrets on-demand socket, with tm and console as clients.

### 15.1 What changed and why

The owner directed (2026-10-01, verbatim): *"Secrets should be its own
service in dashboard. Devs should be able to add secrets to any project or
owner using the console interface, solving the issue of secrets in
transcripts once and for all."*

Three constraints followed the same day: *"Secrets doesn't need to be a
daemon. A crate accessed over UDS"*, *"Should be lightweight and fast."*, and
integrations with *"keychain, 1P, keeper, Vercel etc."* and *"programming
languages."*

The result:

- Value entry moves out of the session and into a console page (§15.6).
- The design ships as a library crate that serves its own on-demand socket; the tm daemon and the console are clients (§15.2, owner ruling 24, 2026-10-02).
- Secrets gain an owner scope beside the project scope (§15.3).
- Nothing resolves at startup (§15.5).
- App code reads secrets through three language tiers (§15.8).

Sections amended in place: §3 G-4, §3.1, §4 T-2/T-3, §5, §6.1, §7, §8.1,
§8.2, §8.4, §9, §10.1, §10.2, §11, §12, §13. Implementation starts after the
search dashboard backend items
([#9028](https://github.com/bobmatnyc/trusty-tools/issues/9028),
[#9029](https://github.com/bobmatnyc/trusty-tools/issues/9029),
[#9030](https://github.com/bobmatnyc/trusty-tools/issues/9030)) finish
(owner ruling 2026-10-01,
[#7517](https://github.com/bobmatnyc/trusty-tools/issues/7517#issuecomment-5940894224)).

### 15.2 The `trusty-secrets` crate and its host

A new library crate, `trusty-secrets`, holds the store abstraction, scope
resolution, masking and the exec-grant logic. It has these library features
(`server`, the socket, is described under **Host** below):

| Feature | Contents | Who depends on it |
|---|---|---|
| `api` | Key names, scope and method types only. No store code. | trusty-console's bridge (with `ancestry`), any caller that only names keys |
| `store` | `SecretBackend` implementations, scope resolution, `mask_secret`, the CLI-source cache | The tm daemon and the `tm` CLI |
| `ancestry` | The process-ancestry walk alone: `ProcessTable`, `OsProcessTable`, `has_agent_ancestor`. std, `thiserror` and `libc`; no store, keychain, server or trusty-common (#9066). | trusty-console's bridge (with `api`); `server` includes it |

There is no `client` feature (owner ruling Df0, 2026-10-11). A caller that
dials the socket links its own `trusty-common`; `api` is the wire vocabulary
it shares.

**Host (owner ruling 24, 2026-10-02).** `trusty-secrets` owns and serves its
own on-demand socket. The tm daemon and the console are clients of that socket;
neither hosts a `secrets.*` method. The socket spawns on the first call, holds
no background task and exits when idle, so it is not a daemon (owner ruling 28).
There is no new resident daemon and no TCP listener. The socket is ~/.trusty-tools/trusty-secrets/secrets.sock under a 0700 parent directory, bound with trusty-common `prepare_socket_dir` plus `bind_singleton_hardened`. Clients spawn it on demand through `uds::on_demand`; there is no launchd job. It exits after 60 s idle, with an env override (name per S2) (ruling 31, 2026-10-05).
An earlier draft placed the methods on the tm daemon's existing UDS socket
(`build_router`); ruling 24 supersedes that placement.

**Methods.**

| Method | Does | Returns |
|---|---|---|
| `secrets.scopes` | Lists the owner and project scopes a caller can pick | Scope names |
| `secrets.list` | Lists keys in one scope | Name, length, `updated_at`, `agents_may_use` (no agent deny, #10386) — never a value |
| `secrets.set` | Upserts one key | `new` or `updated`, plus `mask_secret` output, once |
| `secrets.delete` | Removes one key | Confirmation |
| `secrets.copy` | Copies keys between backends inside one project (§13 Q6); with `source`, one key from a named Keychain item or trusty vault key into the project vault (#10998) | Names copied, names failed; a named copy that fails is its typed error |
| `secrets.doctor` | Runs `detect_backends` (§7) | The detection table |
| `secrets.grant` | Registers an exec grant for a child process (§15.8, S8) | The grant token, its expiry and TTL |
| `secrets.resolve` | Returns one value to an exec-granted caller (§15.8, S8) | A value — the only method that does |
| `secrets.revoke` | Removes an exec grant (§15.8, S8) | Whether a live grant matched |
| `secrets.set_agents_may_use` | Writes (`allowed: false`) or removes (`allowed: true`) one key's agent deny (§15.8, S8, #10386) | The vault, the key and `allowed` as set |
| `secrets.bridge.list`, `.set`, `.delete`, `.copy`, `.set_agents_may_use` | The direct method, run under the console's verdict on its HTTP client; verified console peer only (§15.6, S3a) | What the direct method returns |

**Request deadline and client wait (#7524 P2-M1).** The server gives each
request one whole-operation deadline, counted from its arrival: 120 s for
`secrets.set`, `secrets.delete`, `secrets.copy`, `secrets.grant`,
`secrets.resolve` and `secrets.set_agents_may_use`, which reach vendor CLIs
(#9070),
and 15 s for every other method. Every CLI call the request makes is bounded
by the time left; none starts after the deadline, and one still running then
is killed with its process group. A request that runs out answers
`deadline_exceeded` (-32079), whose text says a backend write already under
way may have landed; a `copy` instead lists in `failed` each key it did not
start and each key whose write the deadline cut short (§8.2). The client
waits the method's deadline plus 15 s. For CLI-backed calls (1Password,
Keeper) that means the server's reply always arrives, and a client timeout
is never followed by a silent commit. Each Keychain call is bounded too
(#7524 P2-L7): by `KEYCHAIN_CALL_TIMEOUT` (60 s), or by the time left before
the deadline when that is less, and none starts after the deadline. One that
blocks, for example on an unanswered Keychain access prompt, answers
`backend_timeout` (-32081), never a miss or a success. That call is abandoned,
not stopped: its thread stays blocked until the prompt ends, and a write it
started may still land then. Until it ends, every later call on the same
Keychain item answers `backend_timeout` at once, so the late write cannot
replace a newer one. A file backend call is not bounded by the deadline,
but the request is (#9572): 2 s past the deadline, a grace that lets a call
which honours the deadline give its own answer, it answers
`deadline_exceeded`, and the call, which no thread can cancel, keeps running
until it returns. Each
server process runs at most 64 method calls at once. A call holds its slot
until its thread finishes, not until its request answers, so calls that never
return hold at most 64 threads per server process; a request that waits for a
slot past its deadline answers `deadline_exceeded`, and a slot granted after
the deadline starts no call. At exit, on idle or a signal, the server waits
at most 2 s for running calls and then abandons any still stuck, so a write
such a call started may or may not land; the exit itself is never held.

**No method returns a value to the console.** `secrets.resolve` has no console
route (the bridge answers 501) and no MCP tool. `tm secrets exec` resolves
in-process through the `store` feature, so its values never cross a socket.

### 15.3 Scopes and references

| Scope | Vault | Who sets it |
|---|---|---|
| Project | `trusty/<owner>/<repo>` (§6.3) | Console or `tm secrets set` in the repo |
| Owner | `trusty/<owner>` | Console, picking the owner |

`<owner>` is the GitHub owner from the git remote. There is no machine scope.
A project key wins over an owner key with the same name (owner answers
2026-10-01).

**github.com only — owner ruling 06 R3, 2026-10-06
([#9328](https://github.com/bobmatnyc/trusty-tools/issues/9328)).** The vault
names carry no host, so a remote on any other host would map to a github.com
project's vaults. In 0.1.0 the `origin` remote must be on `github.com` in
one of these forms, each with or without `.git`:

- `https://[<userinfo>@]github.com[:<port>]/<owner>/<repo>`
- `ssh://[<user>@]github.com[:<port>]/<owner>/<repo>`, also spelled
  `git+ssh://` or `ssh+git://`
- scp form `[<user>@]github.com:<owner>/<repo>`

Any other host, any other scheme (`http://`, `git://`, `file://`, ...), and
any remote-helper URL holding `::` (`<helper>::<address>`) is refused with the
fixed `remote_host_unsupported` error, which names neither the host nor the
URL.
GitHub Enterprise Server support comes later and is additive; the host is
not added to vault names.

**Reference grammar.**

- `secret://KEY` — look up `KEY` in the names-only index: the project vault
  first, then the owner vault. A miss is `SecretsError::NotFound`.
- `secret://<owner>/KEY` — the owner vault, explicitly.
- `secret://<owner>/<repo>/KEY` — a project vault, explicitly.

**Own vaults only — owner ruling 06 R1, 2026-10-06
([#9328](https://github.com/bobmatnyc/trusty-tools/issues/9328)).** An
explicit form may name only a vault in the caller's own lookup order: the
project vault or its owner vault. Any other vault, including a sibling repo
of the same owner, is refused with `SecretsError::VaultOutOfScope`
(`vault_out_of_scope` on the wire) before the index or a backend is read; the
refusal carries no value. Without this rule, a `.env` edited in a pull
request to `DB=secret://victim/prod-repo/DB_URL` would inject another
project's secret. Cross-project access comes later, through the S8 grant
registry (§15.9).

The names-only index stores key names and per-key metadata. It stores no
plaintext (owner answer 2026-10-01).

### 15.4 `SecretBackend` and the integrations

One trait, `SecretBackend`, covers stores and sync targets. Each
implementation declares capability flags:

| Flag | Meaning |
|---|---|
| `READ` | Can return a value to the `store` feature |
| `WRITE` | Can store a value |
| `LIST_NAMES` | Can list key names without reading values |
| `SYNC_TARGET` | Write-only destination; never read back |

| Backend | Kind | Value path |
|---|---|---|
| Keychain | Native store | OS API through `KeyringStore` (DOC-45 §11) |
| 1Password, Keeper, Doppler, AWS Secrets Manager | CLI source | Vendor CLI; the value goes on stdin, never argv (§8.2) |
| Vercel | `SYNC_TARGET` | Write-only; never read back |
| GitHub Actions | `SYNC_TARGET` | Write-only; never read back |

**Vercel mapping.** A project-scope key maps to `{team, project, targets}`. An
owner-scope key maps to the team's shared environment. Targets default to
`production` and `preview`. `development` is opt-in per key, because Vercel
development values are readable (default taken 2026-10-01).

**Order.** Keychain ships first, end to end through the console page (S1–S4).
Then one PR per integration: 1Password, GitHub Actions, Vercel, Keeper (S6+;
GitHub Actions before Vercel by owner ruling D63, 2026-10-13).
Every CLI-backed integration needs the stdin-capable CLI runner (§8.2) first.

**Push (amendment 2026-10-13, #9069, owner ruling D63).** A sync target is
reached only through `secrets.copy` with `to_backend` set to
`github-actions` or `vercel`; there is no `push` method. The rules:

- The key list is required; an empty list is `invalid_params`.
- ~~A caller with a Claude Code ancestor is refused with `agent_use_refused`,
  whether or not the key is denied to agents (#10386 Q3).~~ Superseded for
  agent callers on 2026-11-10 (#10999; owner ruling, Bob 22:22Z: a single-user
  machine, cross-store copy is a user-allowable action, and agents need not
  see the value; Architect decision E). A caller with a Claude Code ancestor
  may push a key that is not denied to agents. The caller's ancestry is still
  judged, and an unreadable one is `grant_refused`; a bridge call is judged
  on the console's verdict. For an agent caller, a key denied to agents fails
  with `agent_key_denied` before its value is read, and the other keys still
  run (Architect F). A key marked push-only for agents (§15.9, #10998) is
  pushed: only a deny refuses, and a deny wins over the mark. A failed lookup
  of the deny or the mark fails the key, never admits it. The launched
  Architect gets no exemption here. The value
  goes from the server to the CLI's stdin only, never to the caller's reply,
  argv, environment, errors or audit. Each key leaves one audit record naming
  the target, the key, the caller's pid and `agent_parent`, never the value
  (Architect G).
- Residual risk, accepted (#10999, Architect E): a pushed value is readable by
  any workflow or deployment a repository writer adds, a wider release than
  §15.8's agent use. Under the single-user-machine premise, an agent that may
  use a key may also push it there.
- The destination comes from the checkout's `origin` remote
  (`github.com/<owner>/<repo>`), never from a vault name. A Vercel project
  mapping lives only in the account's machine config, keyed by
  `<owner>/<repo>`. A tracked project file's `github_actions:` or `vercel:`
  section is refused.
- Each CLI uses its own stored login. Every inherited `GH_*` and `VERCEL_*`
  variable, and `GITHUB_TOKEN`, is removed from the child's environment.
- The value goes on the CLI's stdin. A key counts as copied only after a
  post-write metadata read shows the write (GitHub: `updated_at` advanced;
  Vercel: `vercel env ls` names the key on every target); exit 0 alone never
  counts.
- Vercel (#9069 PR 2): the CLI runs in an empty 0700 directory passed as
  `--cwd`, with `VERCEL_ORG_ID`/`VERCEL_PROJECT_ID` from the mapping. It
  also loses every inherited `NODE_*`, `NOW_*`, `npm_config_*`,
  `NPM_CONFIG_*`, proxy (`HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY`,
  `NO_PROXY`, either case), `SSL_CERT_FILE` and `SSL_CERT_DIR` variable,
  always (D3, D4). It pushes `production` then `preview`; a failing target
  fails the key. An existing variable is overwritten in place with `--force`, never removed
  and re-added; because a listing is presence only, such a key is reported
  failed until the live check shows how to prove an update (D9). Its reason
  says the new value may already be set and that a retry reports the same
  failure (#10999), so an agent does not retry it.
- A sync target is never a configured backend, never read back, never swept
  by `delete`, and never written to the names-only index. A sandboxed server
  opens none.
- Deferred: owner-scope pushes (GitHub org secrets, Vercel team shared
  environment) and Vercel `development`.

**Named copy source (amendment 2026-11-10, #10998, §13 Q6).** `secrets.copy`
takes an optional `source`: `{"keychain_item": {"service", "account"}}`, read
with `from_backend: keychain`, or `{"vault": {"vault", "key"}}`, read on
`from_backend`; `keys` is then exactly the one destination key in the
caller's project vault. The rules:

- The value is read and written inside the server. It is never in argv,
  the environment, a reply, a log, an error or the audit record.
- A Keychain item is any item, under the same 60 s Keychain time limit; a
  service starting `trusty` (a vault or a control item) is `invalid_params`,
  so a trusty key is named as a `vault` source and keeps its deny. A
  sandboxed server opens no Keychain, so it refuses the item too.
- An agent caller is `agent_key_denied` when the vault source key or the
  destination key is denied, before any value is read. A person's copy of a
  denied vault key carries the deny to the destination key's name first.
- An agent's copy of a Keychain item lands **push-only for agents**, a
  per-key mark beside the agent deny (Architect decision 2026-11-11 02:35Z,
  confidence MEDIUM). The mark is written, with a write-ahead
  `secrets.set_agents_may_use` record (`agents_allowed: false`), before the
  value; a destination that cannot hold it is `unsupported`. It is stored
  like the deny — Keychain service `trusty-secrets.agents-push-only`,
  account `<vault>/<key>`; the file backend's `push-only/` directory — so it
  survives restarts, and `secrets.list` reports it as `agents_push_only`
  (`tm secrets list` suffixes the key `(push-only for agents)`), never a
  value.
  - For a caller under Claude Code a push-only key is denied on every
    value-yielding path: `grant` (so `tm secrets exec`), `resolve`, a local
    `copy` with it as the source, a named `copy` with it as the vault
    source, and an agent `set` over it (`agent_key_denied`). The console
    bridge reaches the same checks. A lookup failure refuses.
  - A person's own use is unaffected. `set_agents_may_use` `allowed: true`
    lifts the mark and any deny; `delete` removes it.
  - Why: code-critic HIGH on the first #10998 cut — an item an agent
    copied open could be granted, resolved or piped through
    `tm secrets exec` by the same agent, so any login-Keychain item was one
    copy from an agent transcript; the exec scrubber redacts only the
    literal value. A full deny would also block the owner's trigger case,
    an agent copying a token so it can push it to a sync target; the mark
    keeps that case agent-only. The push side honours the mark (#10999,
    §15.4 "Push"): an agent may push a push-only key, and a failed mark
    lookup refuses the push.
  - Every other copy keeps its rule: a denied source's deny is carried as a
    deny, and an agent's copy of an undenied trusty vault key stays open, as
    that key already was. An agent may not copy over a push-only key; a
    person may.
- A deny carried for a person's copy stays on the destination key if the
  value read then fails; it fails closed and is lifted the same way.
- While a timed-out read of a Keychain item still runs, a new read of that
  item answers `backend_timeout` at once and starts no second read or
  prompt.
- A missing item or key is `not_found`; an unreadable one its backend kind
  (`backend_failed`, `backend_timeout`). The copy's one record per key
  carries `copy_source` (source backend and locator) beside the destination
  backend, vault, key, caller pid and `agent_parent`.
- A sync target on either side is `unsupported` in v1.

### 15.5 Lazy resolution

- **No preload** at daemon start or session start (§10.1).
- **Cache only CLI-backed sources**, filled on first use, to keep one unlock
  per session for 1Password, Keeper, Doppler and AWS (§8.4). Keychain reads
  are not cached.
- **Detection only on `doctor`** (§7).
- No background task. Per-call overhead stays in milliseconds, apart from the
  backend's own unlock.

### 15.6 Console bridge, page, masking and hardening (S3a, S4)

trusty-console adds a `secrets_uds` bridge at `/api/secrets/*` and a page at
`/tools/secrets/`. The bridge is a client of the trusty-secrets socket and forwards its `secrets.*` calls there (socket and spawn contract per ruling 31, 2026-10-05: §15.2).
The console never opens a store.

**Bridge verdict (S3a, #9066; owner Dd7 option B and Architect ruling
2026-10-11).** A bridged call gets the verdict a direct socket call gets.
The socket's peer is the console, not the HTTP client it serves, so the
console makes the ancestry judgment and the server checks who made it.

- The bridge forwards `scopes`, `list`, `set`, `delete`, `copy` and
  `set_agents_may_use` as `secrets.bridge.<method>` (#9067: `scopes`, the
  page's scope picker, is bridged, no longer direct). The server runs the
  direct `secrets.scopes` body: the project scope, then the owner scope
  from the checkout's origin remote, never a machine scope. The console
  relays a scopes result only when every kind is `project` or `owner`.
  `doctor` is not bridged. `resolve` has no console route.
- **Project picker (#9067).** `POST /api/secrets/projects` returns
  `{"projects": [{"name", "path"}]}` from the tm project registry
  (`$TRUSTY_MPM_ROOT/project-paths.json`, else
  `~/.trusty-mpm/project-paths.json`), keeping each row whose path is an
  existing absolute directory. The page picks a project from this list,
  never a typed path or the console's working directory (Architect
  ruling). An absent or empty registry is an empty list; an unreadable or
  malformed one is a fixed 503. The route takes the same guard and CSRF
  header as every secrets route and never dials the socket. The console
  reads the file itself, so trusty-secrets gains no trusty-common edge
  (owner ruling Df0). Known limit: the registry keys each checkout by its
  directory basename and keeps the first one registered, so of two
  checkouts that share a basename (`acme/web`, `bob/web`) only the first
  is listed, and the page cannot reach the second (Architect ruling
  2026-10-11 D1).
- Each bridged call carries a `bridge` field beside the method's own
  params: `agent_parent` (a boolean) and `source`. `mapped` means the
  console found the client's pid and read its chain. `unmappable` means it
  found no pid, which includes every client on a platform other than macOS
  and Linux: the client is treated as an agent, and `agent_parent` must be
  `true` (#9067, Architect Q5: fail closed), so removing a deny
  (`set_agents_may_use` with `allowed: true`), `set` and `delete` are
  `agent_use_refused`, and writing a deny is allowed (#10386).
  `unreadable` means it found a pid but could not read the chain:
  `agent_parent` must be `true`, and the server treats the call as the
  direct socket treats an unreadable chain, so removing a deny, `set` and
  `delete` are `grant_refused`, and writing a deny is allowed. The server
  never takes a pid as a parameter.
- **Verified console.** The server reads the socket peer's pid from the
  kernel, as for every call, then reads that pid's executable from the
  process table (`/proc/<pid>/exe` on Linux, `proc_pidpath` on macOS). The
  file name must be `trusty-console`, and the peer's own parent chain must
  be readable and hold no Claude Code process. This is the identity the
  existing peer code already reads; a launch credential would need a secret
  shared with a server any client may spawn first. Any other peer is
  refused with `bridge_refused` (-32084), whatever it asserted. Known
  limit: a same-uid process outside any agent tree can run a binary named
  `trusty-console`. On Linux a console whose binary was replaced on disk
  reads as `trusty-console (deleted)` and is refused until it restarts.
- A missing, undecodable or contradictory assertion, or one with an
  unknown field, is `invalid_params`.
- Every bridge call is audited, and every bridge record carries `source`
  (`mapped`, `unmappable`, `unreadable`, or `malformed` for a refused
  assertion) and the asserted `agent_parent`. A refused call leaves one
  deny record, naming the vault and key its params carried when they
  decode. An accepted `set`, `delete`, `copy` or `set_agents_may_use` runs
  the direct method body and leaves the direct call's records. An accepted
  `list` or `scopes` leaves one record, allow or deny; a direct `list`
  leaves a record only when denied, and a direct `scopes` never does.
  Every allowed bridge call, `list` and `scopes` included, is admitted
  fail-closed: when the audit log cannot be written it is refused with
  `audit_unavailable` and no backend call runs. Bridge auditing follows the
  machine config's `secrets.audit`, as the direct socket's does (owner
  ruling Ddf, 2026-10-11): with `audit: false` no bridge call writes a
  record, allow or deny, and an unwritable log refuses nothing. Errors
  answer under the direct method's name, with its deadline, so a bridged
  error is the same wire error a direct caller gets.
- There is no human-presence or confirm step. Tailnet requests are
  non-agent; that is S3b's concern (§15.7).

**Masking.** A new `mask_secret` in `trusty-secrets`, exported from the
`api` feature. The bridge links `api` and `ancestry` only (#9066):

- `secrets.list` shows length and `updated_at` only.
- `secrets.set` shows, once, the first 4 and last 5 characters and the
  length for a value of 16 characters or more, the last 5 and the length
  for 10 to 15, and only the length under 10 (owner ruling 2026-10-28,
  #10394; replaces the 2026-10-01 first-8 format).

`mask_secret` is a new function, not a change to `redact_secret`.
[`redact_secret`](https://github.com/bobmatnyc/trusty-tools/blob/51d28c2562f66db27fb5fa91a1be2021cc230e72/crates/trusty-common/src/credentials/redact.rs#L92)
shows a 4-character head
([`DEFAULT_HEAD_LEN`](https://github.com/bobmatnyc/trusty-tools/blob/51d28c2562f66db27fb5fa91a1be2021cc230e72/crates/trusty-common/src/credentials/redact.rs#L34)),
and `memory_core::filter` depends on that format.

**Page (S4).** Scope picker, key list, set, delete and copy. Each key shows a
**"Denied to agents"** toggle, default OFF (§15.8, #10386). Vercel's per-key
`development` opt-in appears with the Vercel integration.

**Hardening (S3a).** These ship before any secret goes through the console:

| Control | Today at `51d28c2562` | Required for secrets routes |
|---|---|---|
| Error text | The UDS router returns `params do not decode: {e}`, which can echo request content ([`router.rs:144`](https://github.com/bobmatnyc/trusty-tools/blob/51d28c2562f66db27fb5fa91a1be2021cc230e72/crates/trusty-common/src/uds/server/router.rs#L144)) | Fixed error text for every `secrets.*` failure |
| CORS | `CorsLayer::permissive()` on the console router ([`router.rs:380`](https://github.com/bobmatnyc/trusty-tools/blob/51d28c2562f66db27fb5fa91a1be2021cc230e72/crates/trusty-console/src/server/router.rs#L380)) | Same-origin only |
| Origin | [`guard_write_origin`](https://github.com/bobmatnyc/trusty-tools/blob/51d28c2562f66db27fb5fa91a1be2021cc230e72/crates/trusty-common/src/server/origin_guard.rs#L263-L305) passes a request with no `Origin` and any loopback origin on any port | Exact match to the console's own origin |
| Host | No Host check (DNS rebinding) | Host must name the console |
| CSRF | None | A per-launch anti-CSRF header on every request |

trusty-console re-exports `guard_write_origin`; the implementation lives in
trusty-common.

### 15.7 Tailnet gate (S3b)

Under `BindMode::Tailscale` the console binds loopback and the machine's
Tailscale IPv4
([`bind.rs`](https://github.com/bobmatnyc/trusty-tools/blob/51d28c2562f66db27fb5fa91a1be2021cc230e72/crates/trusty-console/src/bind.rs#L25-L35)).
The tailnet listener serves every route with no peer authentication —
[#9035](https://github.com/bobmatnyc/trusty-tools/issues/9035). The owner
answer for remote access is *"Local or Tailscale."*

The gate:

1. Record connect info (peer address) on the tailnet listener.
2. Run `tailscale whois` on the peer. The peer's login must equal this
   machine's login.
3. Refuse tagged nodes.
4. Cache the whois answer by peer IP with a short TTL.
5. Require an exact Host and Origin: the tailnet IP or the MagicDNS name.
6. Refuse a loopback request that carries any `Tailscale-*` header. Such a
   request came through `tailscale serve` or Funnel.
7. Serve plain HTTP on the tailnet IP, not through `tailscale serve`.

**Until S3b merges, secrets routes answer 403 on the tailnet listener.** S3b
closes [#9035](https://github.com/bobmatnyc/trusty-tools/issues/9035) for
secrets routes and is the planned fix for every console route.

### 15.8 Language integrations and the per-key agent deny

Owner ruling 2026-10-01: *"It should also have integrations with programming
languages."* All three tiers are in scope.

| Tier | Form | How app code reads a value |
|---|---|---|
| 1 | `tm secrets exec [--env NAME=KEY]... -- <cmd>` | Normal env vars, in any language |
| 2 | `tm secrets exec --dotenv .env -- <cmd>` | Normal env vars. `tm` parses the `.env`, resolves each `secret://` reference, and injects only the values. The `.env` holds references, not values. |
| 3 | `secrets.resolve` over UDS, through a thin client | A function call, only inside an exec-granted process |

Tiers 1 and 2 are built into `tm` and need no per-language package. Tier 2 is
not a per-language library, because a library would need a value-returning
method.

**Exec grant (tier 3).** The grant lives on the trusty-secrets socket, next
to `secrets.resolve`, and tm, the spawner, is its client (ruling 34,
2026-10-05). tm calls `secrets.grant` (S8, #9070; the method name is final)
with the project, the child pid, the allowed keys and a TTL. The server
mints the random token and returns it (Architect ruling 2026-10-10); it
keeps only the token's SHA-256, in memory. So `tm secrets exec` runs in four
steps: spawn the child, call `secrets.grant` for it, pass the token to the
child over an inherited pipe, then exec the command
([#9621](https://github.com/bobmatnyc/trusty-tools/issues/9621), §10.5).
The token never goes in an argv or an environment: the command inherits a
read-only fd on an unlinked file that holds it (§10.5, "Token hand-down"),
and only that fd's number goes in `TRUSTY_SECRETS_TOKEN_FD` (Architect
ruling 2026-10-10; file form #9071 S10). Every client reads it with `pread`
at offset 0 and accepts no other fd shape. Any
same-uid process may call `secrets.grant`. While any grant is unexpired, the
60 s idle exit (ruling 31) waits; `secrets.revoke` removes a grant early.
`secrets.resolve` answers only when all three hold:

1. The token is valid and unexpired.
2. The key is in the grant.
3. The caller's pid is the child or a descendant. The pid comes from the
   socket peer: `LOCAL_PEERPID` on macOS, `SO_PEERCRED` on Linux
   ([`peer_pid`](https://github.com/bobmatnyc/trusty-tools/blob/51d28c2562f66db27fb5fa91a1be2021cc230e72/crates/trusty-common/src/uds/peer.rs#L148-L161)).

`secrets.resolve` has no console route (501) and no MCP tool.

**Destination (amendment 2026-12-24,
[#14196](https://github.com/bobmatnyc/trusty-tools/issues/14196)).** Both
`secrets.grant` and `secrets.resolve` take an optional `destination`, one
exact origin. It is for a caller that sends the value to a site as a request
header (`trusty-browser`, #14102).

1. A grant that names a destination is refused unless the account's
   `secrets.header_sites` (§6.1) lists that origin for every key, under the
   project the server resolved. One unlisted key refuses the whole request.
   The grant pins the destination.
2. A resolve must name the destination its grant pins. A grant for one site
   opens for no other site and for no resolve that leaves the site out. A
   grant made with no destination does not open for a resolve that names one.
   Each mismatch is `grant_refused`.
3. The resolve then checks the list again, as the file is at that moment.
4. Header sites work only for a project that uses its default vaults and
   backend. A grant or resolve that names a destination is refused when the
   project's vaults are not the ones its identity gives (§15.3), when the
   project file names a backend, or when the backend in force is not the
   default one of the account's own machine config (§6.1). An override that
   names the default vault changes nothing. The refusal is `site_not_listed`
   and names no vault. Settings that cannot be read refuse with
   `config_invalid`, as for every request. Both calls check it.

An unlisted site is `site_not_listed` (-32091). The reply and the deny record
name the key and the origin, never a value. All these checks run before a
backend is opened. A `grant` or `resolve` audit record carries `destination`
when the request names one.

A request with no destination is unchanged, `tm secrets exec` included. A
server older than the field refuses a request that carries it
(`invalid_params`), so no value leaves. An older client never sends the field,
and so cannot open a grant that pins a site.

**The consumer's duty.** Any same-uid process may call `secrets.grant`, so an
agent's process can make a grant with no destination. A program that puts the
value into a header must therefore name its own validated site on every resolve
(`GrantedClient::resolve_for`), and must treat every refusal as final. The
server then refuses the grant with no destination. A program that calls plain
`resolve` gets no check.

**Agent deny (amendment 2026-10-28, #10386).** Owner ruling (Bob D69/Af9,
D6a): *"Security model is exactly like .env.local. If it's in the scope
(user/owner/project), then it's usable by the agent."* This replaces the
pre-#10386 opt-in "agents may use" flag (owner answer 2026-10-01). A key
carries no deny by default, and an agent may use every in-scope key without
one. `secrets.set_agents_may_use` writes the deny (`allowed: false`) or
removes it (`allowed: true`) (S8 slice 3,
[#9070](https://github.com/bobmatnyc/trusty-tools/issues/9070)), and the
console toggle that calls it is
[#9067](https://github.com/bobmatnyc/trusty-tools/issues/9067). A caller
whose own parent chain includes Claude Code may write a deny but not remove
one (`agent_use_refused`); an unreadable chain refuses. The allow record is
written before the backend call, and a backend failure after it adds a deny
record with its kind, so no deny change exists without a record.
`secrets.delete` and removing a deny are operator-only: the server refuses a
caller with a Claude Code ancestor (`agent_use_refused`, Architect Q2).
Amendment 2026-11-10 (#10999, owner ruling and Architect E, superseding Q3
and D63 D3 for agents): such a caller may `secrets.copy` a key with no deny
to a sync target; a denied key fails with `agent_key_denied` (§15.4 "Push"). Amendment 2026-10-29 (#10459, Bob:
"fix the guard, it is too restrictive"; reverses Q2 for `set`): such a
caller may `secrets.set` (so `tm secrets import`) and locally `secrets.copy`
a key with no deny in its project or owner scope. The deny is checked under
the key's index lock, so a deny added mid-call refuses; a denied key is
`agent_key_denied` (split from `agent_use_refused`, reversing Q6); a failed
lookup refuses. The agent's `set` confirmation is `[N chars]` only, and its
allow record carries `default_policy: true`, the caller pid and the project. A copy carries the key's deny into the
destination before the value; a denied key is refused (`unsupported`) for a
destination that cannot hold a deny. `delete` removes a deny only after
every value delete succeeded, and `set` never clears one. Every deny written
or removed, including the migration's, has a write-ahead
`secrets.set_agents_may_use` record; without it the deny is unchanged
(`audit_unavailable`). An agent's `grant` and `resolve` allow records carry
`default_policy: true`. Printing a value (`exec -- printenv`) stays
rule-guarded only; see "What it does not protect" in the security guide. The
console process has no agent ancestor even when it serves an agent's
`curl`, so its route has its own gate: the bridge verdict (§15.6, #9066).
The console judges its HTTP client's chain and sends the answer with the
call; the server applies this rule to that answer, and takes it only from
the verified console. The console toggle is
[#9067](https://github.com/bobmatnyc/trusty-tools/issues/9067). `exec` never
injects a key into a process whose parent chain includes Claude Code unless
that key is denied. The rule covers env injection (tiers 1 and 2) and
grant contents (tier 3). It is enforced from the day each `exec` path ships.
For tier 3, `secrets.grant` judges the registrar's own parent chain, from its
socket peer pid, and refuses a denied key with `agent_key_denied` (#10459);
`secrets.resolve` checks the deny again before each read, when either the
registrar or the resolving caller has an agent ancestor. The backend
holds the deny as its own item per key (on the Keychain, service
`trusty-secrets.agents-deny`, account `<vault>/<key>`; on the file backend, a
0600 file under `<values root>/.agent-controls/`), never the names-only
index, which any same-uid process can edit
([#9070](https://github.com/bobmatnyc/trusty-tools/issues/9070)). A backend
that cannot store a deny (1Password, Keeper) refuses one (`unsupported`).
A failed deny lookup refuses. Known limit (owner ruling 2026-10-09, still
true for the deny): a same-uid process can delete or create a Keychain item
it can reach; this closes the index-file edit only.

**Migration (#10386 Q1).** A vault written under the opt-in flag is migrated
once, before its first deny lookup or write, and the migration is recorded
per vault (Keychain service `trusty-secrets.agents-deny-migrated`, account
`<vault>`). `store::DEFAULT_AGENT_DENY_MIGRATION` is the switch. `OpenAll`,
the default (D6a), writes no deny, so every existing key becomes usable by
agents. `KeepClosed` writes a deny for each indexed key whose old flag
(service `trusty-secrets.agents`) was off. Both remove the old flag items. A
marker that cannot be read refuses; a rerun after the marker is a no-op.

Claude Code's env markers — `CLAUDECODE`, `CLAUDE_PID`,
`CLAUDE_CODE_CHILD_SESSION`
([`claude_env_scrub.rs`](https://github.com/bobmatnyc/trusty-tools/blob/51d28c2562f66db27fb5fa91a1be2021cc230e72/crates/trusty-mpm/src/core/claude_env_scrub.rs#L18-L24))
— drive warnings and audit only, never authorization. Any process can set or
unset an env var. The parent-chain decision reads process ancestry.

**Known limit.** An agent with shell access and an exec grant can write a
value to a file and read it back. Tier 1 already allows this;
[#8879](https://github.com/bobmatnyc/trusty-tools/issues/8879) is one
instance. The flag narrows which keys an agent-started process ever holds.
Tier 3 must not widen the limit.

**Packaging.**

| Language | Package | Dependencies |
|---|---|---|
| Rust | `trusty-secrets` with `api` only: `trusty_secrets::granted`, blocking, Unix (no `client` feature, Df0; Architect ruling D1, 2026-10-12, #9071) | None new: `api` enables the already-optional `serde_json` and `libc` |
| Any language | `tm secrets resolve <key>` (Rust command in `tm`) | None new: it resolves a granted key over the socket using `TRUSTY_SECRETS_TOKEN_FD` |
| Go | Later | — |

The wire format is newline-terminated JSON-RPC 2.0
([`rpc.rs`](https://github.com/bobmatnyc/trusty-tools/blob/51d28c2562f66db27fb5fa91a1be2021cc230e72/crates/trusty-common/src/uds/rpc.rs#L13-L18),
[`JSONRPC_VERSION`](https://github.com/bobmatnyc/trusty-tools/blob/51d28c2562f66db27fb5fa91a1be2021cc230e72/crates/trusty-common/src/uds/server/wire.rs#L29)).
No Python or npm package is published (owner ruling 2026-10-21, #9072).
Python and Node callers shell out to `tm secrets resolve <key>`. A
stdlib-only script in the tm bundle is added only when a real in-process
consumer appears. The npm package is dropped.

### 15.9 Slices

Rungs follow the [Rust Test Ladder](../../CLAUDE.md#rust-test-ladder).

Owner ruling 30 makes this S-series the master sequence for milestone 123.

| Slice | Scope | Rung | Gate or dependency |
|---|---|---|---|
| S0 | This amendment and PRD-SECRETS-01 | 1 | — |
| S1 | `trusty-secrets` crate: `api` and `store` features, scopes, `mask_secret`, Keychain backend | 4 | S0 |
| S2 | trusty-secrets on-demand socket serving `secrets.*`; tm daemon as client (socket and spawn contract per ruling 31, 2026-10-05) | 5 | S1 |
| S3a | Console `secrets_uds` bridge and hardening (§15.6) | 5 | S2 |
| S3b | Tailnet gate (§15.7); closes [#9035](https://github.com/bobmatnyc/trusty-tools/issues/9035) for secrets routes | 5 | S3a |
| S4 | `/tools/secrets/` page, including the per-key agent toggle ("Denied to agents" since #10386) | 6 | S3a; tailnet access waits on S3b |
| S5 | `secrets-manager` agent and `tm-secrets` skill text: `set`, console path | 3 | S4 |
| S6+ | One PR per integration: 1Password, GitHub Actions, Vercel, Keeper | 4 each; 5 for GitHub Actions and Vercel (values leave the machine, #9069) | Stdin CLI runner (§8.2) |
| S7 | `tm secrets exec --dotenv` | 5 | Inside [#7525](https://github.com/bobmatnyc/trusty-tools/issues/7525)'s scope |
| S8 | `secrets.grant`, `secrets.resolve`, `secrets.revoke`, the grant registry, the ancestry check | 5 | S2 (the #7524 gate was dropped, Architect ruling 2026-10-10) |
| S9 | Rust client: `trusty_secrets::granted` under `api`, resolve only (Architect rulings D1-D7, 2026-10-12, #9071) | 4 | S8 |
| S10 PR 1 | Token hand-down as a read-only fd on an unlinked file, read with `pread` (§10.5); the Rust client drops its pipe read and `GrantedError::Rearm`; `tm secrets exec` sweeps stale `tm-grant-*` directories (#9071, #9072) | 5 | S9 |
| S10 | `tm secrets resolve <key>` command; no published Python or npm package (owner ruling 2026-10-21, #9072) | 6 | S10 PR 1 |
| S11 | Typed secrets spec (§15.11) and ADR-0072 ([#10238](https://github.com/bobmatnyc/trusty-tools/issues/10238)); added 2026-10-24, owner ruling D3b ([#10237](https://github.com/bobmatnyc/trusty-tools/issues/10237)) | 1 | — |
| S12 | Type in the index and wire, `INDEX_VERSION` 2, `secrets.set_type` ([#10239](https://github.com/bobmatnyc/trusty-tools/issues/10239)); trusty-secrets 0.2.2 | 5 | S11 |
| S13 | `adapters` feature, adapter core, scrubber, `secrets.test`, agent gate; `github_token` and `openai_api_key` ([#10240](https://github.com/bobmatnyc/trusty-tools/issues/10240)); trusty-secrets 0.2.2 | 5 | S12; security review gate before S14 and S15 merge |
| S14 | `postgres_url` adapter and the five-layer write refusal ([#10241](https://github.com/bobmatnyc/trusty-tools/issues/10241)); trusty-secrets 0.2.2 | 5, plus `code-critic` and security review | S13 |
| S15 | `tm secrets test`/`query`/`set-type`/`type`, `--type`, MCP `secrets_test`/`secrets_query`, skill and agent text ([#10242](https://github.com/bobmatnyc/trusty-tools/issues/10242)); trusty-mpm 2.0.0 | 6 | S13; S14 for `query` |

Acceptance criteria for S11–S15 are in §15.11.7.

### 15.10 Child re-scope

| Child | New scope |
|---|---|
| [#7519](https://github.com/bobmatnyc/trusty-tools/issues/7519) | 1Password and Keeper modules in `trusty-secrets` |
| [#7520](https://github.com/bobmatnyc/trusty-tools/issues/7520) | Lazy cache for CLI-backed sources only |
| [#7521](https://github.com/bobmatnyc/trusty-tools/issues/7521) | `tm secrets` CLI over the crate |
| [#7522](https://github.com/bobmatnyc/trusty-tools/issues/7522) | Drops the session-start preload |
| [#7524](https://github.com/bobmatnyc/trusty-tools/issues/7524) | Security review covers the console path and the tailnet gate |
| [#7525](https://github.com/bobmatnyc/trusty-tools/issues/7525) | Scope resolution for `exec` and `secret://`; includes S7 |

### 15.11 Typed secrets and test adapters {#SPEC-SECRETS-15~draft}

Added 2026-10-24 under owner ruling D3b (Bob, 2026-10-24 10:40Z, epic
[#10237](https://github.com/bobmatnyc/trusty-tools/issues/10237); this text is
S11, [#10238](https://github.com/bobmatnyc/trusty-tools/issues/10238)). The
decision record is
[ADR-0072](../adr/0072-probes-run-inside-the-secrets-server-and-a-type-is-index-metadata.md).

A key carries a **type**. The trusty-secrets server runs read-only **probes**
against the stored value — reach, auth, whoami, and for postgres `whereis`,
`server_info` and a guarded `query` — and returns a verdict. The value never
leaves the server's memory. No verb, method or tool in this section returns a
value.

Release placement: nothing ships in trusty-mpm 1.9.0. S12–S14 ship in
trusty-secrets 0.2.2; S15 ships in trusty-mpm 2.0.0. The server and the client
change one wire contract, so they ship as one release train (§15.11.4).

#### 15.11.1 Owner decisions (D3b)

Bob accepted all nine recommendations on 2026-10-24. They are settled; this
section does not reopen them.

| # | Question | Decision |
|---|---|---|
| Q1 | Adapter model | In-process Rust adapters inside the trusty-secrets server, behind an `adapters` cargo feature. No out-of-process adapter executables, no Python. |
| Q2 | Postgres client | `tokio-postgres` with a rustls connector. No `psql` child, no `PG*` environment. |
| Q3 | Who may probe | An agent caller unless the key is denied to agents (§15.8, #10386). A human caller always. |
| Q4 | `query` rows | Capped rows (200 rows and a byte cap) go to agents in v1. A per-key `query` flag follows only if the security review asks for it. |
| Q5 | Type inference | Propose a type and confirm on a TTY; without a TTY the key stays untyped. Never auto-assign. |
| Q6 | v1 types | `postgres_url`, `github_token`, `openai_api_key`. |
| Q7 | Verb name | `tm secrets test`. No `check` alias. |
| Q8 | Milestones | trusty-secrets 0.2.2 (S12–S14) and trusty-mpm 2.0.0 (S15). Not 1.9.0. |
| Q9 | Prototypes | The Architect's Python prototypes (a read-only postgres runner and a key-label rule set) stay in use until S14 and S15 ship. Their test inputs are ported as the Rust statement-guard test corpus in S14. |

#### 15.11.2 What exists today

Verified at `origin/main` `5facb0b2c8`:

| Fact | Where |
|---|---|
| The names-only index row holds `length` and `updated_at` only, `deny_unknown_fields` | `crates/trusty-secrets/src/store/index.rs:46-55` |
| The index format version is 1, and a reader accepts only an equal version | `index.rs:31`, `index.rs:370` |
| `KeyMeta`, the `secrets.list` row, carries name, length, `updated_at` and the agents flag; it is not `deny_unknown_fields` | `crates/trusty-secrets/src/api/methods.rs:92-105` |
| `SetRequest` is closed (`deny_unknown_fields`) and carries vault, key and value | `methods.rs:134-144` |
| The server's method table | `crates/trusty-secrets/src/server/router.rs:414` |
| `secrets.resolve` is the only value-returning method; it needs an exec grant | `crates/trusty-secrets/src/server/exec.rs:190`, `methods.rs:50` |
| The agent-ancestry gate on `secrets.grant` | `exec.rs:75-92`, `crates/trusty-secrets/src/ancestry.rs:129` |
| Wire error kinds, with pinned discriminants | `crates/trusty-secrets/src/server/errors.rs:38` (`AgentUseRefused = 16`, `Internal = 29`) |
| Per-method deadlines: 120 s for backend-reading methods, 15 s for the rest | `crates/trusty-secrets/src/server/deadline.rs:26-29`, `:49-60` |
| `SecretValue` redacts `Debug` and has one read path, `expose`; it does **not** zeroize on drop | `crates/trusty-secrets/src/api/value.rs:24`, `:33`, `:48` |
| The CLI-backend cache holds values as `Zeroizing<String>` | `crates/trusty-secrets/src/store/cache.rs:154` |
| The `server` feature is a default feature and already pulls `trusty-common` with `credentials` | `crates/trusty-secrets/Cargo.toml:28`, `:35`, `:53` |
| `scrub_secrets` removes known values of 8 characters or more | `crates/trusty-common/src/credentials/redact.rs:50`, `:155` |
| `tm secrets exec`'s byte scrubber is private to the `tm` binary | `crates/trusty-mpm/src/bin/tm/commands/secrets/exec_scrub.rs:22-28` |
| `tm secrets` verb dispatch | `crates/trusty-mpm/src/bin/tm/commands/secrets/mod.rs:132` |
| `secrets_get_ref` is the only secrets MCP tool; its answer type | `crates/trusty-mpm/src/mcp/tools/mod.rs:102`, `:133`; `crates/trusty-mpm/src/secrets_client/get_ref.rs:66` |
| The MCP catalog is served over stdio and over the daemon's loopback `POST /rpc` | `crates/trusty-mpm/src/mcp/mod.rs:22-24` |
| The sentinel test shape new tests copy | `resolve_sentinel_never_reaches_the_audit_file_or_logs`, `crates/trusty-secrets/src/server/wire_tests.rs:403` |

No type, kind or adapter concept exists in `crates/trusty-secrets/src`.

#### 15.11.3 Types and probe sets

A type is a closed enum, `SecretType`, serialized as its snake-case id. An id
the build does not know is refused with `invalid_params`.

| Type id | Shape check (before any I/O) | `reach` | `auth` | Read-only probes |
|---|---|---|---|---|
| `postgres_url` | parses as a `postgres://` or `postgresql://` URL with a host | TCP connect, then TLS when the URL asks for it | connect and run `select 1` | `whereis` (endpoint, database, role, `pooled`; opens no connection); `server_info` (`show server_version`, `current_user`, `current_database()`); `query` (one guarded read-only statement) |
| `github_token` | a GitHub token prefix (`ghp_`, `github_pat_`, `gho_`, `ghu_`, `ghs_`, `ghr_`) | HTTPS to `api.github.com` | `GET /user`; `GET /rate_limit` for a token without user scope | `whoami`: login, token kind (classic, fine-grained, app), scopes from the `x-oauth-scopes` header |
| `openai_api_key` | an `sk-` prefix | HTTPS to `api.openai.com` | `GET /v1/models` | `whoami`: the model count only, never model names |

**The shape check runs first.** A value that fails it is `bad_value`, and the
adapter opens no connection. This bounds a retyped key: a postgres URL retyped
as `github_token` is never sent to GitHub as a bearer token. The index is
same-uid editable (§15.8), so the type is not trusted beyond this check.

**Hosts are fixed in v1.** `github_token` and `openai_api_key` reach only the
hosts in the table. No request argument, index field or tracked config names a
base URL, because a caller-chosen host would carry the key to that host. Other
OpenAI-compatible endpoints are deferred types.

**Deferred types** (one adapter and one table row each): `neon_api_key`,
`vercel_token`, `anthropic_api_key`, `openrouter_api_key`, and
`google_oauth_client`. The last needs a client id and a secret, two values, so
it changes the one-key-one-value model and waits for its own decision.

**Postgres refuses writes in five layers.** Any one layer refuses; a test
proves each layer on its own (S14).

1. **Statement guard, before any connection.** The SQL parses (`sqlparser`,
   PostgreSQL dialect) to exactly one query statement whose first keyword is
   `select`, `show`, `explain` or `with`. Refused: a `;`, a comment, a
   backslash, `EXPLAIN ANALYZE`, `FOR UPDATE` or `FOR SHARE`, `SELECT INTO`,
   a data-modifying CTE, and any write, DDL or session keyword. A keyword
   deny list runs as a second check after the parse. A refusal is `refused`
   with zero connections opened.
2. **Session option** `default_transaction_read_only=on` at connect.
3. **`BEGIN READ ONLY` … `ROLLBACK`** around the statement.
4. **Timeouts:** `statement_timeout` 15 s and
   `idle_in_transaction_session_timeout`.
5. **Caps:** 200 rows and the result byte cap (§15.11.5). The adapter stops
   reading at the cap and sets `truncated`.

A pooled host (Neon's `-pooler` endpoint) rejects startup options. The
adapter connects to the direct endpoint instead and reports `pooled: true`
in `whereis`.

#### 15.11.4 Recording and showing the type

**Storage.** The type is not secret, so it lives in the names-only index, never
in the backend item; 1Password and Keeper items are unchanged.

- `IndexRow` gains `secret_type: Option<SecretType>`, with
  `#[serde(default, skip_serializing_if = "Option::is_none")]`.
- `INDEX_VERSION` becomes 2. A 0.2.2 build reads version 1 and version 2 and
  writes version 2; a version-1 row loads as untyped. Today's reader accepts
  only an equal version (`index.rs:370`), so S12 widens that check.
- `KeyMeta` and `SetRequest` gain the same optional field.
- `secrets.copy` carries the type through the destination's index row.

**Wire compatibility.** `KeyMeta` is not `deny_unknown_fields`, so an older
client reads a newer `secrets.list` and ignores the type. `SetRequest` is
closed, so an older server refuses a newer client's typed `set` with
`invalid_params`. An untyped `set` omits the field and still works against an
older server. An older server refuses a version-2 index file as
`index_corrupt` and never resets it; the remedy is to reinstall 0.2.2. This is
why server and client ship as one train.

**Inference (Q5).** Without `--type`, a candidate is proposed and confirmed on
a TTY. Without a TTY the key stays untyped. Name rules run in the CLI and read
no value (key-label rules ported from the prototype). Shape rules
(`postgres://`, a GitHub token prefix, `sk-`) run inside the server, which
returns `proposed_type` with the set outcome; the CLI never reads the value to
infer. Shape alone never assigns a type: `sk-` is shared by several providers.

**Retype.** A new method, `secrets.set_type`, changes a key's type without
touching the value. It writes one audit record.

**Migration.** Nothing is destructive. Every existing key loads as untyped.
`tm secrets list --untyped` lists them. `tm secrets type --suggest` proposes
types from key names only, reads no value, and applies a type on
confirmation. A probe on an untyped key is `type_mismatch` with the hint "set
a type". `tm secrets doctor` prints the untyped count once.

#### 15.11.5 Adapter contract

**Placement (Q1).** Adapters are Rust code inside the trusty-secrets server,
behind a new `adapters` cargo feature that implies `server`. `adapters` joins
the `default` set, so `cargo install trusty-secrets` builds a binary that can
probe. No other feature implies it, so an `api`, `store`, `ancestry` or
`cli-backends` consumer with `default-features = false` links no HTTP or
postgres client; `tests/cli_backends_feature_closure.rs` pins this. New
dependencies sit in `adapters` only: an HTTP client (the workspace `reqwest`,
rustls), `tokio-postgres` with a rustls connector, and `sqlparser`.

**Input.** `secrets.test` takes `{project, vault?, key, probe?, args?}`.

- `probe` is a closed enum: `reach`, `auth`, `whoami`, `whereis`, `query`,
  `server_info`. Omitted, the type's default set runs: `reach`, `auth`, then
  `whoami` or `server_info`.
- `args` is a closed struct per probe. Only `query` takes args: `sql` and
  `limit` (at most 200).
- The caller names a key, never a value. Scope resolution is the existing
  project-then-owner order (§15.3).

**Value path.** The handler reads the value from the backend, passes a
reference to the adapter, and drops it when the probe ends. The value is held
in a zeroize-on-drop container for the whole probe. `SecretValue` does not
zeroize today (`value.rs:24`), so S13 wraps the read in `Zeroizing<String>`, as
the cache already does (`cache.rs:154`). The adapter builds its connection
config or `Authorization` header in memory. It never writes the value to a
file, argv, environment variable or log, and it spawns no child process.

**Output.** A closed `ProbeResult`:
`{type, probe, ok, status, elapsed_ms, facts, rows?, truncated?}`.

- `status` is a closed enum: `ok`, `unreachable`, `auth_failed`, `refused`
  (statement guard), `timeout`, `bad_value` (the value fails the shape check),
  `type_mismatch` (untyped key, or a probe the type lacks), `unsupported_probe`,
  `internal`.
- `facts` is a map of non-secret strings. Each probe has an allow-list of fact
  keys (endpoint id, database, role, login, token kind, scopes, server
  version, model count, `pooled`). The serializer drops a key not on the
  list, so an adapter cannot leak by adding a field.
- `rows` appears for `query` only.

**Scrubbing, three layers.**

1. Output is built from allow-listed fields only.
2. Every string that leaves an adapter — facts, row cells, error text — passes
   through one scrubber. Its needles are the value and every form derived from
   it: the URL, the credential segment, the password raw and percent-decoded,
   the `Authorization` header value, and the base64 of the value. It uses
   `trusty_common::credentials::scrub_secrets` (`redact.rs:155`), already a
   `server` dependency. Rows are built in memory under the caps, not streamed,
   so `exec_scrub.rs`'s byte scrubber is not needed and is not moved.
3. An upstream error maps to a `status` and a fixed message. Raw driver or HTTP
   error text is never forwarded.

Row cells are scrubbed because a hostile or odd table can echo the password.

**Known limit.** `scrub_secrets` skips a needle under 8 characters
(`redact.rs:50`). A postgres password under 8 characters is therefore not
scrubbed from row cells. Layers 1 and 3 still hold for facts and errors. The
S13 security review rules on this limit.

**Timeouts and limits.** Connect 10 s, whole probe 20 s, HTTP response body
64 KiB, rows 200, result 256 KiB. Probes run on a bounded pool of 4, so a hung
host cannot stall `secrets.list`. Defaults sit in
`crates/trusty-secrets/src/server/settings.rs`; hard ceilings sit in code and
a setting cannot exceed them. The probe clock starts after the backend read.
That read can wait on an unlock prompt, so `secrets.test` joins the 120 s
deadline group in `deadline.rs`, not the 15 s default.

**Agent gate (Q3).** When the caller has an agent ancestor, the key must not
carry an agent deny (#10386). Otherwise the reply is `agent_use_refused`, and
the backend is not read. A human caller is not gated. The server judges the socket
peer's ancestry as `secrets.grant` does (`exec.rs:75-92`). Every call from an
MCP tool (§10.2) also carries `agent_caller: true`, because the daemon's
loopback `POST /rpc` path makes the long-running daemon the socket peer, and
the daemon has no agent ancestor. The claim can only tighten the gate: the
server applies the flag rule when either its own ancestry check or the claim
says agent. On that path the gate rests on tm's own code, as the console path
rests on the bridge verdict (§15.6).

**Result and exit contract.** A failed credential is a normal reply with
`ok: false` and a status, never a transport error. Transport errors use the
existing kinds: `invalid_params`, `vault_out_of_scope`, `not_found`,
`agent_key_denied`, `deadline_exceeded`, `audit_unavailable`, `internal`,
and the existing backend kinds for the value read (`backend_locked`,
`backend_timeout`, `backend_failed`).
This design adds no `ErrorKind`. `tm secrets test` and `query` exit `0` when
every probe is `ok`, `1` when a probe ran and failed, `2` on a usage error or a
refusal, and `3` on an internal fault.

**Audit.** One record per probe: key, type, probe, status. A `query` record
carries the SQL's SHA-256 and length, never its text. The record follows the
existing fail-closed rule: no audit, no backend read.

**Surface.** `secrets.test` and `secrets.set_type` join the method table. This
design adds no console route.

#### 15.11.6 Security properties

Each property is a test in the slice that ships it.

| # | Property |
|---|---|
| P1 | No probe output carries the value or a derived form of 8 characters or more: not stdout, stderr, the MCP result, error text, a log line at `trace`, the audit file, or a raw socket frame. |
| P2 | No value enters argv or an environment variable, the CLI's or a child's. The adapter spawns no child. |
| P3 | An echoing upstream — an HTTP stub that reflects the `Authorization` header, a postgres whose error text, `current_user` or row cell holds the password — yields `[REDACTED]` or a dropped field on every channel. |
| P4 | Postgres refuses writes at each of the five layers on its own (§15.11.3); a guard refusal opens zero connections. |
| P5 | An agent caller on a denied key gets `agent_key_denied` (#10459) and zero backend reads. |
| P6 | A value that fails its type's shape check opens no connection. |
| P7 | Removing the output scrubber turns the echo tests red (mutation check, run once and recorded in the S13 PR). |

#### 15.11.7 Slices and acceptance criteria

Rungs follow the [Rust Test Ladder](../../CLAUDE.md#rust-test-ladder). The
security review ([#7524](https://github.com/bobmatnyc/trusty-tools/issues/7524)
scope or a new child) clears S13 before S14 and S15 merge. Rung 4–6 slices
close at On Prod.

**S11 — spec and ADR ([#10238](https://github.com/bobmatnyc/trusty-tools/issues/10238)), docs, rung 1.**
This section, the §3 G-6, §9, §10.2 and §15.9 amendments, and ADR-0072.
§3.1 needs no change: it bars a surface that shows a value, not the use of a
value inside the server. Accepted when the doc gates pass and the nine D3b decisions read as decided.

**S12 — type in the index and wire ([#10239](https://github.com/bobmatnyc/trusty-tools/issues/10239)), trusty-secrets 0.2.2, rung 5.**
`SecretType`, `IndexRow`/`KeyMeta`/`SetRequest.secret_type`, `INDEX_VERSION`
2, `secrets.set_type`, the server-side shape proposal (`proposed_type`).

- A version-1 index file loads with every key untyped; a version-2 file round
  trips.
- An older client reads a newer `secrets.list`; an untyped `set` from a newer
  client works against an older server; a typed one is refused as
  `invalid_params`.
- An unknown type id is refused. `secrets.copy` keeps the type.
- `proposed_type` never assigns a type by itself.

**S13 — adapter core and `secrets.test` ([#10240](https://github.com/bobmatnyc/trusty-tools/issues/10240)), trusty-secrets 0.2.2, rung 5, security review gate.**
The `adapters` feature, the adapter trait, `ProbeResult`, the scrubber, the
audit record, the agent gate, the pool and limits; `reach`, `auth` and
`whoami` for `github_token` and `openai_api_key`.

- P1, P2, P3 (HTTP), P5, P6 and P7 hold, each with a sentinel test copying
  `resolve_sentinel_never_reaches_the_audit_file_or_logs`.
- Fault tests: timeout, unreachable host, wrong credential, malformed value,
  oversized body (cap), non-UTF-8 body, slow-drip server.
- `secrets.test` sits in the 120 s deadline group; the feature-closure test
  proves `api`/`store` consumers link no adapter dependency.

**S14 — `postgres_url` adapter ([#10241](https://github.com/bobmatnyc/trusty-tools/issues/10241)), trusty-secrets 0.2.2, rung 5 plus `code-critic` and security review.**
`whereis`, `server_info`, `query`, the five-layer write refusal, the pooled
endpoint rule.

- P4: one test per layer. The guard refuses `insert`, `update`, `delete`,
  `drop`, `create`, `copy`, `;` stacking, `/* */`, `--`, `select … for
  update`, `select into`, `explain analyze`, and
  `with x as (delete … returning *) select`, each as `refused` with zero
  connects counted by a stub. A test-only hook bypasses the guard and proves
  the server refuses a write: a real local postgres under `#[ignore]`, where
  `CREATE TABLE` fails in a read-only transaction.
- P3 for postgres: the password in error text, `current_user` and a row cell.
- The prototype's guard test inputs pass as the Rust corpus (Q9).

**S15 — CLI and MCP surface ([#10242](https://github.com/bobmatnyc/trusty-tools/issues/10242)), trusty-mpm 2.0.0, rung 6.**
The §9 verbs, the §10.2 tools, the `tm-secrets` skill and `secrets-manager`
agent text. The agent file's "No agent-callable client" line
(`content/agents/secrets-manager.md:47`) changes; both files are asserted on by
`crates/trusty-mpm/src/core/bundle_tests.rs`.

- P1 and P2 on the real binary: spawn `tm secrets test` and `query`, capture
  stdout and stderr, scan argv during a slow probe against a stub.
- MCP schemas are closed and carry no value field; descriptor tests copy
  `secrets_get_ref_schema_is_closed_and_documents_no_value`
  (`crates/trusty-mpm/src/mcp/tools/mod.rs:341`).
- Every MCP call sends `agent_caller: true`.
- Live: one smoke run of each verb under `scripts/sandbox_secrets_console.sh`
  against a local postgres and a stub HTTP server, showing a verdict and no
  value on any channel (the epic's closure condition).

---

## 16. Summary of Owner Amendments Folded In (2026-09-12 to 2026-10-01)

Each clause below responds to a verbatim owner instruction or answer recorded
on [#7517](https://github.com/bobmatnyc/trusty-tools/issues/7517):

- Headless unlock (2026-09-12): accept a service-account token from an env
  var for 1Password and Keeper; otherwise fail closed → §13 Q4.
- "let's just use 'set', remove 'add'" and "make --paste the default, throw
  an error if there is no value in the clipboard" (2026-09-17) → §9, §3 G-4.
- Cross-repo sharing by explicit `secrets.vault` only; `copy` stays
  in-project (2026-09-23) → §13 Q5, Q6.
- Secrets start after the search dashboard; a value of 8 characters or fewer
  shows only its length (2026-10-01) → §15.1, §15.6.
- "Secrets should be its own service in dashboard. Devs should be able to add
  secrets to any project or owner using the console interface, solving the
  issue of secrets in transcripts once and for all." (2026-10-01) → §3.1,
  §4 T-2, §15.6.
- "Secrets doesn't need to be a daemon. A crate accessed over UDS"
  (2026-10-01) → §15.2.
- "Should be lightweight and fast." (2026-10-01) → §7, §8.4, §10.1, §15.5.
- "It should have integrations with keychain, 1P, keeper, Vercel etc."
  (2026-10-01) → §15.4.
- List shows length and `updated_at`; first 8 characters once on set; owner
  scope from the git remote, no machine scope, project > owner; remote
  "Local or Tailscale"; Keychain first, then one PR per integration; Vercel
  development target opt-in per key (2026-10-01) → §15.3, §15.4, §15.6,
  §15.7.
- "It should also have integrations with programming languages."
  (2026-10-01); all three tiers in scope; per-key "agents may use" flag,
  default OFF → §15.8. Superseded 2026-10-28 (#10386, Bob D69/Af9, D6a): a
  per-key agent deny, default none, the `.env.local` model → §15.8.
