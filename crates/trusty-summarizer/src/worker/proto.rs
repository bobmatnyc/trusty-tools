//! The converter worker's wire format, shared by host and worker.
//!
//! Why: the host (this library) and the worker binary
//! (`trusty-summarizer-convert`) are separate processes; one definition keeps
//! them in step.
//!
//! What: newline-delimited JSON over the worker's stdin and stdout.
//!
//! 1. On start the worker writes one [`Hello`] line.
//! 2. The host writes a [`Request`] line, then exactly `len` raw bytes.
//! 3. The worker answers with one [`Response`] line carrying the same `id`.
//!
//! Steps 2 and 3 repeat until the host closes stdin; the worker then exits 0.
//! The worker writes nothing else to stdout; diagnostics go to stderr.
//! #13950: a worker may also exit, at any point, once its stdout has no
//! reader (`worker::watch`); no message changes.
//! Test: `wire_types_round_trip`
//!
//! # Versioning: the additive-field rule (#13965)
//!
//! [`PROTOCOL`] stays as it is while every change follows this rule; a change
//! that breaks it bumps [`PROTOCOL`] and the `+w` part of [`CONVERTER_NAME`].
//!
//! 1. A new [`Request`] field has a default that means the old behaviour,
//!    and is left off the wire at that default, so an old request line is
//!    unchanged.
//! 2. A worker lists each output it serves in [`Hello`]'s `outputs`;
//!    plain is always implied. A host ignores an entry it does not know, so
//!    a later worker's new output does not break an older host. A host
//!    refuses, at the hello and before any document is
//!    sent, a worker that does not list the output it asks for. A worker
//!    from trusty-summarizer 0.2.2 or earlier sends no `outputs` and serves
//!    plain text only.
//! 3. A non-default request is answered with its own [`Response`] status
//!    (`markdown`), which an older worker cannot send; a host fails a file
//!    answered with another status.
//! 4. A change to what an existing request gets back, or to an existing
//!    field's meaning, breaks the rule.
//!
//! Protocol 2 (#14378) is such a change under rule 4: a request for HTML
//! nested past the converter's limit was answered with the text that was
//! left, and is now answered with an error of kind `depth_limit`. The new
//! number makes a host refuse a worker that still cuts such a page, and the
//! new name keeps text cut and cached earlier from being served.
//!
//! Why #13965 was not a bump: a 0.2.2 worker ignores an unknown request field (its
//! `Request` does not deny unknown fields) and would answer a Markdown
//! request with plain text, so rules 2 and 3 are what keep that from
//! passing as Markdown. A bump would refuse a 0.2.2 worker for plain text
//! too, and rename every cached conversion, though plain output did not
//! change. Test: `protocol_1_hosts_and_workers_are_other_builds`,
//! `tests/worker_protocol.rs`.

use serde::{Deserialize, Serialize};

/// The protocol version; part of [`CONVERTER_NAME`].
pub const PROTOCOL: u32 = 2; // #14378: rule 4, see "Versioning".

/// The Xberg release this build links in its worker: `1.3.10`
/// (`workers/summarizer-convert`, MSRV 1.94). The `xberg14` feature names a
/// former Xberg 1.4 build this repository does not carry. See the README,
/// "Build".
#[cfg(not(feature = "xberg14"))]
pub const XBERG_VERSION: &str = "1.3.10";
/// The Xberg release this build links in its worker. See the README, "Build".
#[cfg(feature = "xberg14")]
pub const XBERG_VERSION: &str = "1.4.0";

/// A reader's name for this build, used in messages: `Xberg 1.3.10 build` or
/// `Xberg 1.4 build`.
#[cfg(not(feature = "xberg14"))]
pub const BUILD_NAME: &str = "Xberg 1.3.10 build";
/// A reader's name for this build, used in messages.
#[cfg(feature = "xberg14")]
pub const BUILD_NAME: &str = "Xberg 1.4 build";

/// The converter name the host records and puts in cache keys. It names the
/// Xberg version and the protocol, so a worker whose output can change gets
/// a new name, and text cached by one build is never served by the other.
/// The worker reports it in [`Hello`]; the host refuses a worker that
/// reports another name.
#[cfg(not(feature = "xberg14"))]
pub const CONVERTER_NAME: &str = "xberg-1.3.10+w2";
/// The converter name; see the other build's doc above.
#[cfg(feature = "xberg14")]
pub const CONVERTER_NAME: &str = "xberg-1.4.0+w2";

/// The name the host records for converted text: the worker's
/// [`CONVERTER_NAME`] plus the version of the host's clean-up of that text
/// (`t2`: DOCX `(style_name: …)` labels removed). A new clean-up gets a new
/// name, so text cached by an older host is not reused.
#[cfg(not(feature = "xberg14"))]
pub const HOST_CONVERTER_NAME: &str = "xberg-1.3.10+w2+t2";
/// The host's converter name; see the other build's doc above.
#[cfg(feature = "xberg14")]
pub const HOST_CONVERTER_NAME: &str = "xberg-1.4.0+w2+t2";

/// #13950: the host's name for Markdown output ([`OutputKind::Markdown`]),
/// so Markdown never shares a cache key with plain text. `md<n>` is the version
/// of the Markdown output alone: a change to it takes a new number here and
/// leaves [`CONVERTER_NAME`], and so cached plain text, as it was.
/// #14355: `md2`, HTML keeps the page's content.
#[cfg(not(feature = "xberg14"))]
pub const HOST_MARKDOWN_CONVERTER_NAME: &str = "xberg-1.3.10+w2+t2+md2";
/// The host's Markdown converter name; see the other build's doc above.
#[cfg(feature = "xberg14")]
pub const HOST_MARKDOWN_CONVERTER_NAME: &str = "xberg-1.4.0+w2+t2+md2";

/// Names the build a worker's converter name comes from, for the refusal
/// message: `Xberg 1.3.10 build`, `Xberg 1.4 build`, or `unknown build`.
///
/// Test: `builds_are_named_from_converter_names`
pub fn build_of(converter: &str) -> &'static str {
    match converter.split('+').next() {
        Some("xberg-1.3.10") => "Xberg 1.3.10 build",
        Some("xberg-1.4.0") => "Xberg 1.4 build",
        _ => "unknown build",
    }
}

/// The worker binary's file name (without a platform suffix).
pub const WORKER_BIN: &str = "trusty-summarizer-convert";

/// #14378: the [`Response::Error`] kind for HTML nested deeper than the
/// converter reads; the host makes it [`crate::Error::DepthLimit`].
pub const DEPTH_LIMIT: &str = "depth_limit";

/// The worker's first line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hello {
    /// Always [`WORKER_BIN`].
    pub hello: String,
    /// The worker's [`CONVERTER_NAME`].
    pub converter: String,
    /// The worker's [`PROTOCOL`].
    pub protocol: u32,
    /// #13965: the outputs the worker serves. Absent (a worker from
    /// trusty-summarizer 0.2.2 or earlier) means plain only. See the module
    /// doc, "Versioning". Entries this build does not know are dropped
    /// when the hello is read, so a later worker still says hello here.
    #[serde(default, deserialize_with = "known_outputs")]
    pub outputs: Vec<OutputKind>,
}

/// Reads `outputs`, keeping the [`OutputKind`]s this build knows and
/// dropping the rest (#13965, rule 2).
///
/// Test: `unknown_outputs_in_a_hello_are_ignored`
fn known_outputs<'de, D>(de: D) -> std::result::Result<Vec<OutputKind>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    use serde::de::IntoDeserializer;
    let names = Vec::<String>::deserialize(de)?;
    Ok(names
        .iter()
        .filter_map(|name| {
            let de: serde::de::value::StrDeserializer<'_, serde::de::value::Error> =
                name.as_str().into_deserializer();
            OutputKind::deserialize(de).ok()
        })
        .collect())
}

impl Hello {
    /// The hello this build of the protocol expects.
    pub fn current() -> Self {
        Hello {
            hello: WORKER_BIN.into(),
            converter: CONVERTER_NAME.into(),
            protocol: PROTOCOL,
            outputs: vec![OutputKind::Plain, OutputKind::Markdown],
        }
    }

    /// Whether this hello is from a worker of this build and protocol:
    /// binary, converter name and protocol match [`Hello::current`].
    /// `outputs` is not compared; see [`Hello::serves`].
    pub fn same_build(&self) -> bool {
        let current = Hello::current();
        self.hello == current.hello
            && self.converter == current.converter
            && self.protocol == current.protocol
    }

    /// Whether the worker serves `output`. Every worker serves plain text.
    ///
    /// Test: `hello_outputs_name_what_a_worker_serves`
    pub fn serves(&self, output: OutputKind) -> bool {
        output.is_plain() || self.outputs.contains(&output)
    }
}

/// Which text a [`Request`] asks the worker for.
///
/// Why (#13950): `trusty-markdown` needs Xberg's Markdown renderer; the
/// summarizer keeps plain text, so Markdown is opt-in per request.
/// What: `Plain` (the default) is Xberg's plain output, plus the PDF table
/// blocks; `Markdown` is Xberg's `OutputFormat::Markdown`. A plain request
/// serializes with no `output` key, so the summarizer's request lines are
/// byte-identical to the ones before this field existed.
/// Test: `plain_request_line_is_unchanged`, `markdown_request_round_trips`
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutputKind {
    /// Plain text; the summarizer's output.
    #[default]
    Plain,
    /// Markdown.
    Markdown,
}

impl OutputKind {
    /// Whether this is [`OutputKind::Plain`]; drops the field from a plain request.
    pub fn is_plain(&self) -> bool {
        *self == OutputKind::Plain
    }
}

/// One conversion request header; `len` raw bytes follow it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Request {
    /// Echoed in the response.
    pub id: u64,
    /// The detected format name, e.g. `pdf`.
    pub format: String,
    /// Byte count of the document that follows.
    pub len: u64,
    /// #13950: the text wanted; absent on the wire when plain.
    #[serde(default, skip_serializing_if = "OutputKind::is_plain")]
    pub output: OutputKind,
}

/// The answer to one [`Request`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum Response {
    /// The document's text.
    Ok {
        /// The request's id.
        id: u64,
        /// Extracted plain text; may be empty.
        text: String,
    },
    /// #13950: the document as Markdown, the answer to an
    /// [`OutputKind::Markdown`] request. Its own status, so a worker that
    /// predates Markdown (and answers `ok` with plain text) is detected.
    Markdown {
        /// The request's id.
        id: u64,
        /// The Markdown; may be empty.
        text: String,
    },
    /// The worker could not convert the document.
    Error {
        /// The request's id.
        id: u64,
        /// A short code, e.g. `unsupported_format` or `parse`.
        kind: String,
        /// What went wrong.
        message: String,
    },
}

impl Response {
    /// The request id this answers.
    pub fn id(&self) -> u64 {
        match self {
            Response::Ok { id, .. }
            | Response::Markdown { id, .. }
            | Response::Error { id, .. } => *id,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wire_types_round_trip() {
        let ok = Response::Ok {
            id: 7,
            text: "a\nb".into(),
        };
        let line = serde_json::to_string(&ok).unwrap();
        assert!(!line.contains('\n'), "a response is one line: {line}");
        assert!(line.contains(r#""status":"ok""#));
        assert_eq!(serde_json::from_str::<Response>(&line).unwrap(), ok);
        let hello = serde_json::to_string(&Hello::current()).unwrap();
        assert_eq!(
            serde_json::from_str::<Hello>(&hello).unwrap(),
            Hello::current()
        );
    }

    #[test]
    fn builds_are_named_from_converter_names() {
        assert_eq!(build_of(CONVERTER_NAME), BUILD_NAME);
        assert_eq!(build_of(HOST_CONVERTER_NAME), BUILD_NAME);
        assert!(CONVERTER_NAME.contains(XBERG_VERSION));
        assert_eq!(build_of("xberg-1.3.10+w2"), "Xberg 1.3.10 build");
        assert_eq!(build_of("xberg-1.4.0+w2"), "Xberg 1.4 build");
        assert_eq!(build_of("other"), "unknown build");
    }

    // #13950: the summarizer's plain request line is the pre-#13950 line.
    #[test]
    fn plain_request_line_is_unchanged() {
        let req = Request {
            id: 3,
            format: "pdf".into(),
            len: 10,
            output: OutputKind::Plain,
        };
        assert_eq!(
            serde_json::to_string(&req).unwrap(),
            r#"{"id":3,"format":"pdf","len":10}"#
        );
        let old: Request = serde_json::from_str(r#"{"id":3,"format":"pdf","len":10}"#).unwrap();
        assert_eq!(old, req);
    }

    #[test]
    fn markdown_request_round_trips() {
        let req = Request {
            id: 4,
            format: "docx".into(),
            len: 1,
            output: OutputKind::Markdown,
        };
        let line = serde_json::to_string(&req).unwrap();
        assert!(line.contains(r#""output":"markdown""#), "{line}");
        assert_eq!(serde_json::from_str::<Request>(&line).unwrap(), req);
        let md = Response::Markdown {
            id: 4,
            text: "# T".into(),
        };
        let line = serde_json::to_string(&md).unwrap();
        assert!(line.contains(r#""status":"markdown""#), "{line}");
        assert_eq!(serde_json::from_str::<Response>(&line).unwrap(), md);
        assert_eq!(md.id(), 4);
    }

    /// The v0.2.2 wire types, copied from tag `trusty-summarizer-v0.2.2`
    /// (`crates/trusty-summarizer/src/worker/proto.rs`) with their serde
    /// attributes, so this module reads lines as a 0.2.2 host and worker do.
    mod v022 {
        use serde::{Deserialize, Serialize};

        #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
        pub struct Hello {
            pub hello: String,
            pub converter: String,
            pub protocol: u32,
        }

        #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
        pub struct Request {
            pub id: u64,
            pub format: String,
            pub len: u64,
        }
    }

    // #14378: a 0.2.2 host and a 0.2.2 worker each see this build as another
    // one, so neither gets the other's idea of a deeply nested page. #13965:
    // a 0.2.2 worker ignores `output`, so only the hello can refuse it.
    #[test]
    fn protocol_1_hosts_and_workers_are_other_builds() {
        let line = serde_json::to_string(&Hello::current()).unwrap();
        let seen: v022::Hello = serde_json::from_str(&line).unwrap();
        let old = v022::Hello {
            hello: WORKER_BIN.into(),
            converter: "xberg-1.3.10+w1".into(),
            protocol: 1,
        };
        assert_ne!(seen.converter, old.converter);
        assert_ne!(seen.protocol, old.protocol);
        let parsed: Hello = serde_json::from_str(&serde_json::to_string(&old).unwrap()).unwrap();
        assert!(!parsed.same_build(), "{parsed:?}");
        let md = Request {
            id: 1,
            format: "html".into(),
            len: 2,
            output: OutputKind::Markdown,
        };
        let line = serde_json::to_string(&md).unwrap();
        let seen: v022::Request = serde_json::from_str(&line).unwrap();
        assert_eq!((seen.id, seen.len), (1, 2), "{line}");
    }

    /// The `+w` part of every name is the protocol, in both builds.
    #[test]
    fn converter_names_carry_the_protocol() {
        let w = format!("+w{PROTOCOL}");
        assert!(CONVERTER_NAME.ends_with(&w), "{CONVERTER_NAME}");
        for name in [HOST_CONVERTER_NAME, HOST_MARKDOWN_CONVERTER_NAME] {
            assert!(name.starts_with(CONVERTER_NAME), "{name}");
        }
    }

    #[test]
    fn hello_outputs_name_what_a_worker_serves() {
        let current = Hello::current();
        assert!(current.serves(OutputKind::Plain) && current.serves(OutputKind::Markdown));
        let old = Hello {
            outputs: Vec::new(),
            ..Hello::current()
        };
        assert!(old.serves(OutputKind::Plain));
        assert!(!old.serves(OutputKind::Markdown));
        let line = serde_json::to_string(&current).unwrap();
        assert!(line.contains(r#""outputs":["plain","markdown"]"#), "{line}");
    }

    // #13965 critic HIGH: a later worker's new output must not fail the
    // hello; requests stay strict.
    #[test]
    fn unknown_outputs_in_a_hello_are_ignored() {
        let line = r#"{"hello":"trusty-summarizer-convert","converter":"xberg-1.3.10+w2","protocol":2,"outputs":["plain","markdown","future"]}"#;
        let h: Hello = serde_json::from_str(line).unwrap();
        assert!(h.same_build(), "{h:?}");
        assert!(h.serves(OutputKind::Plain));
        assert!(h.serves(OutputKind::Markdown));
        assert_eq!(h.outputs, vec![OutputKind::Plain, OutputKind::Markdown]);
        let only_future = r#"{"hello":"trusty-summarizer-convert","converter":"xberg-1.3.10+w2","protocol":2,"outputs":["future"]}"#;
        let h: Hello = serde_json::from_str(only_future).unwrap();
        assert!(h.serves(OutputKind::Plain) && !h.serves(OutputKind::Markdown));
        let req = r#"{"id":1,"format":"html","len":2,"output":"future"}"#;
        assert!(
            serde_json::from_str::<Request>(req).is_err(),
            "requests stay strict"
        );
    }
}
