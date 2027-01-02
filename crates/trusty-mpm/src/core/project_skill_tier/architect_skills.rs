//! The Architect's shipped skills, deployed into its project tier at launch (#9540).
//!
//! Why: `tm fleet init` seeds the Architect skills ([`SHIPPED`]: the two
//! `tm-*` skills and, since #9997, the `architect-*` skills) into the
//! Architect project once. Nothing wrote them again, so a deleted copy
//! stayed gone and a framework update never reached an untouched copy. They
//! must reach the Architect only (rulings df-D21, df-D22): the managed skill
//! tier is shared by every PM and outranks the project tier, so the one valid
//! destination is the Architect's own `<project>/.claude/skills`.
//! What: [`SHIPPED`] names each skill; its content file is
//! [`ShippedSkill::source`]. #9132 reads the bytes from content at runtime
//! ([`super::architect_seed`]), and `tm fleet init` seeds the same bytes. [`deploy_for_launch`] runs at every launch,
//! resume and relaunch; for a positive Architect profile it calls
//! [`deploy_architect_skills`], and for anything else it writes nothing. A
//! copy that differs from the last deployed copy is project-custom and is
//! never overwritten. [`health`] is the read-only verdict `tm fleet status`
//! reports.
//! Test: `architect_skills_tests.rs`, `architect_seed_tests.rs`,
//! `session_launch::skills::architect_9540_tests`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::architect_seed::{ArchitectSeedError, local_skills};

/// One skill shipped to the Architect: its stem and its `SKILL.md` bytes.
#[derive(Debug, Clone)]
pub struct ArchitectSkill {
    /// Directory name under `.claude/skills/`.
    pub stem: &'static str,
    /// The shipped `SKILL.md` text, read from content (#9132).
    pub contents: String,
    /// sha256 hex of every earlier shipped `SKILL.md`: a live copy equal to one
    /// of these, with no deploy record, is an untouched tm deploy.
    pub previous: &'static [&'static str],
}

/// The content directory of the Architect's skills, relative to `instructions/`.
pub const SKILLS_DIR: &str = "architect/skills";

/// One shipped skill: its stem and its shipped history.
///
/// Why: #9997 AC5 — adding a skill must be one content file plus one
/// [`SHIPPED`] entry; a second hand-written path could disagree with the stem.
/// What: the content file is always `<SKILLS_DIR>/<stem>.md`
/// ([`Self::source`]); the loader, the seed and the launch deploy all iterate
/// the table they are given.
/// Test: `one_more_shipped_entry_and_content_file_load_seed_and_deploy`.
#[derive(Debug, Clone, Copy)]
pub struct ShippedSkill {
    /// Directory name under `.claude/skills/`, and the content file's stem.
    pub stem: &'static str,
    /// See [`ArchitectSkill::previous`].
    pub previous: &'static [&'static str],
}

impl ShippedSkill {
    /// The `SKILL.md` source, relative to `instructions/` (#9132).
    pub fn source(&self) -> String {
        format!("{SKILLS_DIR}/{}.md", self.stem)
    }
}

/// `tm-fleet-check`, the Architect's per-pass fleet check.
pub const FLEET_CHECK: ShippedSkill = ShippedSkill {
    stem: "tm-fleet-check",
    // Every earlier shipped text (git history of the asset). Edit the asset
    // and the old hash joins this list, or a `tm fleet init` seed of the old
    // text reads as project-custom; `the_shipped_history_is_pinned_*` trips.
    previous: &[
        "3de7f63492d03ef3d7b0ca613c04ef977b82f4349e9e3d379240c323f6b91db6",
        "dc87f24d8905d63671ecb1deed6a832dcbbde8469161b6873b7d982d7352cdae",
        "a485db4f6b3fc33fba3a880a0f56b903da5433ae78474c341b96e8002f0c8726",
        // #9132: the compiled-in text, before `version:` became `metadata:`.
        "58a841696ac206c4bb456de7be55ac3eb1f1ff0caa6ae21d366526b22bb72a8a",
        // #9997: the `records/` text, before the `local/` layout.
        "7535d8bc496f17cd1a9d80e461073aa9539fd070329231cb2508a6e65981287a",
        // #9997 U1b: the `local/` text, before the 250k bar and relay.sh.
        "90391f732f01ebcb4e9551f846e77cdc8706f4bf62ef02ea930ad0450a7ec9aa",
        // #10895: the text before step 1 ran `tm fleet project list`.
        "a2f84da744e5fd37c10a87076779c2f56ecac4554df4c2064e4748e1bd54535a",
        // #10896: the text before step 1 ran `scripts/watch-apply.py`.
        "b465a8a024783fa5bc33737b3efa3fc8f5bd9dc8e387b9781ab820de73220918",
        // #11433: the text before the throwaway-credential exception.
        "b9de2a3d6218fb68e8a99b0c632902d776505d46e4fc4756da45c8929fc9c425",
        // #12897: the text before the relay's `Task: <id>`.
        "8e41b332fcb147ddf9d81d95936315986e5768c4efcd9d91a4149f2e3e7b55fd",
        // #14264: the text before `copy-mode -q` in the by-hand sends.
        "7488f9e8a69ba8817caccecb187002b0f5c951b9d6f867ba761cf16a741ac120",
    ],
};

/// `tm-context-refresh`, the Architect's context refresh.
pub const CONTEXT_REFRESH: ShippedSkill = ShippedSkill {
    stem: "tm-context-refresh",
    previous: &[
        "e44d87a0715798a89ee20ab450ac4ff2b320d274c3ba3569c6894ec0277d883c",
        "922ed43c92abc1288a1053b1180e9cc6e0b1a1b259b5d51a163d6a94b7663e8f",
        // #9132: the compiled-in text, before `version:` became `metadata:`.
        "2267c3436de2a177509f99a9445496e0243f0a3a55e32cd51d5264608175bf7f",
        // #9997: the `records/` text, before the `local/` layout.
        "e71d8d57bdafae52f954fce12a3edc0e9367cd05fad9c2978b627f32a6808240",
        // #9997 U1b: the 50% text, before the 250k-token bar.
        "de6c0d83f2432fd4016c59ec3522e5b03a145db5474a58e4b8ed2bb98c78471d",
        // #10161: the U1b text, before the Intent Ledger handoff.
        "eebce72992c84b3e7cc25356cf9b94bc0001b1e67947a668cd94e14fddd04c12",
        // #10599: the text before the datg-ready self-clear gate.
        "ea25ebe3f0fee74963bcf4ccb1452535c233c47eb844754392d05e17382242e7",
        // #10780: the text before the owner-rulings/inferences keep-list split.
        "6b0fdc7b311e3272b706a410ab9b6f0f5608623eda9778d8577e1e37452ff014",
        // #11433: the text before the throwaway-credential exception.
        "d23af312879f54dad651abffd290af10a7ff62bcdd5148fa2486ae2f1456b8e0",
        // #14264: the text before `copy-mode -q` in the by-hand sends.
        "2a92a066c73c6ebce7b3f07cbf1030936e0aebabf5d4f27d3d3685dc71abce54",
    ],
};

/// `architect-operating-rules`, edited since its first release.
const OPERATING_RULES: ShippedSkill = ShippedSkill {
    stem: "architect-operating-rules",
    previous: &[
        // #10161: the U1b text, before the Asks-to-Actions rename.
        "fa119b43da0dd7275659d652eea2448472743920f33e5d5da68a4e953d06b4c3",
        // #10780: the text before owner labels needed a cited quote.
        "821edcc7c292dc6263ddaa2538bee3e235155679d5f3282c9823b9de1ceb0109",
        // #11064: the text before the technical-level rule.
        "3e4c9ab8d8325d3a052c91e571533c7643508fda3f41a4449137d1eb3b86461e",
        // #11433: the text before the throwaway-credential exception.
        "14d0bae65aeda88741b2ea27e57afc82fa62a227dd8519a24fc3aacfda842342",
        // #12897: the text before the relay template's `Task: <id>`.
        "c81035dbe4fdf7e139300b901d34c3eeeb047ab016eb01bcc5ba246c92cb6e47",
        // MB159a: the text before the mandate, evidence labels, question ids
        // and r-081's evidence clause moved in.
        "630dd0dbd1927963fb7e1a54167a90c230930c967744c1b9678e808fc962ff1c",
        // IN0055: the text that named the MCP `search` tool.
        "5bf15512eb4244c6ab7f3199b6a4829a35b26675faa8fb9a10a229ca97f52427",
        // #11135: the text with hex question ids.
        "cd4130f466da33d8b63baa6a5948d2474b2677862f4b1df4a89d62b5b91dd249",
    ],
};

/// `architect-workflow`, edited since its first release.
const WORKFLOW: ShippedSkill = ShippedSkill {
    stem: "architect-workflow",
    previous: &[
        // #10161: the U1b text, before the Intent Ledger handoff.
        "bcc47e5103279f23c1af085d2d36e90fbf90d06fc1ec1f9e7d6fb65bb7c0f755",
        // #10780: the text before the owner-rulings/inferences resume split.
        "15e6c3d5bff69fccb7066adbe228ea7376f435ea91a6fe826dad3a24f5e2c2e4",
        // #10911: the text that said the Architect never writes AGENTS.md.
        "215f8e5b8f6d9bb04c75d2569c024d5068eab2c951a527229b353c4ff1643a0c",
        // #10895: the text that said `CLAUDE.md` holds the watch set.
        "b0645b7e2ea415922472d45f2936dc844dcf2412420a7b535627ba9c1bcb81fc",
        // #11117: the text that limited AGENTS.md edits to an owner's order.
        "59137538d1832abdab2ed80b30c6f55596898c59fef013f5ecbfdf4672fdc3c6",
        // MB159a: the text before the monitoring and heartbeat rules moved in.
        "cd623d5af69e54c57ddc4272db7a3325626bc01ab7457ebd869b720d4bec0e5f",
    ],
};

/// `architect-strategy`, edited since its first release.
const STRATEGY: ShippedSkill = ShippedSkill {
    stem: "architect-strategy",
    // #10161: the U1b text, before the factory issue-tracking rule.
    // The text before the daily factory status-update rule.
    // #10886: the text before the factory-discussions sweep.
    // #11064: the text before the technical level of briefs.
    // MB159a: the text before "What you own", machine ownership and the
    // morning brief moved in.
    previous: &[
        "2ca70fe0aedf2416933d68818ae440526a33ca590871d5f025c5e1415c55cf77",
        "5388a82b3a5bcab32b10486084d185da24770620aa825099b19327d7a8203dd9",
        "c09c629ca5e93fa6c540955caa7f399a28c905d9356e0366628d55feed62ecbf",
        "a6b725c4a34f673741028e6ab772c4b5154aff845fb1e9db846d3e2d1dcb4aae",
        "0328f1ec2d0ee9856c7bcace4d117f9d5ead4f28e13d1415463d711b1742f674",
    ],
};

/// `architect-completion-standard`, edited since its first release.
const COMPLETION_STANDARD: ShippedSkill = ShippedSkill {
    stem: "architect-completion-standard",
    // #10803: the U1b text, before the fix bar's acceptance-criterion class.
    // MB159a: the text before the reports rule moved in.
    previous: &[
        "5e8aac79b0d9b187a46418d0e9443188e439474b40fed535b71379ceeeb34374",
        "b00cc7544daacb4a48d6b8335666f737cd20aab4211286160974b547fdf71403",
    ],
};

/// `architect-project-provision`, edited since its first release.
const PROJECT_PROVISION: ShippedSkill = ShippedSkill {
    stem: "architect-project-provision",
    // #10263: the D2 text, before hook commands named an interpreter (D73).
    // #10277: the D73 text, before the board step moved to `tm issue board add`.
    // #10895: the text before the record step ran `tm fleet project add`.
    previous: &[
        "102cb4baebb653664a28bb7d0934b2b4d0a20868bd03333ae253cad2ab5a7be8",
        "a1059ba1af14510618d08bd6f99bc46861052f3418ce3bb21fa2c627c908860b",
        "954f6c37e6c800af8819e2153e803ad62d6e29e963139410dab21ee8f473cd1f",
        // MB159a: the text before the Architect-duties rule (r-066) moved in.
        "a4b3d792acb46789bf9d79a1ea7e3c2be455903af48a65bed0560fcca2a37edb",
    ],
};

/// `architect-tmux-ops`, edited since its first release (MB159a: r-079).
const TMUX_OPS: ShippedSkill = ShippedSkill {
    stem: "architect-tmux-ops",
    previous: &[
        "e38c80da0581139ce727e1650cf6404594b2172de0e32077a7cea17956b02382",
        // #12897: the text before the relay's `Task: <id>` and its two flags.
        "4be6fa1b350ef09a43d49dde96870f496a74caac95d493c78fe37a44fa2b159d",
        // #14264: the text before `copy-mode -q` in the by-hand sends.
        "5147d19e35a954e3ccaa8a87627cac059764855157e3cf6de6fb40fd5548b27d",
        // #13308: the text that named `warn` the task-ref default.
        "859ae04bd5e6e68ca1b6bf681b920fbd9e69824e81c35a2fe3856307edb38498",
    ],
};

/// `architect-host-admin`, edited since its first release (MB159a: builder
/// bands, r-191).
const HOST_ADMIN: ShippedSkill = ShippedSkill {
    stem: "architect-host-admin",
    previous: &[
        "e9c576578a627e40d5d2b5259970397fab293289c4526d29716f2f1706b3090e",
        // #11625: the text that named `mcp__trusty-search__search_health`.
        "cf0becdbacdcdc405f9c0f7b93bd8643973aecfa29bc04fdecd638003a0107fb",
    ],
};

/// `architect-improvements`, edited since its first release.
const IMPROVEMENTS: ShippedSkill = ShippedSkill {
    stem: "architect-improvements",
    // R-192/R-193: the D2 text, before the owner-asks rules.
    // MB159a: the text before the full r-192 rule moved in.
    previous: &[
        "bc1e63787be75c0c78df4d13ffbaea579134b2dd05387df57d74a81c3d8be4a0",
        "b37627e2c31c3118884dd5a5e46cbbde5494d9b8206eb17a1c521a53883b5416",
        // #10161 D3c: the text before consolidation named `improvement-curator`.
        "5a0f6be29f925e8df9d3b40263f6ace8f0d72e269cee04b823b89a5dd7e7bf93",
    ],
};

/// `architect-dashboard`, edited since its first release.
const DASHBOARD: ShippedSkill = ShippedSkill {
    stem: "architect-dashboard",
    // R-192/R-193: the D3b text, before the owner-asks rules.
    // #10896: the text before the `watch_changes` queue kind.
    // #11064: the text before the technical level of item text.
    previous: &[
        "c89631b1222af26c1a4c340412340de826e3005adf5f5b18b5bae2888e68815a",
        "e08b26d58e8e9c39a43fa71752ec8b191a795a786708f3ce002103b975956e82",
        "ac71a5540005a50c480c9834e057b98d9614e440e7f7a5be55e90773f7eb44c5",
        // #11064: the text before items below senior-engineer always linked a brief.
        "6a2f6fcf1f8f50523e110cb3216f496bc1b0d2c16905d6fca2b8ffe9dbba345f",
        // #10711: the text before a close kept the owner's answer_note.
        "1bd4e94597f1e17172f0a1ec8106f9ecc3983b2265a0eefe4cdf2eae020e5ffc",
        // #10680: the text before the read-back step in r-183.
        "d46d422b543fc97df9d7b05e3794713320a97302398a651729d8d70060a7d07d",
        // MB159a: the text before the full r-193 rule moved in.
        "dc478edef52c66eb4cd420504a639d2b45f99765784d26a25f37135666bff3e8",
        // IN0055: the text that stored a ruling with MCP `memory_remember`.
        "b5ecfccf1c8e988b05995d2b316282770d5c8570d69b21744022e8591f0c4388",
        // #9457: the text before `fleet init` started the dashboard on macOS.
        "f9803f1f1cf7302dcffae7a7ad65fef4dd32f02514c8f9b625daaca69ff3a0de",
        // #9457: the text that said `fleet init` always started the dashboard on macOS.
        "09b554985b017a035fd9b44b91f0102fd2fd0881f942f9fdb0d03d1d7d5efb50",
        // #14005: the text that said the page reorders goals.
        "908deda6a43c699d7c2d355c3cb0fbfbb64d33d12b6117915aa49e14abc4b0c7",
    ],
};

/// `architect-search-memory`, edited since its first release.
const SEARCH_MEMORY: ShippedSkill = ShippedSkill {
    stem: "architect-search-memory",
    // IN0055: the text that kept the MCP tools for memory and search.
    previous: &[
        "dc52bbe51a9f7544b2f2f78c5b4e0834e4387078926cd9ba1ae715e986aeb303",
        // #11625: the text that kept `list_indexes` and `index_status` on MCP.
        "c2947716d1e2e238e41de5db982bfdda187adf0fb93d7274dda3631c8c40e733",
    ],
};

/// `architect-macos`, edited since its first release.
const MACOS: ShippedSkill = ShippedSkill {
    stem: "architect-macos",
    // IN0055: the text that ran MCP `memory_recall`.
    previous: &["442541a32d8c81f2cdcc4d9e74f0fc3e993ae535f5d94ca9f3223af48487077b"],
};

/// `trusty-tools`, the crate reference and configuration map (#12441).
const TRUSTY_TOOLS: ShippedSkill = ShippedSkill {
    stem: "trusty-tools",
    // #12441: the texts that named the environment-variables page by a
    // `docs/` path, which `tm fleet init` does not seed.
    previous: &[
        "c9eea9a0d301ad44dd542f9224b7c39d79f033654047bb5834aa8fa6f610e441",
        "928d3e1d281704467c841b5be3a419a804edb5ff5acd04f363d47a78fad44add",
        // #12441: the text that called the trusty-search memory-limit default
        // "scaled to the machine" without the formula.
        "453b8b783de48c4108e8d2b580a93c375e7a611ba3f10ae64e010b3e23004f9f",
        // #12441: the text that said `tm architect` creates the Architect
        // project; the installer's `tm fleet init --no-launch` does.
        "fdaf584c7c3e036200cf777944af2cb0850ef30954ea05e23ee865435e803ad6",
        // #12441: the text that gave the memory-limit default as 8192 MB; the
        // daemon sets 25% of host RAM at start (MemoryPolicy::detect).
        "5b5412b2531c682cfc56a1f26e64581e680f19aad3657cf0d44ec8ff9e4277e2",
        // #12441: the text that gave the index-memory-limit default as
        // memory-limit; the daemon sets 75% of host RAM at start.
        "b38719727540f36bb369f39d63afdb3ade72d233ef8f20d8d32711d1a5ca72dc",
        // #13970: the text with no trusty-markdown row or section.
        "201d52dde9033faee3f43d3cc45ada2202e82a1d28c6fa7bc78743591b97c2fb",
        // #14734: the text with no trusty-filer row.
        "f28d955fd4041dc05903b36f34ab2d6ef6cf41e912245d5632058a02af658105",
    ],
};

/// A skill on its first release: no earlier shipped text to recognise.
const fn first_release(stem: &'static str) -> ShippedSkill {
    ShippedSkill {
        stem,
        previous: &[],
    }
}

/// Every skill the Architect receives, in deploy order. A new skill is one
/// entry here plus `content/instructions/<SKILLS_DIR>/<stem>.md` (#9997).
pub const SHIPPED: &[ShippedSkill] = &[
    FLEET_CHECK,
    CONTEXT_REFRESH,
    // #9997 U1b: the skills the operating manual indexes, first shipped here.
    TMUX_OPS,
    OPERATING_RULES,
    WORKFLOW,
    SEARCH_MEMORY,
    first_release("architect-github"),
    STRATEGY,
    COMPLETION_STANDARD,
    first_release("architect-owner-model"),
    // #10161 D2: the review, drift, provisioning, macOS, improvement and
    // host-administration skills, rewritten into trusty-tools form.
    first_release("architect-drift-check"),
    first_release("architect-review"),
    PROJECT_PROVISION,
    MACOS,
    IMPROVEMENTS,
    HOST_ADMIN,
    // #10161 D3b: the dashboard skill, with the served page it describes.
    DASHBOARD,
    // #11896 (ruling D2f): `architect-drift-guard` and `architect-improver`
    // ship as the `drift-guard` and `improver` agents, not skills.
    // #12441: the crate reference and configuration map.
    TRUSTY_TOOLS,
];

/// The deploy record, beside the skills in the project tier.
///
/// Holds, per stem, the sha256 of the bytes tm last wrote or adopted, which
/// is what "unchanged since the last deploy" is measured against.
pub const RECORD_FILE: &str = ".trusty-mpm-architect-skills.json";

/// The Architect project tier: `<project_dir>/.claude/skills`.
pub fn project_tier(project_dir: &Path) -> PathBuf {
    project_dir.join(".claude").join("skills")
}

/// Where `stem`'s `SKILL.md` lives under `skills_dir`.
pub fn skill_path(skills_dir: &Path, stem: &str) -> PathBuf {
    skills_dir.join(stem).join("SKILL.md")
}

/// How one kind of Architect file sits in its project tier.
///
/// Why: #10161 D3c — the Architect agents follow the skills' shipped-history
/// and owner-edit rule, so both kinds share one deploy loop.
/// What: the per-name file path, the deploy record's file name and the noun
/// the log and error lines use.
/// Test: `architect_agents_tests.rs`.
#[derive(Debug, Clone, Copy)]
pub struct Layout {
    /// Where `name`'s file lives under the tier directory.
    pub path: fn(&Path, &str) -> PathBuf,
    /// The deploy record, beside the files in the tier.
    pub record: &'static str,
    /// `skill` or `agent`.
    pub kind: &'static str,
}

/// The skills' layout: `<tier>/<stem>/SKILL.md`, recorded in [`RECORD_FILE`].
pub const SKILL_LAYOUT: Layout = Layout {
    path: skill_path,
    record: RECORD_FILE,
    kind: "skill",
};

/// One skill's state in the project tier, against the shipped bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SkillState {
    /// The live copy is byte-equal to the shipped one.
    Current,
    /// No copy exists.
    Missing,
    /// The live copy is the one tm last deployed, and the shipped bytes moved.
    Stale,
    /// The live copy differs from both: project-custom, never overwritten.
    Custom,
    /// The copy could not be read.
    Unreadable(String),
}

/// What one [`deploy_architect_skills`] run did.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct DeployReport {
    /// Stems whose `SKILL.md` was written.
    pub written: Vec<String>,
    /// Stems left alone because the live copy is project-custom.
    pub kept_custom: Vec<String>,
    /// One line per failure; the launch continues.
    pub errors: Vec<String>,
}

/// The on-disk deploy record.
#[derive(Debug, Default, Serialize, Deserialize)]
struct Record {
    /// Stem -> sha256 hex of the bytes last deployed or adopted.
    deployed: BTreeMap<String, String>,
}

/// Lowercase sha256 hex of `bytes`.
fn sha256_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

/// Read the record; an absent one is empty.
///
/// An unreadable or malformed record is also empty, plus the error line it
/// returns: with no record a differing copy counts as project-custom, so
/// nothing is lost, and the caller must not trust the shipped history either.
fn load_record(dir: &Path, record_file: &str) -> (Record, Option<String>) {
    let path = dir.join(record_file);
    let raw = match std::fs::read_to_string(&path) {
        Ok(raw) => raw,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return (Record::default(), None);
        }
        Err(err) => {
            let why = format!("cannot read {}: {err}", path.display());
            return (Record::default(), Some(why));
        }
    };
    match serde_json::from_str(&raw) {
        Ok(record) => (record, None),
        Err(err) => {
            let why = format!("malformed {}: {err}", path.display());
            (Record::default(), Some(why))
        }
    }
}

/// Classify the copy at `path` against `skill` and the recorded hash.
///
/// With no record entry, a copy equal to an earlier shipped text is an
/// untouched deploy ([`ArchitectSkill::previous`]) unless `trust_history` is
/// false, which is the case when the record itself could not be read.
fn classify(
    path: &Path,
    skill: &ArchitectSkill,
    recorded: Option<&String>,
    trust_history: bool,
) -> SkillState {
    match std::fs::read(path) {
        Ok(live) if live == skill.contents.as_bytes() => SkillState::Current,
        Ok(live) => {
            let hash = sha256_hex(&live);
            let untouched = match recorded {
                Some(recorded) => *recorded == hash,
                None => trust_history && skill.previous.contains(&hash.as_str()),
            };
            if untouched {
                SkillState::Stale
            } else {
                SkillState::Custom
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => SkillState::Missing,
        Err(err) => SkillState::Unreadable(format!("{}: {err}", path.display())),
    }
}

/// `path` with its longest existing prefix canonicalised.
///
/// The tier directory may not exist yet, so a plain `canonicalize` would fail
/// on exactly the first deploy.
fn resolve_lenient(path: &Path) -> PathBuf {
    let mut tail = Vec::new();
    let mut cur = path;
    loop {
        if let Ok(real) = std::fs::canonicalize(cur) {
            return tail.iter().rev().fold(real, |acc, part| acc.join(part));
        }
        match (cur.parent(), cur.file_name()) {
            (Some(parent), Some(name)) => {
                tail.push(name.to_owned());
                cur = parent;
            }
            _ => return path.to_path_buf(),
        }
    }
}

/// An error line when `tier` is, or sits under, one of `reserved`.
///
/// Why: the Architect's skills never go to the managed tier or `~/.claude/skills`
/// (df-D21, df-D22); a symlinked `.claude`, or `$HOME` itself in the allow-list,
/// would send the write there.
/// What: compares real paths, so a symlink anywhere in `tier` is followed.
/// Test: `a_tier_resolving_onto_a_reserved_dir_is_refused`.
pub(crate) fn reserved_conflict(tier: &Path, reserved: &[PathBuf], kind: &str) -> Option<String> {
    let real = resolve_lenient(tier);
    reserved.iter().find_map(|dir| {
        let real_reserved = resolve_lenient(dir);
        real.starts_with(&real_reserved).then(|| {
            format!(
                "{} resolves onto {}, a tier shared {kind}s deploy to; the Architect's \
                 {kind}s are never written there",
                tier.display(),
                real_reserved.display()
            )
        })
    })
}

/// The tiers an Architect skill must never reach, from the framework layout.
fn reserved_tiers_of(fw: &crate::core::paths::FrameworkPaths) -> Vec<PathBuf> {
    vec![fw.skill_deploy_dir(), fw.claude_skills_dir()]
}

/// Deploy `skills` into `project_dir`'s project tier, unless that tier
/// resolves onto one of `reserved`.
///
/// Why/What: see [`deploy_skills_into`]; this is it with the reserved-tier
/// refusal, which becomes the report's one error line.
/// Test: `an_absent_skill_is_written_byte_equal`,
/// `a_tier_resolving_onto_a_reserved_dir_is_refused`.
pub fn deploy_architect_skills(
    project_dir: &Path,
    reserved: &[PathBuf],
    skills: &[ArchitectSkill],
) -> DeployReport {
    let tier = project_tier(project_dir);
    if let Some(why) = reserved_conflict(&tier, reserved, SKILL_LAYOUT.kind) {
        return DeployReport {
            errors: vec![why],
            ..DeployReport::default()
        };
    }
    deploy_skills_into(&tier, skills)
}

/// [`deploy_architect_skills`] with the shipped skills as resolved, or one
/// error line and no write when they did not resolve (#9132: fail closed).
///
/// Test: `an_unreadable_seed_writes_no_skill_and_names_the_file`.
pub fn deploy_resolved(
    project_dir: &Path,
    reserved: &[PathBuf],
    skills: Result<Vec<ArchitectSkill>, ArchitectSeedError>,
) -> DeployReport {
    match skills {
        Ok(skills) => deploy_architect_skills(project_dir, reserved, &skills),
        Err(err) => DeployReport {
            errors: vec![err.to_string()],
            ..DeployReport::default()
        },
    }
}

/// Write each of `skills` into `skills_dir` where it is absent or unchanged
/// since the last deploy; never overwrite a project-custom copy.
///
/// Why: df-D22 — an edited copy is the project's and wins; a framework update
/// must still refresh a copy nobody touched.
/// What: per skill, [`SkillState::Missing`] and [`SkillState::Stale`] are
/// written atomically and recorded; [`SkillState::Current`] is adopted into the
/// record with no file write; [`SkillState::Custom`] is skipped with one warn
/// line; [`SkillState::Unreadable`] and any write failure become an error line.
/// The record is rewritten only when it changed, so a second run with nothing
/// changed writes no file. With no record entry, a copy equal to an earlier
/// shipped text is [`SkillState::Stale`]; a record that cannot be read or parsed
/// is an error line and turns that rule off.
/// Test: `an_absent_skill_is_written_byte_equal`,
/// `a_prior_shipped_seed_with_no_record_is_refreshed_and_recorded`,
/// `other_bytes_with_no_record_stay_custom_even_with_a_history`,
/// `a_malformed_record_keeps_a_differing_copy_and_names_the_record`,
/// `a_record_write_failure_is_an_error_and_the_row_does_not_say_current`,
/// `an_edited_copy_is_kept_and_reported`,
/// `an_untouched_copy_is_refreshed_when_the_shipped_bytes_move`,
/// `a_seeded_copy_with_no_record_and_other_bytes_is_custom`,
/// `a_byte_equal_seed_is_adopted_then_refreshed`,
/// `a_second_run_writes_nothing`, `a_blocked_skill_dir_is_an_error_line`.
pub fn deploy_skills_into(skills_dir: &Path, skills: &[ArchitectSkill]) -> DeployReport {
    deploy_into(skills_dir, skills, &SKILL_LAYOUT)
}

/// [`deploy_skills_into`] for any [`Layout`]: the one deploy loop the skills
/// and, since #10161 D3c, the Architect agents share.
///
/// Test: `a_second_init_follows_the_shipped_history_and_keeps_an_edit`.
pub fn deploy_into(dir: &Path, skills: &[ArchitectSkill], layout: &Layout) -> DeployReport {
    let mut report = DeployReport::default();
    let (mut record, record_error) = load_record(dir, layout.record);
    let trust_history = record_error.is_none();
    report.errors.extend(record_error);
    let mut record_changed = false;
    for skill in skills {
        let path = (layout.path)(dir, skill.stem);
        let shipped = skill.contents.as_bytes();
        let shipped_hash = sha256_hex(shipped);
        match classify(&path, skill, record.deployed.get(skill.stem), trust_history) {
            SkillState::Current => {
                if record.deployed.get(skill.stem) != Some(&shipped_hash) {
                    record.deployed.insert(skill.stem.to_owned(), shipped_hash);
                    record_changed = true;
                }
            }
            SkillState::Missing | SkillState::Stale => {
                match trusty_common::atomic_file::write_atomic(&path, shipped) {
                    Ok(()) => {
                        record.deployed.insert(skill.stem.to_owned(), shipped_hash);
                        record_changed = true;
                        report.written.push(skill.stem.to_owned());
                    }
                    Err(err) => report
                        .errors
                        .push(format!("cannot write {}: {err}", path.display())),
                }
            }
            SkillState::Custom => {
                // #9540: df-D22 — the project's edit wins; never back up and replace.
                tracing::warn!(
                    path = %path.display(),
                    "architect {} {} differs from the last deployed copy: kept as \
                     project-custom, not refreshed",
                    layout.kind,
                    skill.stem
                );
                report.kept_custom.push(skill.stem.to_owned());
            }
            SkillState::Unreadable(why) => report.errors.push(format!("cannot read {why}")),
        }
    }
    if record_changed {
        let path = dir.join(layout.record);
        let body = serde_json::to_vec_pretty(&record).unwrap_or_default();
        if let Err(err) = trusty_common::atomic_file::write_atomic(&path, &body) {
            report
                .errors
                .push(format!("cannot write {}: {err}", path.display()));
        }
    }
    report
}

/// Each of `skills`' state in `skills_dir`, read-only, plus the record's load
/// error when it has one.
///
/// Test: `health_names_each_skill_that_is_not_current`,
/// `the_skills_row_names_a_malformed_record`.
pub fn inspect(
    skills_dir: &Path,
    skills: &[ArchitectSkill],
) -> (Vec<(&'static str, SkillState)>, Option<String>) {
    let (record, record_error) = load_record(skills_dir, RECORD_FILE);
    let states = skills
        .iter()
        .map(|skill| {
            let path = skill_path(skills_dir, skill.stem);
            let recorded = record.deployed.get(skill.stem);
            (
                skill.stem,
                classify(&path, skill, recorded, record_error.is_none()),
            )
        })
        .collect();
    (states, record_error)
}

/// The `tm fleet status` verdict for `project_dir`: `(ok, detail)`.
///
/// Why: a deploy runs fail-open, so its failure must show somewhere a person
/// reads; df-D22 also asks that a kept custom copy be named.
/// What: `ok` only when every shipped skill is [`SkillState::Current`], the
/// record loads, and the tier is not a reserved one; otherwise the detail
/// names each problem. #9132: shipped skills that do not resolve from content
/// are not ok, and the detail names why. Writes nothing.
/// Test: `health_names_each_skill_that_is_not_current`,
/// `a_blocked_skill_dir_is_an_error_line`,
/// `the_skills_row_names_a_malformed_record`,
/// `the_skills_row_names_a_refused_reserved_tier`,
/// `the_skills_row_names_a_missing_or_custom_skill`.
pub fn health(project_dir: &Path) -> (bool, String) {
    let fw = crate::core::paths::FrameworkPaths::default();
    match local_skills(project_dir) {
        Ok(skills) => health_with(project_dir, &reserved_tiers_of(&fw), &skills),
        Err(err) => (false, format!("shipped copies unavailable: {err}")),
    }
}

/// [`health`] against an explicit `reserved` list and shipped `skills`.
///
/// Test: `a_content_update_leaves_skills_stale_until_the_refresh_deploys`.
pub fn health_with(
    project_dir: &Path,
    reserved: &[PathBuf],
    skills: &[ArchitectSkill],
) -> (bool, String) {
    let tier = project_tier(project_dir);
    if let Some(why) = reserved_conflict(&tier, reserved, SKILL_LAYOUT.kind) {
        return (false, format!("deploy refused: {why}"));
    }
    let (states, record_error) = inspect(&tier, skills);
    let mut problems: Vec<String> = states
        .iter()
        .filter_map(|(stem, state)| {
            let why = match state {
                SkillState::Current => return None,
                SkillState::Missing => "missing".to_owned(),
                SkillState::Stale => "stale (the next Architect launch refreshes it)".to_owned(),
                SkillState::Custom => "project-custom copy kept, not refreshed".to_owned(),
                SkillState::Unreadable(why) => format!("unreadable: {why}"),
            };
            Some(format!("{stem}: {why}"))
        })
        .collect();
    problems.extend(record_error.map(|err| format!("deploy record: {err}")));
    if problems.is_empty() {
        (true, format!("{} Architect skills current", states.len()))
    } else {
        (false, problems.join("; "))
    }
}

/// Deploy the Architect's skills when `project_dir` launches as the Architect.
///
/// Why: #9540 — the launch, resume and relaunch paths each call this, so a
/// deleted copy returns and an untouched copy follows a framework update. It
/// resolves the profile itself from `fw_root`'s user config, the same inputs
/// the launch resolves, so no caller's signature changes.
/// What: returns `None` and writes nothing unless
/// [`crate::core::session_profile::resolve`] says Architect (fail closed: a
/// PM, a refused request and an unreadable config all deploy nothing).
/// Otherwise reads the shipped skills from the local content and runs
/// [`deploy_resolved`], logs what it wrote and each error, and returns the
/// report. #9132: content without the skills is an error line, never a
/// write. It never fails the caller.
/// Test: `an_architect_launch_writes_both_skills_byte_equal`,
/// `a_pm_launch_writes_no_architect_skill_anywhere`,
/// `a_deleted_copy_returns_on_the_next_launch_and_on_sync_assets`,
/// `ensure_managed_config_dir_restores_a_deleted_architect_skill`,
/// `a_deploy_error_does_not_fail_the_launch`.
pub fn deploy_for_launch(fw_root: &Path, project_dir: &Path) -> Option<DeployReport> {
    use crate::core::session_profile;
    // Cheap pre-check: a PM project never loads the user config here.
    if !session_profile::requested(project_dir).is_architect() {
        return None;
    }
    let config = crate::core::config::MpmConfig::load(fw_root);
    if !session_profile::resolve(project_dir, &config).is_architect() {
        return None;
    }
    let fw = crate::core::paths::FrameworkPaths::from_root(fw_root);
    // #9132: the launch resolved this content already, so it is never fetched.
    let report = deploy_resolved(
        project_dir,
        &reserved_tiers_of(&fw),
        local_skills(project_dir),
    );
    if !report.written.is_empty() {
        tracing::info!(
            project_dir = %project_dir.display(),
            written = %report.written.join(", "),
            "architect skills deployed into the project tier"
        );
    }
    for err in &report.errors {
        tracing::error!(
            project_dir = %project_dir.display(),
            "architect skills not deployed: {err}"
        );
    }
    Some(report)
}

#[cfg(test)]
#[path = "architect_skills_tests.rs"]
mod tests;
