---
name: rust-review
description: "Rust review checks: idiom, needless clone, allocation and collect, dead code, unused dependency, async lock hazard, suppression form and unwrap in library code, each with how to detect it, its lint and a severity. Use when a review target or diff has .rs files or a Rust crate's Cargo.toml; not for other languages."
user-invocable: false
metadata:
  version: "0.1.0"
category: agent-reference
effort: low
---
# Rust Review

Load this for a review whose target or diff has a `.rs` file or a Rust crate's
`Cargo.toml`. A review with neither does not load it.

It adds checks, not verdict rules. Severity, the 80% confidence filter and the
disposition come from `code-review-standards`. Report only lines the diff adds
or changes.

Lint names are clippy's (rustc's where marked) on toolchain 1.98.1. A
**default-allow** lint reports only when the run adds `-W clippy::<name>`. A
**default-warn** lint already fails a `-D warnings` CI run, so a hit in a
reviewed diff means that gate did not run on it. `redundant_clone`,
`needless_collect` and `significant_drop_*` are nursery lints: confirm each
hit by reading the code before you report it.

## Checks

| Check | How to detect | Lints | Severity |
|---|---|---|---|
| Idiomatic Rust | `&String`, `&Vec<T>` or `&Box<T>` parameters; index loops over a collection; a hand-written `match` where `?`, `map` or `ok_or` reads plainer; a function too long or deep to follow | default-allow: `cognitive_complexity`, `too_many_lines`; default-warn: `needless_range_loop`, `too_many_arguments`, `type_complexity`, `excessive_nesting` | LOW; MEDIUM when the shape hides a bug |
| Needless clone or allocation | `.clone()`, `.to_string()` or `.to_owned()` on a value only borrowed later; an owned parameter only read; `format!` pushed onto a `String`; a `Regex` or client built inside a loop | default-allow: `redundant_clone`, `implicit_clone`, `assigning_clones`, `format_push_string`, `inefficient_to_string`, `needless_pass_by_value`; default-warn: `clone_on_copy`, `unnecessary_to_owned`, `redundant_allocation`, `redundant_iter_cloned`, `iter_overeager_cloned`, `regex_creation_in_loops` | LOW; MEDIUM in a loop, per request or on a hot path |
| Needless collect | `.collect()` then only iterated, counted or searched; a `Vec` literal only iterated; `contains` then `insert` on a set | default-allow: `needless_collect`, `set_contains_or_insert`; default-warn: `useless_vec`, `vec_init_then_push` | LOW; MEDIUM in a loop |
| Dead code | an added item with no caller (search for it); a `pub` item no other crate reaches; a replaced path left in place | rustc default-warn: `dead_code`; rustc default-allow: `unreachable_pub` | MEDIUM |
| Unused dependency | a `Cargo.toml` entry the diff adds whose crate name (`-` read as `_`) no source of that crate uses | rustc default-allow: `unused_crate_dependencies` (noisy across lib, bin and test targets: confirm by search) | MEDIUM |
| Async lock hazard | a `std::sync` `Mutex` or `RwLock` guard, or a `RefCell` borrow, alive at an `.await`; a lock taken in a `match` or `if let` scrutinee; a guard held past its last use; a future dropped by `let _ =`; an `async fn` that never awaits | default-warn: `await_holding_lock`, `await_holding_refcell_ref`, `await_holding_invalid_type`, `let_underscore_future`; default-allow: `significant_drop_tightening`, `significant_drop_in_scrutinee`, `large_futures`, `unused_async`, `mutex_atomic` | HIGH for a guard held across `.await` (deadlock); MEDIUM otherwise |
| Suppression form | an added bare `#[allow(..)]`; prefer `#[expect(lint, reason = "...")]`, or `#[cfg_attr(<cfg>, allow(lint, reason = "..."))]` for a feature-gated item | default-allow: `allow_attributes`, `allow_attributes_without_reason`; rustc default-warn: `unfulfilled_lint_expectations` (an `expect` that no longer fires) | LOW; MEDIUM for a bare `allow(dead_code)` |
| Unwrap in library code | `.unwrap()`, or `.expect()` without a runtime-impossible invariant, in a library crate's non-test code. Tests and a binary's `main` are exempt | default-allow: `unwrap_used` | CRITICAL on a fallible I/O call (`code-review-standards`); MEDIUM otherwise |

## Not In Scope

- Formatting and import order: `cargo fmt` owns them.
- Lines the diff does not touch, unless a CRITICAL security issue sits there.
