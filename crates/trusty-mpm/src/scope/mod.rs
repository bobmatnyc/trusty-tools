//! Session binding and per-palace grants, held by the tm daemon (#14699).
//!
//! Why: the memory daemon must learn which Trusty session a process belongs
//! to, and which other palaces it may reach, from a source the agent cannot
//! write. An agent controls its tool arguments, env, cwd, pin file and git
//! remote, and every file under `~/.trusty-mpm`, all as the same uid. The tm
//! daemon's memory is the one place it does not reach.
//! What: at spawn tm records each managed session's root (its pane process,
//! `(pid, start time)`), its kind and its palace, resolved once
//! ([`registry`]). The memory daemon asks tm over its socket which session a
//! process chain belongs to (`scope.binding_lookup`) and whether a grant
//! allows an access (`scope.grant_check`). A PM session issues, revokes and
//! lists grants (`scope.grant_issue`, `scope.grant_revoke`,
//! `scope.grant_list`); tm finds the issuer from the caller's own kernel peer
//! and ancestry ([`caller`]). A `worker` session ([`spawn_kind`]) may hold
//! grants but never issue, revoke or list them. Method bodies are in
//! [`ops`], wire shapes in [`wire`].
//! Test: `scope::tests`.

pub mod caller;
pub mod grant;
pub mod ops;
pub mod registry;
pub mod spawn_kind;
pub mod wire;

pub use grant::{Grant, GrantVerbs, MAX_GRANT_TTL, Refusal, Verb, parse_ttl};
pub use registry::{Binding, Root, ScopeRegistry, ScopeSessionKind};
pub use spawn_kind::{SpawnKind, UnknownSpawnKind};

#[cfg(test)]
mod tests;
