//! `open`: the one document read call (#13630).
//!
//! Why: an agent read documents through several commands and limits (the
//! read hook, three agent prompts, the README), and nothing cached a summary
//! across reads. One call that picks the form keeps one limit in one place.
//!
//! What: [`Reader::open`] resolves the path (symlinks too) and refuses a
//! real path outside the given roots. It converts the document (locally, no
//! model) and estimates its tokens. At or under `[read] full_max_tokens`
//! the answer is the full text, with no model call and no warm server.
//! Above it: the cached summary and the outline with line ranges. With no
//! cached summary, `cached_only` (a chat turn) answers `not_ready` with the
//! outline and queues one background build (#13630: `reason` says whether
//! it queued, was already queued, failed to queue, or is backing off after a
//! failed build); otherwise the summary is built here, in this process,
//! with the keys this process reads itself, one build per cache key at a
//! time. A build that fails (backend down) gives the outline alone.
//! #13630: with the backend's API key unset, any read, chat or not,
//! answers `not_ready` with reason `no_api_key` and the outline; it makes
//! no model call and queues nothing. `reader_unavailable` is the form a
//! caller reports when it cannot reach this reader at all.
//!
//! Test: `tests/open.rs`.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::backend::BackendRegistry;
use crate::cache::{Cache, content_hash};
use crate::config::Config;
use crate::convert::{
    ConvertInput, Converter, Converters, convert_cached, detect_format, read_limited,
};
use crate::error::{Error, Result};
use crate::followup::{FollowUp, FollowUpOptions, follow_up};
use crate::pipeline::{Summarizer, outline_of, settings_fingerprint};
use crate::record::{ErrorInfo, FileRecord, OutlineEntry};
use crate::savings::BuildRow;
use crate::text::{LineIndex, Span};
use crate::tokens::estimate_tokens;

/// A queued build older than this is taken to have died, and is queued again.
const QUEUED_STALE: Duration = Duration::from_secs(15 * 60);

// #13630: at least 10 minutes, per the critic's resource-pileup finding.
/// After a failed build, how long no background build of the same document
/// version is started (#13630: a failing child was respawned on every read).
pub const BUILD_BACKOFF: Duration = Duration::from_secs(10 * 60);
// #13630: the critic's floor, checked at compile time.
const _: () = assert!(BUILD_BACKOFF.as_secs() >= 600);

/// Which answer a read gave.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Form {
    /// The whole text: `tokens_est` is at or under the limit.
    Full,
    /// The cached summary plus the outline.
    Summary,
    /// The outline alone: a build ran and failed (`reason` says why).
    Outline,
    // #13630: no_api_key moved here from Outline (Architect 13:45Z).
    /// No summary yet and none built in this call: the outline, plus
    /// `reason`. `cached_only` queues a build; a missing API key
    /// (`no_api_key`) queues nothing, chat read or not.
    NotReady,
    /// The caller could not reach the reader; set by callers, never by
    /// [`Reader::open`].
    ReaderUnavailable,
}

/// One read's answer. `path`, `title`, `hash` and `tokens_est` are on every
/// form; they are null only for [`Form::ReaderUnavailable`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReadResult {
    /// Which answer this is.
    pub form: Form,
    /// The real path read.
    pub path: String,
    /// The first outline title, else the file name.
    pub title: Option<String>,
    /// `sha256:<hex>` of the file's bytes.
    pub hash: Option<String>,
    /// Estimated model tokens of the converted text.
    pub tokens_est: Option<usize>,
    /// The limit the form was chosen by.
    pub full_max_tokens: usize,
    /// Line count of the converted text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lines: Option<usize>,
    /// Detected format.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format: Option<String>,
    /// [`Form::Full`]: the converted text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// [`Form::Summary`]: the summary.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    /// Every form but full: topics with line ranges.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outline: Option<Vec<OutlineEntry>>,
    /// [`Form::NotReady`]: whether this read queued the build; `reason`
    /// says why when it did not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build_queued: Option<bool>,
    /// [`Form::Outline`] and [`Form::ReaderUnavailable`]: why. #13630:
    /// [`Form::NotReady`] too, with kind `queued`, `already_queued`,
    /// `queue_failed` (message: the failure), `build_backoff` (message:
    /// the last build's failure) or `no_api_key` (the backend's key is
    /// unset, on any read: no model call, nothing queued).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<ErrorInfo>,
    /// Wall time of this read, in milliseconds.
    pub elapsed_ms: u64,
}

impl ReadResult {
    /// The answer a caller gives when the reader cannot be reached.
    ///
    /// Why: a caller (Search's `document_read`) must report a missing or
    /// broken reader as such, never as an empty document or a success.
    /// Test: `reader_unavailable_is_its_own_form`.
    pub fn reader_unavailable(path: &str, kind: &str, message: &str) -> Self {
        ReadResult {
            form: Form::ReaderUnavailable,
            path: path.to_string(),
            title: None,
            hash: None,
            tokens_est: None,
            full_max_tokens: 0,
            lines: None,
            format: None,
            text: None,
            summary: None,
            outline: None,
            build_queued: None,
            reason: Some(ErrorInfo {
                kind: kind.to_string(),
                message: message.to_string(),
                format: None,
            }),
            elapsed_ms: 0,
        }
    }
}

/// Per-read inputs.
#[derive(Debug, Clone, Default)]
pub struct OpenOptions {
    /// The real path must lie under one of these; empty means no check.
    pub roots: Vec<PathBuf>,
    /// A chat turn: never build a summary here; queue it instead.
    pub cached_only: bool,
}

/// The document reader.
///
/// Why: the summary backend is built only for a large document with no
/// cached summary, so a small read starts no model and no server.
/// Test: `tests/open.rs`.
#[derive(Clone)]
pub struct Reader {
    config: Config,
    backends: BackendRegistry,
    converters: Converters,
}

impl Reader {
    /// A reader. Errors: [`Error::Config`] for an invalid config.
    pub fn new(config: Config, backends: BackendRegistry, converters: Converters) -> Result<Self> {
        config.validate()?;
        Ok(Reader {
            config,
            backends,
            converters,
        })
    }

    /// Reads `path`; see the module docs. `queue_build` starts the
    /// background build of the real path for [`Form::NotReady`].
    ///
    /// Errors: [`Error::OutsideRoot`], and the read and conversion errors of
    /// [`Converters::load_text_cached`]. A summary that cannot be built is
    /// not an error: a failed build is [`Form::Outline`], a missing key
    /// [`Form::NotReady`] (#13630).
    pub fn open(
        &self,
        path: &Path,
        opts: &OpenOptions,
        queue_build: &dyn Fn(&Path) -> io::Result<()>,
    ) -> Result<ReadResult> {
        self.open_measured(path, opts, queue_build).map(|(r, _)| r)
    }

    /// [`Reader::open`], plus the model usage when this call built the
    /// summary, for the savings rows (#13629); `None` on a cache hit.
    ///
    /// Errors: those of [`Reader::open`].
    /// Test: `a_large_read_records_one_read_row_and_one_build_row`,
    /// `a_cache_hit_records_no_second_build_row`.
    pub fn open_measured(
        &self,
        path: &Path,
        opts: &OpenOptions,
        queue_build: &dyn Fn(&Path) -> io::Result<()>,
    ) -> Result<(ReadResult, Option<BuildRow>)> {
        let mut built_row = None;
        let start = Instant::now();
        let config = &self.config;
        // #13630: `follow_up` reads the same converted text, so the load is shared.
        let Loaded {
            real,
            cache,
            hash,
            format,
            converter,
            text,
        } = self.load(path, &opts.roots)?;
        let tokens = estimate_tokens(&text);
        let (_, outline) = outline_of(config, &text, &format);
        let title = outline
            .iter()
            .map(|e| e.title.trim())
            .find(|t| !t.is_empty())
            .map(str::to_string)
            .or_else(|| real.file_name().map(|n| n.to_string_lossy().into_owned()));
        let mut result = ReadResult {
            form: Form::Full,
            path: real.display().to_string(),
            title,
            hash: Some(hash.clone()),
            tokens_est: Some(tokens),
            full_max_tokens: config.read.full_max_tokens,
            lines: Some(LineIndex::new(&text).line_count()),
            format: Some(format),
            text: None,
            summary: None,
            outline: None,
            build_queued: None,
            reason: None,
            elapsed_ms: 0,
        };
        if tokens <= config.read.full_max_tokens {
            result.text = Some(text);
        } else {
            let key = Cache::key(&hash, converter.name(), &settings_fingerprint(config)?);
            let hit = cache
                .as_ref()
                .and_then(|c| c.get(&key))
                .filter(|h| !h.summary.trim().is_empty());
            if let Some(hit) = hit {
                result.form = Form::Summary;
                result.summary = Some(hit.summary);
                result.outline = Some(hit.outline);
            } else if let Some(var) = self.missing_key() {
                // #13630 (Architect 13:45Z): no key is not_ready for chat and
                // plain reads alike; no model call, nothing queued.
                result.form = Form::NotReady;
                result.outline = Some(outline);
                result.build_queued = Some(false);
                result.reason = Some(info(
                    "no_api_key",
                    format!("environment variable {var} is not set; no summary is built"),
                ));
            } else if opts.cached_only {
                result.form = Form::NotReady;
                result.outline = Some(outline);
                // #13630: the reason tells queued, already queued and a
                // failed queue apart; `build_queued` alone did not.
                let (queued, why) = queue(cache.as_ref(), &key, &real, queue_build);
                result.build_queued = Some(queued);
                result.reason = Some(why);
            } else {
                let built = self.build(&real);
                let failure = match built {
                    Ok(FileRecord::Ok(r)) => {
                        built_row = BuildRow::new(&r); // #13629
                        result.form = Form::Summary;
                        result.summary = Some(r.summary);
                        result.outline = Some(r.outline);
                        None
                    }
                    Ok(FileRecord::Error(r)) => Some(r.error),
                    Err(e) => Some(ErrorInfo::from(&e)),
                };
                if let Some(c) = &cache {
                    // #13630: a failed build starts the back-off before its
                    // queued marker goes, so no read respawns it at once.
                    match &failure {
                        Some(e) => c.mark_failed(&key, &format!("{}: {}", e.kind, e.message)),
                        None => c.clear_failed(&key),
                    }
                    c.clear_queued(&key);
                }
                if let Some(e) = failure {
                    result.form = Form::Outline;
                    result.outline = Some(outline);
                    result.reason = Some(e);
                }
            }
        }
        result.elapsed_ms = start.elapsed().as_millis() as u64;
        Ok((result, built_row))
    }

    /// The second evidence lookup for `question` in `path`, avoiding the
    /// `cited` lines; see [`crate::followup`].
    ///
    /// Why: when the passage a reader first cited lacks the answer, one more
    /// lookup chosen by a fixed rule, with its token cost counted for the
    /// savings rows (#13629), recovered three of the benchmark's four misses
    /// (#13630).
    /// What: the same root check and cached conversion as [`Reader::open`],
    /// then [`follow_up`]; no model call. `tokens_est` on the answer is the
    /// retry's cost.
    /// Errors: those of [`Reader::open`]'s load.
    /// Test: `reader_follow_up_counts_the_retry_tokens`.
    pub fn follow_up(
        &self,
        path: &Path,
        question: &str,
        cited: &[Span],
        roots: &[PathBuf],
        opts: FollowUpOptions,
    ) -> Result<FollowUp> {
        let loaded = self.load(path, roots)?;
        Ok(follow_up(&loaded.text, question, cited, opts))
    }

    /// Checks the roots, reads and converts `path` (conversion cached).
    fn load(&self, path: &Path, roots: &[PathBuf]) -> Result<Loaded> {
        let config = &self.config;
        let real = check_roots(path, roots)?;
        let cache = if config.cache.enabled {
            Some(Cache::open(&config.cache_dir()?)?)
        } else {
            None
        };
        let bytes = read_limited(&real, config.max_file_bytes)?;
        let hash = content_hash(&bytes);
        let format = detect_format(&real, &bytes);
        let converter = Arc::clone(self.converters.get(&format)?);
        let input = ConvertInput {
            path: &real,
            bytes: &bytes,
            format: &format,
        };
        let text = convert_cached(converter.as_ref(), &input, cache.as_ref())?;
        Ok(Loaded {
            real,
            cache,
            hash,
            format,
            converter,
            text,
        })
    }

    /// The `api_key_env` the summary backend names, when that variable is
    /// unset or blank in this process (and so in a child it spawns).
    ///
    /// Why: #13630, a chat read with no key spawned a child that could only
    /// fail, and a plain read made a model call that could only fail.
    /// Test: `chat_reads_with_no_key_spawn_no_child`,
    /// `a_plain_read_with_no_key_is_not_ready_with_no_model_call`.
    fn missing_key(&self) -> Option<String> {
        let name = &self.config.summary.backend;
        let var = self
            .config
            .backends
            .get(name)?
            .get("api_key_env")?
            .as_str()?
            .to_string();
        // #13630: the same test the openai backend applies at call time.
        let set = std::env::var(&var).is_ok_and(|k| !k.trim().is_empty());
        (!set).then_some(var)
    }

    /// Builds (or, after waiting on another builder, reads) the summary.
    fn build(&self, real: &Path) -> Result<FileRecord> {
        let summarizer =
            Summarizer::new(self.config.clone(), &self.backends, self.converters.clone())?;
        Ok(summarizer.summarize_file(real))
    }
}

/// A document read and converted for one call.
struct Loaded {
    real: PathBuf,
    cache: Option<Cache>,
    hash: String,
    format: String,
    converter: Arc<dyn Converter>,
    text: String,
}

/// Queues one background build of `key`: whether this call queued it, and
/// the not_ready reason.
///
/// Why: #13630, `build_queued: false` meant both "already queued" and "the
/// queue failed", so a caller could not tell a coming summary from none.
/// What: `build_backoff` while a failed build of `key` is younger than
/// [`BUILD_BACKOFF`]; else the marker, then the spawn. A marker or spawn
/// failure is `queue_failed` with its detail.
/// Test: `a_failed_spawn_is_queue_failed_with_its_detail`,
/// `a_failed_marker_is_queue_failed_with_its_detail`,
/// `a_failed_build_is_not_respawned_inside_the_back_off`.
fn queue(
    cache: Option<&Cache>,
    key: &str,
    real: &Path,
    queue_build: &dyn Fn(&Path) -> io::Result<()>,
) -> (bool, ErrorInfo) {
    // With no cache there is nowhere to keep a summary, so nothing to queue.
    let Some(cache) = cache else {
        return (false, info("queue_failed", "the cache is disabled".into()));
    };
    // #13630: a build that failed is not respawned until the back-off ends.
    if let Some(last) = cache.failed_recently(key, BUILD_BACKOFF) {
        let why = format!("the last build failed ({last}); no retry for {BUILD_BACKOFF:?}");
        return (false, info("build_backoff", why));
    }
    match cache.mark_queued(key, QUEUED_STALE) {
        Ok(true) => match queue_build(real) {
            Ok(()) => (true, info("queued", "one background build started".into())),
            Err(e) => {
                cache.clear_queued(key);
                let why = format!("background build not started: {e}");
                (false, info("queue_failed", why))
            }
        },
        Ok(false) => (
            false,
            info("already_queued", "a build is already queued".into()),
        ),
        Err(e) => (false, info("queue_failed", format!("queued marker: {e}"))),
    }
}

/// A `reason` with no format.
fn info(kind: &str, message: String) -> ErrorInfo {
    ErrorInfo {
        kind: kind.to_string(),
        message,
        format: None,
    }
}

/// The real path of `path`, refused when it lies outside every root.
///
/// Why: a caller scopes a read to its index; a `..` or a symlink must not
/// carry it out (#13630).
/// What: canonicalizes `path` and each root (symlinks resolved), then
/// compares path components. Empty `roots` checks nothing.
/// Test: `paths_outside_the_roots_are_refused_symlinks_included`.
pub fn check_roots(path: &Path, roots: &[PathBuf]) -> Result<PathBuf> {
    let real = path.canonicalize().map_err(|e| Error::io(path, e))?;
    if roots.is_empty() {
        return Ok(real);
    }
    let inside = roots
        .iter()
        .filter_map(|r| r.canonicalize().ok())
        .any(|r| real.starts_with(&r));
    if !inside {
        let roots = roots
            .iter()
            .map(|r| r.display().to_string())
            .collect::<Vec<_>>()
            .join(", ");
        return Err(Error::OutsideRoot { path: real, roots });
    }
    Ok(real)
}

/// Starts `<this executable> open FILE` detached, for [`Form::NotReady`].
///
/// Why: the build must outlive a chat turn's call and never block it.
/// What: the child gets the same `--config` and roots, no stdin and no
/// stdout; stderr is dropped too. Its own `open` clears the queued marker.
/// `--build-only` (#13629): no agent receives its answer, so it records the
/// build and no read.
pub fn spawn_background_build(
    config: Option<&Path>,
    roots: &[PathBuf],
    real: &Path,
) -> io::Result<()> {
    let exe = std::env::current_exe()?;
    let mut cmd = std::process::Command::new(exe);
    if let Some(c) = config {
        cmd.arg("--config").arg(c);
    }
    cmd.args(["open", "--build-only"]);
    for r in roots {
        cmd.arg("--root").arg(r);
    }
    cmd.arg(real)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map(drop)
}
