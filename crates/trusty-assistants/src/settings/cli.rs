//! The `ta settings <family> <get|set>` command line (#14063).
//!
//! Why: the console runs these verbs as a subprocess with an argument list;
//! each prints one JSON object on stdout.
//! What: [`run`] parses `<family> <verb>` and `--flag value` pairs, where
//! every flag takes exactly one value read verbatim (a value may start with
//! `-`), then runs the family's function. A malformed line is
//! [`SettingsError::Usage`].
//! Test: `super::tests::cli_tests`.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::Result;
use serde_json::Value;

use super::profile::ProfileField;
use super::{
    SettingsError, channels, indexes, instance_home, memory, profile, project, projects, sign_ins,
    skills,
};

/// The one-line usage a refused command line prints after its reason.
pub const SETTINGS_USAGE_SHORT: &str = "usage: ta settings project|profile|search-indexes|skills|sign-ins|channels get|set …, memory list|get, or projects list|get|set; `ta settings --help` prints the details";

/// `ta settings --help`.
pub const SETTINGS_USAGE: &str = concat!(
    "Usage:\n  ",
    env!("TA_BIN_NAME"),
    " settings project get --assistant <id>\n  ",
    env!("TA_BIN_NAME"),
    " settings project set --assistant <id> --project-dir <abs dir> --revision <rev>\n  ",
    env!("TA_BIN_NAME"),
    " settings search-indexes get --assistant <id>\n  ",
    env!("TA_BIN_NAME"),
    " settings skills get --assistant <id>\n  ",
    env!("TA_BIN_NAME"),
    " settings sign-ins get --assistant <id>\n  ",
    env!("TA_BIN_NAME"),
    " settings channels get --assistant <id>\n  ",
    env!("TA_BIN_NAME"),
    " settings channels set --assistant <id> --revision <rev> < bindings.json (a JSON array on stdin)\n  ",
    env!("TA_BIN_NAME"),
    " settings memory list --assistant <id>\n  ",
    env!("TA_BIN_NAME"),
    " settings memory get --assistant <id> --drawer <drawer id>\n  ",
    env!("TA_BIN_NAME"),
    " settings profile get\n  ",
    env!("TA_BIN_NAME"),
    " settings profile set --revision <rev> [--name|--email|--timezone|--location|--preferred-model <v>]…\n\n\
Each verb prints one JSON object. A set takes the revision its get printed;\n\
a stale one is refused. A refused request exits 2 with `Error: <kind>: <reason>`\n\
on stderr, kind one of invalid, not_found, stale_revision, claimed, duplicate, unavailable,\n\
palace_missing, palace_refused, timeout.\n",
);

/// The flags of one command line, by name.
pub(crate) type Flags = BTreeMap<String, String>;

/// `--flag value` pairs; a repeated or valueless flag is a usage error.
/// Test: `super::tests::cli_tests::flags_take_one_verbatim_value_each`.
pub(crate) fn parse_flags(words: &[String]) -> Result<Flags, SettingsError> {
    let mut flags = Flags::new();
    let mut rest = words.iter();
    while let Some(flag) = rest.next() {
        if !flag.starts_with("--") {
            return Err(SettingsError::Usage(format!("unexpected word `{flag}`")));
        }
        let value = rest
            .next()
            .ok_or_else(|| SettingsError::Usage(format!("`{flag}` needs a value")))?;
        if flags.insert(flag.clone(), value.clone()).is_some() {
            return Err(SettingsError::Usage(format!("`{flag}` is given twice")));
        }
    }
    Ok(flags)
}

/// Take `flag` out of `flags`, or refuse its absence.
pub(crate) fn required(flags: &mut Flags, flag: &str) -> Result<String, SettingsError> {
    flags
        .remove(flag)
        .ok_or_else(|| SettingsError::Usage(format!("`{flag}` is required")))
}

/// Refuse any flag left after the verb took its own.
pub(crate) fn no_more(flags: &Flags) -> Result<(), SettingsError> {
    match flags.keys().next() {
        Some(flag) => Err(SettingsError::Usage(format!("unknown flag `{flag}`"))),
        None => Ok(()),
    }
}

/// `ta settings …`: print the verb's JSON object.
///
/// # Errors
///
/// A [`SettingsError`]; [`SettingsError::is_refusal`] maps it to exit
/// [`super::EXIT_REFUSED`] in `cli::run_to_completion`.
/// Test: `super::tests::cli_tests`.
pub async fn run(args: &[String]) -> Result<()> {
    if matches!(
        args.first().map(String::as_str),
        None | Some("--help" | "-h")
    ) {
        print!("{SETTINGS_USAGE}{}", projects::USAGE); // #14069
        return Ok(());
    }
    let value = dispatch(args).await?;
    println!("{value}");
    Ok(())
}

/// The JSON answer for one `<family> <verb> <flags…>` line.
pub(crate) async fn dispatch(args: &[String]) -> Result<Value, SettingsError> {
    let [family, verb, words @ ..] = args else {
        return Err(SettingsError::Usage("give a family and get or set".into()));
    };
    let mut flags = parse_flags(words)?;
    match family.as_str() {
        "profile" => return run_profile(verb, &mut flags),
        "projects" => return projects::run(verb, &mut flags), // #14069
        _ => {}
    }
    if !matches!(
        family.as_str(),
        "project" | "search-indexes" | "skills" | "sign-ins" | "memory" | "channels"
    ) {
        return Err(SettingsError::Usage(format!("no family `{family}`")));
    }
    let root = crate::assistants::assistants_root()
        .map_err(|e| SettingsError::Failed(format!("assistant homes: {e}")))?;
    if family == "channels" {
        // #14066: `set` refuses the generic instance before its home is read.
        return channels::run(&root, verb, &mut flags).await;
    }
    let home = instance_home(&root, &required(&mut flags, "--assistant")?)?;
    match (family.as_str(), verb.as_str()) {
        ("project", "get") => no_more(&flags).and_then(|()| project::view(&root, &home)),
        ("project", "set") => {
            let dir = required(&mut flags, "--project-dir")?;
            let revision = required(&mut flags, "--revision")?;
            no_more(&flags)?;
            project::set(&root, &home, Path::new(&dir), &revision)
        }
        ("search-indexes", "get") => {
            no_more(&flags)?;
            indexes::view(&home).await
        }
        ("skills", "get") => no_more(&flags).and_then(|()| skills::view(&home)),
        ("sign-ins", "get") => {
            no_more(&flags)?;
            sign_ins::view(home.id()).await
        }
        // #14068: read only; there is no write verb.
        ("memory", "list") => {
            no_more(&flags)?;
            memory::list(&home).await
        }
        ("memory", "get") => {
            let raw = required(&mut flags, "--drawer")?;
            no_more(&flags)?;
            let drawer = uuid::Uuid::parse_str(&raw)
                .map_err(|_| SettingsError::Invalid("`--drawer` is not a drawer id".into()))?;
            memory::get(&home, drawer).await
        }
        _ => Err(SettingsError::Usage(format!("no verb `{family} {verb}`"))),
    }
}

/// `ta settings profile get|set`.
fn run_profile(verb: &str, flags: &mut Flags) -> Result<Value, SettingsError> {
    let path = profile::profile_path()?;
    match verb {
        "get" => no_more(flags).and_then(|()| profile::view_at(&path)),
        "set" => {
            let revision = required(flags, "--revision")?;
            let mut changes = Vec::new();
            for (flag, value) in std::mem::take(flags) {
                let field = ProfileField::from_flag(&flag)
                    .ok_or_else(|| SettingsError::Usage(format!("unknown flag `{flag}`")))?;
                changes.push((field, value));
            }
            profile::patch_at(&path, &revision, &changes)
        }
        _ => Err(SettingsError::Usage(format!("no verb `profile {verb}`"))),
    }
}
