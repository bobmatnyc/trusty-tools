# trusty-delegation-guard

A library of wire types for the trusty-mpm delegation guard: `dg.event.v1`, the policy bundle, `dg.verdict.v1`, canonical hashing and redaction.

Nothing to configure here. Setup of the tools that use it goes through the Architect: run the installer, then `tm architect`.

## Use

The crate is not on crates.io; depend on it from the repository:

```toml
[dependencies]
trusty-delegation-guard = { git = "https://github.com/bobmatnyc/trusty-tools" }
```

Hash a session id the way a stored event does:

```rust
use trusty_delegation_guard::hash::session_hash;

let hash = session_hash("session-1");
println!("{}", hash.as_str());
```

Wire types for the trusty-mpm focused delegation guard, a SHADOW-only
observer of Agent/Task dispatches.

The `types` feature (default, and the only feature today) defines:

- `dg.event.v1` — one observation of a dispatch at the contract or launch
  boundary. Raw session and tool-use ids are stored only as hashes; the prompt
  is stored as a redacted excerpt of at most 8 KiB plus a digest.
- The per-project policy bundle. A bundle refuses rules from another project.
- `dg.verdict.v1` — the evaluator's answer. An error never becomes `allow`.
- Canonical hashing and the dedupe key.

Every parser rejects unknown keys. The crate has no inference, HTTP or model
dependency. Design decisions are recorded in the crate docs (`src/lib.rs`).

Test fixtures under `tests/fixtures/` are synthetic. The `labels/` directory
is read only by tests and is excluded from the package.
