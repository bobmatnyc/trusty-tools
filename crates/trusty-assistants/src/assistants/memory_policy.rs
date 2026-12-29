//! Assistant-owned durable memory binding and revisioned read policy (#7360).
use super::memory::{
    MemoryConfig, OwnPalaceError, derived_palace as derived_namespace, own_palace_for,
    read_memory_config,
};
use super::{AssistantHome, AssistantInstanceId};
use crate::knowledge::{KnowledgeError, Result, persistence};
use crate::memory::checked_rpc;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use trusty_common::palace_alias::try_alias_target_if_absent;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MemoryPolicy {
    pub assistant_id: String,
    pub namespace: String,
    pub revision: String,
    #[serde(default)]
    pub cross_palace_query: bool,
    /// The palace id `ensure_unshared` approved for `namespace` when this
    /// policy was resolved (#13550). Never stored: an alias can move. `None`
    /// on a policy no check produced; its recalls accept `namespace` only.
    /// #13892: a save, list or forget is sent to this id.
    #[serde(skip)]
    pub reached: Option<String>,
}

/// Where `home`'s policy, and so its pinned namespace, is persisted.
pub(crate) fn state_path(home: &AssistantHome) -> PathBuf {
    home.path().join("stores/memory-policy/state.json")
}

/// Why: identity cannot come from tool arguments or the active project.
/// What: preserve an exclusive legacy binding, otherwise derive from instance ID.
/// #14550: refused, and nothing pinned, when any other home is bound to it.
/// Test: `policy_persists_legacy_binding_and_rejects_stale_revision`,
/// `a_palace_bound_to_another_home_is_neither_resolved_nor_pinned`,
/// `crate::tools::assistant_memory::m47_tests::the_bound_tools_refuse_a_palace_bound_to_another_home`.
pub fn resolve(name: &str) -> Result<MemoryPolicy> {
    let dirs = crate::agents::agents_dir_candidates();
    let root = super::assistants_root().map_err(|e| KnowledgeError::Unavailable(e.to_string()))?;
    resolve_at(&dirs, root, name, None)
}

/// Why: cross-palace reads require a persistent choice without permitting namespace reassignment.
/// What: compare the supplied revision under the binding lock and return the updated immutable-identity policy.
/// Test: `policy_persists_legacy_binding_and_rejects_stale_revision`.
pub fn patch(name: &str, revision: &str, cross: bool) -> Result<MemoryPolicy> {
    let dirs = crate::agents::agents_dir_candidates();
    let root = super::assistants_root().map_err(|e| KnowledgeError::Unavailable(e.to_string()))?;
    resolve_at(&dirs, root, name, Some((revision, cross)))
}

fn resolve_at(
    dirs: &[PathBuf],
    root: PathBuf,
    name: &str,
    patch: Option<(&str, bool)>,
) -> Result<MemoryPolicy> {
    let id =
        AssistantInstanceId::new(name).map_err(|e| KnowledgeError::BadRequest(e.to_string()))?;
    let instances = super::discover_instances(dirs);
    if id.as_str() != name || !instances.contains(&id) {
        return Err(KnowledgeError::BadRequest(
            "Memory belongs to a discovered assistant instance".into(),
        ));
    }
    let config = crate::agents::AgentConfig::by_name_in(dirs, name)
        .map_err(|e| KnowledgeError::Unavailable(e.to_string()))?;
    let palaces: Vec<_> = config
        .stores
        .bindings
        .iter()
        .filter_map(|b| b.palace.as_deref())
        .collect();
    if palaces.len() > 1
        || palaces
            .iter()
            .any(|p| p.is_empty() || p.contains(['/', '\\', '*']))
    {
        return Err(KnowledgeError::InvalidState(
            "Ambiguous memory binding; ask Concierge to repair it".into(),
        ));
    }
    let home = AssistantHome::under(root.clone(), id);
    let path = state_path(&home);
    let directory = path
        .parent()
        .map(std::path::Path::to_path_buf)
        .unwrap_or_else(|| home.path().to_path_buf());
    persistence::private_dir(&directory)?;
    let _guard = persistence::lock(&root.join("memory-bindings.lock"))?;
    let old: Option<MemoryPolicy> = persistence::read(&path)?;
    // #12453 M47: the one rule the ask read path uses too — pin, binding,
    // `[memory] palace`, then `assistant-<hash>`.
    let (namespace, _) = own_palace_for(
        &home,
        config.stores.bindings.first(),
        &read_memory_config(&home),
    )
    .map_err(|e| KnowledgeError::InvalidState(e.to_string()))?;
    // #14550: the ask's rule too, before the palace is pinned below; it sees
    // every home, and stops on a claim that cannot be known.
    let reached = ensure_unshared(dirs, &instances, &root, name, &namespace)
        .and_then(
            |reached| match is_bound_elsewhere(dirs, &home, &[&namespace, &reached]) {
                Ok(false) => Ok(reached),
                Ok(true) => Err(KnowledgeError::InvalidState(
                    "another assistant is bound to it".into(),
                )),
                Err(unknown) => Err(KnowledgeError::InvalidState(unknown)),
            },
        )
        .inspect_err(|e| {
            tracing::warn!(assistant = name, error = %e, "assistant memory palace refused");
        })?;
    let mut policy = old.clone().unwrap_or(MemoryPolicy {
        assistant_id: name.into(),
        namespace,
        revision: String::new(),
        cross_palace_query: false,
        reached: None,
    });
    if policy.assistant_id != name
        || policy.namespace.is_empty()
        || policy.namespace.contains(['/', '\\', '*'])
        || palaces
            .first()
            // #13550: `own_palace_for` trims the bound name, so this does too.
            .is_some_and(|p| p.trim() != policy.namespace)
    {
        return Err(KnowledgeError::InvalidState(
            "Memory identity does not match this assistant".into(),
        ));
    }
    if let Some((revision, cross)) = patch {
        if revision != policy.revision {
            return Err(KnowledgeError::Conflict);
        }
        policy.cross_palace_query = cross;
    }
    if old.is_none() || patch.is_some() {
        policy.revision = format!(
            "{:x}",
            Sha256::digest(format!(
                "{}:{}:{}:{}",
                policy.revision, name, policy.namespace, policy.cross_palace_query
            ))
        );
        let data = serde_json::to_vec_pretty(&policy)
            .map_err(|e| KnowledgeError::InvalidState(e.to_string()))?;
        persistence::write_bytes(&path, &data)?;
    }
    policy.reached = Some(reached);
    Ok(policy)
}

/// The directory holding the palaces and aliases of the daemon the reads dial,
/// as that daemon names it.
///
/// Why: #13892 — a socket need not sit beside the data its daemon serves.
/// What: [`served_registry`] of the dialed socket; without an answer the check
/// that asks refuses. Creates nothing (#11667). A test process that names no
/// live daemon uses the socket's own folder, so no test asks the user's.
/// Test: `alias_tests::the_sharing_check_uses_the_folder_the_daemon_names`,
/// `alias_tests::an_unresolvable_data_directory_refuses`.
pub(crate) fn palace_registry() -> anyhow::Result<PathBuf> {
    let socket = trusty_common::memory_rpc::resolve_memory_dial_socket()?;
    #[cfg(test)]
    if std::env::var_os("TRUSTY_MEMORY_SOCKET").is_none() || !socket.exists() {
        let data_dir = socket.parent().expect("a socket has a folder");
        return Ok(trusty_common::palace_alias::palace_registry_dir_from(
            data_dir.to_path_buf(),
        ));
    }
    served_registry(&socket)
}

/// The palace folder the daemon at `socket` reports in `memory.config`.
///
/// What: an absolute path of a folder that exists here; a failed call or any
/// other answer is an error. The callers are sync and may run inside a
/// runtime, so the call runs on a thread of its own.
/// Test: `alias_tests::a_daemon_that_names_no_folder_refuses`.
fn served_registry(socket: &Path) -> anyhow::Result<PathBuf> {
    let ask = || -> anyhow::Result<serde_json::Value> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let none = serde_json::json!({});
        runtime.block_on(checked_rpc::call(socket, "memory.config", none))
    };
    let config = std::thread::scope(|scope| scope.spawn(ask).join())
        .map_err(|_| anyhow::anyhow!("the memory service could not be asked for its folder"))??;
    let folder = config["data_root"].as_str().map(PathBuf::from);
    folder
        .filter(|folder| folder.is_absolute() && folder.is_dir())
        .ok_or_else(|| anyhow::anyhow!("the memory service named no palace folder"))
}

/// The id of the palace a request for `palace` reaches, by the daemon's rule.
///
/// What: the target of a live alias, else `palace` itself, also when no such
/// palace exists yet. An alias file that cannot be read is an error.
/// Test: `alias_tests::an_unreadable_alias_file_refuses_a_name_without_a_palace`,
/// `alias_tests::an_unparseable_alias_file_redirects_nothing`.
fn reached_palace(registry: &Path, palace: &str) -> anyhow::Result<String> {
    Ok(try_alias_target_if_absent(registry, palace)?.unwrap_or_else(|| palace.to_string()))
}

/// Whether `a` and `b` name one palace on some disk the daemon may use.
///
/// Why: #13550 — the daemon opens `<registry>/<name>`, so two names differing
/// in case are one palace on a case-insensitive disk, the macOS default.
/// What: equal without outer spaces and without regard to case, on any disk.
/// Test: `alias_tests::names_differing_only_in_case_are_refused_by_every_caller`,
/// `alias_tests::names_differing_only_in_outer_spaces_are_refused_by_every_caller`.
pub(crate) fn same_palace(a: &str, b: &str) -> bool {
    a.trim().to_lowercase() == b.trim().to_lowercase()
}

/// The supervisor's palace: its name, and the name a rename gives it
/// (docs/runbooks/trusty-memory-palace-rename.md).
const SUPERVISOR_PALACES: [&str; 2] = ["supervisor", "architect"];

/// Whether any of `names` is the supervisor's palace or an alias of it.
///
/// Why: #14068 — the supervisor is no assistant instance, so
/// [`ensure_unshared`] does not see its claim. Reads only.
/// Test: `crate::settings::memory::tests::the_supervisors_palace_is_refused_by_name_and_by_alias`.
pub(crate) fn is_supervisor_palace(names: &[&str]) -> anyhow::Result<bool> {
    let registry = palace_registry()?;
    for supervisor in SUPERVISOR_PALACES {
        let reached = reached_palace(&registry, supervisor)?;
        if names
            .iter()
            .any(|n| same_palace(n, supervisor) || same_palace(n, &reached))
        {
            return Ok(true);
        }
    }
    Ok(false)
}

const BAD_PIN: &str = "its stores/memory-policy/state.json is a bad pin";
const BAD_AGENT_CONFIG: &str = "its agent config cannot be read or parsed";

/// The log text for assistant `id`, whose palace claim is not known because
/// of `fault`, a fixed text: it names no palace and quotes no file (#14335).
/// Test: `crate::ask::tests::memory_write_tests::a_bad_pin_of_another_assistant_is_named_without_its_content`.
fn unknown_claim(id: &AssistantInstanceId, fault: &str) -> String {
    format!("the memory binding of assistant {id} is not known: {fault}")
}

/// The palace claim in `home`'s `config.toml`, or the fault that hides it.
///
/// Why: #14335 — a fault in another section must not stop the memory of every
/// other assistant. What: reads `[memory] palace` only; a missing file is no
/// claim, and a file that is no TOML is a fault.
/// Test: `crate::settings::memory::tests::a_fault_in_an_unrelated_section_of_another_home_is_no_refusal`,
/// `crate::ask::tests::memory_read_tests::an_unreadable_binding_of_another_home_refuses_every_memory_read`.
fn claimed_config(home: &AssistantHome) -> std::result::Result<MemoryConfig, &'static str> {
    #[derive(Default, Deserialize)]
    struct Memory {
        palace: Option<String>,
    }
    #[derive(Deserialize)]
    struct Config {
        #[serde(default)]
        memory: Memory,
    }
    let raw = match std::fs::read_to_string(home.config_path()) {
        Ok(raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(MemoryConfig::default()),
        Err(_) => return Err("its config.toml cannot be read"),
    };
    let config: Config = toml::from_str(&raw).map_err(|_| "its config.toml cannot be parsed")?;
    Ok(MemoryConfig {
        palace: config.memory.palace,
        ..MemoryConfig::default()
    })
}

/// Whether any of `names` is, or is an alias of, a palace of an assistant
/// other than the one of `home`.
///
/// Why: #14068 — `ta list` shows every home folder with instructions, and
/// [`ensure_unshared`] sees only the assistants with an agent config.
/// What: checks the homes [`super::list_instances`] and
/// [`super::discover_instances`] name. A palace of theirs is the one
/// [`own_palace_for`] gives, any `[[stores]] palace`, the `[memory] palace`,
/// or, with no `[[stores]] palace`, the derived name. Reads only. A home
/// folder without an agent config is no error; a binding or alias file that
/// exists and cannot be read is one. A pin written for another home claims
/// nothing, because [`own_palace_for`] refuses it there (#14335). Any other
/// pin whose name can be read is a claim, also when it conflicts. The error
/// is safe to log: [`unknown_claim`], or a fixed text on the shared files.
/// Test: `crate::settings::memory::tests::a_palace_bound_to_a_home_without_an_agent_config_is_refused`,
/// `crate::settings::memory::tests::an_alias_bound_to_a_home_without_an_agent_config_is_refused`,
/// `crate::settings::memory::tests::another_homes_unreadable_binding_is_refused`,
/// `crate::settings::memory::tests::the_own_palace_is_served_beside_a_home_without_a_palace`,
/// `crate::settings::memory::tests::a_fault_in_an_unrelated_section_of_another_home_is_no_refusal`,
/// `crate::settings::memory::tests::a_conflicting_pin_claims_both_names_and_no_other`,
/// `crate::settings::memory::tests::a_copied_homes_foreign_pin_claims_nothing`,
/// `crate::ask::tests::memory_write_tests::a_copied_pin_is_refused_on_the_ask_path`.
pub(crate) fn is_bound_elsewhere(
    dirs: &[PathBuf],
    home: &AssistantHome,
    names: &[&str],
) -> std::result::Result<bool, String> {
    let registry = palace_registry().map_err(|_| "the memory service's folder is not known")?;
    let root = home
        .path()
        .parent()
        .ok_or("the assistant home has no root directory")?;
    let mut others =
        super::list_instances(root).map_err(|_| "the assistant homes cannot be listed")?;
    others.extend(super::discover_instances(dirs));
    others.sort();
    others.dedup();
    for id in others.into_iter().filter(|id| id != home.id()) {
        let stores = crate::stores::binding::load_stores_strict(dirs, id.as_str())
            .map_err(|_| unknown_claim(&id, BAD_AGENT_CONFIG))?
            .unwrap_or_default();
        let bound: Vec<&str> = stores
            .bindings
            .iter()
            .filter_map(|b| b.palace.as_deref())
            .collect();
        let derived = bound.is_empty().then(|| derived_namespace(id.as_str()));
        let other = AssistantHome::under(root, id);
        // A strict read: an unparsable file may hold a claim.
        let config = claimed_config(&other).map_err(|fault| unknown_claim(other.id(), fault))?;
        let used = match own_palace_for(&other, stores.primary(), &config) {
            Ok((used, _)) => Some(used),
            // #14335: a copied home's pin names another home, so it binds nothing.
            Err(OwnPalaceError::PinForeign { .. }) => None,
            // #14335: the bound name is in `bound`, so both names are claims.
            Err(OwnPalaceError::PinConflict { pinned, .. }) => Some(pinned),
            Err(OwnPalaceError::PinInvalid(pinned)) if !pinned.trim().is_empty() => Some(pinned),
            Err(_) => return Err(unknown_claim(other.id(), BAD_PIN)),
        };
        let claims = bound
            .into_iter()
            .chain(used.as_deref())
            .chain(config.palace.as_deref())
            .chain(derived.as_deref())
            .map(str::trim)
            .filter(|claim| !claim.is_empty());
        for claim in claims {
            let reached = reached_palace(&registry, claim)
                .map_err(|_| "the memory service's alias file cannot be read")?;
            if names
                .iter()
                .any(|n| same_palace(n, claim) || same_palace(n, &reached))
            {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// Refuse `namespace` when another discovered instance also claims it; else
/// the id of the palace it reaches.
///
/// Why: two assistants writing one palace can read, overwrite and forget each
/// other's facts. What: for every discovered instance but `name`, its pinned
/// namespace, any `[[stores]] palace`, its `[memory] palace` (#12453 M47), or,
/// with no binding palace, its derived name that names or reaches the palace
/// `namespace` names or reaches ([`same_palace`]) is an error. #13550: a name
/// may be a palace alias, so ids are resolved from the alias file in the folder
/// the daemon names (#13892); when they cannot be, the palace is refused. The
/// returned id is the one compared, for the recall filter to hold answers to
/// and for the calls that are sent by id.
/// Test: `policy_persists_legacy_binding_and_rejects_stale_revision`,
/// `a_claim_beside_a_fault_in_the_same_config_is_seen`,
/// `alias_tests::two_names_reaching_one_palace_are_refused_by_every_caller`,
/// `alias_tests::names_differing_only_in_case_are_refused_by_every_caller`,
/// `alias_tests::an_alias_repointed_after_the_check_returns_none_of_that_palaces_hits`,
/// `crate::ask::tests::memory_write_tests::two_homes_sharing_a_palace_get_no_memory_write`.
pub(crate) fn ensure_unshared(
    dirs: &[PathBuf],
    instances: &[AssistantInstanceId],
    root: &Path,
    name: &str,
    namespace: &str,
) -> Result<String> {
    // #13550: fail closed, an unresolved id may be another assistant's palace.
    let unresolved = |e: anyhow::Error| {
        KnowledgeError::Unavailable(format!(
            "Cannot tell which palace a memory namespace reaches: {e:#}"
        ))
    };
    let registry = palace_registry().map_err(unresolved)?;
    let reached = reached_palace(&registry, namespace).map_err(unresolved)?;
    for other in instances.iter().filter(|id| id.as_str() != name) {
        let other_home = AssistantHome::under(root, other.clone());
        // #14335: the raw errors quote the file and may not name the assistant.
        let unknown = |fault| KnowledgeError::Unavailable(unknown_claim(other, fault));
        let stored: Option<MemoryPolicy> =
            persistence::read(&state_path(&other_home)).map_err(|_| unknown(BAD_PIN))?;
        let stores = match crate::agents::AgentConfig::by_name_in(dirs, other.as_str()) {
            Ok(config) => config.stores,
            // #14335: a fault elsewhere in the file. Its own `[[stores]]` replace
            // the inherited ones; with none, the inherited claim is not known.
            Err(_) => crate::stores::binding::load_stores_strict(dirs, other.as_str())
                .ok()
                .flatten()
                .filter(|stores| !stores.bindings.is_empty())
                .ok_or_else(|| unknown(BAD_AGENT_CONFIG))?,
        };
        let bindings = &stores.bindings;
        // #14550: a fault outside `[memory]` hides no claim. A file with no
        // readable claim is refused by `is_bound_elsewhere`, run after this.
        let configured = claimed_config(&other_home).unwrap_or_default().palace;
        let derived = bindings
            .iter()
            .all(|b| b.palace.is_none())
            .then(|| derived_namespace(other.as_str()));
        let claims = stored
            .iter()
            // #13550: the tools send a pin as stored, the ask sends it trimmed.
            .flat_map(|p| [p.namespace.as_str(), p.namespace.trim()])
            // `own_palace_for` trims a bound and a configured name.
            .chain(
                bindings
                    .iter()
                    .filter_map(|b| b.palace.as_deref())
                    .map(str::trim),
            )
            .chain(configured.as_deref().map(str::trim))
            .chain(derived.as_deref());
        for claim in claims {
            let claimed = reached_palace(&registry, claim).map_err(unresolved)?;
            let shared = [claim, claimed.as_str()]
                .iter()
                .any(|c| same_palace(c, namespace) || same_palace(c, &reached));
            if shared {
                return Err(KnowledgeError::InvalidState(format!(
                    "Memory namespace {namespace} is also bound to {other}; repair ownership before using memory"
                )));
            }
        }
    }
    Ok(reached)
}

#[cfg(test)]
#[path = "memory_policy_alias_tests.rs"]
pub(crate) mod alias_tests;

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture() -> (tempfile::TempDir, Vec<PathBuf>, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("agents");
        std::fs::create_dir(&dir).unwrap();
        let base = "[agent]\nname='assistant'\nrole='assistant'\nmodel='fixture'\ndescription='fixture'\n[llm]\nmax_tokens=128\ntemperature=0.0\n[system_prompt]\ncontent='fixture'\n";
        std::fs::write(dir.join("assistant.toml"), base).unwrap();
        for name in ["one", "two"] {
            std::fs::write(
                dir.join(format!("{name}.toml")),
                base.replace(
                    "name='assistant'",
                    &format!("name='{name}'\nextends='assistant'"),
                ),
            )
            .unwrap();
        }
        let root = tmp.path().canonicalize().unwrap().join("homes");
        (tmp, vec![dir], root)
    }
    #[test]
    fn policy_persists_legacy_binding_and_rejects_stale_revision() {
        let (_tmp, dirs, root) = fixture();
        let path = dirs[0].join("one.toml");
        let raw = std::fs::read_to_string(&path).unwrap();
        std::fs::write(
            &path,
            format!("{raw}\n[[stores]]\nname='one'\npalace='cto'\n"),
        )
        .unwrap();
        let initial = resolve_at(&dirs, root.clone(), "one", None).unwrap();
        assert_eq!(initial.namespace, "cto");
        assert!(!initial.cross_palace_query);
        let changed =
            resolve_at(&dirs, root.clone(), "one", Some((&initial.revision, true))).unwrap();
        assert_eq!(
            resolve_at(&dirs, root.clone(), "one", None)
                .unwrap()
                .revision,
            changed.revision
        );
        assert!(matches!(
            resolve_at(&dirs, root.clone(), "one", Some((&initial.revision, false))),
            Err(KnowledgeError::Conflict)
        ));
        let other = resolve_at(&dirs, root.clone(), "two", None).unwrap();
        assert_ne!(initial.namespace, other.namespace);
        assert!(!other.cross_palace_query);
        let path = dirs[0].join("two.toml");
        let raw = std::fs::read_to_string(&path).unwrap();
        std::fs::write(
            path,
            format!("{raw}\n[[stores]]\nname='two'\npalace='cto'\n"),
        )
        .unwrap();
        assert!(resolve_at(&dirs, root, "one", None).is_err());
    }

    /// A home for `id` under `root` with `config` as its `config.toml`.
    fn home_with(root: &Path, id: &str, config: &str) -> AssistantHome {
        let home = AssistantHome::under(root, AssistantInstanceId::new(id).unwrap());
        home.ensure().unwrap();
        std::fs::write(home.config_path(), config).unwrap();
        home
    }

    /// Why: #14550 — the tools' resolve refuses a palace bound to a home
    /// without an agent config, or a claim it cannot know, and pins nothing.
    /// A palace no other home names is resolved and pinned (the control).
    #[test]
    fn a_palace_bound_to_another_home_is_neither_resolved_nor_pinned() {
        for (other, refusal) in [
            (
                "[memory]\npalace = \"shared\"\n",
                Some("another assistant is bound to it"),
            ),
            (
                "[memory]\npalace = \"other",
                Some("assistant home-b is not known: its config.toml cannot be parsed"),
            ),
            (
                "[memory]\npalace = \"other\"\n[ask]\nmax_turns = \"many\"\n",
                None,
            ),
        ] {
            let (_tmp, dirs, root) = fixture();
            let one = home_with(&root, "one", "[memory]\npalace = \"shared\"\n");
            home_with(&root, "home-b", other);
            let answer = resolve_at(&dirs, root.clone(), "one", None);
            assert_eq!(state_path(&one).exists(), refusal.is_none(), "{other}");
            match refusal {
                Some(reason) => {
                    let error = answer.unwrap_err().to_string();
                    assert!(error.contains(reason), "{error}");
                    assert!(!error.contains("other\""), "{error}");
                }
                None => assert_eq!(answer.unwrap().namespace, "shared"),
            }
        }
    }

    /// Why: #14550 — a wrong type in `[ask]` made the whole file read as "no
    /// claim", so the palace named beside it was not seen.
    #[test]
    fn a_claim_beside_a_fault_in_the_same_config_is_seen() {
        let (_tmp, dirs, root) = fixture();
        let config = "[memory]\npalace = \"shared\"\n[ask]\nmax_turns = \"many\"\n";
        home_with(&root, "two", config);
        let instances = super::super::discover_instances(&dirs);
        let error = ensure_unshared(&dirs, &instances, &root, "one", "shared").unwrap_err();
        assert!(error.to_string().contains("also bound to two"), "{error}");
    }

    /// The chat (ask/plan) palace of `name`, resolved with no binding.
    fn chat_palace(dirs: &[PathBuf], root: &std::path::Path, name: &str) -> Option<String> {
        super::super::memory::resolve_palace_plan_in(dirs, root, name, None).own
    }

    /// Why: #12453 M47 P2 — the chat path and the memory tools resolve the
    /// same palace for one assistant, before and after the tools pin it, with
    /// no binding rewrite in between; the name is the kept `assistant-<hash>`.
    #[test]
    fn chat_and_tool_paths_resolve_one_palace() {
        let (_tmp, dirs, root) = fixture();
        let before = chat_palace(&dirs, &root, "one");
        let tool = resolve_at(&dirs, root.clone(), "one", None).unwrap();
        assert_eq!(before.as_deref(), Some(tool.namespace.as_str()));
        assert_eq!(tool.namespace, derived_namespace("one"));
        assert_eq!(chat_palace(&dirs, &root, "one"), Some(tool.namespace));
    }

    /// Why: #12453 M47 P2 — a namespace already pinned in `state.json` keeps
    /// resolving on both paths, even after `[memory] palace` names another,
    /// so no palace moves.
    #[test]
    fn a_pinned_namespace_is_kept_by_both_paths() {
        let (_tmp, dirs, root) = fixture();
        let home = AssistantHome::under(root.clone(), AssistantInstanceId::new("one").unwrap());
        std::fs::create_dir_all(home.path().join("stores/memory-policy")).unwrap();
        let legacy = "assistant-0123456789abcdef";
        std::fs::write(
            state_path(&home),
            format!(
                r#"{{"assistant_id":"one","namespace":"{legacy}","revision":"r","cross_palace_query":false}}"#
            ),
        )
        .unwrap();
        std::fs::write(home.config_path(), "[memory]\npalace = \"moved\"\n").unwrap();

        let tool = resolve_at(&dirs, root.clone(), "one", None).unwrap();
        assert_eq!(tool.namespace, legacy);
        assert_eq!(tool.revision, "r", "a pinned policy is not rewritten");
        assert_eq!(chat_palace(&dirs, &root, "one").as_deref(), Some(legacy));
    }
}
