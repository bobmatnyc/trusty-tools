//! Assistant-owned skills (#12981): what a home with, without, or with a
//! broken Metro-North skill gets on the ask path.
//!
//! Why: the loader decides which native tools an assistant gets, so each way
//! a manifest can be wrong must leave zero train tools and no skill text,
//! while the rest of the registry stays. No network call is made: tools are
//! only registered, listed, and dispatched with arguments that fail before
//! any fetch.
//! Test: this module IS the test surface.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use trusty_code::mcp::McpToolSet;
use trusty_code::tools::ToolRegistry;

use super::catalog::{TRAIN_ALERTS_TOOL, TRAIN_SCHEDULE_TOOL, train_source};
use super::*;
use crate::ask::okg_search::OKG_SEARCH_TOOL_NAME;
use crate::ask::tools::build_registry;
use crate::ask::{ABOUT_ME_TOOL_NAME, AskOrigin, system_prompt};
use crate::assistants::{AssistantHome, AssistantInstanceId};
use crate::tools::izzie::metro_north::{DEFAULT_FEED_URL, GetTrainScheduleTool, feed_request};

/// A text only the shipped instructions carry.
const SKILL_TEXT: &str = "Metro-North trains";

/// The repo copy of Izzie's skill unit.
fn repo_skill() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../content/agents/trusty-agents/agents/izzie/skills/metro-north")
}

/// A provisioned home for `izzie` under `tmp`, with no skills directory.
fn home(tmp: &tempfile::TempDir) -> AssistantHome {
    let id = AssistantInstanceId::new("izzie").expect("valid id");
    let home = AssistantHome::under(tmp.path().join("trusty-agents"), id);
    home.ensure().expect("ensure");
    std::fs::write(home.instructions_path(), "You are Izzie.\n").expect("instructions");
    home
}

/// Install the repo skill unit into `home`, as the later install step would.
fn install_repo_skill(home: &AssistantHome) -> PathBuf {
    let dir = home.path().join(SKILLS_DIR).join("metro-north");
    std::fs::create_dir_all(&dir).expect("skill dir");
    for file in [MANIFEST_FILE, INSTRUCTIONS_FILE] {
        std::fs::copy(repo_skill().join(file), dir.join(file)).expect("copy skill file");
    }
    dir
}

/// A skill directory `name` under `home` with `manifest` and instructions.
fn write_skill(home: &AssistantHome, name: &str, manifest: &str) {
    let dir = home.path().join(SKILLS_DIR).join(name);
    std::fs::create_dir_all(&dir).expect("skill dir");
    std::fs::write(dir.join(MANIFEST_FILE), manifest).expect("manifest");
    std::fs::write(
        dir.join(INSTRUCTIONS_FILE),
        format!("{SKILL_TEXT} via {name}.\n"),
    )
    .expect("instructions");
}

/// The production ask registry for an owner turn in `home`.
fn registry(home: &AssistantHome) -> ToolRegistry {
    // #12975: the caller names its origin; the skill tools are reads in every scope.
    build_registry(home, &McpToolSet::default(), AskOrigin::Cli, "ta-ask:test").registry
}

/// The sorted tool names of `registry`.
fn names(registry: &ToolRegistry) -> Vec<String> {
    let mut names: Vec<String> = registry
        .schemas()
        .iter()
        .filter_map(|s| s["function"]["name"].as_str().map(str::to_string))
        .collect();
    names.sort();
    names
}

/// `about_me`'s output for `registry`, as text.
async fn about_me(registry: &ToolRegistry) -> String {
    let result = registry.dispatch(ABOUT_ME_TOOL_NAME, json!({})).await;
    assert!(!result.is_error(), "{}", result.content());
    let out: Value = serde_json::from_str(result.content()).expect("about_me json");
    out["tools"].to_string()
}

/// Neither train tool is registered, about_me lists neither, the prompt has
/// no skill text, and the standard tools are still there.
async fn assert_no_train_skill(home: &AssistantHome, case: &str) {
    let registry = registry(home);
    let names = names(&registry);
    for tool in [TRAIN_SCHEDULE_TOOL, TRAIN_ALERTS_TOOL] {
        assert!(!names.iter().any(|n| n == tool), "{case}: {names:?}");
    }
    assert!(
        names.iter().any(|n| n == OKG_SEARCH_TOOL_NAME),
        "{case}: {names:?}"
    );
    assert!(
        names.iter().any(|n| n == ABOUT_ME_TOOL_NAME),
        "{case}: {names:?}"
    );
    let listed = about_me(&registry).await;
    assert!(!listed.contains("get_train"), "{case}: {listed}");
    let prompt = system_prompt(home, "be brief");
    assert!(!prompt.contains(SKILL_TEXT), "{case}");
    assert!(!prompt.contains("Metro-North"), "{case}");
    assert!(!prompt.contains("metro-north"), "{case}");
}

/// Criterion 1: a home holding the shipped unit gets both train tools,
/// `about_me` lists them, and the prompt carries the skill's instructions.
/// The adapter forwards a call: bad arguments fail before any fetch.
#[tokio::test]
async fn a_home_with_the_skill_gets_the_train_tools() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = home(&tmp);
    install_repo_skill(&home);
    let registry = registry(&home);
    let names = names(&registry);
    for tool in [TRAIN_SCHEDULE_TOOL, TRAIN_ALERTS_TOOL] {
        assert!(names.iter().any(|n| n == tool), "{names:?}");
    }
    let listed = about_me(&registry).await;
    assert!(listed.contains(TRAIN_SCHEDULE_TOOL), "{listed}");
    assert!(listed.contains(TRAIN_ALERTS_TOOL), "{listed}");
    let prompt = system_prompt(&home, "be brief");
    let shipped = std::fs::read_to_string(repo_skill().join(INSTRUCTIONS_FILE)).expect("read");
    // #12981: the shipped file's frontmatter is stripped before the prompt.
    assert!(
        prompt.contains(strip_frontmatter(&shipped).trim_end()),
        "{prompt}"
    );
    assert!(prompt.contains("Skill `metro-north`"), "{prompt}");

    let refused = registry.dispatch(TRAIN_SCHEDULE_TOOL, json!({})).await;
    assert!(refused.is_error());
    assert!(
        refused
            .content()
            .contains("missing required argument `from`")
    );
}

/// Criterion 4: no `skills/` directory, and an empty one, give no train tool
/// and no Metro-North prompt text.
#[tokio::test]
async fn a_home_without_skills_gets_no_train_tool() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = home(&tmp);
    assert_eq!(skills_prompt(&home), "");
    assert_no_train_skill(&home, "no skills dir").await;
    std::fs::create_dir_all(home.path().join(SKILLS_DIR)).expect("skills dir");
    assert_eq!(skills_prompt(&home), "");
    assert_no_train_skill(&home, "empty skills dir").await;
}

/// Criterion 5: a manifest that does not parse disables that skill only; an
/// instructions-only skill beside it still loads.
#[tokio::test]
async fn a_malformed_manifest_disables_only_that_skill() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = home(&tmp);
    let dir = install_repo_skill(&home);
    let broken = "name = \"metro-north\"\nnative_tools = [";
    std::fs::write(dir.join(MANIFEST_FILE), broken).unwrap();
    write_skill(
        &home,
        "notes",
        "name = \"notes\"\ndescription = \"plain\"\n",
    );

    let skills = Skills::load(&home);
    assert_eq!(skills.loaded.len(), 1);
    assert_eq!(skills.loaded[0].name, "notes");
    assert!(skills.loaded[0].tools.is_empty());
    assert_eq!(skills.disabled.len(), 1);
    assert_eq!(skills.disabled[0].0, "metro-north");
    assert!(matches!(skills.disabled[0].1, SkillError::Manifest(_)));

    let registry = registry(&home);
    let names = names(&registry);
    assert!(
        !names.iter().any(|n| n.starts_with("get_train")),
        "{names:?}"
    );
    assert!(names.iter().any(|n| n == OKG_SEARCH_TOOL_NAME), "{names:?}");
    let prompt = system_prompt(&home, "be brief");
    assert!(prompt.contains("Skill `notes`"));
    assert!(!prompt.contains("metro-north"));
}

/// Criterion 5: a manifest naming a tool outside the catalog binds nothing,
/// not even the catalog tools it also names.
#[tokio::test]
async fn an_unknown_native_tool_disables_the_skill() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = home(&tmp);
    let dir = install_repo_skill(&home);
    let shipped = std::fs::read_to_string(dir.join(MANIFEST_FILE)).unwrap();
    let invented = shipped.replace(
        "native_tools = [\"get_train_schedule\", \"get_train_alerts\"]",
        "native_tools = [\"get_train_schedule\", \"run_shell\"]",
    );
    assert_ne!(invented, shipped, "the shipped manifest lists both tools");
    std::fs::write(dir.join(MANIFEST_FILE), invented).unwrap();

    let skills = Skills::load(&home);
    assert!(skills.loaded.is_empty());
    assert_eq!(
        skills.disabled,
        vec![(
            "metro-north".to_string(),
            SkillError::UnknownTool("run_shell".into())
        )]
    );
    assert_no_train_skill(&home, "unknown native tool").await;
}

/// Criterion 5: an unknown key, at the top level or in `[config]`, and a
/// config that fails its checks, each disable the skill.
#[tokio::test]
async fn an_unknown_key_disables_the_skill() {
    let cases = [
        (
            "top-level key",
            "native_tools =",
            "run_anything = true\nnative_tools =",
        ),
        (
            "config key",
            "[config]",
            "[config]\nfeed_urll = \"https://x.test/\"",
        ),
        ("http url", "feed_url = \"https://", "feed_url = \"http://"),
        (
            "key value",
            "api_key_env = \"MTA_API_KEY\"",
            "api_key_env = \"sk-live-x\"",
        ),
    ];
    for (case, from, to) in cases {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = home(&tmp);
        let dir = install_repo_skill(&home);
        let shipped = std::fs::read_to_string(dir.join(MANIFEST_FILE)).unwrap();
        assert!(shipped.contains(from), "{case}");
        std::fs::write(dir.join(MANIFEST_FILE), shipped.replacen(from, to, 1)).unwrap();
        let skills = Skills::load(&home);
        assert!(skills.loaded.is_empty(), "{case}");
        assert_eq!(skills.disabled.len(), 1, "{case}");
        assert_no_train_skill(&home, case).await;
    }
}

/// Criterion 1 (no drift): the repo copy loads with the real loader.
#[test]
fn the_repo_skill_unit_loads_with_the_real_loader() {
    let parent = repo_skill().parent().expect("skills dir").to_path_buf();
    let skills = Skills::load_dir(&parent);
    assert!(skills.disabled.is_empty(), "{:?}", skills.disabled);
    assert_eq!(skills.loaded.len(), 1);
    let skill = &skills.loaded[0];
    assert_eq!(skill.name, "metro-north");
    assert!(!skill.description.is_empty());
    let tools: Vec<&str> = skill.tools.iter().map(|t| t.name()).collect();
    assert_eq!(tools, vec![TRAIN_SCHEDULE_TOOL, TRAIN_ALERTS_TOOL]);
    assert!(skill.instructions.contains(SKILL_TEXT));
    // #12679: the shipped unit reads the same feed as the tools' default.
    let text = std::fs::read_to_string(repo_skill().join(MANIFEST_FILE)).expect("read manifest");
    let manifest: toml::Table = toml::from_str(&text).expect("toml");
    let config = manifest["config"].as_table().expect("[config]");
    assert_eq!(train_source(config).expect("config").url, DEFAULT_FEED_URL);
}

/// #12981: a leading frontmatter block in `instructions.md` never reaches the
/// skill or the prompt; a file holding only frontmatter is empty.
#[test]
fn instructions_frontmatter_never_reaches_the_prompt() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = home(&tmp);
    write_skill(
        &home,
        "notes",
        "name = \"notes\"\ndescription = \"plain\"\n",
    );
    let dir = home.path().join(SKILLS_DIR).join("notes");
    let file = dir.join(INSTRUCTIONS_FILE);
    let front = "---\nmetadata:\n  version: \"0.1.0\"\n---\n";
    let body = format!("{SKILL_TEXT} via notes.\n");
    std::fs::write(&file, format!("{front}{body}")).expect("instructions");

    let skills = Skills::load(&home);
    assert!(skills.disabled.is_empty(), "{:?}", skills.disabled);
    assert_eq!(skills.loaded.len(), 1);
    assert_eq!(skills.loaded[0].instructions, body);
    let prompt = skills_prompt(&home);
    assert!(prompt.contains(body.trim_end()), "{prompt}");
    assert!(!prompt.contains("version: \"0.1.0\""), "{prompt}");

    std::fs::write(&file, front).expect("frontmatter only");
    let skills = Skills::load(&home);
    assert!(skills.loaded.is_empty());
    assert_eq!(
        skills.disabled,
        vec![("notes".to_string(), SkillError::EmptyInstructions)]
    );
}

/// The skill's `feed_url` and `api_key_env` NAME are what the tool requests
/// with, checked at the request builder; no request is sent.
/// #12981: the URL is on the allowed feed host but is not the default path.
#[test]
fn the_skill_config_reaches_the_tools() {
    let config: toml::Table = toml::from_str(
        "feed_url = \"https://api-endpoint.mta.info/Dataservice/mtagtfsfeeds/mnr%2Ftest\"\n\
         api_key_env = \"MTA_API_KEY\"",
    )
    .expect("config");
    let source = train_source(&config).expect("valid config");
    let tool = GetTrainScheduleTool::with_source(source.clone());
    assert_eq!(tool.source(), &source);
    let asked = std::cell::RefCell::new(Vec::new());
    let request = feed_request(&reqwest::Client::new(), tool.source(), |name| {
        asked.borrow_mut().push(name.to_string());
        Some("k".into())
    })
    .build()
    .expect("request");
    assert_eq!(
        request.url().as_str(),
        "https://api-endpoint.mta.info/Dataservice/mtagtfsfeeds/mnr%2Ftest"
    );
    assert_ne!(request.url().as_str(), DEFAULT_FEED_URL);
    assert!(request.headers().get("x-api-key").is_some());
    assert_eq!(asked.into_inner(), vec!["MTA_API_KEY".to_string()]);
}

/// #12981: a manifest cannot send the key to a host, or read a variable, the
/// code does not allow; each case disables the skill with a config reason and
/// registers no train tool.
#[tokio::test]
async fn a_feed_host_or_key_variable_outside_the_allowlist_disables_the_skill() {
    let url = DEFAULT_FEED_URL;
    let key = "api_key_env = \"MTA_API_KEY\"";
    let cases = [
        ("loopback", url, "https://127.0.0.1/feed"),
        ("link-local metadata", url, "https://169.254.169.254/latest"),
        ("another host", url, "https://feeds.example.com/mnr"),
        (
            "allowed host as a prefix",
            url,
            "https://api-endpoint.mta.info.example.com/mnr",
        ),
        (
            "user info",
            url,
            "https://api-endpoint.mta.info@example.com/mnr",
        ),
        (
            "another port",
            url,
            "https://api-endpoint.mta.info:8443/mnr",
        ),
        (
            "another key variable",
            key,
            "api_key_env = \"ANTHROPIC_API_KEY\"",
        ),
    ];
    for (case, from, to) in cases {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = home(&tmp);
        let dir = install_repo_skill(&home);
        let shipped = std::fs::read_to_string(dir.join(MANIFEST_FILE)).expect("read");
        assert!(shipped.contains(from), "{case}");
        std::fs::write(dir.join(MANIFEST_FILE), shipped.replacen(from, to, 1)).expect("write");
        let skills = Skills::load(&home);
        assert!(skills.loaded.is_empty(), "{case}");
        assert_eq!(skills.disabled.len(), 1, "{case}");
        assert_eq!(skills.disabled[0].0, "metro-north", "{case}");
        assert!(
            matches!(skills.disabled[0].1, SkillError::Config(_)),
            "{case}: {:?}",
            skills.disabled[0].1
        );
        assert_no_train_skill(&home, case).await;
    }
}

/// A text only a symlink target carries.
#[cfg(unix)]
const LINK_MARKER: &str = "LINK-TARGET-MARKER-12981";

/// A regular skill with no tools, loaded beside a refused one.
#[cfg(unix)]
const NOTES_MANIFEST: &str = "name = \"notes\"\ndescription = \"plain\"\n";

/// `metro-north` is disabled for its symlinked `file`, no train tool is
/// registered, [`LINK_MARKER`] is not in the prompt, and `notes` still loads.
#[cfg(unix)]
fn assert_link_refused(home: &AssistantHome, file: &str, case: &str) {
    let skills = Skills::load(home);
    let loaded: Vec<&str> = skills.loaded.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(loaded, vec!["notes"], "{case}");
    assert_eq!(
        skills.disabled,
        vec![(
            "metro-north".to_string(),
            SkillError::SymlinkFile(file.to_string())
        )],
        "{case}"
    );
    let names = names(&registry(home));
    assert!(
        !names.iter().any(|n| n.starts_with("get_train")),
        "{case}: {names:?}"
    );
    assert!(
        names.iter().any(|n| n == OKG_SEARCH_TOOL_NAME),
        "{case}: {names:?}"
    );
    let prompt = system_prompt(home, "be brief");
    assert!(!prompt.contains(LINK_MARKER), "{case}");
    assert!(prompt.contains("Skill `notes`"), "{case}");
}

/// #12981: a `skill.toml` that is a symlink to a valid manifest disables the
/// skill; the target is not parsed and the skill's own instructions, which
/// carry the marker, never reach the prompt.
#[cfg(unix)]
#[tokio::test]
async fn a_symlinked_manifest_disables_only_that_skill() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = home(&tmp);
    let dir = install_repo_skill(&home);
    let target = tmp.path().join("outside-skill.toml");
    std::fs::rename(dir.join(MANIFEST_FILE), &target).expect("move manifest");
    std::os::unix::fs::symlink(target, dir.join(MANIFEST_FILE)).expect("symlink");
    std::fs::write(dir.join(INSTRUCTIONS_FILE), format!("{LINK_MARKER}\n")).expect("write");
    write_skill(&home, "notes", NOTES_MANIFEST);
    assert_link_refused(&home, MANIFEST_FILE, "symlinked manifest");
}

/// #12981: an `instructions.md` that is a symlink disables the skill, whether
/// it points outside the home, inside it, or at another symlink.
#[cfg(unix)]
#[tokio::test]
async fn a_symlinked_instructions_file_disables_only_that_skill() {
    for case in ["outside the home", "inside the home", "link to a link"] {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = home(&tmp);
        let dir = install_repo_skill(&home);
        write_skill(&home, "notes", NOTES_MANIFEST);
        let outside = tmp.path().join("outside.md");
        let inside = dir.join("inside.md");
        for path in [&outside, &inside] {
            std::fs::write(path, format!("{LINK_MARKER}\n")).expect("target");
        }
        let target = match case {
            "outside the home" => outside,
            "inside the home" => inside,
            _ => {
                let hop = tmp.path().join("hop.md");
                std::os::unix::fs::symlink(outside, &hop).expect("hop");
                hop
            }
        };
        let link = dir.join(INSTRUCTIONS_FILE);
        std::fs::remove_file(&link).expect("remove instructions");
        std::os::unix::fs::symlink(target, &link).expect("symlink");
        assert_link_refused(&home, INSTRUCTIONS_FILE, case);
    }
}

/// #12981: a FIFO named `instructions.md` or `skill.toml` disables the skill
/// with a not-a-regular-file reason and does not block the load; no train
/// tool is registered and `notes` beside it still loads.
#[cfg(unix)]
#[tokio::test]
async fn a_fifo_skill_file_disables_only_that_skill() {
    for file in [INSTRUCTIONS_FILE, MANIFEST_FILE] {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = home(&tmp);
        let dir = install_repo_skill(&home);
        write_skill(&home, "notes", NOTES_MANIFEST);
        std::fs::remove_file(dir.join(file)).expect("remove file");
        let path = dir.join(file).into_os_string().into_encoded_bytes();
        let fifo = std::ffi::CString::new(path).expect("path");
        // SAFETY: `fifo` is a valid NUL-terminated path for the call's duration.
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0, "mkfifo");
        // Nothing opens the FIFO for writing: a loader that blocks on it hangs here.
        let skills = Skills::load(&home);
        let loaded: Vec<&str> = skills.loaded.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(loaded, vec!["notes"], "{file}");
        assert_eq!(
            skills.disabled,
            vec![(
                "metro-north".to_string(),
                SkillError::Read {
                    file: file.to_string(),
                    reason: NOT_REGULAR_FILE.to_string(),
                }
            )],
            "{file}"
        );
        let names = names(&registry(&home));
        assert!(
            !names.iter().any(|n| n.starts_with("get_train")),
            "{file}: {names:?}"
        );
        assert!(
            names.iter().any(|n| n == OKG_SEARCH_TOOL_NAME),
            "{file}: {names:?}"
        );
    }
}
