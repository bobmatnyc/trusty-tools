//! Write guard for the `agents.*` and `skills.*` catalog mutations (#12707).
//!
//! Why: the catalog handlers write to and delete from the directory
//! `locate_agents_dir`/`locate_skills_dir` resolved, and that resolver falls
//! back to `<project>/.claude/<kind>` when `.trusty-code/<kind>` is absent.
//! A projectless daemon's agents dir is `~/.trusty-code/agents`, read-only:
//! `agents.create`/`agents.delete` refuse before this guard runs (#12779). Listing from there is a read-only
//! compatibility input; writing there edits another product's files.
//! What: [`guard_catalog_target`] refuses any target that is not beneath
//! `<project>/.trusty-code/<kind>`, and fails CLOSED on any metadata or
//! canonicalize error on the way to the target. It decides membership only;
//! it does not change which directory is listed.
//! Test: `agents::protocol::guard_tests::*`, `skills::protocol::guard_tests::*`.

use std::io::ErrorKind;
use std::path::Path;

use crate::jsonrpc::RpcError;

use super::{AnchoredRoot, anchor_native_root, native_child, native_config_dir};

/// Refuse a catalog mutation whose target is not beneath `.trusty-code/<kind>`.
///
/// Why: see the module docs — the resolved catalog `dir` may be another
/// product's directory, and nothing else on the create/delete path checks it.
/// What: `dir` is the catalog directory (`state.dir`), `target` the file or
/// directory about to be written or removed beneath it, `kind` `"agents"` or
/// `"skills"`, `action` the verb phrase for the message (`"write to"`,
/// `"delete"`). Three checks, in order:
/// 1. Lexical — `dir` must equal `<project>/.trusty-code/<kind>` for its own
///    grandparent `<project>`, else refused with a hint naming the directory
///    to create.
/// 2. Root anchoring — `paths::anchor_native_root`, shared with every other
///    native write: a `.trusty-code` resolving anywhere but
///    `<project>/.trusty-code` (e.g. `-> .claude`) is refused.
/// 3. Target containment — the target's nearest existing ancestor must
///    canonicalise inside the anchored root. Any metadata or canonicalize
///    error other than "not found" refuses; it never falls through to a write.
///
/// Every refusal is `-32001 permission_denied` naming the refused path.
/// Test: `create_refuses_claude_agents_dir`,
/// `create_metadata_error_refuses`, `delete_unresolvable_target_refuses`,
/// `create_refuses_claude_skills_dir`, `delete_refuses_claude_skills_dir`,
/// `create_refuses_trusty_code_linked_to_claude`,
/// `delete_refuses_trusty_code_linked_to_claude`,
/// `skill_dir_linked_to_claude_skill_refuses`.
pub(crate) fn guard_catalog_target(
    dir: &Path,
    target: &Path,
    kind: &str,
    action: &str,
) -> Result<(), RpcError> {
    let refuse = |why: String| {
        RpcError::permission_denied(format!("refusing to {action} {}: {why}", target.display()))
    };

    // 1. Lexical: `dir` must be exactly `<project>/.trusty-code/<kind>`.
    let project_root = dir.parent().and_then(Path::parent).unwrap_or(Path::new(""));
    if dir != native_child(project_root, kind) {
        return Err(refuse(format!(
            "tcode manages {kind} only beneath a `.trusty-code` directory, and {} is not one. \
             Create {} and restart the tcode daemon to manage {kind} from tcode",
            dir.display(),
            native_child(project_root, kind).display()
        )));
    }

    // 2. Root anchoring, shared with `check_native_write_target`.
    let canon_root = match anchor_native_root(project_root, target) {
        Ok(AnchoredRoot::Existing(canon_root)) => canon_root,
        Ok(AnchoredRoot::Absent) => {
            // `anchor_native_root` maps every canonicalize failure to Absent;
            // only a genuinely missing `.trusty-code` may proceed (it is then
            // created under the project root). A dangling symlink or an
            // unreadable entry refuses.
            let native_root = native_config_dir(project_root);
            return match std::fs::symlink_metadata(&native_root) {
                Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
                Ok(_) => Err(refuse(format!(
                    "{} exists but cannot be resolved",
                    native_root.display()
                ))),
                Err(e) => Err(refuse(format!(
                    "cannot read {}: {e}",
                    native_root.display()
                ))),
            };
        }
        Err(e) => return Err(refuse(e.to_string())),
    };

    // 3. Target containment, failing closed on every error but "not found".
    let mut current = target;
    loop {
        match std::fs::symlink_metadata(current) {
            Ok(_) => {
                let resolved = current
                    .canonicalize()
                    .map_err(|e| refuse(format!("cannot resolve {}: {e}", current.display())))?;
                if !resolved.starts_with(&canon_root) {
                    return Err(refuse(format!(
                        "it resolves to {}, outside {}",
                        resolved.display(),
                        canon_root.display()
                    )));
                }
                return Ok(());
            }
            Err(e) if e.kind() == ErrorKind::NotFound => match current.parent() {
                Some(parent) => current = parent,
                None => return Err(refuse("no ancestor of it exists".to_string())),
            },
            Err(e) => {
                return Err(refuse(format!("cannot read {}: {e}", current.display())));
            }
        }
    }
}
