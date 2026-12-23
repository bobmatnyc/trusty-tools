# Secrets dual store: Keychain + 1Password on one write

Status: Proposal — awaits owner ratification (design-first rule #14047)
Request (#14103): save passwords in 1Password as well as the Apple Keychain; synchronize vault organization.
Revision 5 (Architect 04:22Z: stop on any conflict; no implicit repair; Dvb managed update; B2 field-preserving edit; vault organization restored as its own slice, Architect 04:21Z). Scope of this phase: design only. No code, no live Keychain or `op` call.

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
Both stores are addressed by `(VaultName, SecretKey)`: 1Password vault `trusty/<owner>[/<repo>]`, item title = key; group = owner vault `trusty/<owner>`. No table. `op` says "isn't a vault" both for a missing 1Password vault and for one this identity cannot see, so O is unknown (`?`, row 6): 1Password is `failed(no_vault)`, the Keychain is `skipped`, nothing is written. The write path (2.1-2.7) never reads in bulk, backfills, deletes, or creates/renames/deletes a vault; one key per call. Vault organization is the separate slice in 2.9.

### 2.3 Managed update: read, decide, re-check, write
Let N = requested value, K = Keychain prior, O = 1Password prior, `abs` = absent, `?` = unknown (read failed, locked, timeout). Both priors are read into `SecretValue` (zeroized, never formatted) BEFORE any write: K via `SecretBackend::get` (`keychain.rs:340`), O via `lookup` then `op read` (`onepassword/mod.rs:173,271`; one lookup per call).
Rule: an existing value changes only when BOTH old copies match each other, on every attempt including a retry. An `op item list` that exits 0 with anything but a JSON array (blank output included) is a failed read, so O is `?`; only `[]` is an empty vault. A missing copy is created only when the existing copy already equals N. Anything else, and any `?`, writes nothing to either store.

| # | K | O | Action | Keychain / 1Password result |
|---|---|---|---|---|
| 1 | abs | abs | create both | saved / saved |
| 2 | = O, != N | = K | update both | updated / updated |
| 3 | = N | = N | none | exists_same / exists_same |
| 4 | = N | abs | create 1Password only | exists_same / saved |
| 5 | abs | = N | create Keychain only | saved / exists_same |
| 6 | any other state, or any `?` | | stop | the store at fault reports `conflict` with reason `reconciliation_needed` (or `failed(reason)` for a `?`); the other `skipped` |

Symmetry check: rows 4 and 5 are mirror images (the existing copy equals N, the absent one is created). Row 2 is the only update and needs K = O. K present with O abs and K != N is row 6 (the old "write both" is removed), as is K abs with O present and != N. Row 1 leaves no old copy to protect.
Concurrency check, per store, immediately before each write; a difference from the first read stops that write and everything after it:
- Keychain: re-read and compare to K (`keychain.rs:340`). No version exists in the code; compare only.
- 1Password: `op item get <id> --vault <v> --format json` and compare `updated_at`/`version` to the first read, else re-read `op read` and compare (`mod.rs:271`). The current listing keeps only id, title, category, vault (`item.rs:28-36`), so the version field is not parsed today; whether `op` returns it is a live-check item (2.8 step 2). Without it the compare is by value.
Sequence: read K, O; decide by table; re-check K and O; write primary; re-check O; write mirror. Both re-checks come before the first write, so a change seen by the re-check stops before any write.
One key at a time: in one server, mirrored sets of the same (vault, key) run one after the other, first read to last write, so neither writes between the other's re-check and its write. A set of another key does not wait. The wait is at most 10 s; then the call is refused as busy (`index_busy`) with nothing read or written. This turn is taken before the index lock, never after it. It does not cover another process, `copy`, `delete`, or a set with the mirror off.
Limits, plainly: a re-read or version check narrows the race and cannot close it. Neither Keychain nor `op` has compare-and-set, and there is no atomic two-store write. An outside editor (1Password app, another machine, Keychain Access) that changes a copy after the last re-check and before our write to that store is overwritten, and nothing detects it afterwards. The same applies between the Keychain write and the 1Password write (the window is one `op item get` plus one `op item edit`). What the user sees: normally the per-store outcomes only; for a change caught by a re-check, `conflict`/`reconciliation_needed` with nothing written; for a change in the unclosed window, a normal-looking success.
Errors map: session lapse or locked is `failed(locked)`, never `conflict`. `reason` is a code, never `op` stderr (`mod.rs:6`).

### 2.4 Response and audit
`SetResponse` gains `backends: [{backend, outcome, reason?}]`, outcome one of `saved | updated | exists_same | conflict | failed | skipped` (additive; `api/methods.rs:189-203` otherwise unchanged). The single `Set` audit record per call (`methods.rs:236`, `Recording::Once`) gains the outcome codes and nothing else. `state.cache` evict (`methods.rs:276-281`) covers both stores.

### 2.5 Partial write: report and stop, no implicit repair
Rule: no rollback, no delete, no restore, no automatic repair, and no marker or new index state (`mirror_pending_version` is removed; nothing else needs it). If one store is updated and the other fails, the call reports the failed store `failed(reason)` or `conflict`/`reconciliation_needed` and the owner reconciles by hand in 1Password or Keychain Access. The next save with K = N and O != N is row 6 and stops; a different value N2 meets the same K != O and stops too.
A Keychain write that ran but did not finish is reported the same way, never as a bare error: when the value landed and its index row did not, the Keychain is `updated` (or `saved`) with reason `index_failed`; when the write was cut at its time limit it may still land, so the Keychain is `failed(timeout)`. 1Password is `skipped` and `reconciliation_needed` is set. The one undo is of an item this same call created: it is removed again when its index row cannot be written, and the call then returns the plain error, because nothing changed. A Keychain item that existed before the call is never deleted, with or without an index row, mirrored or not.
Only rows 1, 4, 5 retry safely: a new key where Keychain was saved and 1Password failed is K = N, O abs on the next identical save, row 4, which creates the missing copy because the existing copy equals N.
Worked example: `API_TOKEN`, K = O = v1. User saves v2: row 2; Keychain becomes v2, `op` fails mid-edit: `updated / failed(locked)`, reported as `reconciliation_needed`. User saves v2 again: K = v2, O = v1, row 6, nothing written, same report. The owner sets the 1Password item to v2 by hand (or restores Keychain); the next save is row 3.

### 2.6 B2: preserve every 1Password field on update
Today `edit` sends a template of title, category and one `password` field (`item.rs:91-105`) with `op item edit <id> --template <file>` (`mod.rs:233-258`); `Listed` drops everything else (`item.rs:28-36`). Whether `op` merges or replaces on that template is not shown by the code, so the update path stops using it.
Mechanism: (1) `op item get <id> --vault <v> --format json` into a zeroizing `SecretValue` (new call beside `lookup`, `mod.rs:173`); the full item including other fields and sections is held in memory only. (2) Parse; replace only the `value` of the field whose id is `password` (the `FIELD` const used at `item.rs:96`); every other field, section, URL, notes and tag is carried unchanged. (3) Write that JSON through the existing `TemplateFile` (0600 file in a 0700 directory, removed on drop, `mod.rs:245`) and run `op item edit <id> --vault <v> --template <file>` as at `mod.rs:247`. The value is never in argv; `op item edit` takes no stdin template, so a `password[password]=N` assignment (value in argv) is rejected. Other fields' values also pass through that same 0600 file; the exposure class is the one the owner approved on 2026-10-07 (`mod.rs:21-22`).
Lines that change: `item.rs` gains `merged_template(full_item, value)` next to `template` (`:91`); `mod.rs:288-300` `set` calls it on the update branch (create keeps `template`, `:214-230`); `edit` (`:233`) takes the merged template. This also changes the existing 1Password-primary update path, which is intended.
Fake `op` shim test (`onepassword/shim.rs`): fetched item carries extra field, section, URL, notes and tags; assert the template the shim receives has every one byte-identical and only the password value differing, and that argv holds no value. A fake cannot show that real `op` accepts read-only fields (`id`, `updated_at`) in a template; step 4 of 2.8 proves that. If real `op` rejects them, the merge strips only those fixed read-only keys, and the test asserts that list.

### 2.9 Vault organization: separate slice; preview, then scoped apply
Request basis: owner 03:20:27Z, "Synchronize vault organization". Independent of 2.1-2.8; it can ship before or after the dual write.
Inputs: a scope selector, `--owner <o>`, `--project <o/r>` or `--group <o>` (group = the owner vault `trusty/<owner>`; project = `trusty/<owner>/<repo>`), resolved to trusty vault names through the existing scope code (`server/methods.rs:130` `scopes`, `store/scope.rs`). No selector in this phase means the checkout's own scope only; never every vault on the machine.
Outputs: one row per trusty vault: `{vault, status, item_count, reason_code}`; names, counts and reason codes only. Statuses: `present` (exactly one private match), `missing` (no match), `ambiguous`, `unknown` (`op` locked, timed out, or an unreadable list).
Ambiguity kinds (reason codes): `several_vaults` (more than one 1Password vault has that exact name); `name_variant` (a vault differs only by case or surrounding/inner whitespace); `shared_vault` (the only match is a shared vault, not private to this account); `title_collision` (two items in the vault share one key title, the condition `single` already refuses, `mod.rs:201`); `foreign_category` (an item with the key's title is not category PASSWORD, `mod.rs:188-190`).
`op` calls, all metadata only:
- `op vault list --format json`: NEW call (no current code runs it; `grep` of `crates/trusty-secrets/src` finds no `vault list`). Returns vault id, name and shared/private indicators; no items, no values. Whether the output marks shared vaults is live step V2.
- `op item list --vault <v> --format json`: EXISTING, `onepassword/mod.rs:173-180` (`lookup`). Parsed by `Listed` (`item.rs:28-36`) which keeps id, title, category, vault id; `op` also returns `version` (the shim row at `shim.rs:62` carries it, and 2.3's version check can use it). It returns item metadata, not field values. The preview counts titles and never calls `op read` or `op item get`.
Both run through the shared runner, absolute path, no value in argv, stderr never copied into an error (`mod.rs:33-39`). Read-only: the preview cannot reach `create`, `edit` or `delete`.
Preview identity: the preview also returns `preview_id`, a SHA-256 over the canonical rows (selector, `op` account id, and for every row vault name, status, reason code, item count, matched vault ids). It holds names and counts only; it is not a secret.

#### 2.9.1 Apply (scoped create), `secrets vault-apply`
Why: the owner asked to synchronize organization; a list alone leaves the owner creating vaults by hand.
Inputs: the same selector as the preview, `--preview-id <id>` from a preview, one or more `--vault <name>` (each must be a row of THAT preview), and `--confirm`. No `--all`, no wildcard, no default selection.
Flow:
1. Re-run the preview for the selector (the same two read-only `op` calls) and recompute `preview_id`.
2. Re-check every selected row against the fresh preview before any create. If the id differs, the apply stops with `stale_preview`. If a selected name is not a row of the preview, `not_in_preview`; if its status is not `missing`, `not_missing`.
3. Any row failing a re-check or stop condition aborts the WHOLE apply before the first create: nothing is created, and each selected row reports its status or reason.
4. Otherwise create one vault per selected row, sequentially: `op vault create <name>`. Argv carries only the validated vault name (`VaultName`, `api/names.rs:176`) and the fixed `--account <pinned id>` taken from the machine config as for every `op` call (`mod.rs:33-39`); no secret exists on this path to put in argv. No optional flag is passed: no `--description`, no `--icon`, and no `--allow-admins-to-manage` (that would override the account's default policy).
5. A create that fails ends the apply: later rows are not attempted, created rows are reported, nothing is rolled back or deleted.
6. After each create, run `op vault list --format json` again and require exactly one matching vault; otherwise report `unverified` and stop.
Private vaults: `op vault create` has no sharing flag, and sharing needs separate `op vault user|group grant` calls that this design never makes, so the new vault is created for the signed-in account alone. The CLI docs do not state the default privacy (checked 2026-12-22 against the `op vault` reference), and the Business account policy can add admin access. That is verified in the later live phase; until it passes, `vault-apply` stays disabled (ships behind the machine-config flag `vault_apply = true`).
Stop reasons (the row writes nothing; all abort the apply per step 3): `ambiguous` (any kind in 2.9), `shared_vault` (a match is shared), `cross_account` (the target vault or session account is not the pinned one), `access_unclear` (`op` locked or timed out, several accounts signed in and none pinned, or permission to create vaults unknown/denied), `stale_preview`, `not_in_preview`, `not_missing`, `invalid_name`, `unverified`.
Never in this slice: rename, delete, permission or membership change, item move, item or value backfill, shared-vault creation, bulk create without per-row selection.
Tests (fake `op` shim only): happy create of one and of several selected rows; each stop reason above; selection mismatch; stale preview (fixture changes between preview and apply); a row failing re-check creates nothing for the other rows; create failure mid-list reports created rows and stops; no `op` call other than `vault list`, `item list`, `vault create`; argv holds only the name and the account id; no rename/delete/grant call is ever made.
Live: NOTHING runs against live vaults in this phase, the preview included. The vault live steps (earlier V1-V4, plus a create against a private test vault and the privacy-default check) move to a later, separately cleared phase with the owner's explicit go-ahead.

### 2.7 No leaks, no deletion
No value in argv, logs, audit, error text, `Debug` or any queue. No delete, no vault operation, no SSH key movement, no fallback to a file when locked. Tests with fakes: each table row; stop on `?`; stop on a changed re-check before any write; partial write reports `reconciliation_needed`, and a retry with K = N, O != N writes nothing; K present with O abs and K != N writes nothing; primary failure writes no mirror; field preservation; leak tests above.

### 2.8 Live check (owner or QA, this Mac; names and outcomes only)
1. By hand in the 1Password app: vault `trusty/<owner>/dualstore-check`, item titled `DUALSTORE_CHECK` (category Password, password = test value T) with an extra field, a section, a URL, notes and a tag. Enable `mirror_onepassword` in the machine config.
2. Confirm `op item get ... --format json` shows `updated_at`/`version` (record yes/no only).
3. In a throwaway checkout, set `DUALSTORE_CHECK` = T from stdin (Keychain has none). Expect row 5: `saved / exists_same`. Setting a value other than T here must instead stop with `reconciliation_needed` and write nothing; try it once.
4. Set a new value twice. Expect row 2 (`updated / updated`) then row 3 (`exists_same / exists_same`); in the app, extra field, section, URL, notes and tag are intact.
5. Lock `op`, set another value: expect `skipped / failed(locked)` from the up-front read; both copies unchanged.
6. Edit the item in the app, then save the value Keychain holds: expect `conflict`/`reconciliation_needed`, nothing written.
No value is printed in any step. The mid-write partial case is covered by fake-store tests, not live.
Undo with no delete by trusty: set `mirror_onepassword = false`; leave the throwaway key, item and vault, or remove them by hand in the 1Password app and Keychain Access.

## 3. New surface
Write slice: one boolean (machine config), one additive response field `backends`, one `op item get` call (no new index state). Vault slice (2.9): read-only `secrets vault-preview`, gated `secrets vault-apply` (flag `vault_apply`), and the `op vault list` and `op vault create` calls. No new crate, process, queue or file. The reconcile verb stays dropped.

## 4. Proposed issues (not filed)

1. Managed-update dual write on `secrets.set`
   - AC1: with `mirror_onepassword = true`, one `secrets.set` reads both priors in memory, applies the 2.3 table (existing values change only when both old copies match), and returns `backends` with an outcome per store.
   - AC2: any `?`, mismatch, or re-check difference stops before any write in either store; nothing is deleted.
   - AC3: the primary is written first and the mirror is never written when the primary fails.
   - AC4: fake-store tests cover every table row; no value in argv, logs, audit, error text or `Debug`.
2. Stop on conflict; no implicit repair
   - AC1: a missing copy is created only when the existing copy equals the new value (rows 4 and 5); K present with O absent and K != N writes nothing.
   - AC2: after a partial write the call reports `reconciliation_needed`; a later save with K = N and O != N writes nothing; no marker or index state exists.
   - AC3: no code path deletes or rolls back a value in either store.
3. Field-preserving 1Password update
   - AC1: the update path fetches the full item and replaces only the `password` field value, with the value never in argv.
   - AC2: a fake `op` shim test asserts every other field, section, URL, notes and tag reaches `op item edit` unchanged.
4. Machine-only flag and live-check procedure
   - AC1: only the account's machine config enables `mirror_onepassword`; a project file naming it is refused.
   - AC2: the 2.8 procedure runs on a throwaway vault, prints no value, and its undo needs no delete by trusty.
5. Vault organization preview (`secrets vault-preview`, read-only; separate from 1-4)
   - AC1: given `--owner`, `--project` or `--group`, it returns per trusty vault a status (`present`/`missing`/`ambiguous`/`unknown`), a reason code (`several_vaults`, `name_variant`, `shared_vault`, `title_collision`, `foreign_category`), counts only, and a `preview_id` over the rows.
   - AC2: it calls only `op vault list --format json` and `op item list --vault <v> --format json`; it never reads an item value and never creates, edits, renames or deletes.
   - AC3: fake-`op` tests cover missing, each ambiguity kind, an empty account and a locked `op` (`unknown`, never `missing`).
6. Scoped vault apply (`secrets vault-apply`, behind `vault_apply`; after 5)
   - AC1: it runs only with a `--preview-id` and explicit `--vault` rows from that preview plus `--confirm`; a fresh re-preview with a different id stops with `stale_preview`, and a selected row that is not in the preview or not `missing` is refused.
   - AC2: if any selected row fails a re-check or hits a stop reason (`ambiguous`, `shared_vault`, `cross_account`, `access_unclear`), nothing is created for any row; otherwise it runs `op vault create <name>` once per row, with only the name and pinned account in argv, and verifies each by a listing.
   - AC3: it never renames, deletes, changes permissions or membership, moves items, backfills, or creates a shared vault.
   - AC4: fake-`op` tests cover happy create, each stop reason, selection mismatch, stale preview and mid-list failure; no live vault is touched in this phase.
