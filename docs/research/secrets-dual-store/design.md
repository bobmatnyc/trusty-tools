# Secrets dual store: Keychain + 1Password on one write

Status: Proposal — awaits owner ratification (design-first rule #14047)
Request: owner, 03:20:27Z via Architect (ar-Tjr@1220): save passwords in 1Password as well as the Apple Keychain; synchronize vault organization.
Revision 3 (owner decision Dvb: managed update; B2: preserve all item fields). Scope of this phase: design only. No code, no live Keychain or `op` call.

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
Machine-config boolean `mirror_onepassword = true` (`MachineSecretsConfig`, `config.rs:59`; only the machine config can set it, as `file` consent is, `server/project.rs:172-174`). Effective only when the project backend is `keychain` and `onepassword` is enabled. Applies to a user `secrets.set` only; `copy`, `delete` and every read path are unchanged. Order: primary (Keychain) first, then mirror. The primary carries the agent-deny and index checks (`methods.rs:258-272`) and compensates (deletes) a NEW key on index failure (`secret_store.rs:344-353`), so the mirror is never written first. That compensation is the one existing delete; this design adds none.
Why not simpler: `secrets.copy` is a second call and overwrites; a client double call loses the single audited write and per-store outcome.

### 2.2 Mapping
Both stores are addressed by `(VaultName, SecretKey)`: 1Password vault `trusty/<owner>[/<repo>]`, item title = key; group = owner vault `trusty/<owner>`. No table. A missing 1Password vault is `failed(no_vault)`. Out of scope, always: bulk reads, backfill of other keys, deletes, vault create/rename/delete. One key per call.

### 2.3 Managed update: read, decide, re-check, write
Let N = requested value, K = Keychain prior, O = 1Password prior, `abs` = absent, `?` = unknown (read failed, locked, timeout). Both priors are read into `SecretValue` (zeroized, never formatted) BEFORE any write: K via `SecretBackend::get` (`keychain.rs:340`), O via `lookup` then `op read` (`onepassword/mod.rs:173,271`; one lookup per call).
Allowed states (any other state, and any `?`, writes nothing to either store):

| # | K | O | Action | Keychain / 1Password result |
|---|---|---|---|---|
| 1 | abs | abs | write both | saved / saved |
| 2 | = O, != N | = K | write both | updated / updated |
| 3 | = N | = N | none | exists_same / exists_same |
| 4 | present | abs | write both (1Password create) | updated or exists_same / saved |
| 5 | abs | = N | primary only (an earlier index failure compensated it) | saved / exists_same |
| 6 | = N | present, != N, repair marker valid (2.5) | mirror update only | exists_same / updated |
| 7 | anything else, or any `?` | | stop | conflict or failed(reason) for the store at fault; the other reports `skipped` |

Row 4 is one user-chosen key, not a backfill. The agreed rotation case ("mirror equals the primary's prior") is row 2; its repaired form is row 6.
Concurrency check, per store, immediately before each write; a difference from the first read stops that write and everything after it:
- Keychain: re-read and compare to K (`keychain.rs:340`). No version exists in the code; compare only.
- 1Password: `op item get <id> --vault <v> --format json` and compare `updated_at`/`version` to the first read, else re-read `op read` and compare (`mod.rs:271`). The current listing keeps only id, title, category, vault (`item.rs:28-36`), so the version field is not parsed today; whether `op` returns it is a live-check item (2.8 step 2). Without it the compare is by value.
Sequence: read K, O; decide by table; re-check K and O; write primary; re-check O; write mirror. Both re-checks come before the first write, so a change in either store stops before any overwrite in either store. Residual window (no compare-and-set in `op` or Keychain): between the last re-check and the write.
Errors map: session lapse or locked is `failed(locked)`, never `conflict`. `reason` is a code, never `op` stderr (`mod.rs:6`).

### 2.4 Response and audit
`SetResponse` gains `backends: [{backend, outcome, reason?}]`, outcome one of `saved | updated | exists_same | conflict | failed | skipped` (additive; `api/methods.rs:189-203` otherwise unchanged). The single `Set` audit record per call (`methods.rs:236`, `Recording::Once`) gains the outcome codes and nothing else. `state.cache` evict (`methods.rs:276-281`) covers both stores.

### 2.5 Partial-write repair rule
Rule: no rollback, no delete, no restore. After a partial write the call reports the mirror `failed` and leaves the primary as written. When the mirror write failed and 1Password was unchanged since the first read, record on the names-only index row (`store/index.rs`) the item version read (`mirror_pending_version`; no value, no hash of a value). The next IDENTICAL user save (same N) reads K = N and O = X != N; row 6 proceeds only if the pending version is present AND the item's current version equals it, which shows nobody changed 1Password since the read that established X. Row 6 writes the mirror only, then clears the marker. Without a marker, or with a version mismatch, or when `op` returns no version, the state is row 7 and nothing is written; the owner resolves by hand in 1Password. A save with a different value N2 is a new decision: the table applies from scratch, and K = N, O = X is row 7.
Worked example: key `API_TOKEN`, K = O = v1. User saves v2. Reads K = O = v1, row 2. Re-checks pass, Keychain becomes v2, `op` is locked: 1Password `failed(locked)`; marker = item version 7. Unlock `op`, user saves v2 again: K = v2 = N, O = v1, marker version 7 equals current 7, row 6, 1Password becomes v2, marker cleared: `exists_same / updated`. Had the owner edited the item in 1Password (version 8) in between, row 7: `conflict`, nothing written.
New state and why: one optional field on the existing names-only index row. Nothing simpler can tell "O is the value we read" from "O is a value someone set since" without storing a value or a value hash.

### 2.6 B2: preserve every 1Password field on update
Today `edit` sends a template of title, category and one `password` field (`item.rs:91-105`) with `op item edit <id> --template <file>` (`mod.rs:233-258`); `Listed` drops everything else (`item.rs:28-36`). Whether `op` merges or replaces on that template is not shown by the code, so the update path stops using it.
Mechanism: (1) `op item get <id> --vault <v> --format json` into a zeroizing `SecretValue` (new call beside `lookup`, `mod.rs:173`); the full item including other fields and sections is held in memory only. (2) Parse; replace only the `value` of the field whose id is `password` (the `FIELD` const used at `item.rs:96`); every other field, section, URL, notes and tag is carried unchanged. (3) Write that JSON through the existing `TemplateFile` (0600 file in a 0700 directory, removed on drop, `mod.rs:245`) and run `op item edit <id> --vault <v> --template <file>` as at `mod.rs:247`. The value is never in argv; `op item edit` takes no stdin template, so a `password[password]=N` assignment (value in argv) is rejected. Other fields' values also pass through that same 0600 file; the exposure class is the one the owner approved on 2026-10-07 (`mod.rs:21-22`).
Lines that change: `item.rs` gains `merged_template(full_item, value)` next to `template` (`:91`); `mod.rs:288-300` `set` calls it on the update branch (create keeps `template`, `:214-230`); `edit` (`:233`) takes the merged template. This also changes the existing 1Password-primary update path, which is intended.
Fake `op` shim test (`onepassword/shim.rs`): fetched item carries extra field, section, URL, notes and tags; assert the template the shim receives has every one byte-identical and only the password value differing, and that argv holds no value. A fake cannot show that real `op` accepts read-only fields (`id`, `updated_at`) in a template; step 4 of 2.8 proves that. If real `op` rejects them, the merge strips only those fixed read-only keys, and the test asserts that list.

### 2.7 No leaks, no deletion
No value in argv, logs, audit, error text, `Debug` or any queue. No delete, no vault operation, no SSH key movement, no fallback to a file when locked. Tests with fakes: each table row; stop on `?`; stop on a changed re-check before any write; partial then repair; marker mismatch refuses; primary failure writes no mirror; field preservation; leak tests above.

### 2.8 Live check (owner or QA, this Mac; names and outcomes only)
1. By hand in the 1Password app: vault `trusty/<owner>/dualstore-check`, item titled `DUALSTORE_CHECK` (category Password) with an extra field, a section, a URL, notes and a tag. Enable `mirror_onepassword` in the machine config.
2. Confirm `op item get ... --format json` shows `updated_at`/`version` (record yes/no only).
3. In a throwaway checkout of that repo, set `DUALSTORE_CHECK` from stdin. Expect row 4: Keychain updated/exists_same, 1Password exists_same or conflict as the item holds; no value printed.
4. Set a new value twice. Expect row 2 (`updated / updated`) then row 3 (`exists_same / exists_same`); in the app, extra field, section, URL, notes and tag are intact.
5. Lock `op`, set a new value: expect `updated / failed(locked)`; unlock, repeat the same value: row 6.
6. Edit the item in the app, set again: expect `conflict`, item unchanged.
Undo with no delete by trusty: set `mirror_onepassword = false`; leave the throwaway key, item and vault, or remove them by hand in the 1Password app and Keychain Access.

## 3. New surface
One boolean (machine config), one additive response field `backends`, one optional names-only index field `mirror_pending_version`, one `op item get` call. No new crate, process, queue, file, verb or doctor row. Dropped: vault-sync verb, reconcile verb.

## 4. Proposed issues (not filed)

1. Managed-update dual write on `secrets.set`
   - AC1: with `mirror_onepassword = true`, one `secrets.set` reads both priors in memory, applies the 2.3 table, and returns `backends` with an outcome per store.
   - AC2: any `?`, mismatch, or re-check difference stops before any write in either store; nothing is deleted.
   - AC3: the primary is written first and the mirror is never written when the primary fails.
   - AC4: fake-store tests cover every table row; no value in argv, logs, audit, error text or `Debug`.
2. Partial-write repair marker
   - AC1: a failed mirror write with an unchanged item records `mirror_pending_version` on the names-only index row, with no value or value hash.
   - AC2: an identical second save proceeds by row 6 only when the version matches, writes the mirror only, and clears the marker; any mismatch or missing version refuses.
3. Field-preserving 1Password update
   - AC1: the update path fetches the full item and replaces only the `password` field value, with the value never in argv.
   - AC2: a fake `op` shim test asserts every other field, section, URL, notes and tag reaches `op item edit` unchanged.
4. Machine-only flag and live-check procedure
   - AC1: only the account's machine config enables `mirror_onepassword`; a project file naming it is refused.
   - AC2: the 2.8 procedure runs on a throwaway vault, prints no value, and its undo needs no delete by trusty.
