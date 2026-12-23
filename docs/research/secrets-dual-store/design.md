# Secrets dual store: Keychain + 1Password on one write

Status: Proposal — awaits owner ratification (design-first rule #14047)
Request: owner, 03:20:27Z via Architect (ar-Tjr@1220): save passwords in 1Password as well as the Apple Keychain; synchronize vault organization.
Revision 2 (Architect review ar-Tkj@1223: B1, B2, simplification, live check). Scope of this phase: design only. No code, no live Keychain or `op` call.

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
Add one boolean in the machine config (`MachineSecretsConfig`, beside `onepassword`, `config.rs:59`): `mirror_onepassword = true`. It takes effect only when the project backend is `keychain` and the `onepassword` backend is enabled. `secrets.set` writes the primary FIRST, then the mirror. Order matters: the primary compensates (deletes) a NEW key when the index publish fails (`secret_store.rs:344-353`), so the mirror must never be written before the primary succeeds. This is the one existing delete; the mirror path adds none. Only the machine config can set the flag (as `file` consent is, `server/project.rs:172-174`).
Why a boolean, not a list: only one mirror backend exists; a list invites untested combinations. Why not simpler: `secrets.copy` is a second call and overwrites; a client double call loses the single audited write and the per-backend outcome.

### 2.2 Mapping (already shared)
Both backends are addressed by `(VaultName, SecretKey)`. 1Password vault = `trusty/<owner>[/<repo>]`, item title = key. Group = owner level `trusty/<owner>`. No table. A missing 1Password vault is `failed(no_vault)` (`onepassword/mod.rs` `NO_VAULT`). Vault creation is out of this phase: the owner creates vaults in 1Password; a write never creates one.

### 2.3 Per-backend outcome (this phase: create-only mirror)
One `lookup` per call (cap total mirror time; each `op` call has its timeout). The mirror reads the item once, then:

| outcome | meaning |
|---|---|
| `saved` | item absent, created with `op item create` (stdin) |
| `exists_same` | item present, value equal; nothing written |
| `conflict` | item present, value differs; NOT written |
| `failed` | locked, no vault, timeout, `op` missing, duplicate title, non-PASSWORD item; a reason CODE only, never `op` stderr |

`SetResponse` gains `backends: [{backend, outcome, reason?}]` (additive). A mirror `conflict` or `failed` leaves the primary written and the call reports partial; the primary is not rolled back. A session that lapses between read and write maps to `failed(locked)`, not `conflict`.

### 2.4 B2: 1Password item edit decision
Established from code: the template is built only from title, category `PASSWORD` and one concealed `password` field (`item.rs:91-105`). `edit` runs `op item edit <id> --template <file>` with that template (`mod.rs:232-258`). Nothing in the code or the module doc states that other fields, sections, URLs, notes or tags survive that edit, and a fake `op` shim cannot show what the real CLI does with the template.
Decision: the mirror REFUSES to update an existing item (`exists_same` or `conflict` only; it never calls `op item edit`). Why: data loss on an item the owner built by hand is unrecoverable without deletion-style repair, and the refusal is provable with fake stores. The existing primary-backend 1Password `set` path (`mod.rs:288`) is unchanged. This gives up updating 1Password on rotation; see 2.5.
If the owner later chooses managed update, it is gated on a live check that `op item edit` keeps every other field/section/URL/notes/tag (2.8 step 5), plus a fake-shim test that the template carries them; not before.

### 2.5 B1: rotation and value compare — OPEN OWNER DECISION (Dvb)
Question: when the primary value is replaced, what happens to the mirror's old value? Not decided here. The text below stays as the proposal under that decision:
- Proposal (this document): the mirror never replaces. A rotation ends `conflict` for 1Password: Keychain new, 1Password old; the owner resolves by hand. Cost: stores diverge on every password change.
- Alternative for the owner to consider (reviewer's managed update, not adopted): compare-and-set on the PRIOR value of both stores; write both only when both priors are equal; fail closed on any read failure; needs new code to read the primary's prior value (`SecretStore::set` never reads it, `secret_store.rs:350`), a repair rule for primary-new/mirror-old, and 2.4's edit-preservation gate. Residual race: no compare-and-set exists in `op`; a change in the 1Password app between read and write is overwritten.

### 2.6 Idempotent retry
Re-running the same set gives `exists_same` where already written and `saved` where it failed. No journal, no queue, no stored plaintext. This holds for NEW keys; after a rotation (2.5) the retry stays `conflict`.

### 2.7 No leaks, no deletion
- Values live in memory only and in `op` stdin; the compare adds no formatting of a value. `reason` is a code. Audit: the existing single `Set` record per call (`methods.rs:236`, `Recording::Once`) gains the per-backend outcome codes, nothing else. `state.cache` evict (`methods.rs:276-281`) covers the mirror; no mirror value is cached.
- No delete, no SSH key movement, no fallback to a file when 1Password is locked.
- Tests (fake `SecretBackend`s as in `store_tests.rs`, fake `op` shim `onepassword/shim.rs`): saved/saved; exists_same; conflict not written and `op item edit` never invoked; mirror failed with Keychain saved; mirror not written when the primary fails; retry; argv, log, audit record, error text and `Debug` of values contain no value.

### 2.8 Live check (owner or QA, this Mac, after install)
Names and outcomes only; no value is printed or read back to the terminal.
1. Create a throwaway 1Password vault `trusty/<owner>/dualstore-check` by hand in the app; enable `mirror_onepassword` in the machine config.
2. In a throwaway checkout of that repo, set key `DUALSTORE_CHECK` from stdin (never argv). Expect `keychain: saved`, `onepassword: saved`.
3. Repeat the identical set. Expect `exists_same` for both.
4. Set a different value. Expect the primary updated and `onepassword: conflict`; confirm in the 1Password app that the item is unchanged.
5. Only if managed update was ratified: add a custom field, note, URL and tag to the item by hand, rotate, and confirm all survive.
6. Check `secrets doctor` and the audit log show names and outcomes and no value.
Undo without deletion: set `mirror_onepassword = false`. Leave the throwaway key and vault in place, or archive/remove them by hand in the 1Password app and Keychain Access; trusty performs no delete.

## 3. New components and config surface
One boolean `mirror_onepassword` (machine config only) and one additive response field `backends`. No new crate, process, queue, file, verb or doctor row. Dropped from the first build: the vault-sync verb and the reconcile report (the bar needs neither; a missing vault is `failed(no_vault)`).

## 4. Proposed issues (not filed)

1. Create-only 1Password mirror on `secrets.set`
   - AC1: with `mirror_onepassword = true`, one `secrets.set` writes Keychain then 1Password and returns `backends` with an outcome per store.
   - AC2: the mirror never calls `op item edit`; a differing existing item is `conflict` and unchanged; a failed mirror leaves the primary written and reports partial.
   - AC3: an identical second set returns `exists_same` for both with no write; the mirror is never written when the primary fails.
   - AC4: fake-store tests cover each outcome; no value in argv, logs, audit, error text or `Debug`.
2. Machine-only `mirror_onepassword` flag
   - AC1: only the account's machine config can enable it; a project file naming it is refused.
   - AC2: it has no effect unless the project backend is `keychain` and `onepassword` is enabled.
3. Live-check script for the dual write (names and outcomes only)
   - AC1: a documented procedure (2.8) runs on the owner's Mac against a throwaway vault and prints no value.
   - AC2: its undo needs no delete by trusty.
4. Owner decision Dvb: rotation and managed update (decision first, build only if ratified)
   - AC1: owner picks refuse-on-rotation (2.5 proposal) or managed update.
   - AC2: if managed update, a fake-shim test shows the edit template carries every other field/section/URL/notes/tag, and live step 5 passes before enablement.
