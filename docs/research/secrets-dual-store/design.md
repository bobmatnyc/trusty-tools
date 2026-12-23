# Secrets dual store: Keychain + 1Password on one write

Status: Proposal — awaits owner ratification (design-first rule #14047)
Request: owner, 03:20:27Z via Architect (ar-Tjr@1220): save passwords in 1Password as well as the Apple Keychain; synchronize vault organization.
Scope of this phase: design only. No code, no live Keychain or `op` call.

## 1. Current state (all paths under `crates/trusty-secrets/`)

- Write path: `secrets.set` handler `methods::set`, `src/server/methods.rs:234`. It opens ONE backend, `project.open_for_write(state, &project.resolved_config().backend)` (`:258`), wraps it in `SecretStore` and calls `set` / `set_for_agent` / `set_for_architect` (`:266-272`). `SecretStore::set` is `src/store/secret_store.rs:246`; it writes the names-only index and one backend.
- Backend trait: `SecretBackend::set(vault, key, value)`, `src/store/backend.rs:103`. It replaces any prior value. It returns `()`, so a backend cannot say "already the same" or "conflict".
- Response: `SetResponse { outcome: New|Updated, masked }`, `src/api/methods.rs:189-203`. One outcome, not per backend.
- Backend choice: `ResolvedConfig.backend` (`src/store/config.rs:292`), one value per project. `onepassword` is enabled only by the machine config (`MachineSecretsConfig.onepassword`, `config.rs:59`, `:157`).
- 1Password backend EXISTS: `src/store/onepassword/mod.rs` (`set` at `:288`). It runs `op item list --vault <v>`, then `op item create ... -` (template on stdin) or `op item edit <id> --template <0600 file>`. Never delete-then-create. Key is the item title, the trusty vault name is the 1Password vault name, category must be PASSWORD. Value never reaches argv. `op` is run by absolute path only (`program.rs`).
- Second-backend moves today: `secrets.copy`, `methods::copy` `:463`, writes through `SecretStore::set`, so it OVERWRITES a differing destination value. `secrets.delete` sweeps every backend (`:297`, `other_backends` `:364`).
- Dual save today: NO. One backend per write. A key can sit in two backends only by running `copy`.
- Missing 1Password vault: `set` fails `NO_VAULT` (`onepassword/mod.rs:~294`); nothing creates the vault.

## 2. Design

### 2.1 One write, two stores
Add a machine-config list `mirror = ["onepassword"]` (in the existing `MachineSecretsConfig`, beside `onepassword`). When the project backend is `keychain` and `mirror` names an enabled backend, `secrets.set` writes the primary first, then each mirror. No new verb, no new daemon, no new queue. Machine config only (as for `onepassword` enablement, `config.rs:157`), so a repository cannot turn on a mirror.
Why nothing simpler: `secrets.copy` already moves a key between backends but overwrites and is a second call; a client-side double call loses atomic audit and per-backend outcome.

### 2.2 Mapping (already shared)
Both backends are addressed by `(VaultName, SecretKey)`: Keychain by service/account derived from them, 1Password by vault name = `trusty/<owner>[/<repo>]` and item title = key. So owner/project/group maps to one vault/item name in both stores with no table. "Group" is the owner level (`trusty/<owner>`). Nothing new is stored.
Vault sync: a missing 1Password vault is a per-backend `failed(no_vault)`. Creating one is a separate opt-in step (issue 3), never implicit in a write.

### 2.3 Per-backend outcome
Add a read-compare before each mirror write, using the backend's own `get` (value stays in memory, `SecretValue`, zeroized):

| outcome | meaning |
|---|---|
| `saved` | key absent, written |
| `exists_same` | key present, value equal; nothing written |
| `conflict` | key present, value differs; NOT overwritten |
| `failed` | locked, no vault, timeout, `op` missing; reason code only |

`SetResponse` gains `backends: [{backend, outcome, reason?}]` (additive; the existing `outcome`/`masked` stay). A conflict or failure does not roll back the primary and the call reports partial. Existing `Updated` semantics on the PRIMARY are unchanged (user asked to set; replace is current behaviour). Mirrors never replace.
Open question for owner: if primary replaces a value and the mirror holds the old one, that is `conflict`. Resolution is the owner's, by hand, via `secrets.copy`-style explicit overwrite (out of scope).

### 2.4 Idempotent retry
Re-running the same set yields `exists_same` for stores already written and `saved` for the one that failed. No journal, no queue: the retry is the caller repeating the command, so no plaintext is ever stored for later.

### 2.5 No leaks, no deletion
- Values travel only in memory and `op` stdin/0600 template (existing `onepassword` runner). Audit and logs carry vault, key, backend, outcome; never a value or masked prefix beyond the existing length-only/mask rule.
- No delete anywhere in this path. `delete` stays as is.
- No SSH key is read, moved or stored. The owner's 1Password SSH-agent setting is not touched.
- No fallback: a locked 1Password is `failed(locked)`, never retried to a file.

### 2.6 Tests (fake stores)
Use the fake `SecretBackend`s used in `store_tests.rs` and `server/onepassword_tests.rs`, and a fake `op` shim (`onepassword/shim.rs`). Cases: saved/saved, exists_same, conflict not overwritten, 1P failed with Keychain saved, retry idempotent, argv and log contain no value. No live read in this phase.

## 3. New components and config surface
- One machine-config key: `mirror`. Why not simpler: the backend list per write must come from somewhere the repository cannot influence.
- One response field `backends`. Why: the owner asked for per-backend outcome.
- No new crate, process, queue or file.

## 4. Proposed issues (not filed)

1. Mirror write on `secrets.set`
   - AC1: with `mirror = ["onepassword"]`, one `secrets.set` writes Keychain then 1Password and returns `backends` with an outcome per store.
   - AC2: mirror never replaces a differing value (`conflict`), and a failed mirror leaves the primary written and reports partial.
   - AC3: a second identical set returns `exists_same` for both with no write.
   - AC4: fake-store tests cover each outcome; no value in argv, logs or audit.
2. Machine-config `mirror` key and doctor row
   - AC1: only the machine config can set `mirror`; a project file naming it is refused.
   - AC2: `secrets doctor` lists configured mirrors and whether each opens, without spawning a secret read.
3. Explicit 1Password vault sync
   - AC1: a separate verb lists trusty vaults missing in 1Password and, only on explicit confirm, runs `op vault create <name>`.
   - AC2: a write never creates a vault; no vault is renamed or deleted.
4. Reconcile report (read-only) for existing keys
   - AC1: reports, per vault/key, `saved/exists_same/conflict/missing` between Keychain and 1Password using the compare in 2.3.
   - AC2: output has names and outcomes only; it is run on demand and does not write.
