//! The environment variables an existing launch agent file already holds
//! (#13389).
//!
//! Why: an install renders the whole plist afresh. A variable someone added
//! by hand (a usage-log path, say) was dropped without a message.
//! What: [`read_existing`] reads the file at the plist path and returns the
//! variables the installer does not own ([`OWNED_ENV`]) and the file's mode.
//! The reader accepts the whole XML property list or refuses it, so a file it
//! does not understand is never replaced. A kept value is carried as the raw
//! XML text of its element and written back unchanged, so the reader refuses
//! inside a key or a string whatever macOS's own reader refuses there. No
//! error text and no printable type here holds a value: it can be a secret.
//! `trusty_common::launchd_secrets` also reads this block, but trims values
//! and passes over malformed XML, so it cannot serve here.
//! Test: `super::tests::agent_env_tests` — the whole module.

use std::collections::BTreeSet;
use std::io::Read as _;
use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};

/// The environment variables the installer owns.
///
/// Why: these follow the install, never the old file. `HOME`, `PATH` and
/// `TA_ASSISTANTS_DIR` are always written; the ask data directory and the tm
/// socket only when they apply, and an old value must not outlive that.
/// What: every key `super::agent::render_unit_plist` can write. A key added
/// there is added here. Any other variable in the file is kept.
/// Test: `super::tests::agent_env_tests::owned_values_are_updated_and_stale_ones_dropped`.
pub(crate) const OWNED_ENV: [&str; 5] = [
    "HOME",
    "PATH",
    crate::assistants::ASSISTANTS_DIR_ENV,
    super::agent::DATA_DIR_ENV,
    trusty_common::mpm_rpc::TRUSTY_MPM_SOCKET_ENV,
];

/// What a dry run shows in place of a kept value.
const HIDDEN: &str = "[kept value, not shown]";

/// How deep dicts and arrays may nest before the file is refused.
const MAX_DEPTH: usize = 64;

/// Why an install wrote nothing.
#[derive(Debug, thiserror::Error)]
pub enum InstallError {
    /// The file already at the plist path cannot be carried over.
    #[error(
        "the existing launch agent file {} {reason}; it was not changed and nothing was loaded. \
         Repair it, or move it away, then install again",
        path.display()
    )]
    Existing { path: PathBuf, reason: String },
    /// The new file could not be written.
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

/// One variable the install keeps. Not `Debug`: `value` may be a secret.
pub(crate) struct KeptVar {
    /// The variable's name, unescaped.
    pub(crate) name: String,
    /// The XML text between `<key>` and `</key>`, as it was in the file.
    key: String,
    /// The XML text between `<string>` and `</string>`, as it was.
    value: String,
}

/// What an install takes over from the file it replaces.
pub(crate) struct Existing {
    pub(crate) kept: Vec<KeptVar>,
    /// The file's permission bits, without write for group and others.
    pub(crate) mode: u32,
}

/// The kept variables as plist lines, in file order; with `show` false each
/// value is a placeholder.
/// Test: `kept_names_are_printed_and_values_are_not` (`tests/plan_runner.rs`).
pub(crate) fn kept_xml(kept: &[KeptVar], show: bool) -> String {
    kept.iter()
        .map(|var| {
            let value = if show { var.value.as_str() } else { HIDDEN };
            format!("    <key>{}</key><string>{value}</string>\n", var.key)
        })
        .collect()
}

/// The unowned variables and the mode of the file at `path`; `None` when
/// there is no file.
///
/// What: a symbolic link is refused, not followed: its target is another
/// file, and replacing the link would lose that file's variables. Every other
/// failure to read or understand the file is [`InstallError::Existing`].
/// Test: `super::tests::agent_env_tests::a_file_that_cannot_be_carried_over_stops_the_install`,
/// `super::tests::agent_env_tests::a_symlink_is_refused_and_left_alone`,
/// `super::tests::agent_env_tests::a_file_without_read_permission_stops_the_install`.
pub(crate) fn read_existing(path: &Path) -> Result<Option<Existing>, InstallError> {
    let refuse = |reason: String| InstallError::Existing {
        path: path.to_path_buf(),
        reason,
    };
    let unreadable = |e: std::io::Error| refuse(format!("cannot be read ({e})"));
    let meta = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(unreadable(e)),
    };
    if meta.file_type().is_symlink() {
        return Err(refuse("is a symbolic link".to_string()));
    }
    if !meta.is_file() {
        return Err(refuse("is not a regular file".to_string()));
    }
    // The mode is kept except write for group and others: a job file others
    // can edit lets them run code as this user.
    // O_NOFOLLOW: a link put there since the check above is not followed.
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .map_err(unreadable)?;
    let mode = file.metadata().map_err(unreadable)?.permissions().mode() & 0o755;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).map_err(unreadable)?;
    if trusty_common::launchd_secrets::is_binary_plist(&bytes) {
        return Err(refuse(
            "is a binary property list, not XML (`plutil -convert xml1` converts it)".to_string(),
        ));
    }
    let text = std::str::from_utf8(&bytes).map_err(|_| refuse("is not valid UTF-8".to_string()))?;
    let mut kept = environment(text)
        .map_err(|why| refuse(format!("cannot be parsed as a launch agent ({why})")))?;
    kept.retain(|var| !OWNED_ENV.contains(&var.name.as_str()));
    Ok(Some(Existing { kept, mode }))
}

/// A structural reason; never file content other than a variable's name.
type Parsed<T> = Result<T, String>;

/// Every variable of the plist's `EnvironmentVariables` dict; none when the
/// plist has no such key.
/// Test: `super::tests::agent_env_tests::a_file_that_cannot_be_carried_over_stops_the_install`,
/// `super::tests::agent_env_tests::a_file_without_an_environment_block_is_replaced`.
fn environment(text: &str) -> Parsed<Vec<KeptVar>> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    if !text.chars().all(is_xml_char) {
        return Err("it holds a control character".to_string());
    }
    let mut reader = Reader { rest: text };
    reader.prolog()?;
    reader.expect(Tag::Open("plist"), "there is no <plist> element")?;
    reader.expect(Tag::Open("dict"), "the top level is not a dictionary")?;
    let mut env = None;
    while let Some((name, _)) = reader.key()? {
        if name != "EnvironmentVariables" {
            let tag = reader.tag()?;
            reader.skip_value(tag, 0)?;
        } else if env.is_some() {
            return Err("EnvironmentVariables is there twice".to_string());
        } else {
            env = Some(reader.variables()?);
        }
    }
    reader.expect(Tag::Close("plist"), "<plist> is not closed")?;
    reader.expect(Tag::End, "there is content after </plist>")?;
    Ok(env.unwrap_or_default())
}

/// Whether XML 1.0 allows `c`.
fn is_xml_char(c: char) -> bool {
    matches!(c, '\t' | '\n' | '\r') || (c >= ' ' && !matches!(c, '\u{fffe}' | '\u{ffff}'))
}

/// One element tag, or the end of the text.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Tag<'a> {
    Open(&'a str),
    Close(&'a str),
    /// `<name/>`.
    Empty(&'a str),
    End,
}

/// A cursor over the XML text of a property list.
struct Reader<'a> {
    rest: &'a str,
}

impl<'a> Reader<'a> {
    /// The text before `end`; the cursor moves past `end`.
    fn until(&mut self, end: &str, what: &str) -> Parsed<&'a str> {
        let (before, after) = self
            .rest
            .split_once(end)
            .ok_or_else(|| format!("{what} is not terminated"))?;
        self.rest = after;
        Ok(before)
    }

    /// Skip white space and comments between tags.
    fn skip_blank(&mut self) -> Parsed<()> {
        loop {
            self.rest = self.rest.trim_start();
            match self.rest.strip_prefix("<!--") {
                Some(after) => {
                    self.rest = after;
                    self.until("-->", "a comment")?;
                }
                None => return Ok(()),
            }
        }
    }

    /// Skip the XML declaration and the DOCTYPE. A declared encoding other
    /// than UTF-8 is refused, since the bytes were read as UTF-8; so is a
    /// DOCTYPE that declares its own entities.
    fn prolog(&mut self) -> Parsed<()> {
        self.skip_blank()?;
        if let Some(after) = self.rest.strip_prefix("<?xml") {
            self.rest = after;
            let declaration = self.until("?>", "the XML declaration")?;
            if let Some((_, encoding)) = declaration.split_once("encoding") {
                let encoding = encoding.to_ascii_lowercase();
                if !encoding.contains("\"utf-8\"") && !encoding.contains("'utf-8'") {
                    return Err("its declared encoding is not UTF-8".to_string());
                }
            }
        }
        self.skip_blank()?;
        if let Some(after) = self.rest.strip_prefix("<!DOCTYPE") {
            self.rest = after;
            if self.until(">", "the DOCTYPE")?.contains('[') {
                return Err("its DOCTYPE has declarations of its own".to_string());
            }
        }
        Ok(())
    }

    /// The next tag. Text between tags is an error.
    fn tag(&mut self) -> Parsed<Tag<'a>> {
        self.skip_blank()?;
        if self.rest.is_empty() {
            return Ok(Tag::End);
        }
        let Some(after) = self.rest.strip_prefix('<') else {
            return Err("there is text outside an element".to_string());
        };
        self.rest = after;
        let body = self.until(">", "a tag")?;
        if let Some(name) = body.strip_prefix('/') {
            return Ok(Tag::Close(name.trim_end()));
        }
        let (body, empty) = match body.strip_suffix('/') {
            Some(body) => (body, true),
            None => (body, false),
        };
        let name = body.split_ascii_whitespace().next().unwrap_or("");
        // `<plist version="1.0">` is the one element with an attribute.
        if name != body.trim_end() && name != "plist" {
            return Err("an element has attributes".to_string());
        }
        Ok(if empty {
            Tag::Empty(name)
        } else {
            Tag::Open(name)
        })
    }

    /// Read the next tag, which must be `want`.
    fn expect(&mut self, want: Tag<'_>, otherwise: &str) -> Parsed<()> {
        if self.tag()? == want {
            Ok(())
        } else {
            Err(otherwise.to_string())
        }
    }

    /// The raw text up to `</name>`; the opening tag is already read.
    /// A CDATA section belongs to the text. A comment is refused: macOS
    /// rejects a plist with one inside a key or a string.
    fn text(&mut self, name: &str) -> Parsed<&'a str> {
        let start = self.rest;
        loop {
            let at = self
                .rest
                .find('<')
                .ok_or_else(|| format!("a <{name}> is not closed"))?;
            let len = start.len() - self.rest.len() + at;
            self.rest = &self.rest[at..];
            if self.rest.starts_with("<!--") {
                return Err(format!("a comment is inside a <{name}>"));
            }
            if let Some(after) = self.rest.strip_prefix("<![CDATA[") {
                self.rest = after;
                self.until("]]>", "a CDATA section")?;
            } else if self.tag()? == Tag::Close(name) {
                return Ok(&start[..len]);
            } else {
                return Err(format!("a <{name}> is not closed"));
            }
        }
    }

    /// The next dict key, unescaped and raw; `None` at `</dict>`.
    fn key(&mut self) -> Parsed<Option<(String, &'a str)>> {
        match self.tag()? {
            Tag::Close("dict") => Ok(None),
            Tag::Open("key") => {
                let raw = self.text("key")?;
                Ok(Some((unescape(raw)?, raw)))
            }
            _ => Err("a dictionary holds something other than keys and values".to_string()),
        }
    }

    /// Skip the value that starts with `tag`.
    fn skip_value(&mut self, tag: Tag<'a>, depth: usize) -> Parsed<()> {
        if depth > MAX_DEPTH {
            return Err("it is nested too deeply".to_string());
        }
        match tag {
            Tag::Empty("dict" | "array" | "string" | "data" | "true" | "false") => Ok(()),
            Tag::Open("dict") => {
                while self.key()?.is_some() {
                    let tag = self.tag()?;
                    self.skip_value(tag, depth + 1)?;
                }
                Ok(())
            }
            Tag::Open("array") => loop {
                match self.tag()? {
                    Tag::Close("array") => return Ok(()),
                    tag => self.skip_value(tag, depth + 1)?,
                }
            },
            Tag::Open(
                name @ ("string" | "data" | "date" | "integer" | "real" | "true" | "false"),
            ) => {
                let raw = self.text(name)?;
                unescape(raw).map(|_| ())
            }
            _ => Err("a key has no valid value".to_string()),
        }
    }

    /// The variables of the `EnvironmentVariables` dict that comes next:
    /// distinct names, each with a string.
    fn variables(&mut self) -> Parsed<Vec<KeptVar>> {
        match self.tag()? {
            Tag::Empty("dict") => return Ok(Vec::new()),
            Tag::Open("dict") => {}
            _ => return Err("EnvironmentVariables is not a dictionary".to_string()),
        }
        let mut seen = BTreeSet::new();
        let mut vars = Vec::new();
        while let Some((name, key)) = self.key()? {
            let value = match self.tag()? {
                Tag::Empty("string") => "",
                Tag::Open("string") => self.text("string")?,
                _ => return Err(format!("the value of {} is not a string", shown(&name))),
            };
            unescape(value)?;
            if !seen.insert(name.clone()) {
                return Err(format!("the variable {} is there twice", shown(&name)));
            }
            vars.push(KeptVar {
                name,
                key: key.to_string(),
                value: value.to_string(),
            });
        }
        Ok(vars)
    }
}

/// A variable's name for a message, on one line.
pub(crate) fn shown(name: &str) -> String {
    name.escape_debug().to_string()
}

/// The text of `raw` XML character data: entities resolved, CDATA sections
/// unwrapped. An unknown entity, or any other markup, is an error.
/// Test: `super::tests::agent_env_tests::values_survive_byte_for_byte`,
/// `super::tests::agent_env_tests::an_owned_key_written_with_an_entity_is_still_owned`.
fn unescape(raw: &str) -> Parsed<String> {
    let mut out = String::new();
    let mut reader = Reader { rest: raw };
    while let Some(at) = reader.rest.find(['&', '<']) {
        out.push_str(&reader.rest[..at]);
        reader.rest = &reader.rest[at..];
        if let Some(after) = reader.rest.strip_prefix("<![CDATA[") {
            reader.rest = after;
            out.push_str(reader.until("]]>", "a CDATA section")?);
        } else {
            let Some(after) = reader.rest.strip_prefix('&') else {
                return Err("there is markup inside a key or a value".to_string());
            };
            reader.rest = after;
            let entity = reader.until(";", "an entity")?;
            out.push(entity_char(entity).ok_or_else(|| "an entity is not valid".to_string())?);
        }
    }
    out.push_str(reader.rest);
    Ok(out)
}

/// The most digits macOS reads in a character reference, decimal or hex
/// (`plutil -lint`): one more, even a leading zero, and it rejects the file.
const MAX_REFERENCE_DIGITS: usize = 8;

/// The character `&{entity};` stands for.
/// Test: `super::tests::agent_env_tests::a_file_that_cannot_be_carried_over_stops_the_install`,
/// `super::tests::agent_env_tests::a_reference_with_too_many_digits_stops_the_install`.
fn entity_char(entity: &str) -> Option<char> {
    match entity {
        "lt" => return Some('<'),
        "gt" => return Some('>'),
        "amp" => return Some('&'),
        "quot" => return Some('"'),
        "apos" => return Some('\''),
        _ => {}
    }
    let number = entity.strip_prefix('#')?;
    let (digits, radix) = match number.strip_prefix('x') {
        Some(hex) => (hex, 16),
        None => (number, 10),
    };
    // `from_str_radix` alone would accept a leading `+`.
    if digits.len() > MAX_REFERENCE_DIGITS || !digits.chars().all(|c| c.is_digit(radix)) {
        return None;
    }
    let code = u32::from_str_radix(digits, radix).ok()?;
    char::from_u32(code).filter(|c| is_xml_char(*c))
}
