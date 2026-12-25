# Changelog

All notable changes are documented in this file.

Format follows [Keep a Changelog](https://keepachangelog.com/en/1.0.0/).

---

## [0.71.5] — 2026-12-25

### Fixed

- Claude cost estimates use the published price of each model version instead of one old price per family. `inference::pricing` returns `None` for a Claude version that is not listed, and for Haiku 5.5, whose price depends on the prompt size of each request. New: `inference::pricing_for_prompt` prices one request of known prompt size, and `inference::cache_write_1h_rate` gives the 1-hour cache-write price (refs [#13818](https://github.com/bobmatnyc/trusty-tools/issues/13818))

### Changed

- `.env.local`, in a project and in `$HOME`, no longer sets a fixed list of variables: those that configure other programs (`GIT_*`, `LD_*`, `DYLD_*`, `PATH`, `HOME`, `SHELL`, `EDITOR`, `PAGER`, and `GH_FORCE_TTY`, the terminal setting of gh), and those that name a program, a library or the folder our tools read such a choice from (`*_BIN`, `*_CMD`, `*_PYTHON`, `CARGO_*`, `PYTHON*`, `UV_*`, `TRUSTY_DATA_DIR`, `TRUSTY_MPM_ROOT`, `CLAUDE_CONFIG_DIR`, `AWS_CONFIG_FILE`, `GH_CONFIG_DIR`, `GH_PATH`, `CLOUDSDK_CONFIG` and `CLOUDSDK_PYTHON_ARGS` among them); `is_child_setting` in `credentials/dotenv.rs` holds the whole list
- keys, tokens, model names, proxies and every other setting load as before, `GH_TOKEN`, `GH_HOST` and `GH_REPO` included; a skipped variable now belongs in the shell or the service definition
- a skipped name is logged as a warning, without its value, when the program has started its log before it reads the file; a program that reads the file earlier skips the name without a message
- git calls ignore a bare repository that is found only by its directory

## [0.71.3] — 2026-12-22

### Added

- `TRUSTY_EVENTS_SOCKET` (constant `control_bus::TRUSTY_EVENTS_SOCKET_ENV`) names the event bus socket: when set, `events_socket_path()` and `events_dial_socket_path()` return that absolute path unchanged and create nothing, so a process with its own data directory still reaches the real bus. A bad value (empty or blank, surrounding whitespace, relative, ending in `/`, an existing directory, not valid Unicode) is an error naming the variable, never a fall-back to the default path. Unset, both helpers behave as before (Refs [#12453](https://github.com/bobmatnyc/trusty-tools/issues/12453))
- `index_id::main_checkout_of_worktree` maps a linked worktree's `.git` file to its main checkout without the `palace-resolve` feature. It moved from `palace_resolve`, whose `find_project_root` now calls it; that function's behaviour is unchanged (#12771).
- `presence_local` module (feature `presence-local`, off by default): the local presence check moved from trusty-mpm — the `Authenticator` trait, `PresenceOutcome`, `LocalAuthenticator` (Touch ID or the login password through macOS LocalAuthentication, refused over SSH, 120-second prompt timeout) and `headless_reason`. `objc2` and `block2` are optional macOS-only dependencies of the feature; off macOS the authenticator answers `Unavailable` as before (Refs [#12975](https://github.com/bobmatnyc/trusty-tools/issues/12975))

### Fixed

- The embedder sidecar's startup probe is no longer cut off by the per-call IPC timeout (`TRUSTY_EMBEDDERD_CALL_TIMEOUT_SECS`). The probe is the client's first request and now waits for the whole startup-probe budget when that budget is longer, so a cold python import that answers after 120 s but inside a 240 s budget starts instead of failing with "embed call timed out". Every later embed call keeps the configured call timeout, and a sidecar that never answers still fails at the probe budget and is killed (Refs [#12582](https://github.com/bobmatnyc/trusty-tools/issues/12582))
- `RepoIdentity::derive`, the origin-remote read and `resolve_operator_identity` (and so `ProjectIdentity::derive` / `index_id_for_root`) bound each git probe at 5 s (`git::PROBE_TIMEOUT`) through the new `git::output_bounded`, which kills and reaps a stalled child; a stalled probe yields no identity and a warning instead of a hang ([#13137](https://github.com/bobmatnyc/trusty-tools/issues/13137))
- The `daemon_addr` unit tests each get an exclusively created temp directory. The old directory name was the process id plus a wall-clock timestamp, which ticks in microseconds on macOS, so two parallel tests could share one `http_addr` file and `check_already_running_returns_none_when_address_dead` failed intermittently. Test-only change; no shipped behaviour changes (Refs [#13342](https://github.com/bobmatnyc/trusty-tools/issues/13342))
- `launchd_labels` now registers `com.trusty.perf-monitoring` (constant `PERF_MONITORING`, a `SERVICES` row with member `perf-monitoring`), the label of the perf-monitoring timer that `scripts/perf_timer_install.sh` installs. The workspace label scan accepted no unregistered label, so it failed on that script, its self-test and `scripts/launchd/com.trusty.perf-monitoring.plist` (Refs [#13411](https://github.com/bobmatnyc/trusty-tools/issues/13411))
- The embedder supervisor now treats an unrequested sidecar exit with status 0 as a crash: it restarts the sidecar under the same back-off and `max_restarts` budget, and once that budget is spent it sets `terminated` and `has_given_up` as it does after crashes. Before, a clean exit ended supervision with neither signal set, so trusty-search never fell back to ort and embedding stayed broken until a restart. Explicit shutdown, idle-shutdown and recycle are unchanged (#13576).

### Security

- tokio moves to 1.53.4 for RUSTSEC-2026-0386 (I/O safety in `AsyncFd::new`). The Linux lifecycle `PinnedProcess` now registers its pidfd with `AsyncFd::register_with_interest`, which replaces the deprecated `AsyncFd::with_interest`; a registration failure still returns the same `register pidfd of <pid>` error and closes the pidfd (Refs [#13443](https://github.com/bobmatnyc/trusty-tools/issues/13443))

## [0.71.2] — 2026-12-07

### Fixed

- tm and trusty-code now register one trusty-search index per root in every case (#12813). `search_index::ensure_project_indexed*` registers a git worktree BM25+KG-only for every caller (new `index_skips_vector`), so the vector setting no longer depends on which tool registers the worktree first.
- When the basename id names another tree, a failed `search.indexes.list` during the collision recovery now registers nothing instead of minting a second id. An index tm already registered for the root under its registry id is adopted, as before.
- New `search_index::SEARCH_INDEX_ENV` (`TRUSTY_INDEX`), the variable both tools export into the MCP servers they spawn.

## [0.71.1] — 2026-12-06

### Added

- `log_drain::upload_prepared` uploads caller-built bodies with the same manifest skip and put as `run_once`, under a key the caller names, and calls a hook after each confirmed put; a hook error keeps the file out of the manifest so the next pass retries it. `log_drain::load_local_manifest` and `log_drain::save_local_manifest` keep that manifest in a local file and never read the bucket, so a `s3:PutObject`-only uploader works. Also adds `log_drain::gzip_body`, a `log_drain::Bytes` re-export, and the `launchd_labels::ARCHIVE` label (#12739).
- `credentials::shape_redact::{redact, Redacted}`: the credential-shape detectors from trusty-delegation-guard, moved unchanged; the `credentials` feature now enables `regex` (#12739).

### Fixed

- The `chat` Bedrock client (`BedrockProvider`, `bedrock` feature) now bounds each `ConverseStream` attempt at 240 s, with the same policy and code path as the `inference` Bedrock adapter. A stalled stream is retried with a fresh signature, up to the SDK's default 3 attempts, and then fails with an error that says `ConverseStream timed out` instead of an expired-signature error (#12677).

### Documentation

- The docs.rs build no longer fails on intra-doc links to feature-gated items (`update`, `mpm_rpc`, `search_index`, `uds`, the `crate-config` workspace-layout resolvers, `init_tracing_with_buffer_and_capture`). These links now name the item and its feature as plain code, so the default-feature docs.rs build resolves every link (#11455).

## [0.71.0] — 2026-12-05

### Breaking

- `inference::ChatMessage`, `inference::AssistantMessage` and `inference::StreamCompletion` gain a public `reasoning: Vec<ReasoningBlock>` field, and `inference::ReasoningBlock` is new. A struct literal of any of the three must now set it (`Vec::new()` for none). `ChatMessage` never serialises it; `AssistantMessage` serialises it only when non-empty (#12453).
- `AssistantMessage.reasoning` uses the serde key `trusty_reasoning`, so a provider's own `message.reasoning` (OpenRouter sends a string or `null`) is ignored on parse, as before (#12453).

### Added

- `Embedder::identity()` reports the model, dimension and precision an embedder produces (default `None`); `FastEmbedder` reports its loaded model. `EmbedderIdentity`, `fastembed_identity` and `configured_fastembed_identity` are exported from `trusty_common::embedder` (#12271).
- `bin_resolve::installed_binaries("trusty-architect")` lists `trusty-architect-commit-hooks` and `trusty-architect-build-pipeline`, so all 29 `src/bin` targets are placed and kept from a release archive (#12282, #12284)
- The binary resolver lists `trusty-architect-instructions`, the port of `instructions.py`, so all 28 `src/bin` targets of `trusty-architect` are placed and signed (#12283).
- `trusty-architect-secondary-guard` joins the `trusty-architect` binaries the installer resolves, now 28 (#12286).
- `trusty-architect-project-lifecycle` joins the `trusty-architect` binaries the installer resolves, now 28 (#12287).
- `trusty-architect-session` joins the `trusty-architect` binaries the installer resolves, now 33 (#12289).
- `trusty-architect-hooks` joins the `trusty-architect` binary list, now 35 binaries (#12291).
- `trusty-architect-tasks` joins the `trusty-architect` binary list, now 35 binaries (#12292).
- `trusty-architect-il-jobs` joins the `trusty-architect` binary list, now 34 binaries (#12294).
- `trusty-architect-mcp` joins the `trusty-architect` binary list, now 37 binaries (#12300).
- `lookup_crates_io` and `LookupError` in `trusty_common::update` answer `Err` when the crates.io lookup fails, so a caller can tell a failed lookup from "no newer version"; `check_crates_io` now logs the failure at `info` before mapping it to `None` (#12480).
- `BedrockAdapter::chat_with_fields` and `chat_stream_with_fields` send a JSON object as Converse `additionalModelRequestFields` (for example an `anthropic_beta` list); a non-object is refused before any AWS call. `chat` and `chat_stream` are unchanged (#12518).

- `inference::bedrock::{MIN_CACHEABLE_TOKENS, estimate_tokens, estimate_tools_tokens}` expose the cache-point size floor and its estimates, so a caller can tell a marker it forces will not be sent; the floor is unchanged (#12518).

### Fixed

- The embed batch in flight when the embedder supervisor kills its sidecar over the hard footprint limit is no longer dropped. The batch waits for the replacement sidecar and is sent to it once, so the embed pass continues and trusty-search no longer marks the semantic stage `Failed`. If no replacement comes (the supervisor gives up, or none answers within the respawn probe timeout plus 10 s), or the replacement fails the batch, the call still fails, and the error names the requeue and the kill's original cause (#12349).
- `EmbedderSupervisor` records a hard footprint kill as the last recycle: `RecycleSnapshot` (`/health` `embedder_recycle`) now reports `last_trigger: "hard_footprint"`, the killed pid, the respawned pid and the time, where it used to keep naming an older recycle. The new `last_footprint_mb` field carries the footprint (MB) the last trigger fired on, `None` when it was not read (#12387). A struct literal of `RecycleSnapshot` outside this crate must add the field.
- The Bedrock adapter keeps a reply's `reasoningContent` blocks (reasoning text with its signature, and encrypted `redactedContent`) from both `chat` and `chat_stream`, and sends them back unchanged, ahead of the turn's text and tool use, when that assistant turn is replayed. Before, they were dropped on parse (#12453).
- Bedrock `Converse` and `ConverseStream` request bodies are now byte-identical for identical requests: every JSON object key is sorted before signing, so tool schemas, replayed tool-use inputs and `additionalModelRequestFields` no longer change key order between calls and the prompt cache can hit (#12661).
- A stalled Bedrock `ConverseStream` attempt now ends after 240 s, inside the 300 s SigV4 validity window. The SDK retries it with a fresh signature, up to its default 3 attempts, so a stalled call fails after about 12 minutes with one `BedrockError::Timeout`. That timeout is not retryable for callers, so an agent loop does not stack its own retries on the SDK's. The bound ends when the response headers arrive, so an open stream is not cut off. Unary `Converse` keeps no attempt bound (#12677).

### Changed

- `bin_resolve::installed_binaries("trusty-summarizer")` now lists
  `trusty-summarizer` and `trusty-summarizer-convert`, the two binaries the
  release archive carries (Refs #12470).

## [0.70.12] — 2026-11-30

### Added

- `search_rpc::METHOD_PROJECT_HEALTH`, the `ProjectHealthCounts` reply type and the `project_health_at` client for trusty-search's new `search.project.health` counts (#10535). A reply without all five counts is an error, never zero counts.
- `RpcRouter::mark_cancel_on_hangup` marks a cancel-safe method that has side
  effects; the socket server drops its handler when the client hangs up, as it
  does for a `mark_read_only` method. `ClientGone` now reads "client hung up;
  cancelled method <name>" for either marker (Refs #12019).
- `bin_resolve::installed_binaries("trusty-architect")` lists all 22 `trusty-architect-*` binaries, scheduler first, so the cargo ownership guard and the installer's tarball allowlist cover every binary a trusty-architect install places (Refs [#12265](https://github.com/bobmatnyc/trusty-tools/issues/12265))
- `bin_resolve::installed_binaries("trusty-architect")` lists `trusty-architect-share-requests`, so all 27 `src/bin` targets are placed and kept from a release archive (#12279)
- `bin_resolve::installed_binaries("trusty-architect")` lists `trusty-architect-rc`, so all 26 `src/bin` targets are placed and kept from a release archive (#12281)

### Fixed

- trusty-common tests that mutate process environment variables now serialise on `ENV_LOCK`, removing a test-only race that made them fail intermittently (#12082)
- `linux_lifecycle`'s `/proc` scan no longer fails `start`, `stop` or `restart` with `InstanceUnreadable` when a matching process exits mid-scan: the kernel makes an exiting process's `environ` root-owned, and a denied `environ` read whose process has released its address space now counts as not running. An undumpable live process still fails closed (#12238)
- `bin_resolve::installed_binaries("trusty-architect")` now lists `trusty-architect-inbox`, so all 26 `src/bin` targets are placed, signed and kept from a release archive (Refs [#12288](https://github.com/bobmatnyc/trusty-tools/issues/12288))
- `bin_resolve::installed_binaries("trusty-architect")` now lists `trusty-architect-cli-profile` and `trusty-architect-dream-catchup`, so all 24 `src/bin` targets are placed, signed and kept from a release archive (Refs [#12333](https://github.com/bobmatnyc/trusty-tools/issues/12333))

### Changed

- Bedrock `chat_stream` errors now arrive as `InferenceError::Bedrock`, and callers that match `InferenceError::Provider` must change. A `chat_stream` that fails after the stream opened now returns `InferenceError::Bedrock(BedrockError)`, not `InferenceError::Provider(String)`, so a caller can tell a throttle (`Api` with the AWS error code), a timeout, a transport fault, a missing credential and an unreadable frame apart (#11228). The display text and the `is_retryable`/`is_alarm` results are unchanged. An identity-resolution timeout still surfaces as `Transport`.

## [0.70.11] — 2026-11-28

### Fixed

- `bin_resolve::installed_binaries("trusty-browser")` names both binaries the crate installs, `trusty-browser` and `trusty-browser-mcp` (Refs #11587).
- A daemon started through `daemon_guard::spawn_detached`, `spawn_current_exe` or their `_forwarding_parent_link` forms now starts with its cwd set to `$HOME` (or `/` when `HOME` is unset or missing), not the spawning CLI's cwd. A `trusty-memory serve --foreground` auto-started by a stdio bridge inside an agent worktree held that worktree as its cwd after the agent finished, so `tm pr cleanup` refused to reclaim it (#11904). Consequence: such a daemon's dotenv lookup, which walks up from cwd, no longer finds a project-level dotenv file; the dotenv file in `$HOME`, the secure store and the process environment still apply. Per-request caller cwd sent by the stdio bridge is unchanged.

## [0.70.10] — 2026-11-27

### Breaking

- trusty-common 0.70.9 ships a public-API break under the internal numbering
  policy (docs/reference/semver-gate.md); recorded in `scripts/semver-accepted-breaks/trusty-common-0.70.9.txt` (Refs #8699).

### Changed

- `content::default_cache_dir` and the catch-up watermark state (`load_catchup_state`, `save_catchup_state` and their `_in` forms with no state root) now resolve `.trusty-mpm` under the configured config dir (`TRUSTY_MPM_CONFIG_DIR`, then `install.toml`, then `$HOME`). With no env var and no install file the paths are unchanged: `~/.trusty-mpm/content` and `~/.trusty-mpm/projects/<palace-id>/catchup-state.json`. A broken `install.toml` makes `default_cache_dir` return `None` and the watermark save fail before creating any directory; the watermark load reads it as no watermark (#11821).

## [0.70.9] — 2026-11-27

### Breaking

- `InferenceError` gains a `Bedrock(BedrockError)` variant: a failed Bedrock `Converse`/`ConverseStream` send now arrives as this variant instead of `Provider(String)`. Its display text and its `is_retryable`/`is_alarm` answers are unchanged; an exhaustive `match` on `InferenceError` needs one more arm (#10892).

### Added

- `inference::BedrockError`: the typed cause of a failed Bedrock send — `Api { status, code, message }`, `Transport`, `MissingCredential`, `Timeout`, `Other`. A missing AWS credential is `MissingCredential` whichever SDK phase reports it (#10892).
- `inference::bedrock::arn`: the Bedrock model-ARN parser (`parse`, `BedrockArn`, `ArnKind`, `is_unpriced`) and `mask_account_ids`, moved unchanged from trusty-review so every Bedrock consumer shares them (#10892).
- `install_paths` module: `InstallPaths::resolve()` returns the absolute projects root, config dir (holding `.trusty-tools` and `.trusty-mpm`), Claude config dir and Codex home, with the winning source per key (flag, env, install file or default). Reads the new `TRUSTY_MPM_CONFIG_DIR` env var and `~/.trusty-tools/install.toml`; a relative, empty or unknown value is a typed error. `write_install_file` is the one writer (#11821).
- `workspace_layout::resolve_workspace_root` and `crate_config::crate_config_dir` / `crate_config_path` now read those sources too; with no new env var or install file their results are unchanged. `thiserror` and `toml` become unconditional dependencies.
- A malformed or unreadable `install.toml` that no env var overrides makes `crate_config::save` and `crate_config::load` return a typed `InvalidData` error and `crate_config_dir` / `crate_config_path` return `None`; they never fall back to writing under `$HOME`. Env values are resolved before the file is read, so a valid env value still wins over a broken file.
- `workspace_layout::try_resolve_workspace_root` returns an `InstallPathsError` when `~/.trusty-tools/install.toml` is broken and neither `TRUSTY_MPM_WORKSPACE_ROOT` nor the template decides the root. Callers that clone, delete or write under the root use it; `resolve_workspace_root` keeps its logged default for readers (#11821).
- `codex_config::codex_config_path_in` and `codex_config::resolve_codex_config_path`: the Codex config file under the configured Codex home (`CODEX_HOME` or `codex_home` in `install.toml`), else `~/.codex/config.toml`. The resolver form returns the `InstallPathsError` on a broken `install.toml` and never falls back to `~/.codex` (#11821).
- `palace_resolve::plan_palace_create` decides, from a project directory and a caller-supplied palace-existence lookup, whether its resolved palace exists, should be aliased to an existing palace stored under the project folder name, or should be created. A malformed pin is an error, a start outside any project directory is rejected, and a failed lookup refuses the plan (`PalaceCreatePlanError::Lookup`) instead of planning a create. `plan_palace_create_for_project` and `resolve_palace_for_project` are the same decision without this process's `TRUSTY_MEMORY_PALACE`, for a daemon serving a client's project; `folder_palace_slug` is the shared folder-name rule. Additive API behind the `palace-resolve` feature (#11823).

### Fixed

- `derive_github_path` and `derive_remote_repo` now ignore an inherited `GIT_DIR`, `GIT_COMMON_DIR`, `GIT_WORK_TREE` or other repository-redirecting variable, so they always read the directory's own `origin`. The redirect list and its scrub, `git::GIT_ENV_REDIRECTS` and `git::remove_redirects`, are now public in trusty-common (#11217).
- A failed Bedrock send or mid-stream error no longer exposes an AWS account id: `BedrockError` and `ConverseStream` mid-stream error messages mask the 12-digit account id of every ARN, in the model id and in the AWS error text (#11865).
- `credentials::test_sandbox::CredentialSandbox` removes `GIT_CONFIG_COUNT` before its `GIT_CONFIG_KEY_<n>` / `GIT_CONFIG_VALUE_<n>` pairs and restores it after them. A git run by a concurrent, unserialized test no longer fails with "missing config value GIT_CONFIG_VALUE_0" while a sandbox enters or drops (#11877).

### Changed

- The projects root has one precedence rule for every caller: `TRUSTY_MPM_WORKSPACE_ROOT` env, then `install.toml` `projects_root`, then the `config.yaml` `workspace_root_template`, then `~/trusty-mpm-projects`. `workspace_layout::resolve_workspace_root` and `try_resolve_workspace_root` now wrap the `install_paths` chain, so the install file outranks the template and a relative env or template value is refused (`InstallPathsError::Relative`); the reader logs it and answers the default. `PathSource::Template` labels the template rung and `PathOverrides::projects_root_template` carries it (#11821).
- `try_resolve_workspace_root` with no home directory now returns `InstallPathsError::NoHome` instead of `/tmp/trusty-mpm-projects` (#11821).
- New `install_paths::try_config_dir` and `try_config_dir_under(home)` resolve the config dir for one process or one home, failing closed on a broken install file (#11821).

## [0.70.8] — 2026-11-24

### Fixed

- The candle embedder's first-use model download no longer fails with `RelativeUrlWithoutBase`: hf-hub moves to 0.5, which follows HuggingFace's relative 307 redirect. `HF_HOME` is still honoured, and concurrent first-use downloads in one process are serialized (#10866). Candle-only builds now verify TLS against bundled Mozilla roots instead of the system trust store, so custom or corporate CAs are not trusted on that path.

## [0.70.7] — 2026-11-23

### Added

- `StdioMcpClient::spawn_grouped_with_env` spawns an MCP server as the leader of its own process group (unix). Dropping or respawning the client sends `SIGKILL` to the whole group, so a wrapper command's grandchild (`npx`, `uvx`) does not outlive it. Existing spawn constructors are unchanged (#11650).

### Fixed

- The pause sanitizer keeps a JSON key's closing quote (`"token": "[REDACTED]"`), redacts a JWT after a credential key as one value across its dots, and redacts a letter-only value after `=` or `:` (#10595).
- `resolve_data_dir_no_create`, `daemon_socket_path_no_create`, `search_dial_socket`, `resolve_memory_dial_socket` and `events_dial_socket_path` resolve the same paths as their creating versions and create no directory, for dial-side lookups (#11667).

### Changed

- `catchup::pause::write_pause_snapshot` keeps commit SHAs and message ids in the PM's free text instead of replacing them with `<sha?>`, so a resumed session reads them back exactly. It now redacts only secret-shaped tokens as `[REDACTED]`: a hex word longer than 40 characters (longer than any SHA-1 id) or a word of at least 20 characters opening with a credential prefix such as `ghp_`, `sk-`, `xoxb-` or `AKIA`, or a hex or base64-like value of 16 or more characters after a credential key such as `api_key=`, `token:` or `Bearer` (#10595).

### Removed

- The public `catchup::sha_scrub` module (`scrub_sha_like`, `is_sha_like`, `SHA_PLACEHOLDER`) is removed; use `catchup::secret_scrub` instead. This is a semver break for any caller of the old module (#10595).

## [0.70.6] — 2026-11-23

### Added

- `launchd_labels::ARCHITECT_SCHED` registers `com.trusty.architect-sched`, and the stray-label scan exempts the leaf crate `trusty-architect`'s plist renderer, which cannot import it (#9171 A1).
- `console_rpc::METHOD_CONSOLE_METRICS` (`console.console_metrics`, #10907), now listed in `console_rpc::METHODS`. It answers a `ConsoleMetricsReport` whose `metrics` follow the `by_*` breakdown convention.
- `launchd_labels::COMPUTER` constant and `trusty-computer` service entry for the trusty-computer desktop control daemon.
- The shared memory client (`memory_rpc::call_memory_tool_at_with_timeout`) waits out a `-32007` palace-opening answer: it asks again with a 250 ms to 2 s backoff for up to 30 s (`PALACE_OPENING_WAIT`), then returns the last `-32007` as the error. New `CODE_PALACE_OPENING` and `MemoryRpcError::is_palace_opening` (#11613).

### Fixed

- `uds::server`: a method marked with the new `RpcRouter::mark_read_only` is cancelled when its client hangs up, and `handle_connection` reports `RpcServerError::ClientGone` instead of running the abandoned request to completion. Unmarked methods, including every write, still run to completion (#11256).

### Changed

- `launchd_labels::AGENTS_SLACK` (`com.trusty.agents.slack`) moves to `RETIRED_SERVICES` under member `trusty-assistants`: `tagent --slack` no longer exists, so nothing installs the unit and an upgrade evicts it (#11632).
- `bin_resolve` maps `trusty-assistants` to its `ta` binary and the one-release `tagent` alias, replacing the `trusty-agents` row (#11632).

## [0.70.5] — 2026-11-20

### Documentation

- Test data in the search monitor TUI tests uses the neutral `dev-acme` project name instead of a real organisation's ([#11519](https://github.com/bobmatnyc/trusty-tools/issues/11519)).

## [0.70.4] — 2026-11-19

### Documentation

- Comments and examples use neutral `acme` org names.

## [0.70.3] — 2026-11-18

### Changed

- Exempt three more paths from the launchd-label source scan in the `launchd_labels` tests (#11440).

## [0.70.2] — 2026-11-16

### Added

- `linux_lifecycle::passthrough::MEMORY_DAEMON` and `SEARCH_DAEMON`: the non-credential variables a Linux-started trusty-memory or trusty-search daemon keeps. Both daemons' descriptors and trusty-console's read them, so a daemon a console bridge auto-starts gets the same settings as one its own `start` spawns (#11085). Both lists carry `RUST_LOG_BUFFER`, the log-buffer filter both daemons read through `tracing_init`.
- `linux_lifecycle::stop_pid`, `stop_pid_with`, `restart_pid` and `restart_pid_with` stop or restart a daemon the caller identified by pid, such as a trusty-console whose socket bind failed. The pid is pinned with a pidfd and must be proven this instance (binary, `liveness_args`, `instance_env`, `instance_path_args`) before any signal; a pid that is gone falls back to the socket path, and a live pid that is not this instance is the new `LifecycleError::NotThisInstance` (#11085).
- Before any signal, `stop_pid` and `restart_pid` also refuse: a descriptor with empty `liveness_args` (`InvalidDescriptor`); a pid whose `instance_path_args` flag has no value, or a relative or unresolvable one (the new `LifecycleError::InstanceUndecided`); a socket served by another pid (the new `LifecycleError::ServedByAnother` for `stop_pid`, `RestartBlocked` naming that pid for `restart_pid`); and a socket that cannot be probed (`ProbeInconclusive`). `restart_pid` returns `BinaryMissing` before its stop when the install binary is absent (#11085).
- `DaemonDescriptor::instance_path_args` declares argv flags, such as `--data-dir`, whose value names the instance's directory. A process that gives such a flag only values naming another path is a sibling and no longer blocks `stop`, `start` or `restart`; a relative or unresolvable value still counts as this instance for that scan. Descriptors that leave it empty behave as before (#11085).
- `linux_lifecycle::ProcessTable` and `stop_with_table`, `start_with_table`, `restart_with_table`, `stop_pid_with_table` and `restart_pid_with_table`: the liveness scan can read an injected process table instead of `/proc`, so a lifecycle test no longer depends on the host's processes (#11085). The existing entry points scan `/proc` as before, and a stop by pid still reads its pinned process in the real `/proc`.

### Fixed

- `linux_lifecycle::restart` no longer stops a healthy daemon that its start would then refuse to replace. While the daemon serves, another process that the `/proc` scan reads as this instance now fails the restart with the new `LifecycleError::RestartBlocked` before any signal, and the running daemon stays up (#11085).
- `linux_lifecycle::restart` checks that the install binary exists before it stops anything, so a restart during an upgrade that briefly removed the binary returns `BinaryMissing` and leaves the running daemon up instead of stopping it and starting nothing (#11085).

## [0.70.0] — 2026-11-12

### Added

- `console_token` (behind `daemon-token`): the one loader for the trusty-console token file named by `TRUSTY_CONSOLE_TOKEN_FILE` (#11074). It refuses a missing file, a non-regular file, a file with a group or other permission bit, and a token shorter than 32 bytes, longer than 4 KiB or holding a byte outside visible ASCII. Errors name the path and the problem, never the content. `ConsoleToken` has a redacted `Debug` and compares in constant time.
- Registered the per-user Trusty Browser LaunchAgent under its canonical service label.

### Fixed

- `running_under_test_harness()` recognises test binaries again under rustc 1.100, whose cargo writes them to `target/<profile>/build/<crate>/<hash>/out/<name>-<hash>` instead of `target/<profile>/deps/`; the daemon guards had stopped skipping, and test processes sent real requests to live daemons (#11138)
  - detection now fails closed: an unreadable executable path, or a name carrying cargo's 16-hex metadata hash in an unknown layout, counts as a test process; a binary without the hash (`target/<profile>/<name>`, `~/.cargo/bin/<name>`) still counts as production, and `TRUSTY_ALLOW_PRODUCTION_STATE=1` still overrides
  - a Linux `/proc/self/exe` path ending in ` (deleted)`, left when a concurrent build replaces the running test binary, is read without that suffix and still counts as a test process

## [0.69.3] — 2026-11-12

### Added

- `console_rpc` gains the method names `console.machine_status` and `console.history` (#10942), and a `console_rpc::metrics` submodule, gated on `console-metrics` + `host-metrics`, with their request types `MachineStatusRequest` and `HistoryRequest` and response types `ConsoleMachineStatus` (`ready` plus the `MachineStatus` body) and `HistorySnapshot`. The request types accept absent, `null`, an object or `[]` and refuse anything else.
- `HistorySnapshot`, `ServiceSample`, `ServiceTransition`, `ServiceState` and `MACHINE_HISTORY_SCHEMA_VERSION` moved here from trusty-console, so a client without a trusty-console dependency can decode the history, including the per-service CPU/RSS rings in `service_samples` (#10943). Every `HistorySnapshot` field now defaults on decode.
- `ServiceStatus` gains an `Unknown` variant, and an unrecognised `ServiceStatus` or `ServiceState` string now decodes to `Unknown` instead of failing the whole answer, so an older `tm tui` still reads a newer console (#10996).

### Fixed

- A failed git step in `catchup::session_refs` now names the child's exit code, or the signal that killed it, and says when stderr was empty (#10667).
- `linux_lifecycle::stop`, `start` and `restart` no longer read an unlinked or unanswering socket as "not running": a process of the daemon's binary that carries the descriptor's new `liveness_args` makes them fail with `LifecycleError::RunningUnserved`, so `restart` never starts a second daemon beside a running one (#11098).
- `linux_lifecycle::start` spawns the daemon in the descriptor's new `working_dir` (default `/`), never the caller's cwd, and with a cleared environment holding only `DaemonDescriptor::BASE_ENV` plus the descriptor's new `env_passthrough` names, so a start from inside a checkout cannot load its `.env.local` or hand the daemon the caller's tokens (#11098).
- The `linux_lifecycle` liveness scan counts only processes of this daemon instance: the descriptor's new `instance_env` names the variables, and their values, that identify the instance (default: the caller's `TRUSTY_DATA_DIR_OVERRIDE`), and `start` spawns the daemon with exactly those values. A sibling instance with the same binary and argv but another data dir, such as a sandbox, no longer makes `stop`, `start` or `restart` refuse, so `restart` brings the daemon back and a stopped daemon is started (#11098).
- The scan fails closed: a matching process whose environment cannot be read is the new `LifecycleError::InstanceUnreadable`, and a `/proc` read error other than a vanished process or another uid's hidden entry (for example `EMFILE`), or a `/proc/<pid>/status` that cannot be parsed, is an error instead of "not running" (#11098).
- The `linux_lifecycle` liveness scan reads `/proc/<pid>/status` as bytes, so a process anywhere on the host whose name is not valid UTF-8 no longer makes `stop`, `start` or `restart` fail for an unrelated daemon (#11098).

## [0.69.1] — 2026-11-12

### Added

- New Linux-only `linux_lifecycle` module (feature `uds`): `stop`, `start` and `restart` for a daemon described by a caller-built `DaemonDescriptor`. `stop` identifies the listener by the socket's `SO_PEERCRED` pid and its `/proc/<pid>/exe` name, signals it through a pidfd (SIGTERM, then SIGKILL after the grace), and returns `Stopped` only once the pid has exited and the descriptor's stopped signal holds; a pid that outlives SIGKILL is a `Survivor` error. `start` spawns `<install dir>/<binary>` detached and succeeds only when the spawned pid serves the socket; when it fails after the spawn it kills and reaps the child, and `NotReady` and `ChildUnpinned` (no pidfd for the child) carry `killed`. `restart` starts only after a `Stopped` or `NotRunning` stop ([#11084](https://github.com/bobmatnyc/trusty-tools/issues/11084))

## [0.69.0] — 2026-11-10

### Added

- `search_rpc::METHOD_INDEX_FILE_STATUS`, `IndexIdentity` and `IndexFileStatus` decode the trusty-search index identity and per-file status replies (#10738).
- `control_bus::METHOD_EVENTS_HEALTH` (`"events.health"`) with its `EventsHealthParams` request and `EventsHealth` reply (`status`, `service`, `version`, `uptime_secs`, `ingested`, `deduped`, `evicted`, `log_dropped`, `subscribers`, `head_seq`), the health half of the trusty-events socket contract (#10901).
- New ungated module `console_rpc` (#10902): the method names `console.health` and `console.fleet_status`, their response types `ConsoleHealth` and `ConsoleFleetStatus`, and the per-service row types `ServiceInfo`, `ServiceStatus` and `ServiceLifecycle` (moved from trusty-console), so a client without a trusty-console dependency can decode the console socket's answers. No type uses `deny_unknown_fields`.
- `control_bus::METHOD_EVENTS_CONSOLE_METRICS` (`"events.console_metrics"`), `EventsConsoleMetricsParams`, and the reserved `by_project` keys `UNATTRIBUTED_PROJECT` and `OVERFLOW_PROJECT` (#10906).
- `console_metrics::by_convention`: the contract note for the `<svc>.console_metrics` UDS method and the `by_*` breakdown convention, with `check_by_convention` to test a payload against it (#10906).
- `HarnessSource::as_str` and `MessageDirection::as_str`, the wire strings without serialising (#10906).

### Changed

- `HarnessEvent` gains an optional `project` field (`serde(default)`, omitted when `None`), wire-compatible both ways. A struct literal must now name it (#10906).
- `claude_temperature::accepts_temperature` is now public (behind the `bedrock` or `inference-client` feature), so downstream request builders reuse the Opus/Sonnet 5.5 temperature rule (#10939).

## [0.67.6] — 2026-11-09

### Security

- Bump `rusqlite` to 0.41 so the bundled `libsqlite3-sys` is 0.39 or later, which fixes RUSTSEC-2026-0459.

## [0.67.5] — 2026-11-07

### Added

- `search_rpc::METHOD_PROJECT_ENSURE`, `ensure_project_params` and `ensure_project_blocking` call the daemon's `search.project.ensure` (#10531).
- `search_index::best_effort_trigger_reindex` is public, so a caller that found an index through `search.project.ensure` can run the freshness-gated reindex trigger (#10531).
- `FastEmbedder::fallback_reason` returns the primary model's init error when the embedder fell back to the other model, and the fp32 reference test prints it (#10639).
- `embedder::retry_transient_init` and `embedder::InitRetryPolicy`, moved from trusty-agents so `FastEmbedder` and the trusty-agents embedder share one transient-error classifier and backoff (#10662).

### Fixed

- `bind_singleton_hardened` now releases its bind lock explicitly, so a child forked during the bind no longer leaves the next binder refused with `BindInProgress` (#10661).
- `FastEmbedder` no longer loads the other model when the primary model's init fails on an error the classifier treats as transient: a held hf-hub blob lock, HTTP 429, 500, 502, 503 or 504, a timeout, or a reset, refused or failed connection, a failed DNS lookup or unresolved host, an unreachable network, no route to host, or a stalled body read. It makes up to 5 attempts, then fails with a named `embedder init failed` error (#10662).
- An offline host with only the INT8 model cached now fails with that error after its attempts instead of loading INT8. If connects hang rather than fail fast, a daemon's `TRUSTY_EMBEDDER_INIT_TIMEOUT_SECS` bound (default 180 s) can fire first (#10662).
- Any other init error, including HTTP 401, 403 and 404 and a CoreML hang, is not retried and takes the same fallback path as before (#10662).

## [0.67.4] — 2026-10-30

### Added

- `derive_registry_index_id(name, project_key)`, `registry_id_for_root`, `index_id_for_root` and `RegisteredProject` (feature `registry-index-id`, implied by `search-index`) derive an index id, `<slug(name)>-<8 hex of sha256("v2:" + project_key)>`, from a key tm stores once. `ensure_project_indexed_reporting_as` and `ensure_project_indexed_with_as` take the registry project. Index naming stays the legacy `derive_index_id` basename until `REGISTRY_IDS_ADOPTED` flips, so tm and trusty-code keep naming one index (#10530)

### Security

- `ChunkTokenizer::for_fastembed_model` and `for_fastembed_model_in` now reject a model-cache `refs/main` revision that is empty, contains `/`, `\` or `..`, or uses a character outside `[A-Za-z0-9._-]`, returning the new `ChunkError::InvalidRevision` before any tokenizer file is read (#10514)

## [0.67.3] — 2026-10-30

### Fixed

- `build_session_name` strips a leaf's own leading `tm-` and trailing `-NN` before adding the prefix, so a hint of `tm-mpm-bugs-01` gives `tm-mpm-bugs`, not `tm-tm-mpm-bugs-01-01`. `leaf_slug_from_hint` applies the same strip, so the picker preview matches the daemon (#10478).
- The first session for a leaf is bare `tm-<leaf>`. A `-02`, `-03`, … counter is added only when a taken name already holds `tm-<leaf>` or `tm-<leaf>-NN`; an existing `-01` counts as holding the base. Existing sessions keep their names (#10478).

## [0.67.2] — 2026-10-30

### Added

- `EmbedderClient::last_reported_window`, read by `StdioEmbedderClient` from the optional `result.window` field of the first success frame that carries it; an earlier error or orphan frame no longer blocks it (#9284).
- `PushClient::drain_buffered` removes and returns every buffered frame, oldest first, so a producer can hand undelivered events to a fallback store at shutdown (#10412).

### Fixed

- A child process no longer inherits the parent's sockets on macOS. `mio` sets close-on-exec on a new socket in a second step, so a child forked in that window kept a dropped connection open (511 of 20,000 in the issue's model). The new `child_fds::seal_inherited` hook marks every inherited descriptor close-on-exec before `exec`, and `git::command*`, `GhCommand`, `daemon_guard` detached spawns and the UDS supervisor child use it (#10083).

## [0.67.1] — 2026-10-29

### Security

- The workspace lockfile moves libz-sys from 1.1.28 to 1.1.31, fixing RUSTSEC-2026-0418 (libz-sys build script leaks environment variables in the build directory), which failed the pre-publish `cargo audit` and `cargo deny` gates.
- 0.67.0 was tagged (`trusty-common-v0.67.0`) but never published to crates.io, and its tag cannot move. 0.67.1 carries the 0.67.0 changes and is the first published release of that line.

## [0.67.0] — 2026-10-29

### Breaking

- The `memory-core` feature, a no-op since the Memory Palace engine moved to trusty-memory in 0.64.0, is removed. A manifest that still names `trusty-common/memory-core` no longer resolves: drop it, depend on `trusty-memory` for the engine, and name `embedder`, `credentials`, `redb-open` or `chat-attachments` directly for what it used to imply ([#9272](https://github.com/bobmatnyc/trusty-tools/issues/9272))

### Added

- `credentials::resolve_env_var_bounded_store_first` and its hermetic core `resolve_provider_bounded_store_first_with` resolve a credential from the bounded store first, then the process environment (which reflects `.env.local`). A store read failure is returned as `Timeout` or `Store`, never answered from the environment. `resolve_env_var_bounded` keeps its env-first order (#9936).
- `exec_stub::write_executable(path, contents)` writes a mode-0755 executable through a `/bin/cp` child, so this process never holds a write fd to it and a sibling fork cannot make the later exec fail with ETXTBSY. Every test that writes and then execs a stub uses it (#10248).
- `stdio_mcp_client::capped_line::read_capped_line`, the cancel-safe 16 MiB-capped line reader, is public, with `MAX_LINE_BYTES` and `log_field`, so other stdio JSON-RPC clients share the same framing rules (#10360).

### Fixed

- `memory_rpc::call_memory_tool_at_with_timeout` (and so `call_memory_tool`, `call_memory_tool_at`, the monitor memory client and catch-up `fetch_recent_palace_drawers`) now runs the cached `memory.protocol` check before every call and refuses a daemon from another release with a downcastable `MemoryProtocolError` instead of misreading its replies. The check costs at most one extra round trip per socket per ten seconds; on a cache miss the handshake and the call each get the full timeout, so the worst case is twice the budget. Added `call_memory_tool_at_raw_with_timeout`, the explicit unchecked call for the handshake itself and for a probe that must report rather than refuse (#9538).
- `claude_config::write_json_atomic` keeps an existing file's permission bits, creates a new file at 0600, and creates its staging file at 0600 before any byte is written. It used to publish every rewrite at the umask default, so a `.claude.json` tightened to 0600 went back to 0644 on the next write (#10041).
- `StdioMcpClient` keeps the partial bytes of a stdout line when a call times out mid-line, so the next call resumes that line instead of failing with "parsing JSON-RPC frame" on its tail. A skipped frame that carries the awaited id now logs at `warn` with its id and method (#10360).
- `stdio_mcp_client::is_response_to` is now public, so other stdio JSON-RPC clients apply the same response rule (#10360).
- `StdioMcpClient` caps a buffered stdout line at 16 MiB. A longer line fails the call with an error naming the cap, and its remaining bytes are discarded up to the next newline. Logged frame ids, methods and unparsable lines are cut to 64 characters (#10360).
- `StdioMcpClient` returns a frame as a call's result only when it is a response (`result` or `error`, no `method`) to the in-flight request id. A server request such as `roots/list` that reused the id was returned as the result, and `respawn` restarted ids at 1, so a frame carrying an id from the earlier process lifetime matched a request of the new one. Ids now keep counting across a respawn (#10360).

## [0.66.0] — 2026-10-26

### Breaking

- `embedder_client::RecycleTrigger` gains the `HardFootprint` variant and `RecycleSnapshot` gains the `hard_footprint_kills` field (#10207); an exhaustive `match` on the enum or a struct literal of the snapshot outside this crate no longer compiles. `RecycleConfig` gains `hard_footprint_mb` and `startup_load_scale_max` (it is `#[non_exhaustive]`, so no caller breaks).

### Added

- `uds::send_framed_stream_request_with(path, request, open_timeout, frame_timeout)` takes separate budgets for the dial and request write and for each frame read. `send_framed_stream_request` and `send_framed_stream_request_capped` keep their signatures and pass their one figure to both (#7216).
- `uds::test_support::bind_hardened_stub(dir)`, behind the new `uds-test-support` feature, binds a test stub at `dir/stub.sock` with `dir` at `0700` and the socket at `0600`, so `connect_hardened` accepts it. It returns `Result<(UnixListener, PathBuf), UdsSecurityError>` (#7215).
- `embedder_client::SupervisorConfig::first_spawn_probe_timeout(load_per_cpu)` returns the load-scaled first-spawn startup-probe timeout, for a caller that wraps the first spawn in its own timeout (#10207).
- `claude_config::discover_claude_settings_with(home, depth, on_home_device)` runs the settings walk with the device check supplied as a predicate; `HOME_SKIP_DIRS` and `same_device` are public alongside it ([#10267](https://github.com/bobmatnyc/trusty-tools/issues/10267))

### Fixed

- `EmbedderSupervisor` bounds the sidecar footprint when a footprint recycle cannot start its replacement (#10207). A hard limit, `TRUSTY_EMBEDDERD_RECYCLE_HARD_FOOTPRINT_MB` (default twice the recycle ceiling, `0` disables, a value not above the ceiling is ignored with a WARN), is checked on every recycle tick, during a recycle back-off hold, and while a replacement is starting. Over it, the sidecar is killed through the crash path and respawned with no back-off delay; the kill counts toward `TRUSTY_EMBEDDERD_MAX_RESTARTS` (not as a wedge restart), and `/health` `embedder_recycle.hard_footprint_kills` counts it.
- The sidecar startup probe scales with host load: the timeout is multiplied by `1 + load1/ncpu`, capped by `TRUSTY_EMBEDDERD_STARTUP_LOAD_SCALE_MAX` (default 4), and a recycle replacement or crash respawn gets at least 120 s before scaling (#10207).
- New `sys_metrics::load_per_cpu()` returns the one-minute load average per CPU.
- Every failed sidecar footprint read counts in `/health` `embedder_recycle.footprint_read_errors`, including reads during a recycle back-off hold, on a generation's first tick, and while a replacement is starting, so a hard limit that cannot read the sidecar is visible (#10207). A startup timeout too large to scale (for example a huge `TRUSTY_EMBEDDERD_STARTUP_TIMEOUT_SECS`) is used unscaled instead of panicking.
- `discover_claude_settings` and `discover_claude_projects` no longer enter `~/Documents`, `~/Desktop`, `~/Downloads`, `~/Pictures`, `~/Movies` or `~/Music`, and never cross onto another device; a directory whose device cannot be read is skipped. A read in an iCloud-synced folder could freeze the walk ([#10267](https://github.com/bobmatnyc/trusty-tools/issues/10267))

### Documentation

- `daemon_token`'s module docs describe `trusty-code serve --http` as retired rather than as a running listener ([#6637](https://github.com/bobmatnyc/trusty-tools/issues/6637))

## [0.65.0] — 2026-10-22

### Breaking

- A `message` event says which end recorded it: `MessageEvent` has a new `direction` field (`sent` or `received`, the new `MessageDirection`). A frame written without one reads as `sent`. Code that builds a `MessageEvent` with a struct literal must set the field (#9167).

## [0.64.0] — 2026-10-21

### Breaking

- `control_bus::ActionMeta` gains `attrs: BTreeMap<String, serde_json::Value>`, the producer's own metadata for a row (counts, durations, versions, outcome codes). On the wire it is additive: omitted when empty, and a payload without it deserializes. A struct literal of `ActionMeta` outside trusty-common must add `attrs: Default::default()` (#9078).
- `control_bus::HarnessSource` is `#[non_exhaustive]`: a `match` on it outside trusty-common needs a wildcard arm. Later producers can then be added without another breaking release (#9078).
- The `memory_core` module is removed: the Memory Palace engine now lives in trusty-memory as `trusty_memory::engine`, so import it from there. The `memory-core` feature stays as a no-op that enables nothing, so a consumer that relied on it for `embedder`, `embedder-bundled-ort`, `credentials`, `redb-open` or `chat-attachments` must name those features itself. `memory-core-test-support` is removed (its fixtures are trusty-memory's `memory-core-test-support` now). `hnsw_rs`, `git2`, `postcard`, `dashmap` and `unicode-normalization` leave this crate's dependency graph, and `palace_alias::try_alias_target_if_absent` becomes public so the engine can keep calling it ([#9271](https://github.com/bobmatnyc/trusty-tools/issues/9271))
- `embedder_client::SupervisorConfig` gains a public `recycle: RecycleConfig` field, so a struct literal that names every field no longer compiles; add `recycle: RecycleConfig::from_env()` or end the literal with `..SupervisorConfig::default()` (#9828).
- `daemon_guard::DaemonAddrLayout` is removed, with its only layout `TRUSTY_SEARCH`, that layout's `default_port: 7878`, and the `discovery_file_path`, `port_file_path` and `resolve_base_url` methods. trusty-search binds no TCP port since #9214, and no workspace crate read the layout. A daemon client resolves trusty-search through its Unix socket instead. `daemon_guard::write_addr_file_atomic` stays ([#9957](https://github.com/bobmatnyc/trusty-tools/issues/9957))

### Added

- `control_bus` carries the subscribe half of the event-bus wire contract (ADR-0065): `events_socket_path()` resolves `<data dir>/trusty-events/trusty-events.sock`, `METHOD_EVENTS_SUBSCRIBE` names the streaming `events.subscribe` method, and `SubscribeParams`, `SubscribeFilter` (with `kind` and `actor` axes) and `SubscribeItem` are its serde frames. Behind `uds`, `SubscribeRequest` builds and decodes the request line and `SubscribeFrameError` names each reason one is refused; an unknown params or filter field is an error (#9075).
- `control_bus::SubscribeParams::since_id`: the id of the event a reader holds at `since_seq`. The bus refuses a resume from a non-zero `since_seq` without it, or when the event now at that `seq` has a different id, so a `seq` reassigned after a crash cannot make a reader skip events silently. Omitted from the frame when absent (#9075).
- `control_bus::HarnessSource::Analyze` (wire value `"analyze"`) names trusty-analyze as an event producer, so a `Filter` or `SubscribeFilter` with `source: analyze` selects its LSP events. A reader built before this variant rejects an event carrying `"analyze"` with a decode error (#9078).
- `catchup::session_refs::hydrate_session_cache_with_env` sets a caller-supplied env (for example a pinned gh token and a `GIT_CONFIG_*` credential-helper pin) on the hydration's one network call, the `git fetch`. `hydrate_session_cache` is unchanged and delegates with no env (#9160).
- New test-only `test-support` feature exposes `log_buffer::capture_logs`, `atomic_file::test_support::ReadOnlyDir` and, with `credentials`, `credentials::env_guard::EnvVarGuard` to another crate's tests; the engine's tests in trusty-memory use them. It implies nothing and belongs in `[dev-dependencies]` only ([#9271](https://github.com/bobmatnyc/trusty-tools/issues/9271))
- `PalaceHandle::snapshot` takes a consistent backup of a live palace into `<data root>/backups/manual/<palace>/<UTC>/`: `kg.redb` and `chat_sessions.redb` are each copied from one redb read transaction (writers are not paused), journals up to their last complete line, with a manifest of per-table row counts and a SHA-256 per file. `restore_palace_snapshot` verifies that manifest before it writes anything, and writes only into an empty palace root (#9282).
- The chunk backfill (`PalaceHandle::reembed_slice`) now splits a stored drawer whose text needs more than 4096 chunks, instead of recording it as a failure and retrying it once a day (#9735). The head drawer keeps its id, `fact_key` and KG triples and shrinks to the first part; the other parts are new drawers with deterministic ids. Every part carries `split-of:<head id>` and `split-part:k/N` tags and the head's room, importance, type, tags, creation time, access history and expiry (a Tier C head's parts carry no expiry, so a sweep never reaps them). Parts hold at most 1024 chunks and embed in later slices. The original content hash is journalled under the new `DeletionReason::SplitOversized`. Forgetting the head forgets every part and journals each one. Dream dedup never merges a split part. Remember, import and rebuild still refuse such text.
- The embed sidecar supervisor recycles the sidecar gracefully when its footprint passes a ceiling (`TRUSTY_EMBEDDERD_RECYCLE_FOOTPRINT_MB`, default 4096), its age passes a maximum (`TRUSTY_EMBEDDERD_RECYCLE_MAX_AGE_SECS`, default 21600) or its embed-call count passes a maximum (`TRUSTY_EMBEDDERD_RECYCLE_MAX_CALLS`, default 100000). The replacement starts and takes new calls before the old sidecar is stopped; calls that still reach the old client forward to the replacement. The old sidecar is stopped once no call is in flight on it, or once no call on it has finished for `max(TRUSTY_EMBEDDERD_RECYCLE_DRAIN_SECS, per-call timeout + 5 s)` (default 60 s); a call that is still inside its own per-call timeout is not cut off. A recycle never counts toward `TRUSTY_EMBEDDERD_MAX_RESTARTS`. Recycles that fire on a fresh sidecar's first check, and replacements that fail to start, back off exponentially (twice the check interval, doubling, at most 1 h), and `RecycleSnapshot` reports `backoff_level`, `backoff_cause` and `backoff_until_unix_secs`. An old sidecar that crashes while its replacement is starting goes down the normal crash-restart path. A check interval below 10 ms, zero included, runs at 10 ms. Three failed footprint reads recycle once, then the footprint trigger stays off until a read succeeds. New public API: `RecycleConfig` (`#[non_exhaustive]`; the `SupervisorConfig::recycle` field), `RecycleHooks`, `RecycleStats`, `RecycleSnapshot`, `RecycleTrigger`, `process_recycle_stats` and `EmbedderSupervisor::with_recycle_hooks` (#9828).
- `catchup::json::snapshot_json` maps one native session snapshot file to its `PausedSessionJson` record with the parser the digest uses, so the lean `session_context_catchup` default can return the resolved snapshot without scanning the store (#9883).
- `update::perform_upgrade_with_force` and `update::perform_upgrade_captured_with_force` run `cargo install <crate> --locked --force` under the same #5777 ownership guard as `perform_upgrade` / `perform_upgrade_captured`; with `force = false` the command is unchanged. trusty-installer uses them to take the `trusty-embedderd-py` launcher over from a standalone install (#9974).
- `StdioMcpClient::call_tool_with_timeout` calls one MCP tool under a caller-chosen timeout, so a tool that legitimately runs past the 30 s default (a long chat turn) is not cut off. `call_tool` and every other request keep the 30 s default (#9979).
- `events.subscribe` gains opt-in liveness: `SubscribeParams::heartbeat_ms` asks the bus for a `SubscribeItem::Heartbeat { head }` at once and then on that interval. A request without it is unchanged on the wire, and the bus never sends a heartbeat to it. `HEARTBEAT_MS_MIN` (100) and `HEARTBEAT_MS_MAX` (3,600,000) are the bounds the bus accepts. `SubscribeParams` has a new public field, so a struct literal must set it (#10071).
- The trusty-events wire contract has a `message` domain: `HarnessPayload::Message(MessageEvent)` records one inter-session message with its channel (`sendmessage`, `tmux`, `hook_push`, `poll_wake`), sender session, recipient, relay marker, byte count and sha256. The body is optional and absent by default. The six-kind `ActionEvent` taxonomy is unchanged, and a subscriber that matches on `domain` skips a `message` frame (#9167).

### Fixed

- `control_bus::PushClient::flush` no longer loses a frame when the flush future is dropped mid-write (a flush task aborted at shutdown, or an outer timeout): the frame goes back to the front of the buffer, as it already did on a write error or the per-frame timeout (#9078).
- A legal `UsearchStore::upsert_chunks` group no longer trips the sticky HNSW op breaker because its total time exceeds the op budget (`TRUSTY_HNSW_OP_BUDGET_SECS`, default 60 s). The budget for a group write is now a stall watchdog: it restarts after the redb commit and after each indexed point, so a 4096-chunk group on a large palace completes, and only a group with no point indexed for one whole budget trips the breaker. Every other bounded operation keeps the wall-clock budget, and a trip still refuses every operation until the palace reopens ([#9728](https://github.com/bobmatnyc/trusty-tools/issues/9728))
- `UsearchStore::chunk_shapes` returns the `Wedged` error once the op breaker has tripped, so chunk health never counts a tripped group's committed but unindexed tail as complete ([#9728](https://github.com/bobmatnyc/trusty-tools/issues/9728))
- A progressing `upsert_chunks` group no longer reads as a wedged `hnsw` lock on trusty-memory `/health`: `HnswStore::oldest_op` now ages a group write from its latest indexed point, not from the start of the call, so a legal group that outlasts the op budget stays under the wedge threshold. A stalled group still ages from its last progress and reads as wedged as before ([#9728](https://github.com/bobmatnyc/trusty-tools/issues/9728))

### Changed

- `control_bus::PushClient` and the `control_bus` module docs now name the trusty-events socket (`events_socket_path()`) as the one producers push to, since the bus moved from trusty-console to the `trusty-events` daemon (ADR-0065). Documentation only; no API or behaviour change (#9075).
- `PalaceHandle::snapshot`'s `dest` is now a name relative to the palace's backup root, `<backup data root>/backups/manual/` (`<data root>/.trusty-memory/backups/manual/` in the flat layout, `<data root>/backups/manual/` when palaces live under `<data root>/palaces`); the default is `<palace>/<UTC>`. An absolute path, `..`, `.`, an empty segment and a NUL byte are refused before any I/O (`SnapshotError::InvalidBackupName`); a symlinked or non-directory segment of the root (`BackupRootUnsafe`) or of the name (`UnsafeBackupComponent`) is also refused, and no backup is written. A backup can no longer land in the palace registry directory, where it was listed as a palace, or create `<data root>/palaces`, which switched the daemon's registry on the next start; `palaceſ`, which case-folds to `palaces` on APFS, is a plain name under the root. The new public `check_backup_name` runs the name rules for callers that do I/O before the snapshot (#9282).
- `bin_resolve::installed_binaries("trusty-search")` now lists `trusty-embedderd-py` as well, so the cargo ownership guard and tctl's tarball allowlist cover the launcher trusty-search ships (#9468).

## [0.63.0] — 2026-10-12

### Breaking

- memory_core: `PalaceHandle::l1_drawers` changed type from `Vec<Drawer>` to `Arc<RwLock<Vec<Drawer>>>`, and `PalaceHandle::refresh_l1` now takes `&self` (#9719). Read it with `handle.l1_drawers.read()`.

### Added

- `memory_core::filter::find_secret_spans` returns every secret hit in a string as a byte range with the rule that flagged it (`SecretSpan { range, rule }`). The list is empty exactly when `check_secret` accepts the string, and its first span is the hit `find_secret_token` previews. `SecretRule` (`provider_prefix`, `aws_key_id`, `private_key_block`, `jwt`, `base64_blob`, `mixed_case_alnum`) and `SECRET_FILTER_VERSION` (1) are public; a fingerprint test fails when a prefix list, length or label changes without a version bump ([#8623](https://github.com/bobmatnyc/trusty-tools/issues/8623))
- `memory_core::filter::classify_secret` returns a `SecretShape` for a string: its length in chars, its character classes (`cls`, a fixed-order subset of `u`, `l`, `d`, `s`) and its Shannon entropy in tenths of a bit per char. `mask_content(content, spans)` replaces each `SecretSpan` with the marker `⟦S{i}:rule:len:cls:ent⟧` (0-based `i`) and copies all other text byte for byte; a span list that is out of bounds, off a char boundary, empty, overlapping or out of order is a `MaskError`, never a panic. `SecretRule`, `SecretSpan`, `SecretShape` and `MaskError` are `#[non_exhaustive]`. `SECRET_FILTER_VERSION` stays 1 ([#8624](https://github.com/bobmatnyc/trusty-tools/issues/8624))
- `PalaceHandle::reembed_slice` re-embeds one bounded slice of missing-vector and short (pre-chunking) drawers: the embed runs outside `write_mutex`, and the commit takes the mutex only to recheck the drawer text and upsert once, so a forget or rewrite during the embed writes nothing. `SliceBounds` (env `TRUSTY_CHUNK_BACKFILL_*`) caps wall time, drawers and chunks between drawers, and one drawer's embed and lock wait; none of the between-drawer limits bounds one drawer. Nothing calls it yet (#9735).
- `EmbedHealth::chunk_progress` derives `ChunkProgress { total, done, pending, failed, state }` from the index; `state` is `unknown` when the chunk check did not run. `ChunkMarker` reads and writes the advisory `chunk_backfill.json`, which is never proof of completeness (#9735).
- A slice whose embeds return `TRUSTY_CHUNK_BACKFILL_HOST_FAILURES` (default 2) consecutive errors with no success is host-level and writes no embed ledger rows. A split failure, an upsert failure and an embed timeout are always ledgered against their drawer. A timeout also ends the slice, because the embedder may still be running that drawer, so the next slice moves past it. Each ledger row is written on its own, the repaired drawers' rows are cleared even after a failed row, and a failed write is reported in `SliceReport.ledger_error`. The health check warns once per unsplittable drawer per process, then logs at debug (#9735).

### Fixed

- memory_core: L1 now follows the drawer table on a live palace handle; a drawer remembered, forgotten or imported after open reaches `retrieve_l0_l1` without a reopen (#9719).
- memory_core: L1 serves each drawer from its live drawer-table row, so an expiry, backdate or retired `fact_key` reaches L1 as it reaches L2; a wing-scoped recall (`recall_scoped`, `recall_deep_scoped`) no longer returns another wing's drawer from L1; and a drawer found by the L2/L3 lane is reported at that layer instead of as its L1 copy (#9719). New: `retrieval::retrieve_l0_l1_scoped`.
- memory_core: a stale second palace handle can no longer revive a forgotten drawer at the next open. The first maintainer open persists any snapshot-only drawers and stamps a `drawers_authoritative` marker in `kg_schema`; a stamped palace no longer gap-fills its drawer table from `l1_cache.json` (#9722).
- memory_core: an open-time adoption of snapshot drawers that overruns its write budget is cancelled instead of committing later, so a `forget` issued after that open can no longer be undone by it; `KgStoreRedb::adopt_snapshot_drawers` takes a `may_commit` gate checked once the write lock is held (#9722). `retrieval::dedup_extend` is now public.
- The vector backfill (`palace_reembed`) no longer leaves an orphan vector row when a drawer is forgotten during its embed, and no longer commits a group for text that was rewritten meanwhile. The embed and its retry sleeps run with no lock; `write_mutex` is held only to recheck the drawer text and run one upsert, and an upsert retry sleeps outside it. A drawer skipped this way is not counted attempted or failing and gets no ledger row. A write-lock wait past `TRUSTY_WRITE_LOCK_TIMEOUT_SECS` now ends the run with an error naming the palace (#9735).
- A chunked embed's timeout is now `min(per_chunk × chunks, max(per_chunk, cap))`, where `cap` is `TRUSTY_EMBED_CHUNKED_CAP_SECS` (default 600 s). Before, a 4096-chunk drawer at the default 30 s per chunk waited about 34 hours, including under `write_mutex` in the dream merge. When `per_chunk` (`TRUSTY_EMBED_BATCH_TIMEOUT_SECS`) is above the cap and a drawer has more than one chunk, the ceiling drops to `per_chunk`, one chunk's worth; raising `TRUSTY_EMBED_CHUNKED_CAP_SECS` raises it. Below the cap nothing changes (#9735).

### Security

- `check_secret` now refuses a PEM private key (`-----BEGIN …PRIVATE KEY`) as one hit, including an unterminated block and the armor line alone. Before, a key was refused only when a body line tripped a token rule, so the armor line by itself, or a short body, was stored. A JWT is labelled `jwt` rather than `mixed_case_alnum`; which strings are refused is otherwise unchanged ([#8623](https://github.com/bobmatnyc/trusty-tools/issues/8623))

## [0.61.0] — 2026-10-12

### Breaking

- The palace format is now 2 (`PALACE_FORMAT_SUPPORTED`): it permits `{uuid}#{n}` chunk rows in the vector index. A format-1 palace is stamped 2 at its first writer-intent open, behind a verified backup; nothing is rewritten or re-embedded. Until then a read-only open refuses it with `FormatNeedsMigration` (#9275).
- A format-0 palace, and the record of a 0 -> 1 migration a 0.33.x binary left interrupted, are refused `FormatTooOld` under every open intent; open the palace with trusty-memory 0.33.x first (ADR-0067 D3 rule 2, N-1 only) (#9275).
- A format-2 palace cannot be downgraded: trusty-memory 0.33.x refuses it `FormatTooNew`. To roll back, restore the format-migration backup and delete the palace's `index.usearch.redb`, then re-embed with `palace_reembed` and `dry_run: false` (it defaults to `true` in 0.33.0 and re-embeds nothing). trusty-memory 0.32.0 and 0.32.1 gate at format 0 and already refuse it `FormatTooNew`; binaries older than 0.32.0 have no format gate and must not open a format-2 palace (#9275).
- The 1 -> 2 migration step fails closed: it commits nothing unless the KG it holds is at format 1 with triple key v1. The 0 -> 1 triple-key rewrite is removed (#9275).

### Added

- The memory pipeline embeds a drawer longer than the embedder window as one vector per window-sized chunk and stores them under `{uuid}#{n}` keys, so a fact late in a long drawer is findable. Every drawer-vector writer (remember, the deferred lane, `palace_reembed` repair, shared-memory import and the dream index rebuild) uses the new `retrieval::embed_chunks` and `UsearchStore::upsert_chunks`, so a rewrite to shorter text drops the stale chunk rows (#9275).
- `Embedder::chunking_tokenizer()`, a provided trait method (default `Ok(None)`) that hands the chunker the tokenizer an embedder truncates with; `FastEmbedder` loads it once and caches it. A known window with a tokenizer that will not load is an embed error, never one truncated vector (#9275).
- `UsearchStore::chunk_shapes()` and `ChunkShape`, each drawer's chunk-row count and highest chunk index; `MockEmbedder::with_chunking(window)` and `seed_shared_embedder_with` for tests (#9275).
- A dream dedup merge that appends text re-embeds the survivor as a full chunk group before it commits, so the merged drawer reads healthy and its appended text is findable by vector search. An embed, split or upsert failure commits no merge and keeps both drawers (#9275).
- The dream index rebuild builds its chunk planner before it resets the index, so a planner error leaves the index as it was. A drawer that fails to split, embed or store is logged, counted in the rebuild's `skipped` and left for embed health to report; the rebuild goes on to the next drawer (#9275).
- On the remember path, the deferred lane and the dream merge, `TRUSTY_EMBED_BATCH_TIMEOUT_SECS` bounds each chunk: a drawer's embed may take that long once per chunk (#9275).
- `Embedder::input_window()`, a provided trait method (default `None`) that reports the longest input an embedder encodes before truncating, in tokens including special tokens. `FastEmbedder` reports 256 (all-MiniLM-L6-v2's sentence-transformers `max_seq_length`, exported as `FASTEMBED_MAX_LENGTH`), `CandleEmbedder` 128, and `MockEmbedder::with_input_window` sets it for tests (#9275).
- `embedder::chunk_text`, which splits text into overlapping, gap-free chunks that each fit an embedder window, counted with the real tokenizer through the new `ChunkTokenizer` (`FastEmbedder::chunk_tokenizer()` loads the cached tokenizer of the model it loaded). Consecutive chunks repeat `CHUNK_OVERLAP_PERCENT` (10%) of the budget. A tokenizer that cannot be loaded is a `ChunkError`, never an estimated split (#9275).
- `memory_core::store::format_v1_fixture` (`write_format_1_palace`, `write_format_1_palace_with`, `FORMAT_1_DRAWERS`, `FORMAT_1_TRIPLES`) under the `memory-core-test-support` feature: a format-1 palace for consumer tests (#9275).
- The memory vector store holds several vectors per drawer: chunk 0 under the bare `{uuid}` key (every existing row) and chunk `n` under `{uuid}#n`. `UsearchStore::upsert_chunks` writes a drawer's chunks in one transaction, replacing its earlier rows, and refuses an empty list, more than 4096 chunks, or a wrong dimension without writing anything (`HnswStoreError::ChunkCount`). `HnswStore::replace_group` and `HnswStore::delete_group` refuse an empty drawer key or one holding `#` (`HnswStoreError::DrawerKey`). Search returns each drawer once, scored by its best chunk, with `top_k` counting drawers and a malformed key taking no slot; `remove`, orphan compaction, alias repair (`unalias` frees the whole drawer), the dream rebuild check and the open-time orphan warning treat a drawer's rows as one, and the last two still count rows that name no drawer. No production writer uses chunk keys yet, and existing palaces need no migration (#9275).
- `RememberOptions::verify_with`: a Tier C slot write can carry the command that re-reads its fact. It is stored as the KG triple `drawer:<id> verify_with <command>` under the slot write's commit guard, with no drawer-row or palace-format change. A command without a `fact_key`, an empty one, or a secret-shaped one fails the write before anything is stored; a refused slot stores no command. A write that retires a slot occupant closes that drawer's command. A command that fails to record after the drawer commits does not skip the post-commit steps: the deferred embed, L1 snapshot and closet rebuild still run, and the write then returns `VerifyNotStored`, which names the committed drawer. `KnowledgeGraph::verify_with_many` reads the commands for a set of drawers in one transaction, and `verify_with` joins `FUNCTIONAL_PREDICATES` (#9390).
- `OpenIntent::Observer`: a read-only open that always copies the live redb file and opens the copy, so the caller never takes the live file's lock, never creates a store, palace directory or `recall.db`, and reads no format marker on the live `kg.redb`. `tm sm serve` uses it; with no daemon running it reads a snapshot copy and cannot create a palace or read a format-0 one until the daemon has run (#9659).
- `PalaceRegistry::open_with_intent(data_root, intent)` hydrates every palace with the given intent from the first open. Under `Writer` a palace that fails to open logs an ERROR and is recorded unopenable, never handed back as a read-only snapshot (#9659).

### Fixed

- The drawer chunk-cap test runs its accept/refuse boundary at a cap of 32 through a new `HnswStore::replace_group_capped` seam, so it no longer outruns the 60 s HNSW op budget on CI; the production cap stays 4096 (#9275).
- `catchup::pause::write_pause_snapshot` flags commit-SHA-like tokens in the PM's free text (Summary, Completed, In Progress, Next Steps) as `<sha?>`, so a snapshot no longer records a PR head the next session would trust. A token is SHA-like when it is a whole word of 7-40 hex characters with at least one digit and one letter; words, dates, branch names, issue numbers and UUIDs are kept. The code-generated `Last commit:` line is unchanged. The rule is public as `catchup::sha_scrub` (#9390).
- L2 and L3 recall fetch more candidates when expired Tier C slots fill the vector window, until they have `top_k` live candidates, the index is exhausted, or 1024 candidates were fetched. Before, a pile of expired slots matching the query better than the live slot hid the live slot. Nothing is deleted; `retrieval::next_refill_window` is the shared stop rule (#9390).
- `retrieve_l0_l1` no longer serves a drawer that `forget` removed from a live `PalaceHandle`; L1 entries absent from the drawer table are dropped at read time (#9706).
- `uds::bind_hardened` no longer exposes the socket path at the umask mode between `bind` and `chmod`. It binds a temporary name in the same directory, narrows it to `0600`, then hard-links it to the final path, so a client sees the path at `0600` or not at all. Before, a same-uid client that dialled in that gap was refused by `verify_socket_for_connect` as an untrusted `0755` socket. An occupied final path still fails with `EADDRINUSE`, and no temporary name is left behind on success or failure (#9714).

### Changed

- `EmbedHealth` gains `short_chunk_ids` (drawers with a vector but fewer or gapped chunk rows than their text needs) and `chunk_check` (`ChunkCheck::Ran` or `Unavailable(reason)`); `is_healthy()` is false for a short drawer and while the chunk check could not run. `VectorBackfillReport` gains `short`, `still_short_ids` and `chunk_check`, and `backfill_missing_vectors` repairs short drawers after the missing ones, with `limit` capping both. A palace written before chunking reads as unhealthy until `palace_reembed` adds its missing chunks. Both structs gain public fields, a semver break (#9275).
- `FastEmbedder` passes `max_length` 256 to fastembed, so every all-MiniLM-L6-v2 input truncates at 256 tokens on every host, as CI and sentence-transformers do. fastembed truncates at the smaller of that option and the cached `tokenizer_config.json` `model_max_length`. Hosts holding the old cache (`Qdrant/all-MiniLM-L6-v2-onnx` revision `5f1b8cd78bc4`, `model_max_length` 512) used to embed inputs of 257-512 tokens in full; they now truncate at 256. Vectors already stored on those hosts for inputs over 256 tokens keep their tail until the text is re-embedded, and nothing forces a re-embed (#9275).
- `PalaceRegistry::with_writer_intent()` on an already-hydrated registry now drops any read-only snapshot handle, logs an ERROR and records that palace unopenable, instead of keeping the snapshot (#9659).

## [0.60.0] — 2026-10-10

### Breaking

- A format-0 palace is refused with `FormatNeedsMigration` on every read-only open — `PalaceHandle::open_with_intent(.., OpenIntent::ReadOnlyClient)` and a `PalaceRegistry` left at its default intent — until a writer-intent open migrates it (ADR-0067 D3 rule 2). A registry that is the sole owner of its root must call `with_writer_intent()`.
- `KgStoreRedb::open` and `KgStoreRedb::open_with_intent` refuse a format-0 `kg.redb` under every intent; open the palace through a writer-intent `PalaceHandle` first.
- A `kg.redb` in an incompatible redb format is refused under writer intent, its bytes untouched, instead of being renamed to `*.v2-incompatible` and recreated empty (ADR-0067 D5).
- A palace at format 1 cannot be downgraded: a binary that reads only format 0 refuses it, and no 1 → 0 migration exists. Restore the format-migration backup under `<data_root>/backups/format-migration/<palace>/` to go back.

### Added

- Palace format 1 and the 0 → 1 migration (ADR-0067, #9274). The first writer-intent `PalaceHandle` open of a format-0 palace migrates it, including the daemon's startup hydration, which opens each palace that way (ADR-0067 Consequences): free-space check, verified backup with its manifest written last, `kg.redb` held exclusively, a `format_migration.json` record naming that backup, the `palace.json` mirror, then the triple-key rewrite and both `kg_schema` markers in one redb transaction. A crash or error at any step is completed by the next writer open; a resume trusts only a backup that still verifies.
- One migration of a palace runs at a time: a second writer open in the same process waits and then sees the migrated palace, and a second process fails at once with `FormatMigrationFailed`, writing nothing, while another holds the palace directory's migration lock.
- `palace_format::palace_format_status` and `PalaceFormatStatus`, a no-write read of a palace's format state for `doctor`, with `Unverified` for a `kg.redb` that cannot be read without writing (held by a running daemon, or in need of crash repair); and `format_backup::backup_data_root`.
- `PalaceStoreError::FormatMigrationFailed`, a format refusal naming the palace, both formats and the failed step.
- The `memory-core-test-support` feature and `memory_core::store::format_v0_fixture`, a format-0 palace written from the old on-disk shapes, for a downstream test that its registry migrates existing palaces.

### Changed

- `PALACE_FORMAT_SUPPORTED` is now 1. A new KG is stamped at format 1 when it is created.
- The #4810 triple-key rewrite no longer runs at every KG open and no longer fails open: it is the KG step of the format migration, behind the format backup, and an undecodable legacy row or a triple-key marker above 1 fails the migration instead of being skipped. The `kg.redb.pre-4810.bak` sidecar is no longer written.
- Derived stores keep the #702 recovery of an incompatible redb file.
- The KG open re-reads the format marker on the database it opened on every fresh open, not only when the pre-open read was deferred.
- A format-migration backup is reused only when its manifest matches the palace's current files.

## [0.59.2] — 2026-10-10

### Breaking

- `bind_with_auto_port` and the `port` module are removed. No workspace crate called them after #9214; trusty-console is the one TCP listener (a REST proxy, no MCP endpoint) (ADR-0032, #9542).

### Added

- `PalaceRegistry::rename_palace` moves a palace to a new id: it writes `old -> new` into the alias map, moves the directory, and rewrites `palace.json`. It refuses a missing or aliased source, an invalid target, a target that is another palace's alias, a non-empty target, and a source in a newer on-disk format (before anything changes); with `replace_empty` an empty target goes to `<root>/.trash/<new>-replaced-<UTC>/`. A referenced handle makes it answer `Busy` with nothing changed, a failed move rolls the alias keys back, and a re-run finishes a rename a crash left partway (#9544).
- `PalaceAliasStore::rename_target_with_undo` does the `rename_target` write and returns an `AliasUndo` naming every alias key it changed; `PalaceAliasStore::undo` restores exactly those keys (#9544).
- `memory_core::palace_emptiness::check_palace_empty` is the shared "this palace is empty" check: no drawers, no unabsorbed legacy data, and no chat sessions (#9544).
- `json_rmw::update_blank_as_absent` reads a whitespace-only document as absent (#9544).

### Fixed

- Palace alias writes (`register_alias`, `remove_alias`, `rename_target`) now run under the alias file's cross-process lock, so concurrent writers no longer lose updates or share one temp file (#9544).
- `register_alias` and `remove_alias` now refuse a corrupt `palace_aliases.json` and leave its bytes unchanged, instead of overwriting it or answering "no such alias" (#9544).
- The first alias write stamps schema `version: 1`, and a whitespace-only alias file still accepts a write (#9544).

## [0.59.1] — 2026-10-10

### Breaking

- `memory_core::palace::DrawerType` is now `#[non_exhaustive]`. A crate outside trusty-common that matches on it needs a wildcard arm; no crate in this workspace does (#9144).
- `crate_config::ConfigError::Yaml { path, message: String }` is now `ConfigError::Yaml { path, detail: YamlErrorDetail }`, and `YamlErrorKind` is `#[non_exhaustive]`. A crate outside trusty-common that reads or builds the `message` field must use `detail` (kind, key path, line, column) instead; no crate in this workspace does (#9603).

### Added

- `memory_core::palace::DrawerType` has five new variants: `Ruling`, `Decision`, `Status`, `Turn` and `Reference`. They follow `Task`, so every existing postcard index and stored `drawer_type` tag decodes as before. None of them gets a default TTL or dream-cycle protection (#9144).
- `DrawerType::parse_write_type` parses a type a caller names. It accepts exactly `Ruling`, `Decision`, `Status`, `Turn` and `Reference`, in any ASCII case, and returns the new `ParseDrawerTypeError` for anything else. The lenient `DrawerType::from_tag` still decodes an unrecognised stored tag to `Unknown` (#9144).
- `palace_alias::PalaceAliasStore::rename_target` points a renamed palace's old id, and every alias of that old id, at the new id in one write. It fails, and leaves the file unchanged, when the alias file is corrupt. `PalaceAliasStore::remove_alias` removes one alias. `palace_alias::canonical_palace_id` names the palace id a request reaches through a live alias (#9544).

### Fixed

- The two `search_index` hung-up-create tests no longer fail under full-suite load. Their mock daemon now drops the connection without running the process-global panic hook, which could stall the mock's only thread past the registry-confirm deadline (#9125). Test-only; no runtime behavior changes.
- The local model server probe (`local_probe::probe_local`, `list_models`, `chat::auto_detect_local_provider`) now holds to its one-second budget even when building the HTTP client stalls, as the macOS system-proxy lookup can. The client is built off the async worker threads, and one deadline covers the build and the request; a missed deadline reports the server as unreachable (#9213).
- Requests to Claude Opus 5.5 and Sonnet 5.5 (`claude-opus-5-5`, `claude-sonnet-5-5`, in Anthropic, Bedrock profile and Bedrock ARN forms) no longer send `temperature`, which those models reject. This covers the Bedrock inference adapter, the Anthropic adapter, the `config keys test` auth probe and the chat Bedrock provider. Every other model still receives `temperature` when it is set (#9318).
- A config file that fails to parse no longer writes the offending value to the log or to the error text. `crate_config::ConfigError::Yaml` now carries a `YamlErrorDetail` (error kind, key path, line and column) in place of `serde_yaml`'s message, which quoted the rejected scalar; a type error under trusty-mpm's `log_drain.secrets` had logged the token at warn on every config load (#9603). The warn-and-default fallback of `load_or_default` is unchanged, and the new `load_or_default_at` is its path-taking core.

### Changed

- `PalaceRegistry::create_palace` refuses an id that is a live palace alias with `palace_alias::LiveAliasError`, instead of creating a palace that shadows the alias. It also fails when the alias file exists but cannot be read; a missing alias file still means no aliases. Ids that already own a palace, and aliases whose target is gone, create as before (#9544).

## [0.58.0] — 2026-10-10

### Added

- A palace whose format marker (the `palace_format` row in `kg.redb`) or `palace.json` `format_version` mirror names a format newer than this binary reads is now refused under every open intent, and `ChatSessionStore::open` refuses its chat store, before any file in the palace changes. A marker and mirror that disagree, or a marker that cannot be decoded, also refuse the palace. The new `PalaceStoreError` variants are `FormatTooNew`, `FormatNeedsMigration`, `FormatTooOld`, `FormatMarkerMismatch` and `FormatMarkerUnreadable` (#9274, ADR-0067).
- New `memory_core::store::format_backup` module: `ensure_format_backup` copies the primary palace files into `<data_root>/backups/format-migration/<palace>/<from>-to-<to>-<UTC>/`, checks free space first, verifies every copy and its source by SHA-256, writes a `MANIFEST` last and keeps the two newest backups. Failures are `BackupFailed`, `BackupVerifyMismatch` and `InsufficientSpace`. No migration calls it yet (#9274).
- No marker is stamped in this release, so every existing palace reads as format 0 and opens as before. Three pre-existing fail-open paths remain until the format 0 to 1 migration lands: the triple-key migration, its undecodable-row skip, and the redb 2 rename-aside recovery (#9274).

### Changed

- `PalaceStoreError` is now `#[non_exhaustive]`; a `match` on it outside trusty-common needs a wildcard arm. `PalaceStore::save_palace` keeps an existing `format_version` mirror and refuses to rewrite a `palace.json` that names a newer format (#9274).

## [0.57.0] — 2026-10-09

### Breaking

- `monitor::search_client` speaks the trusty-search daemon socket only (#9214). `resolve_search_url`, `normalize_url`, `DEFAULT_SEARCH_URL`, `SearchClient::base_url` and `SearchClient::set_base_url` are removed; use `resolve_search_socket`, `SearchClient::resolve` and `SearchClient::socket`. `SearchClient::new` takes the socket path, and `SearchClient::logs_tail` returns a `Result` instead of an empty list when the daemon does not answer.
- `monitor::search_tui::run_with_url` is renamed `run_with_socket` and takes the socket path (#9214).

### Fixed

- The `host-metrics` feature now enumerates Linux tmpfs mounts, so `host_metrics::mount_for_path` measures a path on a tmpfs `/tmp` instead of answering `None`, and the trusty-mpm worktree disk guard no longer refuses every worktree on such a host (#9523).
- On Linux, trusty-console's disk gauge now lists tmpfs mounts (for example `/tmp` and `/dev/shm`) and counts them in its aggregate disk total. This lowers the reported usage percentage on a host with large, mostly empty tmpfs mounts.

### Changed

- Incremental per-file indexing (`index_files_best_effort`) and `probe_index_readiness` reach trusty-search over its Unix socket (`search.index.file.put`, `search.index.status`), never the retired `:7878` listener (#9214).
- `search_rpc::search_socket` honours `TRUSTY_DATA_DIR` the way the trusty-search daemon does, so a client reaches a daemon isolated with a custom data directory; an empty value counts as unset and a relative one is refused. The rule lives in the new `search_rpc::search_socket_under` (with `TRUSTY_SEARCH_DATA_DIR_ENV`), which the daemon now resolves its own socket through (#9214).

## [0.56.0] — 2026-10-09

### Breaking

- `memory_rpc::MemoryRpcError` gains a public `data` field, which carries the
  JSON-RPC error `data` member the client used to drop, and is now
  `#[non_exhaustive]`: a struct literal outside trusty-common no longer
  compiles, and a pattern needs `..`. The new `MemoryProtocolInfo` is
  `#[non_exhaustive]` too; build it with `MemoryProtocolInfo::new`
  ([#9288](https://github.com/bobmatnyc/trusty-tools/issues/9288)).
- `HnswStoreError` gains the `OpBudget` variant (#9487) and is now `#[non_exhaustive]`. A `match` on it outside trusty-common needs a wildcard arm; later variants are no longer a breaking change.

### Added

- `memory_rpc::check_memory_protocol_at` and `ensure_memory_protocol_at` ask a
  trusty-memory daemon for its `protocol_version` and refuse one outside
  `SUPPORTED_MEMORY_PROTOCOLS` with the named `MemoryProtocolError`. A daemon
  that predates the handshake reads as `MemoryProtocol::PreHandshake` while
  protocol 1 is supported, and is reported once per process; any other failed
  check is an error
  ([#9288](https://github.com/bobmatnyc/trusty-tools/issues/9288)).
- HNSW operations now have a time budget and a fail-closed breaker (#9487). An `upsert`, `search` or `remove` that cannot take its lock or finish its blocking task within `TRUSTY_HNSW_OP_BUDGET_SECS` returns `OpBudgetError::BudgetExceeded` through `HnswStoreError::OpBudget`, and trips that store's breaker. The default budget is twice the redb write-transaction deadline (`TRUSTY_WRITE_TXN_DEADLINE_SECS`, so 60 s by default), so an upsert waiting out one deadlined transaction on `begin_write` does not trip it; a malformed value logs a warning and uses the default. The budget clock runs in a spawned watcher, so the breaker still trips, and counts the operation exactly once, when the caller's future is dropped first (a disconnected client, the remember pipeline ceiling). Every later operation on the store returns `OpBudgetError::Wedged` at once, spawning no thread, until the palace is reopened or the process restarts. A remember whose vector step fails this way writes no drawer and no KG row. `HnswStore::op_breaker` / `UsearchStore::op_breaker` expose the breaker state and an abandoned-operation counter; `op_budget::abandoned_ops_in_flight` counts, process-wide, abandoned operations whose task is still running; `op_budget_error` recovers the typed error from an `anyhow` chain.

### Fixed

- The `http_client` loopback proxy tests no longer flake on the guarded
  client: their stub server reads the request head before it answers, sends
  `Connection: close`, and shuts down its write half, so the 200 can neither
  reach the client on an idle connection nor be lost to a TCP reset. Test-only;
  no library behaviour changes (#6575).

## [0.55.3] — 2026-10-09

### Added

- `HnswStore::oldest_op` and `UsearchStore::oldest_hnsw_op` report the longest-running in-flight `upsert` or `search` (`HnswOp`, `HnswOpKind`). The entry is registered on the blocking thread, so it stays visible after the awaiting future is dropped by a timeout. `OpPark` (behind `embedder-test-support`) holds a call inside that section for tests (#9487).

## [0.55.2] — 2026-10-09

### Breaking

- trusty-common 0.55.2 ships a public-API break under the internal numbering
  policy (owner ruling 2026-09-26); recorded in `scripts/semver-accepted-breaks/trusty-common-0.55.2.txt` (Refs #8699).

### Fixed

- `palace_resolve::read_project_pin` refuses a pin whose `schema_version` is
  newer than `PIN_SCHEMA_VERSION`, with the new
  `PalaceResolveError::PinSchemaTooNew { path, found, supported }` naming the
  file and both versions. The version is read before the full parse, so a newer
  pin of any shape reports as too new, not malformed (ADR-0067 D2, #9274).
- `ProjectPin` keeps the keys it does not know and writes them back, and
  `ProjectPin::preserving_unknown_fields_of` carries them from the pin on disk
  into a freshly built one, so a rewrite no longer drops a field a later release
  added (#9274).

## [0.55.1] — 2026-10-09

### Fixed

- A memory search no longer deadlocks against a concurrent write on the same
  palace. The exact-scan search re-acquired a read lock inside `hnsw_rs`'s point
  iterator; a queued insert blocked that second acquire while waiting on the
  first, which wedged the palace until a daemon restart. The scan now takes one
  short read per graph layer (#9487).

## [0.55.0] — 2026-10-09

### Added

- `intent_source::extract_issue_refs` returns every issue a text links, as
  `IssueRef { number, owner_repo }`, in order of first occurrence and without
  duplicates. A ref counts only when a link keyword (`fixes`, `closes`,
  `resolves`, `refs`, `part of`, `see` and their forms) directly precedes it on
  the same line; code blocks, code spans and HTML comments are skipped, and
  `ADR-0043`, JIRA ids, `AB#N` and URLs never match (#9197).

## [0.54.5] — 2026-10-08

### Fixed

- A Tier C write that retires a `fact_key` slot's incumbent now records `drawer:<retired> superseded_by drawer:<newcomer>` after the atomic retire-and-replace commit, so recall ranks the retired fact below its replacement. A failed commit writes no edge. A failed edge write leaves the remember successful and logs a WARN naming the palace and both drawers. Existing palaces are not backfilled (#9433).

## [0.54.4] — 2026-10-08

### Added

- `PalaceHandle::without_idle_touch` runs a future with `PalaceHandle::touch` suppressed, so a cross-palace fan-out can search palaces without resetting their idle clocks (#9299, ADR-0071 D2).
- `recall_across_palaces_reporting` runs the same fan-out as `recall_across_palaces` and returns a `CrossPalaceRecall` that also names the palaces whose recall errored, so a caller can report them instead of counting them as searched. `recall_across_palaces` is unchanged (#9299).

## [0.54.3] — 2026-10-07

### Added

- `Dreamer::with_after_cycle` installs a callback that runs after every dream cycle that claimed its palace: with `Some(DreamStats)` when the cycle completed, and with `None` when it failed. A failed cycle can still have persisted dedup merges. trusty-memory uses the callback to queue BM25 repair after a cycle that merged or consolidated drawers, or failed (#8246).
- `bm25::effective_corpus_cap()` returns the BM25 corpus cap upserts enforce right now (the `TRUSTY_BM25_CORPUS_CAP` override, else the 50 000 default), so a consumer can report which cap truncated its corpus (#9235).
- `KnowledgeGraph::superseded_by_many` returns the active `superseded_by` replacement for each drawer id in a batch, in one read transaction. Edges that were retracted, that point at something other than a drawer, or that point back at the same drawer are left out (#9421).

### Fixed

- The vector index keeps its list of unreachable drawers more current after each write. A write that pushed an existing drawer out of its only neighbour list left that drawer unreachable by graph search until the palace was reopened; on palaces above 24,576 drawers it was missing from recall in the meantime. Each write now re-tests the drawers it pushed out and scans any it stranded. A drawer stranded indirectly, because its only path into the graph ran through a pushed-out drawer, is still missed until the palace is reopened (#9174).
- Recall keeps keywords of two characters, such as `e1`, `v2`, `f0` and the `42` of `#42`, in the closet index and the query. A drawer whose content holds a query id (two or three characters with a digit) gains 0.3 in L2 and L3, so "ruling e1" ranks the E1 ruling first. Before, tokens shorter than three bytes were dropped and the drawer ranked 12th. The boost applies only to a rare id: one held by at most max(2, candidates / 5) of the fetched candidates. A two-letter word without a digit, such as `pm` or `pr`, is not an id and earns no boost, so ordinary queries keep their order and a weak drawer stays below the hook relevance floor. Tokens of three or more characters keep the closet boost they had before. Deep recall (L3) fetches three times `top_k` vector candidates when the query names an id. `am`, `go`, `id`, `vs`, `hi`, `oh`, `ok`, `up`, `my`, `us` and `me` join the stop words (#9279).
- L2 and L3 scores above 0.9 are compressed below 1.0 instead of clamped to 1.0, so strong matches keep their similarity order. Scores at or below 0.9 are unchanged (#9279).
- Two opens of one palace rank every recall query identically up to 24,576 live drawers. The exact-scan threshold rises from 4,096 to 24,576, and the graph-arm sort, the stranded-point merge, and the L2 and L3 recall sorts all break ties by id, so tied drawers no longer change order between opens. Above 24,576 drawers the graph arm still answers, and its order is measured but not guaranteed (#9280).
- A dream cycle no longer re-embeds a palace that has not changed since its last full cycle. The idle loop ran dedup and the recall benchmark on every resident palace every `idle_secs`, and each run raised the memory daemon's RSS by 0.8–1.7 GB. A full cycle that changes nothing now records a fingerprint of the drawer set in `dream_settled.json`; while the drawer set still matches it, later cycles skip dedup, the recall benchmark and semantic consolidation, and still run pruning and compaction. Any add, forget or content edit changes the fingerprint, and a missing or unreadable marker makes the cycle run in full. A cycle records the marker only when every pass it ran completed: a failed dedup merge or loser evict, a parked or misconfigured semantic phase, an inference error, or a semantic run cut short by its call budget leaves the palace unsettled. Turning semantic consolidation on or changing its model also makes the next cycle run (#9391).
- `FastEmbedder` bounds each ONNX call by input size as well as count. A batch pads to its longest input, so one long drawer sized every attention tensor of its 16-input call at up to 512 tokens. A call now takes only as many inputs as keep `inputs × longest input` within 8 KiB, with an input over 2 KiB counted as 2 KiB, so a call of 512-token inputs holds 4 instead of 16. Inputs are not truncated or reordered. A call padded as before returns the same bits; an input that now shares a call with shorter inputs can differ by float rounding (measured at most 1.2e-7 per element), the same difference an unchanged build already shows when cache misses group differently (#9391).

### Security

- `bin_resolve::resolve_binary` now searches only the absolute entries of the live `PATH` ([#7524](https://github.com/bobmatnyc/trusty-tools/issues/7524)). An empty, `.` or other relative entry names the caller's working directory, so a binary planted in a checkout — for example a fake `trusty-secrets`, which the on-demand client then started as the secrets server — was run. The well-known fallback directories are unchanged.

## [0.54.2] — 2026-10-06

### Added

- `credentials::ExternalCliCommand`: the shared runner that hands a `Secret` to a vendor CLI (`op`, `keeper`, `vercel`, `gh`) on stdin only, never argv or env. Errors and `Debug` output never carry the value or the child's output, a missing binary fails closed as `ExternalCliError::NotInstalled`, and the child is killed and reaped when the stdin write fails ([#9311](https://github.com/bobmatnyc/trusty-tools/issues/9311))

### Fixed

- Vector search no longer re-reads every `VECTOR_KEYS` and `DELETED_VECTORS` row on each call. `HnswStore` caches the reverse map and tombstone set and rebuilds them only after a write commits; the cache is shared by every store open on the same palace file, so a write through one handle reaches the others (#9141).
- A recall's hit-log rows are written in one redb commit instead of one commit per hit (`RecallLog::record_batch`). A failed hit-log write is now logged at `warn` with its row count instead of being discarded; the recall still answers (#9141).
- `CredentialSandbox::enter` now removes `GIT_CONFIG_COUNT`, every `GIT_CONFIG_KEY_<n>` / `GIT_CONFIG_VALUE_<n>` pair and `GIT_CONFIG_PARAMETERS` as one set, and restores them on drop. It used to remove only the keys, so git inside the sandbox failed with "missing config key GIT_CONFIG_KEY_0" in a shell that exports `GIT_CONFIG_COUNT`, such as a tm session (#9222).

## [0.54.1] — 2026-10-06

### Added

- `test_harness::test_repo_root()` and the pure `resolve_repo_root()` name the Cargo workspace a test reads repository content from, at runtime: `TRUSTY_TEST_REPO_ROOT` (`test_harness::REPO_ROOT_ENV`) first, then the runtime `CARGO_MANIFEST_DIR`, then the current directory, each walked up to the `[workspace]` manifest. It never falls back to a compile-time path (#9298).

### Fixed

- Tests that read repository content outside this crate resolve the checkout at runtime through `trusty_common::test_harness::test_repo_root()`, so a test binary built in one worktree under a shared `CARGO_TARGET_DIR` no longer reads another worktree's files (#9298).

### Changed

- A user forget (`PalaceHandle::forget`: `memory_forget`, the HTTP/UDS drawer delete, and so `palace reclaim --apply`) now writes a `user_forget` record to `maintenance_deletions.jsonl` (#9283). The record carries the drawer id, time and a new optional `content_hash` field, and never a content copy, so forgotten text cannot be recovered from the journal. A forgotten dedup survivor is still recorded as `forget_of_merged_survivor` with its copy (#9172). Adds `DeletionReason::UserForget` and `MaintenanceDeletion::with_content_hash_of`.

## [0.54.0] — 2026-10-06

### Added

- Each maintenance journal record written by a dream pass, a TTL purge through the handle, or a forget of a dedup survivor carries a `drawer` copy of the removed drawer: content, room, tags, importance, creation time and `fact_key`, so a wrongly removed drawer can be recreated. The copy is kept when the L1 snapshot save after the delete fails (the record is written before the error returns) and when the journal append fails (the `error` line that stands in for the record carries it as journal JSON) (#8729).
- `PalaceRegistry::with_data_root` and `PalaceRegistry::data_root` name the root a registry's palaces live under; `PalaceRegistry::open` sets it. The trusty-memory dream scheduler uses it to reach palaces that are not open (#9173).

### Fixed

- Dream dedup writes the merged survivor to the palace store before it deletes the loser, so merged text survives a reopen; if that write fails, both drawers stay. The merge no longer cuts text at 500 bytes, and appends nothing when the survivor already holds the loser's text. A merge whose text would pass 4 KiB is skipped and both drawers are kept, so a recurring near-duplicate cannot grow one drawer without bound (#9172).
- Dream dedup picks the current drawer as survivor: a `fact_key` slot holder, then a `ruling`-tagged drawer, then the newer `created_at`, then the higher importance. Two slot holders are never merged (#9172).
- Forgetting a drawer that the maintenance journal names as a dedup survivor writes a `forget_of_merged_survivor` record (#9172).
- One palace handle runs one dream cycle at a time. A cycle that starts while another runs on the same palace (the idle loop, the dream rotation, `dream_run`) returns empty stats without running a pass, so it can no longer delete a drawer the running cycle has just merged text into (#9172).
- `memory_core`: in a palace above 4,096 vectors, the vector lane finds a drawer that the HNSW graph search cannot. `hnsw_rs` prunes and evicts neighbour edges so that a point next to many identical vectors can end with no incoming edge, and an outlier can sit outside the search budget; on a copy of the 6,931-drawer trusty-tools palace that left 7–8 drawers out of their own top 10. Each open now searches for every point's own vector and keeps the points that search misses, each upsert does the same for its point, and every graph-arm query scores those points exactly, one distance per distinct vector. A point that a later upsert strands is picked up at the next open. Drawers whose vector is shared by more than 10 others still cannot all rank in a top 10 (#9174).
- `memory_core`: opening or growing a palace past 50,000 vectors no longer writes `hnsw_rs`'s insert-count line to stdout, which corrupted the JSON-RPC stream of a daemon serving MCP over stdio. The insert that `hnsw_rs` 0.3.4 prints from runs alone, with stdout pointed at `/dev/null` under Rust's stdout lock; every other insert, including the parallel replay, runs as before. If stdout cannot be silenced, that insert does not run and the open or upsert fails with the new `HnswStoreError::StdoutGuard` variant. The enum is public and not `#[non_exhaustive]`, so an exhaustive `match` on it must add an arm (#9187).

## [0.53.5] — 2026-10-05

### Added

- `credentials::sandbox_flag_set` and `credentials::SANDBOX_ENV_VAR` are public, so a caller can require the `.env.local` opt-out on the same exact-`1` rule the loader uses (#9178).

### Fixed

- `parent_death`: the watchdog's graceful-shutdown window is now `shutdown::CLEANUP_RESERVE` plus 5 s (10 s), derived from the reserve rather than a separate 5 s literal. The old window equalled the reserve, so a daemon whose parent died could be force-exited during a full-budget exit flush, before it unlinked its socket (#7085).
- The memory secret filter stores a bare Google Docs/Sheets/Drive document id when the same text names a Google document (`spreadsheet`, `sheet`, `doc`, `drive`, `folder`, …) and the token has Google's exact id shape. A bare id with no such word, and every credential shape tested beside those words, is still refused (#8589).
- The catch-up digest's warning for a failed `memory_list` prints the whole cause chain (a timeout, a refused socket file, a dead socket) and no longer calls every failure "could not reach trusty-memory" (#9026).
- `url_userinfo::strip_url_secret` no longer reads an `@` in the path or query as the end of the userinfo when the authority is a plain `host:port` or an IPv6 `[...]` host: `https://host:8080/@scope/pkg` and `ssh://h:2222/o/r@x` are stored unchanged instead of as `https://scope/pkg` and `ssh://h@x`, so `tm register` keeps the clone URL intact (#9124). The log redactor keeps its over-read.
- `PalaceStore::load_palace` uses the directory it read `palace.json` from as the palace's `data_dir`, not the absolute path recorded at creation. A palace root copied elsewhere no longer opens the original palace's files.
- A second in-process open of a live palace shares the first handle's recall log (`RecallLog::open_shared`) instead of failing with "Database already open" and running with recall analytics disabled.
- A cold palace open replays its stored vectors into the HNSW graph in parallel, which was the largest cost of a cold open (#9141).
- The HNSW graph `HnswStore::open` rebuilds is single-layer. `hnsw_rs` seeds its layer generator from OS entropy, so the 16-layer graph got a new hierarchy on every open and two opens of one palace ranked recalls differently above the 4,096-drawer exact-search limit (#9141). The replay stays parallel after a serial first insert, so no parallel insert can read an empty entry point and be stored with no neighbours, out of reach of every search. Identical results across opens hold while the search finds the exact top k, which `hnsw_rs` does not guarantee.
- `TRUSTY_SANDBOX=1` in the process environment now stops `load_env_local_once` from loading the project `.env.local` or `$HOME/.env.local`. `env_local_value` and `read_var_from_env_local` answer `None` under the same flag, so no tool reports a tier that resolution skips. Only the exact value `1` opts out; empty, `0`, `true` and non-UTF-8 values do not. Before this, a daemon started under `env -i` still loaded the developer's credentials from `.env.local` (#9178).
- `classify_model_shape` and `conclusive_shape_mismatch` classify a Bedrock model ARN (`arn:aws:bedrock:<region>:<account>:application-inference-profile/<id>`, `inference-profile/<id>`, or `arn:aws:bedrock:<region>::foundation-model/<id>`) as Bedrock with conclusive evidence. Before, the `/` in the ARN read as an OpenRouter slug and routed the id to OpenRouter. Malformed ARNs, other ARN services and partitions, and ids that only contain `arn:aws:bedrock:` past the start keep their old classification (#9200).

### Security

- `parse_github_path`, `parse_remote_url`, `owner_repo_from_git_remote` and `repo_slug_from_git_remote` strip a remote URL's userinfo before deriving anything, so a token embedded as `https://user:<token>@host/x.git` no longer becomes the owner of a managed-checkout path, a palace id, a log line or an error (#9124). New `url_userinfo::strip_userinfo` and `url_userinfo::userinfo_end`.
- New `url_userinfo::strip_url_secret` removes only a URL's secret, for a URL that is stored and cloned: the `:password` on any scheme and the whole userinfo on `http(s)://`, keeping the `git@` ssh login. New `url_userinfo::scp_userinfo_end` locates the userinfo of an scp-style `user@host:path` (#9155).

## [0.53.4] — 2026-10-05

### Added

- `SpawnSpec::stderr_to(path)` appends a detached child's stderr to an owner-only (`0600`) log file instead of inheriting the caller's. An existing file is set to `0600` as well, and a file past 8 MiB is moved to `<path>.1` at spawn so the log stays bounded. A file that cannot be opened fails the spawn with the new `SupervisorError::StderrLog` before any child starts. `OnDemandAnalyze::quiet()` uses it to send a probe-started analyze server's stderr to `trusty-analyze.stderr.log` beside its socket; `analyze_stderr_log` names that path (#8103).
- `catchup::resolve` resolves a relaunched session's own snapshot by its tmux
  session name when the window route misses, and reports it as
  `ResolutionPath::TmuxSession` (`"tmux_session"`). A relaunch recreates the
  tmux window, so the window id the caller holds afterwards never matched its
  last pause. The route needs the caller's tmux `#{session_created}`
  (`CallerIdentity::with_tmux_session_created`, used by the new
  `resolve_snapshot_for_identity`) and matches only snapshots paused after it,
  so a later session reusing the name never claims an earlier session's
  snapshot. `resolve_snapshot_for_caller` carries no creation time and never
  takes this route. A digits-only session name never matches.
  `catchup::resolve::session_name_of` is the new parser.
- `redact_sessions_not_owned_by` grants ownership by tmux session name only
  to the one snapshot the resolver answered, never to every entry sharing the
  name.
- `credentials::test_sandbox` behind the new `credential-test-sandbox` feature
  (dev-dependencies only): `CredentialSandbox::enter()` clears every
  credential-shaped environment variable, points `HOME`, the XDG dirs,
  `GH_CONFIG_DIR` and `TRUSTY_DATA_DIR_OVERRIDE` at a temp tree, sets
  `GIT_CONFIG_NOSYSTEM=1` and `GIT_TERMINAL_PROMPT=0`, keeps the one-time
  `.env.local` loader from reading a file, and panics when isolation does not
  take. While a sandbox is live, `default_store()` skips the OS keychain and
  `env_local_value()` returns `None`; a build without the feature cannot turn
  either tier off. `assert_secret_eq` prints only a redacted preview on
  mismatch. The crate's own unit tests use the sandbox too: the
  `resolved_secret_values` scrub test now resolves one synthetic key instead
  of every real secret on the machine (#9123).

### Fixed

- The catch-up digest treats a `memory_list` not-found refusal (a palace that was never created) as an empty palace. It no longer writes "could not reach trusty-memory" to stderr on every run for such a project, or renders the memory section as unreachable. Any other refusal still reports the daemon unreachable (#9026).

### Changed

- Every drawer a maintenance pass deletes (dream dedup, content prune, prune, room consolidation, TTL purge) is now logged on its own `warn` line naming the palace, drawer id and reason, beside its journal record. Before, the log showed only a per-pass count (#8729).
- `content::DEV_CLASS_SOURCES` reads `skills`, `instructions`, `instructions/output-styles` and `instructions/sm_instructions` from `content/`, where #9012 moved them; every destination now lives under the checkout's `content/` tree.

## [0.53.1] — 2026-10-03

### Changed

- `content::DEV_CLASS_SOURCES` reads the `agents` destination from `content/agents` and `instructions/harness_understanding` from `content/instructions/harness_understanding`, where #9011 moved them; the dev override no longer refuses a post-move checkout as `NotACheckout` (#9011).

## [0.53.0] — 2026-10-02

### Breaking

- `uds::server::RpcError` and `search_rpc::SearchRpcError` each gain a public `data: Option<serde_json::Value>` field. Code that builds either with a struct literal, or destructures one without `..`, must add the field; `RpcError::new` and the other constructors are unchanged (#6285).
- `memory_core::store::hnsw_store::HnswStoreError` gains the variant `WriteDeadline`, for a palace write transaction that stalls past its deadline. The enum is public and not `#[non_exhaustive]`, so an exhaustive `match` on it must add an arm (#8749).
- The `embedder-test-support` feature no longer enables `embedder`. A crate that relied on it to get the embedder must enable `embedder` itself; see Changed (#8838).
- The `symgraph::server` module and the `symgraph-server` cargo feature are removed; see Removed (#8926).

### Added

- `uds::server::RpcError` now carries JSON-RPC 2.0's optional `data` member, set with the new `RpcError::with_data` builder. It is omitted from the frame when unset, and a frame from an older peer with no `data` still parses (#6285).
- `search_rpc::SearchRpcError` carries the daemon's `data` member, so `search_rpc::call_at` callers read a refusal's structured detail, not only its code and message (#6285).
- `memory_pressure::read_memory_pressure` (feature `memory-pressure`) reads the kernel's own memory-pressure verdict — macOS `kern.memorystatus_vm_pressure_level` and `kern.memorystatus_level` via `sysctlbyname`, Linux cgroup v2 `memory.pressure` inside a container, host PSI `/proc/pressure/memory`, or `MemAvailable / MemTotal` without PSI — as a normal/warn/critical level with every raw signal attached (#8261). Nothing is guessed: an unreadable source is an error the caller decides on.
- `content::resolve` (feature `content-resolver`) is the runtime resolver for instructional content (ADR-0064, #8378). A trusty-tools checkout wins when one is found from the start directory or named explicitly; otherwise `content-lock.toml` pins a `content-vX.Y.Z` tag and a sha256, and the cached `<tag>.tar.gz` is hashed, checked against the lock, checked against its own `bundle-manifest.toml` tag, and unpacked in memory. A missing or unreadable lock, a missing bundle, a sha256 mismatch, a tag mismatch, a malformed archive and an incomplete named checkout each return a typed `ContentError`; none falls back to another source. `ContentLock` loads and atomically stores the lock.
- The content resolver's hardening (#8378 review): a checkout is detected only at the enclosing repository root (the walk stops at the first `.git`), and is trusted only with a `.git` marker, a `Cargo.toml` holding a `[workspace]` table and, on unix, a root, `.git` and `Cargo.toml` all owned by the current effective uid in a root that is not world-writable (group write is allowed), so a tree planted under a shared directory such as `/tmp` is never served, not even to root (`ContentError::UntrustedCheckout`). A bundle is refused as `BundleCorrupt` for a duplicate entry (`./a` and `a` included), and as `BundleTooLarge` over `MAX_BUNDLE_BYTES` (64 MiB), `MAX_UNPACKED_BYTES` (256 MiB) or `MAX_BUNDLE_ENTRIES` (20,000). `MAX_UNPACKED_BYTES` counts each entry's size as tar reads it, a pax `size=` override included, and the decompressed stream itself is capped at that plus 4 KiB per permitted entry, so oversized pax or GNU long-name records are refused too. Dev mode serves only regular files reached through real directories; a symlink, a directory or a dot-file is `NotFound`. `DevOverride`, `ResolveOptions` and `ContentSource` are `#[non_exhaustive]`; build options with `ResolveOptions::new`.
- `integrity::Sha256Digest` (feature `integrity`) parses a digest or a `sha256sum` sidecar line, hashes bytes or a file, and verifies against a pinned digest. It is the one sha256 implementation; trusty-installer's pinned downloads now call it (#8378).
- `content::resolve` refuses a bundle whose `bundle-manifest.toml` declares a
  `schema_major` newer than `SUPPORTED_SCHEMA_MAJOR` (1) with the new
  `ContentError::UnsupportedSchema`, and refuses a manifest with no
  `schema_major` as `BundleCorrupt` (ADR-0064 PHASE_3 (iv)). The major is
  read before the rest of the manifest, so a newer layout that renames a key
  is refused as `UnsupportedSchema`, not as `BundleCorrupt`.
- `content::validate_tag` is public, so a caller can refuse a malformed
  `content-vX.Y.Z` tag before it builds a download URL from it.
- `uds::server::request_peer_pid()` returns the kernel-reported pid of the
  process whose request a socket handler is serving, or `None` outside a
  socket dispatch. A handler can bind a privilege to the caller's process
  instead of a caller-written parameter (#8531).
- `uds::server::request_peer()` returns that pid with the instant the
  connection was accepted, stamped before the request frame is read, so a
  consumer can refuse a process that took the pid over later (#8531).

### Fixed

- The `bug-capture` error store (`errors.jsonl`) no longer grows without bound. The live file rotates to `errors.jsonl.1` at 4 MiB and at most two rotated files are kept; an oversized pre-fix file keeps only its newest 4 MiB when first rotated. When a rotation fails, the store stops writing to disk and counts the refusal (`ErrorStore::refused_disk_writes`) instead of growing the file; records stay in memory and the next append retries.
- Concurrent writers no longer corrupt `errors.jsonl`. Each record is written as one full line in a single append, so records from separate processes cannot fuse into one line.
- A malformed line in `errors.jsonl`, including invalid UTF-8, is skipped and counted (`ErrorStore::corrupt_lines_skipped`) and no longer empties the whole read. Readers also load records from the rotated files.
- Compacting an oversized pre-fix `errors.jsonl` no longer loses records that other processes append while it runs. The live file is renamed aside first, so new appends start a fresh file, and bytes written through an already-open descriptor are copied into the compacted slot. When the compaction fails, the whole file moves into `errors.jsonl.1` instead; no failure path deletes a record.
- `ErrorStore::append` no longer holds the store lock while it waits for the rotation lock or writes to disk, and that wait is capped at 50 ms instead of 2 s. A stuck rotation-lock holder no longer delays every other ERROR event and every reader of the store.
- Reading a store while it rotates no longer returns the same records twice, so the multi-store bug-report view no longer double-counts them.
- The search-index registry confirm poll (feature `search-index`) now reads its deadline from an injected clock, so its test drives the poll schedule on a stepped clock instead of the wall clock. The test no longer flakes when one slow registry read under CI load spends the whole deadline (#8284). Production behaviour is unchanged.
- `uds::rpc` clients no longer fail an exchange with `half-close … Socket is not connected (os error 57)` on macOS when the daemon replies and closes before the client shuts down its write side. `ENOTCONN` from that shutdown now means the peer already closed, and the response read decides the outcome: the buffered reply, or `NoResponse` (#8464). This was the intermittent `memory_verbs_socket` failure in `tm memory recall|remember|note`.
- `memory_core`: a palace redb write transaction that stalls past its deadline is rolled back instead of committed, so it releases redb's write lock and the palace commit-order guard and the next writer proceeds. The deadline lives in the new shared `store::write_deadline::DeadlinedWrite`, checked between ops and before commit on every kg.redb write and on the vector store's `compact_orphans` / `unalias` sweeps. The abort surfaces as the typed `WriteTxnError::DeadlineExceeded` (also `HnswStoreError::WriteDeadline`), including to every caller queued in the aborted `KgWriter` batch, and is logged at warn with the palace id and how long the lock was held. Default 30 s, overridable with `TRUSTY_WRITE_TXN_DEADLINE_SECS`; a value of zero or at/above the write-pipeline ceiling or the write-lock wait (`TRUSTY_WRITE_LOCK_TIMEOUT_SECS`) falls back to the default with a warning logged once per process. The write-pipeline ceiling's floor warning is also logged once per process now that it is read on every write transaction. A stall inside one redb call (one op, or `commit()`'s fsync) still cannot be interrupted (#8749).
- `memory_core`: a writer that gives up waiting now fails with the typed `timeouts::WriteTimeout` — `LockWait` for the palace write mutex, `PipelineBudget` for the write-pipeline ceiling — with the same message text as before (#8749).

### Changed

- The `embedder-test-support` feature no longer implies `embedder`. On its own it compiles nothing and pulls no ONNX; it exposes `MockEmbedder` and `seed_shared_embedder_with_mock` only alongside `embedder` or `memory-core`. A crate that enabled `embedder-test-support` alone to get the embedder must now name `embedder` as well — every in-workspace consumer already does.
- `content::DEV_CLASS_SOURCES` now lists bundle destinations under the three content classes, `agents`, `skills` and `instructions` (owner ruling 2026-10-01, #8378). The former classes `output-styles`, `sm_instructions` and `harness_understanding` are served as `instructions/output-styles/`, `instructions/sm_instructions/` and `instructions/harness_understanding/`, read from the same crate directories as before. In a checkout, `ResolvedContent::list("instructions")` includes those subfolders and `list("instructions/output-styles")` lists one of them; `read("output-styles/…")` now finds nothing in a checkout or in a bundle built after this change, and `list("output-styles")` returns the new `ContentError::UnknownClass` in both backings, as does any first path segment other than the three classes.

### Removed

- BREAKING (public API): deleted the `symgraph::server` module (`AppState`, `router`, `serve`, `DEFAULT_PORT`, `ApiError`) and the `symgraph-server` cargo feature. The module bound `0.0.0.0` and had no caller in the workspace; only the console may bind TCP (ADR-0032). Refs [#8926](https://github.com/bobmatnyc/trusty-tools/issues/8926)

## [0.52.7] — 2026-09-28

### Breaking

- trusty-common 0.52.7 ships a public-API break under the internal numbering
  policy (owner ruling 2026-09-26); recorded in `scripts/semver-accepted-breaks/trusty-common-0.52.7.txt` (Refs #8699).

### Added

- `daemon_guard::start_in_new_session(&mut Command)` makes a spawned process lead a new session (`setsid` in a `pre_exec` hook, Unix; a no-op elsewhere), for a daemon start that needs its own stdio or cwd and so cannot use `spawn_detached`. Combined with `Command::process_group` the spawn fails with `EPERM`, because a group leader cannot call `setsid` (#8783).

### Fixed

- Tests that write `HOME`, `OLLAMA_HOST` or the memory-core timeout knobs now share one serialization domain with every other writer and reader of the same variable: every `HOME` reader and writer in the lib tests (`update`, `workspace_layout`, `bin_resolve`, `launchd`, `catchup`, `search_index`, `embedder`) holds `data_dir::ENV_LOCK`, `update/tests.rs`'s private lock is gone, `memory_core::timeouts` takes the same lock, and the `OLLAMA_HOST` writers share `dotenv_credential_env` (#5937). Test-only.
- The env-lock ratchet now accepts only the exact path `crate::data_dir::ENV_LOCK` (or a `use` of it) and fails on any new private env mutex in the lib target (#5937). Test-only.
- `FileKeyStore::try_get` now returns an `Io` or `Toml` error when the credential file exists but cannot be read or parsed, instead of reporting the credential as absent. A missing file still reads as an empty store, and `get` keeps its `None`-on-failure contract (#8569).
- `FileKeyStore::set` and `unset` now hold an exclusive advisory lock on a `0600` `credentials.toml.lock` beside the store across the read, modify and atomic write, so concurrent writers in separate processes no longer lose each other's keys. A writer waits at most 10 seconds for a live holder, then fails with a `TimedOut` I/O error; the kernel releases the lock when a holder process dies (#8569).
- The stdio embedder client now restarts a sidecar that answers only requests that have already timed out. Only a reply to a still-pending request resets the wedge counter or re-arms the call deadline; a late or orphan reply does neither. Before this, a sidecar working through abandoned requests at high CPU reset the counter on every late reply and never tripped the three-timeout wedge restart (#8600).
- With several embed requests in flight, a sidecar that never answers the oldest one while it keeps answering newer ones now times the oldest out and trips the wedge restart. The call deadline belongs to the oldest pending request and re-arms only when that request resolves or times out, and only a reply that resolves the oldest pending request resets the wedge counter. Before, every reply to a newer request re-armed the shared deadline, so the stuck request never timed out (#8600).
- `PersistedDreamStats::save` now publishes `dream_stats.json` through `atomic_file::write_atomic` (sibling temp file, `fsync`, rename) instead of a truncating `fs::write`. A concurrent `load` no longer reads an empty or partial file (`EOF while parsing a value`), and a failed save leaves the previous snapshot intact (#8733).
- `atomic_file::write_atomic` now stages each call in its own `<name>.<pid>.<n>.tm-tmp` file, opened with `create_new`, instead of one shared `<path>.tm-tmp`. Two concurrent writers to one path each publish a complete file, and neither fails with `ENOENT`. Before, one writer could truncate the other's staging file, so a partial file was published. This covers every caller: the dream stats snapshot, `codex_config`, and the `tm doctor` LaunchAgent repair (#8733).
- `atomic_file::write_atomic` creates its staging file with mode `0600` on Unix, so a copy stranded by a crash between the write and the rename is owner-only. The published file keeps the target's existing mode, and a new target still gets the plain-create default (`0666 & !umask`) (#8733).
- Two daemons binding the same socket through `uds::bind_singleton_hardened` at the same time can no longer both succeed. The whole probe, takeover and bind now runs under an exclusive lock on `<socket>.lock`; a second binder that finds the lock held refuses with the new `UdsSecurityError::BindInProgress`, and one that cannot take the lock refuses with `UdsSecurityError::BindLock` instead of binding unlocked (refs [#8759](https://github.com/bobmatnyc/trusty-tools/issues/8759))
- The singleton bind lock at `<socket>.lock` is never followed through a symlink, and a lock path holding anything but a regular file (a symlink, directory or FIFO) refuses the bind with `UdsSecurityError::BindLock` naming that path, so a planted link can no longer make the bind create or lock a file elsewhere (refs [#8759](https://github.com/bobmatnyc/trusty-tools/issues/8759))
- A daemon started through `daemon_guard::spawn_detached` or `spawn_current_exe` (and their `_forwarding_parent_link` forms) now starts in its own session (`setsid`, Unix), so a SIGKILL or Ctrl-C aimed at the spawning CLI's process group no longer kills it (#8783).
- A detached `uds::UdsServiceSupervisor` child (`SupervisorConfig::with_detached`, used for the on-demand trusty-analyze daemon) now starts in its own session too, so it outlives a group kill or Ctrl-C aimed at its caller. A supervised child stays in the caller's group (#8783).
- The dream concurrency tests no longer read a peak of 3 against the cap of 2. `the_in_flight_gauge_counts_a_held_cycle` enters the process-wide in-flight gauge without a permit, so it now shares the `dream_permits` serial key with `ten_palaces_never_exceed_the_concurrency_cap` and `dream_permits_cap_concurrent_holders`. A test-only reset also rebases the peak mark before the cap test measures (#8835). Test-only.
- `dream_cycles_peak_in_flight`'s doc comment linked `reset_dream_cycles_peak_in_flight_for_test` as an intra-doc link; that helper is `#[cfg(test)]`-only, so a non-test rustdoc build (the release pre-publish gate) never sees it and the link reported broken, failing both the rustdoc intra-doc-link gate and `check_contracts.sh` (Refs #8835). The reference is now plain backticks, no behaviour change.

### Changed

- Tests: nine previously `#[ignore]`d tests (filesystem, redb, fail-open, `cargo` probe) now run by default; the two recall-ranking tests use the real ONNX embedder in the pre-publish gate instead of silently seeding the mock; every remaining ignored test states its reason (refs #8787 audit).

## [0.52.6] — 2026-09-27

0.52.5 was tagged but never published.

### Added

- `memory_core::maintenance_log`: every drawer deleted by dream dedup, content prune, prune, room consolidation, `purge_expired` or the palace-open TTL sweep is appended to `<palace data_dir>/maintenance_deletions.jsonl` with the palace, drawer id, reason, pid and, for dedup, the surviving drawer id and cosine score. The journal rotates once at 4 MiB; the size check, rotation and append run under a cross-process lock, so concurrent writers never discard a generation. If the lock cannot be taken or the rotation fails, the record is appended without rotating. A failed append leaves the deletion in place and logs the full record at `error`. User deletions through `PalaceHandle::forget` are not recorded; maintenance paths call the new `PalaceHandle::forget_for_maintenance` (#8732).

### Fixed

- `memory_core`: a process that loses the maintenance lease now reports the holder's pid. Before, a loser that arrived between the winner's lock and its pid write reported no pid ("pid unknown") or the previous holder's stale pid. The lock attempt and the pid write or read now run under a sidecar `<data_root>/maintenance.lock.gate` lock, polled for at most 500 ms; past that bound the election proceeds ungated and only the reported pid can be missing (#8733).
- `memory_core`: dream passes and the open-time TTL purge run in at most one process per data root. A new `MaintenanceLease` holds an exclusive `flock` on `<data_root>/maintenance.lock` for the holder's lifetime; `PalaceRegistry::with_maintenance_lease` gates the dream loop and every registry open on it. A non-holder retries each tick and takes over when the holder exits. A lock file that cannot be created fails closed with a warn. The holder logs its pid at warn and writes it into the lock file (#8733).

## [0.52.4] — 2026-09-26

### Fixed

- A palace reopen no longer waits on a write transaction that never finishes (#8314). The vector store's open is write-free once the file is initialised, and the open-time expired-drawer sweep waits at most 2 s for its deletes before the open proceeds, logging an error that names the palace and the operation. A read that has to reopen an evicted palace now answers with the last committed data instead of hanging.
- The registry's reopen path no longer waits on a stuck write either (#8314). Room backfill and default-wing seeding at open begin no write when every row already exists, and otherwise run under the same 2 s bound; a skipped row is written on a later open.
- Repeated reopens behind a stuck write no longer park one more helper thread each (#8314). At most one open-time write per database is outstanding; later opens skip their maintenance writes and log a warning until it finishes.
- A write that exceeds its pipeline budget now logs an ERROR naming the palace and the `remember` operation, not only an error returned to a client that may already have given up (#8314).

## [0.52.3] — 2026-09-25

### Fixed

- The memory secret filter (`check_secret`) no longer refuses relative source paths whose file or directory names are long CamelCase identifiers made of letters only, such as `src/main/java/com/example/ReservationForecastAdjustmentServiceImpl.java`. These paths were most of the memories a kuzu-memory import refused ([#277](https://github.com/bobmatnyc/trusty-tools/issues/277), [#8589](https://github.com/bobmatnyc/trusty-tools/issues/8589))
- A file name such as `BituKura.java` or `Oauth2ClientRegistration.java` now stores when its extension is 1 to 5 lowercase letters or digits and every word of its name opens with a capital (an acronym of up to 5 capitals counts), averages at least 4 letters, and the letters are at least 27% vowels, with at most one digit group and one single letter per `-`/`_`/`.` piece. A lowercase first word (`getUserId.java`), an acronym plus a short word (`GTSBejm.java`), and a name with a vowel-free word (`Http2ClientPool.java`) are still refused, because random keys take those shapes ([#277](https://github.com/bobmatnyc/trusty-tools/issues/277))
- A long CamelCase name now needs 27% vowels instead of 30% ([#277](https://github.com/bobmatnyc/trusty-tools/issues/277))
- These shapes now store: a GitHub noreply email (`12345+login@users.noreply.github.com`); `KEY=<url>` where the URL passes the ordinary-URL test and has no `user@` or `user:pass@`; an npm `name@1.2.3` path segment with a lowercase name and a semver version; and a ticket key with a CamelCase title (`AB-1234-FixRateLoader`) ([#277](https://github.com/bobmatnyc/trusty-tools/issues/277))
- Google Docs, Sheets, Slides and Drive URLs (`https://docs.google.com/spreadsheets/d/<id>`) now store. The document id is admitted only in its URL position on `docs.google.com` or `drive.google.com`, and only at a length Google issues (19, 28, 33 or 44 characters, or an 86-character `2PACX-` published id). A bare id is still refused ([#8589](https://github.com/bobmatnyc/trusty-tools/issues/8589))

### Changed

- The memory secret filter (`check_secret`) no longer refuses a path for the shape of a short file name. A `<stem>.<ext>` file name whose stem is 19 characters or fewer now stores whatever its word shape (`GTSBejm.java`, `getUserId.java`, `Http2ClientPool.java`), provided each `-`/`_`/`.` piece of the stem has at most one digit group and one single letter, and the stem plus every other path segment, before or after it, that is not plain lowercase adds up to at most 19 characters. A provider-prefixed or AWS-key-id stem, a stem of 20 or more characters, and a short stem beside mixed-case segments that reach credential length are still refused. In a kuzu-memory import dry run this admits 2,163 of the 3,057 memories the filter still refused ([#8589](https://github.com/bobmatnyc/trusty-tools/issues/8589))

### Security

- The memory secret filter (`check_secret`) now screens the key of a `KEY=value` token the way it screens a bare token. A random 40-character key in front of a path, such as `<key>=src/main.rs`, was admitted because only the key's characters were checked; it is now refused ([#8589](https://github.com/bobmatnyc/trusty-tools/issues/8589))
- The value of a `KEY=value` token is now screened the same way. A credential-shaped value with no `/`, such as `TOKEN=<base62 key>` or `TOKEN=<base64>==`, and a token with an empty key were admitted, although the value alone is refused; they are now refused. Ordinary values such as `LOG_LEVEL=debug`, `PORT=8080` and `RATE_SRC=src/main.rs` still store ([#8589](https://github.com/bobmatnyc/trusty-tools/issues/8589))

## [0.52.2] — 2026-09-25

### Documentation

- `KnowledgeGraph::assert_sync`, `upsert_drawer_sync` and `store` docs no longer cite the removed `kuzu_migrate` tests; their `Test:` pointers name the room-backfill and Tier C tests that call them.

## [0.52.1] — 2026-09-23

### Added

- `tmux::exact_session_target`, `exact_window_target`, `exact_pane_target`, `shell_exact_session_target`, `shell_attach_command`, `is_immutable_id` and `check_session_name` are the one place a tmux target is spelled. They normalize `:` and `.` in a session name to `_`, matching the name tmux actually stores (#8443).
- `TmuxTarget::try_session`, `TmuxTarget::validate`, `TmuxCommand::validate_targets` and `TmuxTargetError` let a caller refuse an empty session name before tmux runs (#8443).

### Fixed

- Every tmux `-t` target that `tmux::tmux_argv` and `TmuxTarget::as_target` render is now exact: `=<name>` for the session verbs (`has-session`, `kill-session`, `rename-session`, `list-windows`, `set-environment`) and `=<name>:` for the window and pane verbs (`list-panes -s`, `send-keys`, `capture-pane`). A bare name let tmux prefix-match `tm-cto` onto a live `tm-cto-reports` and kill it. `$N`, `@N` and `%N` ids pass through unchanged (#8443).
- An empty session name (or `=` alone) no longer renders `=:`, which tmux resolves to the current session; it renders a target that matches nothing, and `TmuxCommand::validate_targets` rejects it (#8443).

## [0.52.0] — 2026-09-23

This release lowers the tmux scrollback limit from 100,000 lines to 10,000. The lower limit removes the keystroke lag in tm sessions ([#8404](https://github.com/bobmatnyc/trusty-tools/issues/8404)).

### Added

- `load_average` module (feature `load-average`): the kernel's 1/5/15-minute load average from `getloadavg(3)` on macOS/BSD and `/proc/loadavg` on Linux, as a `Result` that never substitutes a guessed value for a failed reading. Builder admission needs a sustained saturation measure, which `host_metrics`' instantaneous `CpuMetrics::usage_pct` is not. Adds no crate to the lockfile (#8261).

### Fixed

- `launchd_secrets`'s module doc no longer links to the private `plist` submodule, which rustdoc could never resolve (#8236).
- The shared Unix-socket client retries a transient dial a bounded number of times instead of surfacing the first `ENOENT` / `ECONNREFUSED` / `ENOTCONN` as a hard failure. Three attempts with a 20 ms doubling backoff by default; `uds::ConnectRetry` and `uds::send_framed_request_retrying` let a caller state its own bound. Every attempt logs through `tracing`, and an exhausted retry returns `UdsRpcError::ConnectRetriesExhausted`, naming the socket, the attempt count and the last OS error. `UdsRpcError::is_dial_failure` is the predicate that spans that wrapper and the bare `Dial` variant (#8267).
- Half-closing the write side is its own failure now, `UdsRpcError::HalfClose`, and is never retried. `UdsRpcError::Write` covers the `write_all` + `flush` phase only, where a failure provably leaves the peer without a newline-terminated frame. Folding the two together would have let a retry re-send a request the daemon had already dispatched (#8267).

### Changed

- `DEFAULT_TMUX_HISTORY_LIMIT` is now 10,000 lines, down from 100,000. The larger value, with a long pane history, gave every tmux pane on the host seconds of lag per keystroke. `tmux.history_limit` in `~/.trusty-tools/trusty-mpm/config.yaml` still overrides it, with the 1,000-line floor unchanged (Refs [#8404](https://github.com/bobmatnyc/trusty-tools/issues/8404)).

### Security

- `credentials::resolve_env_var_bounded` is the one credential read a daemon may make: process environment, then `.env.local`, then the credential store. `.env` is deliberately not a tier — it is a committed file, and a credential in one is the same defect as a credential in a LaunchAgent plist (#8236).
- Every resolution failure is now a typed `SecretResolveError` naming the variable and a value-free error KIND — absent, unregistered, timeout, or the store's own failure class — so a caller can tell "nothing is configured" from "the keychain refused". No arm falls back to a default or a stale value.
- Store reads are bounded at 3 seconds, single-flight per key, and negative-cached for 45 seconds, with the reading thread detached rather than cancelled. Under launchd a rebuilt binary's first Keychain read blocks on a SecurityAgent dialog; the caller now gives up while the read keeps waiting, so a late approval still counts (#8236).
- `credential_registry` is ungated, so the LaunchAgent plist scanner names a credential by registry membership rather than by a suffix guess on every feature set. Plist rewrites go through a new `atomic_file::write_atomic`, which fsyncs the temp file before the rename and the directory after it, so an interrupted repair cannot leave a half-written plist and a power loss cannot lose the published one.
- `atomic_file::write_atomic` refuses a symlinked target. `rename(2)` replaces the link itself, so writing through one would sever an operator's symlink and silently leave the real file stale.
- A store read that succeeds now clears that key's negative-cache entry instead of waiting out the 45-second window. A Keychain approval that lands after the caller gave up is picked up by the next resolve, which is what detaching the reader was for; previously the cached timeout discarded it.
- A resolution failure reports whether it came from the negative cache or from a fresh read, so "approve the dialog" and "the suppression window is still open" are distinguishable by the caller.
- That retirement now holds under concurrency: the negative-cache write and the outcome publish share one critical section, so a caller whose bound elapsed can no longer record a `Timeout` after the reader cleared one and leave a stale entry suppressing reads for the full 45 seconds while the approved value was already in hand.
- Generated launchd plists no longer carry credential values. `LaunchdConfig::render_plist` drops any `EnvironmentVariables` entry whose key names a credential (logging the key, never the value) and refuses a `ProgramArguments` entry carrying a credential-shaped value — a plist is user-readable, so anything written there is readable by every process running as the user and by every backup (#8236).
- New `launchd_secrets` module: credential-key and credential-value detection, the renderer's strip, and `scrub_plist_credential_env` for rewriting an already-installed plist in place. A plist it cannot parse is an error, never a silent "clean".

### Documentation

- `write_atomic`'s `Test:` pointer now sits in the Why/What/Test section, not inside its `# Code Contract` block, so the contract check computes a verdict again. `contracts.json` now carries the `write_atomic`, `is_credential_env_key` and `strip_credential_env` contracts. (#8236)

## [0.51.1] — 2026-09-18

### Changed

- `HostSampler::sample` now refreshes disk metrics on their own slower cadence (`DISK_SAMPLE_INTERVAL_SECS`, default 15 s) instead of every call, serving the cached `DiskMetrics` in between; CPU, memory and network keep the 1 s cadence. The first sample always refreshes. New `HostSampler::with_thresholds_and_disk_interval` sets the cadence explicitly.

## [0.51.0] — 2026-09-16

### Added

- `catchup::session_refs` — the read side of ADR-0062 session-history refs
  (refs [#7830](https://github.com/bobmatnyc/trusty-tools/issues/7830))
  - `ensure_fetch_refspec` registers `+refs/tm/sessions/*:refs/tm/sessions/*` on
    `remote.origin.fetch` idempotently; without it a plain clone sees no session
    refs at all
  - `list_session_refs` is the `git for-each-ref` aggregator over
    `refs/tm/sessions/**`
  - `hydrate_session_cache` rebuilds `.trusty-mpm/sessions/` from each ref's tip
    tree, synthesizing the `sessions-log.jsonl` pause line that attributes each
    restored snapshot, and never overwriting a file already on disk
  - `refs/tm/sessions/**` has no server-side access control, so hydration reads
    exactly ONE ref — the caller's own `SessionRefTarget` — rather than every
    ref under a matching user id. A self-consistent sibling ref pushed under the
    victim's login would otherwise be materialized, and a future-dated snapshot
    with a matching `## Tmux Window` body wins the resume's newest-first pick
  - within that ref, only the single `session-*.md` the commit names is written,
    at a path that session may own; the tree is never walked and the
    `Session-Id` trailer is never read, so a ref carrying `sessions-log.jsonl`
    or a second blob changes nothing on disk
  - a checkout with no `origin` is refused before any config write — adding the
    refspec there used to create a phantom `origin` with an empty URL

### Fixed

- `file_lock` acquisition is bounded instead of blocking forever. A holder that
  is wedged rather than dead — SIGSTOP'd, stopped in a debugger, blocked on a
  network-mounted `$HOME` — used to hang every writer of the guarded file with
  no output; acquisition now retries up to `DEFAULT_LOCK_TIMEOUT` (10s) and then
  fails with an `io::ErrorKind::TimedOut` error wrapping the new `LockTimeout`,
  which names the sidecar and, when the sidecar records one, the holder's pid.
  New `with_exclusive_lock_timeout(path, timeout, f)` takes the bound from the
  caller for non-interactive writers; `with_exclusive_lock` delegates to it at
  the default, so no caller needs a change (#7762).
- `cargo clippy -p trusty-common --features memory-rpc --all-targets -- -D
  warnings` no longer fails on dead code in `uds_mock.rs`. `BlockingMockDaemon`
  and `spawn_blocking_at` are used only by `search_index`'s synchronous test
  rigs, which live behind the `search-index` feature; `memory-rpc` pulls in
  the whole `uds_mock` module (via `uds`) without pulling in `search-index`,
  so those two items were unconstructed. They now carry their own
  `#[cfg(feature = "search-index")]` gate (#7765).
- `file_lock`'s module doc links to `DEFAULT_LOCK_TIMEOUT` and `LockTimeout`
  now resolve at rustdoc's default (no-feature) documentation pass. Both
  links previously relied on ordinary intra-doc resolution, which rustdoc
  attributes to the merged doc block at the `pub mod file_lock;` declaration
  site rather than the module's own scope; explicit reference-link
  definitions (matching the existing ones for `with_exclusive_lock` and
  `lock_path`) sidestep that misattribution (#7910).

## [0.50.0] — 2026-09-13

### Added

- `inference::providers::local` probes the local model server before every request, so an unreachable or wedged Ollama fails inside a one-second budget with an `InferenceError::Transport` naming the endpoint instead of hanging on a client that carried no timeout. The probe itself is the new unconditional `local_probe` module, shared with `chat::auto_detect_local_provider` — one implementation and one `LOCAL_PROBE_TIMEOUT`, so the two callers cannot drift. This is the capability `ChatProvider`'s ecosystem had and `InferenceAdapter` lacked, and a prerequisite for migrating trusty-search and trusty-memory off `ChatProvider`
- `local_probe` gained `list_models` (the served model ids, from the same `/v1/models` request the liveness probe issues) and `local_host` (the one reader of `OLLAMA_HOST`), so a caller that needs the catalog or the host no longer keeps its own HTTP call or its own default. `config keys test local` now answers what an operator actually asked — whether the local model server is up, as the new `ProbeOutcome::Reachable` naming the endpoint, or a failure carrying the probe's own text — instead of Bedrock's "authenticates via the AWS credential chain", which it inherited by being keyless
- `inference::bedrock` exposes the three pieces a consumer with its own Converse call path needs: `resolve_bedrock_region` and the pure `resolve_region_from` walk behind it, the `DEFAULT_REGION` constant, `BedrockAdapter::client` (the lazily-built Converse client), and `BedrockAdapter::with_client` (an injection seam for a pre-built, credential-free client). trusty-review's `BedrockProvider` routes through these instead of resolving the region and building an AWS client itself
- `ChatRequest` carries `response_schema: Option<StructuredOutput>`, so a caller can constrain a response to a JSON Schema instead of describing the schema in prose and hoping the model complies. `StructuredOutput` is dialect-free; the adapter renders it — the OpenAI-compatible family (openrouter, fireworks, openai, together, atlascloud, and the local wrapper) sends `response_format: {type: json_schema, json_schema: {name, strict, schema}}`, translated once in `OpenAiCompatAdapter::wire_body` so the buffered and streaming paths cannot disagree, and Anthropic-direct sends `output_config.format`, which carries the schema alone. Bedrock's registry `structured_output` flips to `false`: the Converse API has no equivalent parameter. A schema sent to a provider whose registry flag is `false` is the new `InferenceError::UnsupportedCapability{provider, capability}`, raised before any network call — including before the Local adapter's liveness probe — rather than dropped in silence. The field is `#[serde(default, skip_serializing_if = "Option::is_none")]`, so a request serialised before this change round-trips byte-identically. Refs #5588
- `log_drain` gains destination-side pruning (#6536, Phase 4 of #6533): `LogDestination::delete` (implemented for `ObjectStoreDestination`, idempotent — deleting an already-absent key is `Ok(())`), `DrainManifest::prunable`/`remove_entry`, and the two entry points `prunable_candidates` (read-only: manifest-confirmed object keys at least a given age) and `prune_confirmed` (deletes each surviving key and drops its manifest entry in the same save). Nothing here decides retention or debounces the delete — that stays the caller's, per the module's existing "the core does not schedule" stance.
- Fix round (#7154): `prune_confirmed` now refuses a confirmed prune batch outright — deleting nothing that tick — when it exceeds `PRUNE_BATCH_COUNT_CEILING` (500 entries) or more than `PRUNE_BATCH_FRACTION_CEILING` (50%) of a manifest over `PRUNE_FRACTION_FLOOR` (20) entries, reporting the refusal via the new `PruneOutcome::refused`/`PruneRefusal`/`PruneRefusalReason`. Also: `FailingDestination` in the test suite now injects a `delete` failure alongside its existing `put` injection, proving a failed delete keeps both the object and its manifest entry.
- **`log_drain::single_source` consolidates the single-project drain shape
  trusty-agents and trusty-code each reimplemented (#6537).** New
  `SingleSourceSection` (the 8-field `[log_drain]`/`log_drain.yaml` shape),
  `resolve_single_source`, `DrainOutcome`, and `run_tick` give every
  single-project daemon one resolver and one scheduler tick instead of a
  per-crate copy; each consumer keeps only its file-format adapter (a TOML
  section or a standalone YAML file) and names its own crate/include glob.
  `run_tick` takes the local idempotency-manifest-cache directory as a
  parameter rather than resolving it internally, so callers (and their
  tests) never touch a real home directory implicitly. trusty-mpm's own
  multi-source `sources[]` resolver is not part of this consolidation — see
  epic #6533's follow-up.
- `uds::sse`, behind the `axum-server` feature: renders one framed JSON-RPC
  stream as the Server-Sent Events a browser reads — `sse_response`, `sse_tail`,
  `sse_data`, the 20-second `SSE_HEARTBEAT_INTERVAL` and the 64-item
  `SSE_BUFFER`. Hoisted verbatim out of `trusty-console`'s crate-private
  `uds_sse` so a second UI crate bridging a webview onto a daemon socket shares
  it rather than carrying a third copy
  ([#6637](https://github.com/bobmatnyc/trusty-tools/issues/6637)).
- `control_bus::HarnessPayload::Action`, carrying the six-kind `ActionEvent` taxonomy (`Workflow`/`Agent`/`File`/`Tool`/`Session`/`Inference`) and its supporting types (`ActionMeta`, `Actor`, `ObjectRef`, `ObjectType`, `PathRef`, and five phase enums) per DOC-73 §3.2. Additive: an old subscriber matching on `domain` alone skips an `action` frame cleanly.
- `control_bus::PushClient` (behind the `uds` feature, unix only): the buffered producer-side UDS transport to trusty-console's event-bus ingest socket (DOC-73 §4.2). `send` is synchronous and never blocks the producer; it enqueues into a buffer bounded by BOTH a frame count (default capacity 4096) and a cumulative byte budget (default 8 MiB, `DEFAULT_PUSH_BUFFER_BYTES`), dropping the oldest frame on either overflow and counting every drop. `flush` dials console ONCE for the whole drain — not once per frame — writes every buffered frame down that one connection, then half-closes; it stops and re-queues the first failed frame. `ObjectRef.label`, `PathRef.path`, and `PathRef.diff_ref` now carry a doc note that producers must scrub free text through `credentials::scrub_secrets` before setting them, and `EventId`'s module doc notes its UUIDv7 timestamp is redundant with `HarnessEvent.at`.
- `control_bus::HarnessEvent` now carries `id: EventId` (a UUIDv7 minted by the emitting process) and `parent_id: Option<EventId>` (the call-graph edge; `None` for a root), per DOC-73 §3.1. Both fields carry `#[serde(default)]`, so an event serialized before this change still deserializes: a missing `id` mints a fresh one, a missing `parent_id` becomes `None`. `uuid` is now a mandatory dependency of this crate rather than optional (it was previously gated behind `rpc`/`daemon-token`/`session-naming`/`symgraph-parser`/`memory-core`/`tickets`); those features no longer need a `dep:uuid` entry since the dependency compiles unconditionally now. This is a public API change to an existing struct's field set — adding two required public fields to `HarnessEvent` — which is a MINOR-level break under Cargo's 0.x rule; the crate version is not bumped in this PR (#6847).
- `sys_metrics::dir_allocated_bytes` measures a directory's allocated on-disk size (`st_blocks`), the figure `du -s` reports, rather than the sum of file lengths — redb's sparse preallocation put the apparent size 36% above `du` on a 1.7 GB palace store. `sys_metrics::self_memory_breakdown` reports the calling process's heap / file-backed / compressed split from macOS `TASK_VM_INFO`, so a large footprint can be diagnosed instead of merely reported.
- `inference::pricing` now prices the Claude 5 Fable/Mythos tier: any slug containing `claude-fable` or `claude-mythos` (so `claude-fable-5`, `claude-fable-5-1` and `claude-mythos-5-1`, with or without a routing prefix) returns $10.00 input / $50.00 output and $0.25 cache-read per million tokens. That tier names none of `opus`/`sonnet`/`haiku`, so before this it fell through every Claude arm and returned `None` — and a `None` is not cosmetic downstream: trusty-mpm's divert savings ledger declines to write a row for a model it cannot price, so a session running on `claude-fable-5-1` recorded no savings at all (#6972).
- The Fable/Mythos arm is matched before opus/sonnet/haiku, and no existing rate moved. `claude-opus-5` and `claude-sonnet-5` already priced through the bare `claude-opus` / `claude-sonnet` substrings and still resolve to the same figures they did; `claude_5_opus_and_sonnet_keep_their_existing_rates` pins that (#6972).
- `crate_config::save_raw_at` writes caller-supplied bytes to a config path
  atomically — temp sibling, then rename — for a caller that already holds the
  exact text to land and cannot go through `save_at`'s serialise-and-header
  path. `tm issue seed-config` appends its `agents.ticketing` block textually to
  preserve an operator's comments, and now routes that write here instead of a
  truncating `std::fs::write`, so an interrupted seed leaves the existing config
  byte-identical rather than half-written. `save_at` delegates to it, keeping one
  atomic-config-write implementation in the workspace (#7067).
- `parent_death` links a spawned process to its spawner's lifetime: `exit_with_parent` stamps `TRUSTY_EXIT_WITH_PARENT` on a `Command`, and `arm_from_env` inside the spawned program starts a watchdog thread that raises SIGTERM on itself once that parent is gone, forcing the exit only if graceful shutdown has not completed within five seconds. `Drop` on a `Child` handle only reaps while the parent is still executing, so a SIGKILL of the parent leaves the child running forever — the mechanism has to live inside the child. The stamp carries the spawner's pid AND its own process start time, read before the fork, so a pid the OS recycles between the spawn and the child's arming reads as death rather than making the watchdog adopt an unrelated process and wait on it indefinitely. The watchdog holds its SIGTERM until the process has installed a handler for it, up to ten seconds, because arming happens before a daemon registers one and raising into the default disposition would kill the process outright instead of running its shutdown path. `arm_for_named_parent` is the `--parent-pid` variant `trusty-agents` had carried as a private copy, now the same implementation. `daemon_guard::spawn_detached` scrubs the stamp so an inherited value cannot silently arm a detached daemon; `spawn_detached_forwarding_parent_link` and `spawn_current_exe_forwarding_parent_link` are the explicit opt-in for a daemon that must die with whoever started the CLI that forked it (#7085).
- `residency` module (unconditional): `ActiveProjectSet`/`ActiveProject` wire types and `ResidencySnapshot`, the injected-clock freshness state machine every active-project-residency consumer wraps a pulled set in, plus the four `TRUSTY_RESIDENCY_*` env parsers (#7087 slice 1a).
- `mpm_rpc` module (behind the `uds` feature): `fetch_active_projects`/`fetch_active_projects_at` client for the trusty-mpm daemon's forthcoming `mpm.residency.active` method (#7087 slice 1a).
- New `trusty_common::git` module: the workspace's single entry point for
  constructing a `git` subprocess. `git::command()` / `git::command_in()`
  (sync) and `git::tokio_command()` / `git::tokio_command_in()` (async) all
  carry `-c maintenance.auto=false -c gc.auto=0` on argv, preventing a fleet
  of worktrees from independently triggering `git maintenance run --auto`
  repacks against a shared object store (#7171).
- `search_rpc`, the one trusty-search socket client, moved down from `trusty_mpm::daemon::search_rpc` so the two consumers share one implementation (#7237). It exposes `search_socket`, `call_at`, the synchronous `call_blocking` (its own OS thread and runtime, for callers inside a tokio runtime), the daemon's method-name constants, and `SearchRpcError` carrying the daemon's own JSON-RPC code. Behind the `uds` feature, which `search-index` now implies.
- ratchet the lib target's env-mutating tests against `data_dir::ENV_LOCK`. A test that mutates the process environment under a `serial_test` attribute must take the lock too: `#[serial]` and `ENV_LOCK` are different mutexes, so a test holding one still runs inside another test's `setenv` — the race behind the `http_client.rs` flake (#6575) and a 1-in-6 failure in trusty-search. `env_lock_ratchet_tests.rs` scans `src/**`, holds the 19 files that predate the rule in an explicit table, and fails on a new one or on a table row that has become stale. Test-only; no production behaviour changed
- Share bounded image/table attachment types, provider image conversion and session-owned durable image assets across chat transports.
- `host_metrics::mount_for_path` returns the usage of the mount that holds a
  given path, and `host_metrics::select_mount_for_path` exposes the
  longest-prefix selection rule behind it. A caller deciding something about one
  directory — "is the volume this worktree would land on nearly full?" — needed
  that mount rather than the cross-mount aggregate, and nothing offered the
  lookup (#7497).
- The lookup resolves the nearest EXISTING ancestor first, so it answers for a
  directory that is about to be created, and picks the mount by device id.
  The device match is what makes it correct on macOS, where `/Users/...` is
  firmlinked onto the `/System/Volumes/Data` mount and is therefore not a
  lexical child of its own mount point; prefix matching remains the fallback
  where device ids are unavailable (#7497).
- Where a device id IS readable it is authoritative, and a miss returns `None`:
  a path on a filesystem `sysinfo` does not enumerate (NFS, sshfs, some ZFS
  datasets) is reported as UNMEASURABLE rather than measured as `/`. A caller
  decides what that costs; nothing substitutes a wrong number for no number
  (#7497).
- `BM25Index::docs_containing_all` returns the document ids whose postings carry every term in a list, intersecting the inverted index at `O(min df)` instead of scanning the corpus. trusty-search's exact-match floor uses it to generate candidates for a verbatim literal rather than matching a regex against every chunk's content (#7675).
- `memory_rpc::MemoryHealthStatus` reads the `status` of a trusty-memory `memory.health` answer (`Ok`, `Degraded`, `Wedged`, `Unrecognised`, `Missing`), so consumers share one client-side parser and only `ok` reads as healthy. (#7685)

### Fixed

- size the accepted end of a UDS connection with the new `uds::accept_sized`. Only macOS copies a listener's `SO_SNDBUF`/`SO_RCVBUF` onto the sockets `accept` returns, so #6896's listener-only sizing left every server-side socket on Linux at `net.core.wmem_default`
- `uds::sockbuf` splits into `tune_listener_buffers` (strict) and `tune_connected_buffers` (forgiving), and `bind_hardened` calls the strict one. The hung-up-peer classification rests on `getpeername` failing, and `getpeername` always fails on a listening socket — so the single forgiving entry point degraded on the listener to trusting the errno alone, and any `EINVAL` from `setsockopt` would have left `bind_hardened` returning a listener silently sized at the platform default. The strict form has no benign outcome in its return type ([#6896](https://github.com/bobmatnyc/trusty-tools/issues/6896))
- a `getsockopt` read-back failure reports `UdsSecurityError::SocketBufferRead` ("read SO_SNDBUF back: …") instead of borrowing the set-failure message, which named a write the branch never attempted ([#6896](https://github.com/bobmatnyc/trusty-tools/issues/6896))
- `uds` now sizes `SO_SNDBUF` and `SO_RCVBUF` to 1 MiB — an eighth of the 8 MiB frame budget — on both ends of every socket it owns: the listener in `bind_hardened`, each accepted stream in `server::handle_connection`, and the dialled stream in `connect_hardened`. macOS ships those buffers at 8 KiB, so an 8 MiB frame cost roughly 1,100 write-then-drain round trips, each a task park and unpark; on this host the measured in-flight window rises from 8 KiB to 1 MiB, taking that frame from 1024 round trips to 8. The new `uds::sockbuf::tune_socket_buffers` is the single entry point, and a `setsockopt` failure is reported as `UdsSecurityError::SocketBuffer` rather than absorbed into the platform default ([#6896](https://github.com/bobmatnyc/trusty-tools/issues/6896))
- `origin_is_loopback` and `origin_matches_self` reject two authority shapes
  that reached a loopback verdict for a URL connecting somewhere else (#6945).
  The bracketed-IPv6 branch of the shared parser split on `]` and dropped
  whatever followed, so `http://[::1].evil.com` read as host `::1`; and neither
  branch handled userinfo, so `http://127.0.0.1:80@evil.com` and
  `http://[::1]:80@evil.com` read the part before the `@` as the host. The
  parser now returns `None` for any authority containing `@`, and for a
  bracketed literal trailed by anything that is not a `:port`. No well-formed
  `Origin` header or `http_addr` discovery file carries either shape.
- give each `migrations::file_stamp` test its own `tempfile::TempDir`. The old scratch-directory name was `trusty-common-stamp-test-{pid}-{nanos}`, and every test in the module runs in one process, so two tests that started inside the same clock tick shared a directory and overwrote each other's stamp file. Test-only; no production behaviour changed
- `StructuredOutput::openai_response_format` normalizes a strict schema before it reaches the wire, so an OpenAI-family provider no longer rejects the call with `Invalid schema for response_format '<name>': ... 'additionalProperties' is required to be supplied and to be false`. The new `trusty_common::inference::strict_json_schema` returns a copy of a JSON Schema with `additionalProperties: false` and a complete `required` list on every object node, recursing through `properties`, `items` and `prefixItems` in both the single-schema and tuple forms, `$defs`, `definitions`, `anyOf`/`oneOf`/`allOf`, and an object-valued `additionalProperties` — a map-style object keeps its value schema rather than being closed. The caller's own schema value is never mutated. Normalization runs only for a strict directive: with `StructuredOutput::lenient` no provider requires the rules, and forcing every optional property into `required` would narrow a schema whose author asked for best-effort JSON. This is now the workspace's one implementation of strict-mode compliance — `trusty-review`'s `enforce_strict_mode` delegates to it. Refs #7082
- `strict_json_schema` walks `prefixItems`, draft 2020-12's tuple keyword. An object nested under it was previously left open, so a schema using the modern tuple spelling still drew the 400 this normalization exists to prevent. Refs #7082
- `PalaceHandle::open_with_intent` no longer stamps `last_accessed` to the open time — it starts at "never accessed" instead, so a restart's hydration burst (`load_palaces_from_disk` opening every persisted palace) no longer reads as a burst of fresh recalls to `evict_idle`. Every genuine access still calls `PalaceHandle::touch`, which continues to make a handle recent. `PalaceHandle::new` (in-memory / test handles) is unchanged. Slice 0 of #7087.
- `FastEmbedder::embed_batch` now runs ONNX in bounded batches instead of handing fastembed its whole cache-miss list (#7106). It passed `None`, taking fastembed's default of 256 inputs at up to 512 tokens; one attention tensor at that batch is `256 × 12 heads × 512² × 4 B ≈ 9.7 GB` before hidden states and the FFN, which is how one dream cycle took the daemon to 21.3 GB RSS. The peak was set by the batch and not by the corpus, so it was the same size for a 141-drawer palace as for a 365-drawer one. Bounding it here bounds it for every caller — the dream dedup pass, the deferred-embed lane, the write pipeline, `share::import` — rather than one caller at a time.
- `TRUSTY_EMBED_ONNX_BATCH` sets that bound; default 16 (#7106). A malformed or zero value logs a `warn` naming the rejected value and keeps the default, so a typo can never restore an unbounded batch.
- The dream dedup pass chunks at 16 drawers rather than 256, matching the embedder's own ceiling (#7106). The pass checks its `max_cycle_ms` budget between chunks, so a chunk larger than one inference would hide several ONNX runs inside one uninterruptible step.
- Palace-scoped redb databases now open with an explicit 64 MB page-cache ceiling instead of redb's 1 GiB default (#7106). Three redb files per palace against the default 64 resident palaces left a 192 GiB theoretical ceiling that nothing bounded, and the allocator grew into it — the trusty-memory daemon reached 11–23 GB of heap (35 GB peak recorded) from a 233 MB start. The new `redb_cache` module is the single tuning point every memory-core open routes through, overridable with `TRUSTY_MEMORY_REDB_CACHE_MB`; an unparsable value keeps the bounded default and logs a warning naming it, never falling back to redb's 1 GiB. A `redb_cache_bounds` ratchet test fails if any palace-scoped open goes back to a bare `Database::create` / `ReadOnlyDatabase::open`.
- `KnowledgeGraph::community_count` memoises its Louvain partition per adjacency write generation (#7106). The palace roster asks every resident palace for this on every poll and `kg_graph` asks again on every call; each ask previously re-partitioned the whole graph, so a 94-palace roster ran 94 full partitions per poll with no write to justify one of them. A KG write bumps the generation and forces exactly one recomputation. `KnowledgeGraph::community_computations` reports how many partitions a handle has actually run.
- `PalaceRegistry::release_if_unreferenced` drops one cached palace handle when the cache holds the sole reference, so a startup sweep can hand back what it brought in without racing an in-flight recall or dream cycle (#7106). `remove` is unconditional and `evict_idle` is estate-wide and keyed on an idle clock the sweep's own open just reset, so neither could serve this.
- Dream cycles now queue behind a process-wide concurrency bound instead of running one per resident palace at once (#7106). Every path that runs a cycle — the idle loops and the on-demand `palace_dream` / `dream_consolidate_room` tools — acquires a permit from one shared semaphore sized by `TRUSTY_DREAM_MAX_CONCURRENT` (default 2), released on drop so no error or early-return arm can leak one. The transient this bounds was measured at 43 GB on a 61-palace host, because the peak is one cycle's working set times however many cycles run together, and #7115 bounded only the steady state.
- `Dreamer::start_with_shutdown` takes a first-tick stagger, so a cold start spreads the first cycle across the idle window rather than firing every palace in the same second (#7106). Palace k of n waits `idle_secs * k / n` past its first interval and the plain interval thereafter, which keeps the phase offset for the process's life. Deterministic, so a restart reproduces the same schedule.
- The dedup pass embeds in bounded 256-drawer chunks and checks the cycle's `max_cycle_ms` budget between them (#7106). It used to hand a palace's entire corpus to one `embed_batch` call — about six live copies of the corpus at peak, counting the embedder's own — with the budget checked only after that call returned, so a cycle could overrun its budget by minutes in one unbreakable step.
- A dream cycle now clones the drawer table once instead of four times (#7106). The content-prune and prune passes collect victim ids under the read lock, and the closet refresh builds its index straight from the read guard; only the dedup pass, which needs the rows across an await, still snapshots. No lock is held across an await.
- An interactive dream — the `palace_dream` / `dream_consolidate_room` tools — waits at most `TRUSTY_DREAM_PERMIT_WAIT_SECS` (default 30) for a slot and then returns `DreamBusy`, naming the cap and the live count (#7106). The idle loops still wait indefinitely, because nothing is watching them. Without the bound, sharing the new cap would have turned a user-invoked dream into a silent hang behind two idle cycles, and one semantic-consolidation call alone is bounded at 120 s per palace.
- Each dedup chunk's `embed_batch` is bounded by `timeouts::embed_batch_timeout()`, matching every other `embed_batch` caller in the crate (#7106). A wedged embedder would otherwise hold a dream slot indefinitely — the exact blocking the slot exists to bound. A timed-out chunk ends the pass with an error, so no partial stats are written and the permit drops.
- `dream_cycles_in_flight` and `dream_cycles_peak_in_flight` report how many cycles are running and the high-water mark, so a memory spike can be attributed to the dreamer (#7106).
- **The monitor dashboard stopped opening every palace on disk twice a second.** `MemoryClient::palaces` sent `memory.palaces_list` an empty params object, which the daemon reads as `counts: true` — so each 2-second poll opened, hydrated and LRU-pinned every palace on the estate. On the ~94-palace install that prompted the issue that held the registry's 64-slot cache at its ceiling for as long as the monitor ran, a multi-GB floor the daemon never dropped below. It sends `counts: false` now; a palace the daemon already has open still reports real counts, and one it does not comes back flagged `cached: false`, which the existing projection has rendered as unknown rather than as zero since #4682 ([#7125](https://github.com/bobmatnyc/trusty-tools/issues/7125))
  - `MemoryClient::fetch_palace` is unchanged and still opens one named palace for its real numbers
  - `monitor_client_poll_leaves_closed_palaces_closed` (in `trusty-memory/tests/palaces_list_poll_residency.rs`) drives a real daemon through this client and asserts the registry's open-handle count is still zero afterwards — against the previous code it read 6 of 6
- The bare `[`ensure_private_dir`]` link in `private_dir`'s inner doc comment and the bare `[`command`]`/`[`command_in`]`/`[`tokio_command`]`/`[`tokio_command_in`]`/`[`MAINTENANCE_DISABLE_ARGS`]` links in `git`'s now resolve. A module declared as `pub mod x;` merges the declaration site's outer doc with the module's own inner `//!` doc onto one rustdoc page, but a bare link written inside the inner doc resolves against the DECLARING scope (crate root), not `x`'s own — the same failure mode #7162 fixed elsewhere in this crate, missed here because both modules landed after that pass. Fixed with `[`name`]: crate::module::name` link-reference definitions; trusty-common now reports 0 broken intra-doc links (#7157).
- Every intra-doc link in `parent_death` and `redb_cache` now resolves under `cargo doc`'s default rustdoc pass. A module declared as `pub mod x;` with both an outer doc comment at the declaration site and its own inner `//!` doc gets both merged onto one rustdoc page, but links written bare in the inner doc resolve against the DECLARING module's scope, not `x`'s own — so `[`exit_with_parent`]` written inside `parent_death.rs` itself failed to resolve even though the item lives right there. Fixed with `[`name`]: crate::path::to::name` link-reference definitions, the same pattern already used for `GitBackend`/`FakeGitBackend` in `trusty-mpm`'s `provisioner` module. The three genuinely private items `parent_death` referenced this way (`ParentIdentity`, `wait_for_term_handler`, `HANDLER_WAIT`) are now plain code spans, since a private item has no public doc page to link to. `sys_metrics::physical_footprint_bytes` — macOS-only — is also now a plain code span rather than a link that breaks the docs build on every other target (#7157).
- The log-drain manifest cache directory (`<state_dir>/log-drain/<destination>/<cache_key>/`, under `~/.trusty-code/log-drain` and `~/.trusty-agents/log-drain`) is now created at `0700`, atomically (ancestors included), with a pre-existing symlink or non-directory refused rather than followed, via the new shared `private_dir::ensure_private_dir`. The directory records filenames and hashes of what has already left the machine, and gets the same tightening PR #7155 gave the sibling log directories in #6537. `webhook_relay::inbox::Inbox::open` moves onto the same shared helper, closing the gap between its own create-then-chmod and `uds::dir::prepare_socket_dir`'s atomic, symlink-safe pattern. `trusty-code::paths::private_state` and `trusty-agents`' own directory-hardening call sites are unchanged — `trusty-common` cannot depend on either crate — and migrate onto this helper in a follow-up. Refs #7158
- `control_bus::push_client::tests::ten_thousand_sends_with_no_socket_complete_under_one_second` no longer flakes under CI/CPU contention: it now asserts the deterministic buffer-state outcome of 10,000 sends (`buffered_len` and `dropped` against the default capacity) as the primary check, with the wall-clock budget widened 10x (1s to 10s) as a secondary regression guard against `send` reverting to per-call I/O (#7168).
- `uds::server::write_stream` ends when its peer closes the socket, instead of
  waiting on the producer channel alone. A client that hung up on a quiet stream
  used to leave the connection handler parked, so `serve_until`'s shutdown drain
  spent its whole budget before returning. The departure is reported as the
  `BrokenPipe` write failure it is, and a client that merely half-closes its
  write side — which every streaming client does once its request frame is out —
  is not mistaken for one that left. `write_stream` now takes `&mut UnixStream`
  rather than any `AsyncWrite`, because reading the peer's state needs the socket
  ([#7217](https://github.com/bobmatnyc/trusty-tools/issues/7217)).
- Registering a trusty-search index no longer reports the index as unregistered when the daemon answers the create after the client's one-second budget. The daemon reloads a cold-parked index inside its `search.index.create` handler — 3.8 s for a 32,754-chunk index — so the registration lands after the client has stopped waiting, and the client was reading that silence as a refusal: it withheld the id, left the session unpinned against an index that existed, then fired a reindex the daemon answered with `unknown index`. `search_index` now tells a create the daemon never ANSWERED (a timeout, a hang-up, or a read that failed part-way) apart from one it REFUSED, and settles the first by re-reading `search.indexes.list` until an index whose `root_path` is this tree appears. An answered create still costs at most the same one second; only an unanswered one pays the confirm poll, whose own deadline is four seconds. A launch that exhausts that deadline still withholds the id, so a genuinely absent index is withheld exactly as before, and confirmation comes only from a registry entry at this root, so no daemon error can produce a confirmed index. The reindex trigger now runs only after a confirmed registration, which removes the misleading `unknown index` warning that followed every failed create (#7237)
- `search_index`'s index registration now speaks the trusty-search daemon's Unix socket instead of `http://127.0.0.1:7878` (#7237). `ensure_project_indexed*` resolved the legacy `http_addr` discovery file and POSTed `/indexes` at a listener ADR-0032 retired, so every session launch against a project with no index logged `error sending request for url` and then withheld the index id as `NotConfirmed`. The find-or-create is now `search.index.create` with a bare `CreateIndexRequest`, the collision recovery reads `search.indexes.list`, and the follow-up populate is `search.index.status` plus `search.index.reindex`. There is deliberately no HTTP fallback: an absent socket logs one warning naming the path and reports `DaemonUnreachable`, so a stale `http_addr` left by an older daemon cannot resurrect the failure. The per-file incremental `index-file` path is unchanged and still HTTP.
- The `search-index` feature is now unix-only, and says so (#7237). `search_index`, `index_dispatch` and `search_readiness` are gated on `all(unix, feature = "search-index")` alongside the socket client they reach for; enabling the feature on any other target is a `compile_error!` naming the reason instead of an unresolved `crate::search_rpc`.
- `bin_resolve::is_ephemeral_build_path` now rejects any path running through a Cargo build tree, not only the literal substrings `target/debug` and `target/release`: it matches the layout Cargo produces — a `target` or `target-<anything>` component immediately followed by `debug`/`release`, and a `deps`/`build` component under a profile directory or a `target*` ancestor — as well as anything under the directory `CARGO_TARGET_DIR` names (compared canonically). This repo builds each agent worktree into its own `target-<issue>` directory, whose artifact paths contain neither old literal, so a running `cargo test` binary at `…/target-7224/debug/deps/test_session_lifecycle-<hash>` read as a stable installed path and was persisted into a real project's `.claude/settings.json` as the command for every hook (#7244). Matching is component-wise AND position-aware, so an ordinary directory that merely shares one of those names — `/Users/target/.cargo/bin/tm`, `/Users/x/build/tools/tm`, `/Users/x/deps/vendor/tm`, `/opt/deps-tool/bin/tm` — stays accepted; misclassifying one stops hooks being written at all, which is the same end-state as the bug, reached from the other direction. Third root cause in the same family as #2229 and #4485.
- `uds::bind_singleton_hardened` refuses a socket path holding anything that is
  not a socket, instead of unlinking it and binding over it. The takeover
  decision used to rest on the connect probe alone, and the two platforms
  disagree about which errno a connect to a non-socket returns: macOS/BSD
  answers `ENOTSOCK`, which classified as `Inconclusive` and refused, while
  Linux's `unix_find_other` sets `-ECONNREFUSED` before its `S_ISSOCK` test,
  which classified as `NotServing` and licensed the unlink. So on Linux a daemon
  pointed at a path holding an ordinary file deleted that file and came up
  serving. The file type is now read with `lstat` and outranks the probe, and
  the refusal is its own `UdsSecurityError::NotASocketFile` naming what is
  actually there rather than the borrowed `AlreadyServing`
  ([#7312](https://github.com/bobmatnyc/trusty-tools/issues/7312),
  [#7219](https://github.com/bobmatnyc/trusty-tools/pull/7219))
- A trusty-search index-registration conflict that the #6864 recovery resolves in the same second now logs at INFO instead of WARN, and the line says the client is resolving it rather than repeating the daemon's advice to "use the relocate endpoint to move it, or register the other tree under a distinct id" — advice aimed at a human holding a failed create, not at a caller that is already working around the collision. A session opening in a second checkout of one repository hit this every time and the WARN read as a condition needing manual repair when nothing was broken. The registered path and the requested path stay in the line; WARN stays on the arms no recovery follows — a transport failure, a non-conflict refusal, and a recovery that itself fails — and the resolved id and the root it serves are now reported on their own INFO line (#7365)
- Share provenance-aware deleted-source recognition so knowledge writers and search use the same tombstone contract.
- A `search.index.create` the trusty-search daemon has not answered within the one-second client budget now logs at INFO instead of WARN, and the line says the client is checking the registry for a late registration rather than reporting the call as having gone unanswered. That line fires before the #7237 confirm loop has run, so a session whose index the daemon registered a few seconds late — a cold-parked corpus reloading inside the create handler, which is the case the confirm loop was built for — ended up correctly pinned while its log claimed a failed registration. The confirm loop's own two outcome lines are unchanged and still carry the verdict: INFO when it pins the index the daemon registered, WARN when it exhausts its four-second deadline and withholds the id. The create's one-second budget is unchanged (#7390)
- The memory secret heuristic no longer rejects a bare Vercel deployment id. `dpl_` plus exactly 28 alphanumeric characters is a public identifier — it is the `uid` Vercel's REST API returns and what `vercel` CLI output carries — but it has a credential's upper+lower+digit profile and offers `is_structural_token` nothing to decompose, so the mixed-case fallback of `looks_like_secret` flagged it and no memory could mention a deployment. The new `is_public_resource_id` allowlist exempts that whole-token shape and nothing else: `PUBLIC_ID_PREFIXES` holds the one prefix #7482 produced evidence for, the prefix match is case-sensitive, and `PUBLIC_ID_TAIL_LEN` is a single exact length taken from the two id samples in Vercel's API reference rather than a range. The exemption's cost is documented rather than overstated — a credential body of exactly 28 alphanumeric characters written flush behind `dpl_` is exempted too, because it is character-for-character indistinguishable from a real id; pinning one exact length is what reduces that blind spot to the single shape no predicate can separate. Two forms are explicitly NOT covered and are pinned as such: an id inside a dashboard URL (the whole URL is one token, so the id is never seen as a token) and any other tail length. Refs #7482
- Secret detection now matches a known provider prefix (`sk-`, `ghp_`, `xoxb-`, …) at any delimiter boundary in a token, not only at its start, so a key written after a prepended segment, an `=`, a quote, or inside a JSON pair is redacted instead of being rescued as a segmented identifier (#7549).

### Changed

- The `monitor-tui` feature now builds against ratatui 0.30 and crossterm 0.29, up from 0.29 and 0.28. ratatui 0.29 pulled in `lru 0.12.5`, which carries RUSTSEC-2026-0002 (`IterMut` violates Stacked Borrows) and RUSTSEC-2026-0253 (use-after-free in `LruCache::pop`); ratatui 0.30 splits into `ratatui-core`/`ratatui-widgets` and takes `lru ^0.18` instead, so the 0.12 line is gone from the workspace graph entirely (#2872). ratatui 0.30 gave the `Backend` trait an associated `Error` type where 0.29 hard-coded `std::io::Error`, so the generic `run_loop` functions behind `monitor::memory_tui` and `monitor::search_tui` gained a `B::Error: Send + Sync + 'static` bound. The crossterm backend both dashboards actually run on keeps `Error = std::io::Error`, so nothing at a call site changes.

### Removed

- **`embedder_client::RemoteEmbedderClient` and the two error variants that served it.** It spoke `POST /embed` over TCP to `trusty-embedderd --http`, a listener ADR-0032 retired in [#6289](https://github.com/bobmatnyc/trusty-tools/issues/6289); a client for a server that no longer exists is dead code that reads as a supported path. `UdsEmbedderClient` is the remote transport. `EmbedderError` loses `Transport(reqwest::Error)` and `RemoteError { status, body }`, and gains `#[non_exhaustive]` in the same change so the next variant is not another breaking one
- `Dreamer::start`, the shutdown-less spawn path, which nothing in the workspace called and which would have reintroduced the un-staggered, un-capped loop (#7106). Use `start_with_shutdown`, which now takes a first-tick stagger.

### Documentation

- `workspace_layout`'s module doc no longer cites `provisioner::workspace::provision_in` as a worktree creation site — ADR-0055 deleted it ([#6000](https://github.com/bobmatnyc/trusty-tools/issues/6000)). `inproject::worktree_path_for` is the remaining one. No behavior change.
- resolve the two `sockbuf` intra-doc links in `uds` left unresolved by #6907

## [0.49.0] — 2026-09-06

### Added

- `ProcessCpuSampler` now refreshes process memory alongside CPU and exposes
  `rss_bytes(pid)`, so one refresh per tick serves both figures for a set of
  tracked pids. `physical_footprint_bytes` is the byte-granular form of
  `physical_footprint_mb` on macOS, which now divides it down rather than
  reading `proc_pid_rusage` a second time (#6773).
- `review_gap_contract`: the one definition of the "trusty-analyze lane DID NOT
  RUN" headline a `trusty-review` report leads a dead analyze lane with, plus the
  `analyze_lane_is_dead` predicate its readers apply. `trusty-review` and
  `trusty-audit` deliberately do not depend on each other (DOC-67 §5), so each
  spelled the phrase as its own literal and they drifted (#6784).
- **`machine_tier` — one place that answers "how much RAM is really here" and "how many MB may I hold".** New module behind the new `machine-tier` feature (no new dependencies). It carries the cgroup-aware RAM read (`detect_total_ram_mb`), the tier bands (`MemoryTier`), the four proportional formulas (`compute_memory_limit_mb`, `compute_index_memory_limit_mb`, `compute_max_chunks`, `compute_max_batch_size`), and `MachineBudget`, which ties them together. Every value moved verbatim out of trusty-search's private `core::memory_policy`, where trusty-search could read it and trusty-memory could not — so trusty-memory sized its palace cap off a fixed 64 whether the host had 12 GB or 128 GB ([#6820](https://github.com/bobmatnyc/trusty-tools/issues/6820))
  - `MINIMUM_SUPPORTED_RAM_MB` (16 GB) and `SUPPORTED_TARGET_RAM_MB` (24 GB) name the suite's hardware bar so it can be tested rather than only described. 24 GB needs no boundary of its own: it sits inside `MemoryTier::Medium` (16–31 GB) and resolves to 6144 MB / 18432 MB, the same pair the pre-move formula produced
  - `MemoryTier::Degraded` is new — the sub-16 GB band. `MachineBudget::minimum_advisory` returns the operator-facing message for it as a `String`, not an `Err`, which is what makes "below the minimum does not abort startup" visible in the signature
  - Distinct from `host_metrics`, which samples LIVE CPU/memory pressure through `sysinfo` and applies no cgroup clamp. `sysinfo::total_memory()` reports the host's RAM inside a capped container; this module reports what the cgroup allows
- New public `control_bus` module carrying the shared event types every harness
  and trusty-console agree on: the `HarnessEvent` envelope, its `HarnessPayload`
  domain union, the `LifecycleEvent` / `HarnessSource` taxonomy, and the
  subscriber-side `Filter`. Moved verbatim from `trusty_agents_common::events`
  so consuming the envelope no longer means depending on a producer crate.
  Types only — no channel and no global state, enforced against the module's own
  sources by `control_bus::tests::control_bus_declares_no_transport`. Ungated:
  `serde`, `serde_json` and `chrono` were already unconditional, so the module
  adds no dependency. (#6846)
- `catchup::session_id::derive_session_id` computes the `session_id` a pause is filed under from the caller's own identity — the managed session id when the caller runs in a `tm`-managed pane, else the stable tmux window id rendered as `tmux-window-<N>`, and `None` when the caller is neither. The pause writer and the catch-up reader run the same function over the same identity, so the two key the same string by construction instead of by the PM retyping a free-text id it invented at pause time. `catchup::session_id::managed_session_id_from_env` reads `TM_MANAGED_SESSION_ID` for the one process that legitimately can — the `trusty-mpm serve --stdio` bridge, which Claude Code spawns inside the pane. #5272's rule is unchanged: a derived id keys exactly one caller, never "latest overall", and an unidentifiable caller derives nothing (#6888).

### Fixed

- `ensure_project_indexed_reporting` no longer fails a session when the derived
  index id already identifies another tree. On a `409` — or a
  `200 {created:false}` naming a different root — it reads
  `GET /indexes?details=true` and pins the index whose `root_path` IS the
  requested project, and registers under `derive_checkout_index_id` when nothing
  serves it. Two checkouts of one repository used to leave the second unpinned,
  so every MCP `search` in that session answered `missing required string field:
  index_id` (#6864).

## [0.47.2] — 2026-09-03

### Added

- `sys_metrics::ProcessCpuSampler` measures CPU for a SET of other processes.
  `SysMetrics` only ever measured the current process, so a supervisor asking
  "how much CPU is this child using" had nothing to call. One `sysinfo::System`
  is refreshed once per tick over the tracked pids only — never the whole
  process table — and a pid whose process exits is dropped, so `cpu_pct` answers
  `None` rather than reporting a recycled pid's stranger under the old name
  ([#6642](https://github.com/bobmatnyc/trusty-tools/issues/6642)).
- `uds::peer_pid` reads which process is on the other end of a Unix-domain
  connection (`SO_PEERCRED` on Linux, `LOCAL_PEERPID` on Darwin). A UDS daemon
  publishes no pid anywhere, so the connection a client already makes is the
  only identifier available. It returns `Option` rather than `Result` because
  every caller treats "cannot identify the peer" as a metric it does not have —
  unlike `peer_uid`, whose failure must refuse a connection
  ([#6642](https://github.com/bobmatnyc/trusty-tools/issues/6642)).
- `host_metrics::history::MetricRing::last` borrows the newest item, so a caller
  that wants one point no longer clones the whole 600-point window through
  `snapshot()` ([#6642](https://github.com/bobmatnyc/trusty-tools/issues/6642)).

### Fixed

- `catchup::session_log::append_entry` writes a log line and its trailing
  newline in one `write` instead of two. `writeln!` on a `File` formats
  piecewise, so each pause cost two `write(2)` calls; `O_APPEND` makes an
  individual write atomic but not a pair of them, so two concurrent pauses could
  interleave into `<lineA><lineB>\n\n` — one unparseable line plus one blank,
  which `read_log` skips as malformed and the record is gone
  ([#6732](https://github.com/bobmatnyc/trusty-tools/issues/6732)). A run of
  1024 concurrent appends corrupted 439 lines before the change and none after.

### Changed

- The `tickets` feature no longer depends on `trusty-mcp`. That edge closed a
  dependency cycle — `trusty-mcp` depends on this crate — and blocked the shared
  stdio↔UDS JSON-RPC forwarder ([#6316](https://github.com/bobmatnyc/trusty-tools/issues/6316)).
  The `tickets-mcp` binary now runs on a private, dependency-free JSON-RPC stdio
  loop in `tickets::stdio`; `trusty_mcp::run_stdio_loop` stays the shared loop
  for every MCP server outside this crate. The public API of
  `trusty_common::tickets` is unchanged — `server::run_stdio`,
  `server::handle_message` and `server::handle_tool_call` keep their signatures,
  and the wire behaviour (handshake, notification suppression, error codes) is
  byte-identical.
- The host-metric window is sampled every second instead of every five:
  `HOST_SAMPLE_INTERVAL_SECS` is `1` and `HOST_HISTORY_CAPACITY` is `600`. The
  span it covers is the same ten minutes; the console's home-page cards draw a
  bar per second, which a five-second sample cannot render
  ([#6642](https://github.com/bobmatnyc/trusty-tools/issues/6642)).

## [0.47.1] — 2026-09-02

### Added

- `launchd_restart` — `await_unload` polls a label out of launchd, and
  `restart_sequence` orders a live bounce around that wait: quiesce, boot out,
  wait, bootstrap, and one retry after a second wait. `launchctl bootout` returns
  when the unload is ACCEPTED, not when the job is gone, so a bootstrap issued
  immediately afterwards raced its own bootout and launchd refused it with
  `Bootstrap failed: 5: Input/output error` (#6618). Every effect is injected, so
  the ordering is asserted rather than described.
- `LaunchdConfig::restart_gracefully` binds that sequence to the real
  `launchctl`, the real SIGTERM, and a one-second clock. Its wait budget is
  `shutdown::termination_grace()` — launchd cannot deregister a job before the
  process it is terminating has gone, so a shorter budget would give up
  mid-unload.
- `launchd_claim` — `socket_owner` decides whether a launchd unit owns the socket
  an on-demand spawn is about to bind, and `launchd_socket_owner` reads the two
  registration signals off the real launchd. `launchctl print` alone cannot
  answer it: in the bootout/bootstrap window that loses the race the unit is
  booted out and launchd reports nothing, so the INSTALLED PLIST counts as
  registration too (#6619). Not macOS-gated, so cross-platform daemon guards call
  it without a `cfg` split; off macOS it answers "no unit".
- `launchd::plist_path_for_label` and `launchd::label_is_loaded` — the label-only
  readers behind that check. `LaunchdConfig::plist_path` and
  `LaunchdConfig::is_loaded` now delegate to them, so there is one spelling of
  `~/Library/LaunchAgents/<label>.plist` and one `launchctl print`.
- `RpcRouter::mark_liveness` / `typed_liveness` classify a method as a liveness
  check. `serve_until_idle` answers such a method normally but does not restart
  the idle window for it, so a monitor polling faster than the window can no
  longer keep an on-demand service resident. A connect-and-close probe was
  already exempt; a health RPC was not (#6621).
- `host_metrics::history` — a bounded FIFO of metric samples behind the console's
  real-time graphs. `MetricRing::push` is the single write path, so a sample the
  console takes itself and one a service pushes (#6284) enter the buffer
  identically; at capacity it evicts the oldest and preserves insertion order.
  `HOST_HISTORY_CAPACITY` (120) and `HOST_SAMPLE_INTERVAL_SECS` (5) pin the
  owner's 10-minute window (#6641).
- `kg.redb` copy-then-swap compaction (#6652). `memory_core::dream::kg_compact_pass` measures the palace's knowledge-graph store read-only, prunes closed `hist:` triple rows older than `dream.prune_history_after_days`, and rewrites the file into a fresh sibling that is renamed into place under the palace write mutex. redb never returns freed pages to the filesystem, so before this the store only ever grew.
- `store::kg_redb::KgRedbStats` — a read-only per-table measurement (row counts, stored/metadata/fragmented bytes, the active-vs-history triple split, and a reclaimable estimate). Opens the file `O_RDONLY`, or a throw-away snapshot when a writer holds it, so it never writes to the store it measures.
- `store::ReadOnlyRedb` — a redb open that provably cannot write to the live file.
- `DreamConfig` gains `compact`, `prune_history_after_days`, `compact_min_bytes` and `compact_keep_backup`; `DreamStats` gains `kg_bytes_reclaimed`, `kg_bytes_after` and `kg_history_rows_pruned`.
- An `s3://` log-drain destination can name its own AWS identity:
  `?profile=<name>` reads credentials and region from that `~/.aws` profile
  alone, and `?role_arn=<arn>` assumes that role over whatever base identity
  resolved (#6657). Both combine, and both sit beside the existing `?region=`;
  every other query key is still rejected, and a repeated key is now rejected
  rather than resolving to the last occurrence. Without either, the destination
  keeps today's AWS default provider chain.
- `DestinationUri::cache_namespace()` now separates two identities against one
  bucket, so a skip decision recorded under one profile is never read back under
  another. A destination that pins no identity keeps the namespace it already
  had, so upgrading orphans no existing manifest cache.
- `github_path::parse_remote_url` parses a git remote URL into its host and its
  `owner/repo`, keeping the case the remote spells them in, and
  `github_path::derive_remote_repo` reads a directory's `origin` and parses it
  (#6657). This is the workspace's one git-remote-URL parser: it replaces the
  three private copies `trusty-git-analytics` (twice) and `trusty-code` carried.
  Unlike `parse_github_path` it does not slugify, carries the host so a caller
  can filter on it, and refuses a path that is not exactly `<owner>/<repo>`.
- `env_vars::ENV_AUDIT_REPORT_TEMPLATE` and `env_vars::ENV_AUDIT_REPORT_CODE_ONLY` — the shared names `trusty-audit` writes and `trusty-review` reads for an engagement's report selection, so the spelling has one home rather than a literal in each crate. (#6669)

### Fixed

- `KgStoreRedb::assert` and `apply_batch`'s `Assert` op already shared one
  close-and-replace implementation (`batch_assert`) as of the #4810 triple-key
  rework — this closes the remaining gap #4922 found: `kg_writer.rs`'s module
  and `commit_and_reply` doc comments claimed a single queued op falls back to
  "the matching single-op method," but `commit_and_reply` calls
  `KgStoreRedb::apply_batch` unconditionally, for every batch size from 1
  upward. The comments now describe that unconditional path; the single-op
  methods on `KgStoreRedb` are reachable only via `KgWriter::bypass` (no
  running actor) and the actor's own closed-channel fallback, never from the
  coalescing loop. Added
  `single_assert_and_apply_batch_one_op_agree_on_valid_from`, which pins that
  the sync single-op path and a one-element `apply_batch` produce
  byte-identical stored triples (`valid_from`/`valid_to` included) — the
  agreement PR #4920's Tier S `affirmed_at` derivation depends on.
- `log_drain` now streams each log file instead of reading it whole, so a file
  over the old 64 MiB ceiling uploads rather than being skipped forever. The
  collector held five live copies of a body — plaintext, decoded, filtered,
  scrubbed, gzipped — which is the only reason the ceiling existed; 29 of 86
  daily-rotated daemon logs, up to 176 MB each, were permanently undrainable on
  the first live run (#6547). The new `pipeline` module reads 1 MiB at a time,
  splitting on the last line terminator, and carries the level filter's
  disposition and a scrub window across each boundary, so the streamed result
  matches the buffered one. The scrub window holds back the last
  `longest needle - 1` bytes of every chunk, which is what makes chunking safe
  for a secret that straddles a boundary (the hazard #6534 refused to chunk
  over).
- `DEFAULT_MAX_FILE_BYTES` moved from 64 MiB to 4 GiB, and a second bound,
  `DEFAULT_MAX_WIRE_BYTES` (64 MiB), caps the COMPRESSED body — the one buffer
  that still scales with the file, since `LogDestination::put` takes an
  in-memory `Bytes`. `collect` now takes a `CollectLimits` in place of a bare
  `max_file_bytes`, and `DrainConfig` gained `with_max_wire_bytes`.
- A file that does trip either bound has the decision recorded in the manifest
  as a `SkipRecord`, so it is made once per `(file, size, mtime)` rather than
  every cycle. The drain re-decided ~40 permanently-oversize files every 15
  minutes and re-logged the same warning — 1,276 of them in 48 hours. A later
  pass that sees an unchanged file counts it silently; a size or mtime change
  re-evaluates it; and any file the pass can read has its record dropped, so
  raising a bound takes effect on the next pass. `DrainReport` gained
  `skips_recorded`, the count of decisions that actually warned. `skips` is
  `#[serde(default)]`, so manifests written before this change still decode.
- `log_drain`'s local manifest cache is now keyed by the destination as well as
  the identity, so switching `log_drain.destination` from one bucket to another
  re-uploads instead of silently skipping. The cache lived at
  `<state_dir>/log-drain/<github_id>/<session_id>/`, which described no
  particular destination: repointing a session at a brand-new bucket found the
  record written for the old one, and because the new bucket had no remote
  manifest to override it, every previously drained file was classified
  `SkipUnchanged` — 86 of them never arrived, while sources with no prior entry
  uploaded normally (#6548). The cache path now carries
  `DestinationUri::cache_namespace()` — scheme, bucket-or-path and key prefix,
  hashed; `?region=` is excluded so a region override does not orphan a valid
  cache. `LogDestination` gained a `cache_namespace` method, so the identity
  comes from the destination rather than from a caller who could name the wrong
  one.
- A run whose manifest came from the destination now `head`s one sampled entry
  and warns when that object is missing, reporting it in `DrainReport`'s new
  `manifest_spot_check_missing` counter. Manifests written before the keying fix
  list objects their bucket never received, and every file such a manifest names
  skips forever; the repair is to delete the manifest object, documented in
  `docs/reference/log-drain.md`.
- Index-id derivation no longer falls back to the home directory's basename
  (#6550). `resolve_project_root` returns the start path when nothing above it
  is a git repository, so a registration handed `$HOME` created an index named
  after the operator — the live daemon held a named index for an unrelated
  repository. `ensure_project_indexed_reporting` and the incremental
  `index_files_best_effort` path now refuse a root that is the home directory
  or the filesystem root, log at error, and return no id, so no caller can pin
  one. New shared predicate `trusty_common::refuse_unindexable_root` (and its
  pure `*_against` form) is the one implementation trusty-search's
  `detect_project` routes through too.
  - `IndexRegistration` gains a `RefusedUnindexableRoot(IndexRootRefusal)`
    variant reporting that outcome.
- `blocking_loopback_client_ignores_exported_http_proxy` no longer builds its
  reqwest clients while another test is inside `setenv`/`unsetenv`. This binary
  serializes environment mutation in three domains that do not exclude each
  other — `#[serial]`'s default group, the named `dotenv_credential_env` group,
  and `data_dir::ENV_LOCK` — and reqwest re-reads `HTTP_PROXY` / `http_proxy` /
  `ALL_PROXY` at every client build, so holding one domain left the other two
  free to republish the environment mid-test. Both proxy tests now hold the
  named group and take `ENV_LOCK` (#6575).
- `install_and_activate` now verifies the ACTIVE launchd unit's shutdown grace
  before the bootout it performs, and stops the daemon itself when that grace is
  too short (#6590). The corrected 60 s `ExitTimeOut` #4393 added to
  `render_plist` could never govern the shutdown that matters: launchd applies
  the `ExitTimeOut` of the job it has LOADED, and re-reads the plist file only
  at `bootstrap` — which happens AFTER `bootstrap`'s own bootout. A host whose
  loaded unit predated #4393 was therefore still granted launchd's 5 s default,
  so a daemon flushing 50 index snapshots was SIGKILLed mid-write and
  `KeepAlive` respawned the old binary as an orphan holding the port.
- The new `launchd_grace` module reads the window launchd will really grant —
  the loaded job's `exit timeout` first, falling back to the installed plist,
  where an absent `ExitTimeOut` key resolves to the 5 s system default rather
  than to "unknown". When it is shorter than
  `shutdown::TERMINATION_GRACE_SECS`, the daemon is sent SIGTERM directly, which
  launchd does not bound, and waited for; the bootout that follows then unloads
  an already-exited job. An unreadable unit changes nothing, and a quiesce that
  fails falls through to the bootout as before.
- `UdsServiceSupervisor::ensure_running` now watches the child it spawned as
  well as the socket, so a child that dies before binding is reported within one
  poll interval instead of after the whole `ServiceTimeouts::spawn_probe` window
  (#6600). The #6595 CI signature was a child that failed `FactStore::open` on a
  held redb lock in ~100 ms and surfaced 20 s later as `SpawnTimeout`, whose
  message blames the probe budget — a budget that had nothing to do with it.
- New `SupervisorError::ChildExited` carries the child's exit status and the
  last 20 lines it wrote to stderr. A supervised (non-detached) child's stderr is
  piped and copied through to this process's stderr unchanged, so the operator's
  log stream is unaffected while the tail stays quotable. A DETACHED child keeps
  `Stdio::inherit()` and reports an empty tail: it outlives the process that
  spawned it, and a pipe whose read end went with that process turns the child's
  next log write into `EPIPE`.
- `SupervisorError::SpawnTimeout` carries that same stderr tail. Its message
  guesses the cause ("its spawn_probe is too small"), and a child still loading a
  model and one spinning on a lock it will never get produce the same timeout and
  different logs.
- The stderr relay bounds each line at 8 KiB rather than only the line COUNT, so
  a child that writes a megabyte before its first newline can no longer be
  buffered and retained whole. An over-long line is passed through to stderr in
  8 KiB pieces — no bytes are lost — and the retained tail is bounded at about
  160 KiB per child. The relay also survives invalid UTF-8 rather than treating
  it as EOF, and writes each line and its terminator in one call so two children
  cannot interleave mid-line.
- A child that is alive but slow still gets the full probe window, and a
  `try_wait` that errors is treated as "still running" rather than as a death.
- One over-cap stderr line now occupies ONE slot in the 20-line ring instead of
  one slot per capped read (#6601 review). A child printing a real diagnosis and
  then a megabyte of padding left `entries=20` of padding and evicted the
  diagnosis — on the exact path this reporting exists to serve. The relay keeps
  the capped prefix with a marker naming the dropped byte count, reads on to the
  next newline without retaining it, and still relays every byte to stderr. A
  line ending exactly at the cap no longer yields an empty entry, and a codepoint
  the cap splits is dropped rather than rendered as U+FFFD.
- `ensure_running`'s documentation now states that a detached child's
  `ChildExited` and `SpawnTimeout` carry an EMPTY stderr tail: detached children
  keep `Stdio::inherit()`, so there is nothing to quote. The status and the
  one-probe-interval latency are unaffected.
- `uds::server::serve_until_idle` now drains in-flight connections on
  SIGTERM/SIGINT before returning `ServeExit::Shutdown` (#6601). It used to
  return the instant the signal resolved, so the caller's socket unlink ran while
  handlers still held their `Arc<RpcRouter>` clones — and through them whatever a
  service's handlers own. In `trusty-analyze` that is a redb `Database`, and the
  unlink is exactly the signal a client acts on by spawning a successor, which
  then died on `Database already open. Cannot acquire lock.` (#6595).
- Connections are now counted whether or not an idle policy is configured, so
  every service behind this loop gets the guarantee rather than the one caller
  that noticed and polled `Arc::strong_count` itself.
- A client that dials during the drain is accepted and immediately closed, which
  reaches it as `UdsRpcError::NoResponse` rather than sitting in the kernel
  backlog until the listener drops and resets it.
- New `RpcServeOptions::shutdown_drain` bounds that wait. It defaults to
  `shutdown::plannable_grace()` — the SIGTERM-to-SIGKILL window MINUS the new
  shared `shutdown::CLEANUP_RESERVE` — so the caller's post-serve work still has
  a budget when the drain runs long. `trusty-memory` runs its BM25 exit flush
  after `serve_until` returns, and a drain sized to the whole window would have
  spent the time that flush needs. A handler that outlives the budget warns,
  naming the socket, and the loop returns anyway.
- A service whose real SIGKILL deadline is shorter than the process grace window
  may set `shutdown_drain` explicitly, but must first establish that the deadline
  reaches the serving process. `trusty-analyze` does not qualify: it runs
  detached, so it is absent from its supervisor's population and no reap path
  signals it while it is serving.
- The BM25 exit flush `trusty-memory` runs after `serve_until` is now awaited
  under `shutdown::CLEANUP_RESERVE`. Holding the time back does not by itself
  spend it well — `bm25_lane::shutdown` had no deadline, so a slow flush could
  consume the whole reserve and the socket unlink after it would never run. An
  abandoned flush is logged and costs nothing a SIGKILL would not: the snapshot
  write is a temp-file rename, so every palace keeps what its last tick
  published.
- `shutdown::CLEANUP_RESERVE` and `shutdown::plannable_grace` are new, and
  `trusty-search`'s `ShutdownBudget` now subtracts through them instead of
  keeping its own copy of the same 5 s policy.
- `sld::parse_inline_refs` no longer drops an inline `# Spec References` entry
  whose path carries a `..` traversal segment or is absolute. It used to
  `continue` past one with no diagnostic, so the reference never reached
  `check_reference` and its anchor was never validated — a whole block could
  name a spec id that exists nowhere and `check_sld.sh` still reported
  `0 error(s)` (#6605). The reader now returns every reference the DOC-38 §2.2
  grammar matches, whatever the path shape, and leaves §2.1 path conformance to
  the linter, which has a `file:line` to report it at. Safe, repo-root-relative
  paths behave exactly as before.
- The kg.redb compaction swap now excludes every writer, not just the ones holding the palace write mutex (#6652). `KgWriter`'s actor commits on a blocking thread holding only `Arc<KgStoreRedb>`, so `KnowledgeGraph::assert`/`retract` — and everything behind them — never took that mutex; a commit landing between the swap's fingerprint re-check and its rename went to the inode the rename was about to unlink, and the caller was told it succeeded. Every kg.redb write transaction now rides a per-store `swap_lock` that the swap takes exclusively across the re-check, the rename, and the handle install.
- Two intra-doc links that rustdoc could not resolve, so the pre-publish gate is
  green again: `launchd_claim`'s reference to the macOS-gated `launchd` module,
  which does not exist on the Linux runner that builds the docs, and
  `github_path`'s `RemoteRepo` / `parse_remote_url` mentions, which had no link
  reference definition alongside the module's other three (#6693).

### Changed

- `LaunchdConfig::guard_short_grace` (the #6590 short-`ExitTimeOut` quiesce) is
  crate-visible instead of private to `launchd_activate`. `restart_gracefully`
  needs the same guard for the same reason — its bootout is bounded by the same
  loaded `ExitTimeOut` — and calls this one rather than growing a second copy.
- `uds::server::Served::Answered` carries a `liveness` flag saying whether the
  method answered was marked as a liveness check (#6621).
- The dream cycle's `handle.kg.checkpoint()` step, a documented no-op since the SQLite era, is replaced by the kg.redb prune-and-compact phase (#6652).
- A pinned `?profile=` is the WHOLE identity for that destination: the default
  chain is not consulted, so `AWS_ACCESS_KEY_ID` in a daemon's environment can
  no longer silently re-point one destination at another account. Region
  resolution for such a destination is `?region=` → the profile's own `region` →
  refusal with `DrainError::Credentials`.
- The log-drain key layout is now `<owner>/<project>/<crate>/<file>` beneath the
  destination prefix, replacing `<github_id>/<session_id>/logs/…` (#6657).
  `DrainTarget` carries `owner` and `project` instead, and `logs_prefix()` is
  now `key_prefix()`. Objects already uploaded under the old layout stay where
  they are — the manifest is keyed by destination and key, so the first pass
  after the upgrade re-uploads the current files under the new prefix and then
  dedupes as before.

### Removed

- `TRIPLES_BY_PREDICATE` index maintenance (#6652). No reader anywhere in the workspace consumed it, so every assert and retract was paying for an index nothing queried. The table itself is reclaimed by the compaction not copying it — off the request path, size-gated, and behind a verified backup — rather than by an at-open `delete_table`, which would put a full-table page walk on every daemon start.

### Documentation

- Repair launchd module links so rustdoc resolves each referenced helper and constant.

## [0.46.6] — 2026-09-01

### Added

- `host_metrics` module (behind the new `host-metrics` feature): whole-machine
  CPU, memory (with a provisional pressure signal), disk (per-mount + aggregate),
  and network-throughput sampling via `HostSampler`, plus the
  `console_metrics::machine_status::MachineStatus` aggregation that rolls up the
  per-service `ConsoleMetricsReport`s. Data foundation for the Foundry
  machine-status dashboard (#6517). The `host-metrics` feature enables `sysinfo`'s
  `disk`/`network` features only for opt-in consumers.
- `log_drain` module (behind the new `log-drain` feature): uploads trusty-* log
  files to object storage. Ships the `LogDestination` trait with `s3://` and
  `file://` adapters over `object_store`, a closed-scheme `DestinationUri` parser
  (`gs://`/`az://` are reserved and refused), the
  `<prefix>/<github_id>/<session_id>/logs/<crate>/<file>` key layout, a
  size+mtime+SHA-256 manifest that makes a re-run skip unchanged files, and a
  collector that level-filters `tracing` output, scrubs secrets via
  `credentials::scrub_secrets`, and gzips each body before `run_once` uploads it
  (#6533). S3 credentials come from the AWS default provider chain already used
  by the Bedrock adapters; no bucket or region is hardcoded. This is the drain
  core only — no scheduler, no consumers, and no GitHub-identity resolution: the
  caller supplies a `DrainTarget`, and an empty `github_id` or `session_id` is
  refused rather than defaulted. The `log-drain` feature implies `credentials`
  so the scrub cannot be compiled out from under the collector.

### Fixed

- The launchd-label drift scan no longer reads a plist's `CFBundleIdentifier` as
  a stray launchd label. launchd takes a job label from `<key>Label</key>` and
  from no other key, so `TrustyConsole.saver`'s bundle identifier turned
  `cargo test -p trusty-common` red on `main` and blocked every release, while
  the failure's own advice — derive it from the registry — would have
  invalidated the bundle's designated requirement (#6540, #5438, #2558). The
  codesign-identifier naming check also widened from `scripts/install-*-signed.sh`
  to every `scripts/*.sh` that runs `codesign`, which is what let the console-saver
  build script mint an unnamed identifier in the first place.

### Changed

- Pinned `object_store` to 0.13 (from 0.14) for the `log-drain` feature. 0.14
  moved to `reqwest` 0.13, `md-5` 0.11 and a new `crc-fast`, each of which lands
  as a second copy of a crate the workspace already resolves — the workspace,
  `async-openai`, `teloxide-core`, `hf-hub` and `reqwest-eventsource` are all on
  `reqwest` 0.12, `lopdf` holds `md-5` 0.10, and `ring` holds `spin` 0.9. 0.13.2
  needs none of them and the drain uses no 0.14-only API, so this drops three
  duplicate crate versions and keeps a second reqwest/hyper/rustls stack out of
  every binary. Revisit when the workspace itself moves to `reqwest` 0.13
  (#6549).

### Documentation

- Fixed 13 broken intra-doc links in the `host_metrics` and `log_drain` module
  headers. Both headers are concatenated with the outer `///` block on their
  `pub mod` declaration in `lib.rs`, so rustdoc resolves them in the crate-root
  scope and bare item names never resolved. Link targets are now crate-qualified,
  matching the `sys_metrics` link that already worked. A broken link is baked
  into a docs.rs page permanently, so these had to land before publishing
  (#6549).

## [0.46.5] — 2026-09-01

### Fixed

- Resolved 7 broken intra-doc links on the `daemon_token` / `server::bearer_auth` surface (#5439) so the pre-publish rustdoc-link gate is green again.

## [0.46.4] — 2026-09-01

### Fixed

- `load_catchup_state(palace_id)` and `save_catchup_state(palace_id, state)` keep the signatures they have carried since 0.46.0. The 0.46.3 section says both "gain the parameter" — they did on the branch, and `cargo-semver-checks` rejected it as `function_parameter_count_changed`, so the 0.46.3 tag never shipped and that version is spent. The `state_root` override now lives on new `load_catchup_state_in` / `save_catchup_state_in` functions, the same `_in` convention `run_catchup_in`, `generate_catchup_context_in` and `generate_catchup_json_in` already use, and the two original functions delegate to them with `None`. Nothing about the #4323 fix changes: catch-up's watermark read and write still take a state root, so a test can point the `.trusty-mpm` framework root at a temp directory instead of the operator's real state dir (#4323).

## [0.46.3] — 2026-08-31

### Added

- `daemon_token` (behind the new `daemon-token` feature): the local-client credential a loopback daemon and its clients share through a `0600` file. `ensure_token` reads or mints one on the server side and publishes it atomically (tmp-plus-rename, so a concurrent reader never sees an empty file and two daemons starting together cannot overwrite each other's mint); `read_token` is the best-effort client side; `credentials_match` is the constant-time comparison every verifier must use instead of `==`, and refuses an expected value below `MIN_TOKEN_LEN` so an empty credential can never authenticate a bare `Authorization: Bearer `. A `0600` file is an OS-user and browser-origin boundary, not isolation from an untrusted process running as the same uid — the module's honesty clause says so, and callers must not describe it as more ([#5439](https://github.com/bobmatnyc/trusty-tools/issues/5439))
- `daemon_token::url_targets_loopback` and `daemon_token::credential_for`: the one gate and the one resolution path every client uses. The gate parses with WHATWG rules (the `url` crate) and rejects any userinfo, because `server::origin_guard::origin_is_loopback` reads an `Origin` HEADER — it splits the authority at the first `:` and so reads `http://127.0.0.1:7882@attacker.example` as loopback, while the HTTP client dialling that URL reaches `attacker.example`. Resolving through one function also removes the second copy of the loopback-gate/override/file-read sequence that each consuming crate had grown ([#5439](https://github.com/bobmatnyc/trusty-tools/issues/5439))
- `server::bearer_auth` (with `daemon-token` and `axum-server` both on): the router-wide `require_bearer` guard the origin guard deliberately is not. `guard_write_origin` passes every request that sends no `Origin` at all, so a loopback daemon still served any local process; this adds the caller check. `DaemonAuth::new` names the paths that stay public and refuses a credential below `MIN_TOKEN_LEN` outright, so a weak token is a visible startup failure rather than a daemon that `401`s every real client. Its SSE tickets — for browser `EventSource`, which cannot send an `Authorization` header — are single-use, expire in 30 seconds, and are bound at issue time to one path and the `GET` method, so a ticket read from a trace log buys that one stream rather than an arbitrary authenticated request ([#5439](https://github.com/bobmatnyc/trusty-tools/issues/5439))

### Fixed

- Catch-up's watermark read and write take a `state_root` override, so a test can point the `.trusty-mpm` framework root at a temp directory. `run_catchup(&opts, true)` resolved `~/.trusty-mpm/projects/<palace-id>/` from the home directory with no seam, and the palace id derives from the project directory — so every test exercising the advancing path left one more directory in the operator's real state dir (39,749 of 39,910 were test artifacts, one carrying a `2099-01-01` watermark). `load_catchup_state` and `save_catchup_state` gain the parameter; `run_catchup_in`, `generate_catchup_context_in` and `generate_catchup_json_in` are the base-taking entry points, with the existing three unchanged and delegating with `None` (#4323).

## [0.46.2] — 2026-08-31

### Fixed

- Tier C: a `fact_key` slot's incumbent is now looked up in redb when the
  in-memory drawer table does not hold it, so the newcomer retires it instead of
  joining it. Before, an incumbent missing from that table — left by a commit
  whose mirror never ran (#6366) or a degraded open that skipped rows (#6201) —
  read as an empty slot, and two drawer rows ended up carrying one live
  `fact_key` with nothing able to retire the stranded one (#6438).
- `KgStoreRedb::load_drawer` / `KnowledgeGraph::load_drawer` point-read one
  drawer row by id. `Ok(None)` means no such row; a row that exists but cannot be
  decoded returns `Err` rather than reading as absent, so an unreadable incumbent
  fails the write instead of admitting a second live claimant.

## [0.46.0] — 2026-08-31

### Breaking

- **`memory_rpc` dials trusty-memory's Unix socket instead of an HTTP base URL** (#6286, ADR-0032). `resolve_memory_base_url`, `resolve_memory_base_url_or_unreachable` and `TRUSTY_MEMORY_URL_ENV` are replaced by `resolve_memory_socket`, `resolve_memory_socket_or_unreachable` and `TRUSTY_MEMORY_SOCKET_ENV`; `call_memory_tool_at` takes a `&Path` rather than a `&str` base URL, and `call_memory_tool_at_with_timeout` is new. The `memory-rpc` feature now implies `uds`
- **`CatchupOptions::memory_url: String` is `memory_socket: PathBuf`**, and `catchup::palace::fetch_recent_palace_drawers` takes a `&Path`
- **`monitor::memory_client` speaks JSON-RPC over the socket.** `MemoryClient::new` takes a socket path; `base_url`/`set_base_url` are `socket`/`set_socket`; `resolve_memory_url`, `normalize_url`, `DEFAULT_MEMORY_URL` and `parse_palaces` are removed, and `monitor-tui` now implies `memory-rpc`
- **`monitor::memory_tui::run_with_url(String)` is `run_with_socket(PathBuf)`**, and `MemoryTuiState::base_url` is `daemon_addr`

### Added

- `redb_open`, behind the new light `redb-open` feature, is the workspace's
  single redb corruption / obsolete-format classifier (#5063). Five crates each
  carried a byte-identical copy of the four-arm `match` that decides whether an
  unopenable redb file may be quarantined, so a safety change to that decision
  had to land five times. The module also carries the quarantine-path helper
  (`INCOMPATIBLE_SUFFIX`, `incompatible_backup_path`,
  `backup_incompatible_file`) that two of them duplicated verbatim, numbered
  anti-clobber rule included. `redb-open` gates only `dep:redb` — the classifier
  used to sit under `memory-core`, which pulls in usearch, git2 and a bundled
  ORT embedder, which is why no consumer reused it. `memory-core` enables the
  new feature, and `memory_core::store::redb_open` re-exports every item
  unchanged, so no existing path moves. Each store's recovery POLICY stays in
  its own crate: they diverge for recorded reasons (#4227, #5064) and are
  deliberately not collapsed.
- `session_naming::RESERVED_TEST_PREFIX` (`tm-xtest-`) and
  `is_reserved_test_session_name`, the namespace trusty-mpm's adoption sweep
  refuses (#6116). It sits inside the managed `tm-` prefix, so a session in it
  is still recognised by `is_managed_session_name` and still reapable by the
  orphan-GC; what changes is that no automatic path adopts it into the session
  store. The constant lives here because the daemon that refuses such a name and
  the test fixture that mints one both read it, and a second copy would drift.
  Its doc states what a project legitimately named `xtest-…` pays: no automatic
  adoption of its sessions, and — on a machine running trusty-mpm's own suite —
  a tmux-level sweep that kills such a session after 30 minutes.
- `SymbolGraph::resolve_symbol` returns `SymbolMatch::{Unique, Ambiguous,
  NotFound}` for a caller-supplied name (#6170), so a consumer anchoring a trace
  can report which definition it took and what else matched instead of silently
  taking whichever was registered first.
- **`daemon_socket_path(app_name)`** — the UDS counterpart of `read_daemon_addr`, returning `<data dir>/<app>.sock`. The socket path is a cross-crate contract: `trusty-review` binds it while `trusty-console` and `trusty-installer` dial it, and neither consumer has a Cargo edge on the daemon to import a constant from. Deriving it in three places is the drift that produces a daemon that is up and a probe that reports it down. Unconditional rather than behind the `uds` feature, so a caller that only wants the path does not compile the socket machinery (ADR-0032, [#6277](https://github.com/bobmatnyc/trusty-tools/issues/6277))
- `uds::server` serves the other end of `uds::rpc`: a caller registers method
  names against handlers over its own request and response types
  (`RpcRouter::typed`), and `RpcServer::run` binds through `bind_hardened`,
  checks the peer uid on every accepted connection, dispatches each in its own
  task, and unlinks the socket on shutdown (#6277). An unknown method answers a
  JSON-RPC method-not-found frame rather than dropping the connection, so a
  drifted client reads the reason instead of a transport failure, and a handler
  that panics is logged by name instead of vanishing with its task. Existing
  callers are unaffected — `webhook_relay` keeps its own single-method listener.
- **`monitor::memory_client::ActivityFeed`** — a live subscription to `memory.activity_stream`, draining onto a background task so the TUI's render tick can take what arrived without blocking. The monitor's activity log consumes it instead of the 2-second `memory.activity` poll, so an event appears as it happens ([#6286](https://github.com/bobmatnyc/trusty-tools/issues/6286))
  - a stream that ends — a daemon restart, a socket that went away, a terminal error frame — flips `is_live()` and records why on `last_error()`. The TUI says so in the log and falls back to polling, then retries the stream on the next tick so a restarted daemon re-attaches with no operator action. Blanking the log instead would present a live daemon as an idle one
  - the poll's cursor advances on every tick whether or not the feed is live, so a fallback resumes where the stream left off rather than replaying
- `uds::server::RpcRouter::fallback` mounts a service's own generic
  `(method, params)` dispatcher as the router's catch-all, so a daemon with an
  existing dispatch table serves it whole instead of re-registering every method
  by name (#6286). The fallback is consulted only after the registered-method
  lookup misses, so a name registered with `RpcRouter::method` still wins, and an
  error it returns crosses the wire as a JSON-RPC error frame with its own code
  and message intact. A router that sets no fallback is unchanged: an unknown
  method still answers method-not-found naming the methods it does serve.
- A UDS RPC method can now answer in many frames instead of one, so a daemon
  migrating to `uds::server` keeps a token stream rather than buffering it
  (#6286). `RpcRouter::typed_stream` registers a handler that returns a
  `tokio::sync::mpsc::Receiver` of items — the shape `trusty-memory`'s chat
  handler already produces — and `uds::send_framed_stream_request` reads the
  reply frame by frame as a `FramedStream`, which yields items through
  `next_frame()` or adapts into a `futures_util::Stream`.
- Streaming is opt-in per request, through one optional `"stream": true` field
  on the existing JSON-RPC request frame. Without it the protocol is byte-for-byte
  what it was, so an old client against a new server, and a new client calling a
  method that does not stream, behave exactly as before.
- A stream terminates on a frame, never on EOF: exactly one `"stream":"end"` or
  `"stream":"error"` frame is written on every path, including a handler that
  fails mid-stream, one that fails to open, and an item too large for
  `RpcServeOptions::max_frame_bytes` (which now applies per frame). A client that
  reaches EOF without a terminal frame reports it rather than returning a
  truncated answer as a complete one.
- The two protocol mismatches fail immediately in the shape the caller reads,
  rather than hanging: a request without the flag against a streaming method gets
  one ordinary response frame carrying `CODE_STREAM_REQUIRED`, and a streaming
  request against anything that does not stream gets one terminal error frame
  carrying `CODE_STREAM_UNSUPPORTED`, naming the methods this listener does
  stream.
- `launchd_labels::EvictionOutcome` and `LabelEviction` report per label whether
  a launchd unit was evicted, was already absent, or FAILED to go down.
- `LaunchdConfig::evict_legacy_detailed` returns those outcomes. `evict_legacy`
  keeps its signature and now reports only labels that were genuinely evicted.
- `launchd_labels::RETIRED_SERVICES` records units a current install must EVICT
  but never write, with `retired_service_for_member` and
  `retired_labels_for_member` to read it.
- `trusty-review`'s row moved there from `SERVICES` (#6290): the daemon is
  retired, but `com.trusty.review` is still loaded on every host that ran the
  old binary, so the row has to survive for anything to boot it out.
- `gui_mcp_client` renders the MCP registration a GUI client launched by
  launchd needs: the absolute path of the running binary, read from
  `current_exe` and canonicalized, plus a working directory that exists
  (#6307). A GUI app started by launchd inherits
  `PATH=/usr/bin:/bin:/usr/sbin:/sbin`, which holds neither `~/.cargo/bin` nor
  any shim directory, so an entry whose `command` is the bare name
  `trusty-memory` exits 127 before the server speaks a byte of MCP and the
  client reports only that no tools were found. `build_entry` rejects both
  failing shapes — a relative command and a working directory that does not
  exist — before anything is written or printed. `configure` writes the client's
  own config file through `claude_config::patch_mcp_server` when the client
  keeps one, and hands the values back to be printed when it does not; ChatGPT
  desktop is the latter, so nothing on disk is touched for it.
- `uds::server::serve_until_idle` and `uds::server::IdleTracker` give a UDS
  service an idle-exit policy: the accept loop returns `ServeExit::Idle` once no
  connection has ANSWERED anything for the configured window. A bare
  connect-and-close liveness probe does not restart the window, so a status page
  polling a service cannot pin it resident (#6350).
- `uds::OnDemandAnalyze` is the single entry point every client uses to start
  `trusty-analyze` before dialling it. Its spawn gate keeps two concurrent
  callers in one process from starting two servers, and every failure — no
  binary, a refused spawn, a socket that never appeared — is returned rather than
  degraded to a success (#6350).
- `SupervisorConfig::with_detached` spawns children without `kill_on_drop` and
  keeps them out of the population map, so a short-lived CLI does not SIGKILL a
  server another client is mid-request against (#6350).
- **`PalaceHandle::remember_with_options_within`** — the same write with an explicit ceiling on its critical section, so a caller with its own SLA (and the concurrency tests) can set one without mutating process-wide env. `remember_with_options` delegates to it with `write_pipeline_timeout()` ([#6366](https://github.com/bobmatnyc/trusty-tools/issues/6366))
- **`write_pipeline_timeout()` and `slow_write_warn_threshold()`** in `memory_core::timeouts` — the ceiling on one write's critical section and the elapsed time above which a completed write is logged as slow ([#6366](https://github.com/bobmatnyc/trusty-tools/issues/6366))
- `UsearchStore::try_index_size()` returns the live vector count as a `Result`, for a caller that needs to tell a read failure apart from a genuinely empty index. `index_size()` keeps its existing `unwrap_or(0)` degrade for its purely-informational callers and now delegates to this new method ([#6376](https://github.com/bobmatnyc/trusty-tools/issues/6376))

### Fixed

- Two broken intra-doc links that failed the pre-publish rustdoc gate
  (`scripts/check_rustdoc_links.sh`): `secret::check_secret`'s doc comment
  pointed at `[\`FilterConfig::apply\`]` without `FilterConfig` in scope, and
  `KgStoreRedb::load_drawers`'s doc comment pointed at
  `[\`load_drawers_with_skipped\`]` without the `Self::` qualifier its sibling
  method needs. Both now resolve — the first via the fully-qualified path
  `crate::memory_core::filter::FilterConfig::apply`, the second via
  `Self::load_drawers_with_skipped`.
- **A non-empty `default` can no longer disarm the zero-feature test guard.**
  The #4901 guard reads Cargo's `CARGO_FEATURE_*` env vars and discounts
  `CARGO_FEATURE_DEFAULT`, because Cargo activates `default` on every build.
  That discount is correct only while `default` is `[]` — setting
  `default = ["docgen"]` made a bare `cargo test -p trusty-common` look like a
  deliberate feature selection, and the run went green over 407 of the crate's
  ~2062 tests with nothing red anywhere. `build.rs` now reads the manifest and
  a non-empty `default` is a `cfg(test)` `compile_error!`, so the guard says it
  went inert instead of going quiet. `cargo build` / `cargo check` and every
  consumer crate are untouched ([#4901](https://github.com/bobmatnyc/trusty-tools/issues/4901))
- **Which feature sets constitute full coverage is now a manifest fact a test
  checks.** `default = []` and 47 opt-in features mean no single
  `cargo test -p trusty-common` run covers the crate, and which combination
  does was tribal knowledge: `--features inference-client` looked thorough
  while never compiling `inference::bedrock`, and `credentials`,
  `session-naming` and `memory-core` each shipped a PR whose prescribed gate
  never ran their tests. `[package.metadata.trusty-test-coverage]` in
  `Cargo.toml` now names four coverage lanes — `unconditional`, `core`,
  `inference`, `symgraph` — plus five exemptions that each state why no lane
  can run them. `tests/feature_coverage.rs` resolves every lane's transitive
  feature closure from the `[features]` table and fails when the union plus the
  exemptions is not exactly that table, so a feature added without a lane is a
  test failure rather than a silent coverage hole. That test target declares no
  `required-features`, so every invocation runs it — it cannot be gated out by
  the mechanism it polices. `scripts/test_trusty_common_lanes.sh` reads the same
  rows through `cargo metadata` and runs them, so the runner cannot drift from
  the statement ([#4474](https://github.com/bobmatnyc/trusty-tools/issues/4474))
- Memory-palace vector search is now exact for every palace this fleet holds.
  `HnswStore::search` scans every point up to 4096 live drawers (was 1024), so
  the sizes that still went through the HNSW graph are answered exactly.
  Measured on this repo's own palace embeddings, queries losing a true top-10
  neighbour fell from 28.1% to 0% at 1025 live vectors, 14.9% to 0% at 1354,
  14.9% to 0% at 2048 and 20.5% to 0% at 2879 — the largest palace on this
  machine holds about 2900. The scan is linear, so a query over 4096 points
  costs about 1.4ms against 0.43ms over 1024; above 4096 the graph arm is still
  approximate. Nothing migrates: no graph is persisted, and every palace open
  rebuilds the index from its stored vectors. (#5179)
- Memory-palace vector search no longer loses true nearest neighbours as a
  palace grows past 256 drawers. `HnswStore::search` now answers exactly by
  scanning every point up to 1024 live drawers (was 256), and above that scales
  its HNSW `ef_search` with the live-drawer count instead of holding it at 64.
  Measured on this repo's own palace embeddings, recall@10 misses fell from
  17.4% of queries to 0% at 512 drawers, from 24.5% to 0% at 1024, and from
  23.3% to 17.7% at 2048. Recall above 1024 drawers is improved, not closed —
  and the wider search costs more per query there, roughly 0.5ms to 2.2ms at
  2900 drawers. (#5179)
- A palace above the exhaustive threshold that has deleted drawers within a
  session can no longer return fewer results than asked for. The graph arm cut
  its candidate list to `2k` before filtering tombstoned ids, so deleted drawers
  spent the caller's result slots and a palace whose nearest neighbours had been
  deleted could return nothing at all while live neighbours sat in the index.
  Tombstones are now filtered before the candidate pool is judged deep enough,
  and the pool widens until `k` live drawers survive. (#5179)
- **Dream semantic consolidation is opt-in and never falls back to a local model endpoint.** `SemanticConsolidationConfig::default().enabled` and `DreamConfig::default().local_model_enabled` are both `false` now. Backend selection moved out of `build_consolidator_from_config`'s "no OpenRouter key, so use Ollama" branch and into the new `resolve_consolidation_provider`: only an `ollama/` or `local/` prefix on `semantic.model` selects a local model server, and `local_model_enabled` merely permits that choice. With the phase enabled and no usable provider, the cycle logs one `warn!` naming the provider and parks for the `Dreamer`'s lifetime instead of retrying — it no longer opens a connection to `http://localhost:11434`. The local base URL now honours `OLLAMA_HOST`, matching the rest of the workspace. `SemanticConsolidator::consolidate` also parks the whole run on the first batch that errors rather than spending all 20 per-cycle calls against a backend that just failed, each blocking until the 120 s request timeout ([#5188](https://github.com/bobmatnyc/trusty-tools/issues/5188))
- The launchd-label scan now enforces its codesign-identifier exemption instead
  of assuming it. `signed_install_scripts_name_codesign_identifiers_by_convention`
  fails when a `scripts/install-*-signed.sh` binds an identifier under a name
  `codesign_stripped` cannot see, naming the script, the variable, the label and
  the `*_IDENTIFIER=` expectation. The stray-label panic message now tells a
  developer to check the namespace first: deriving a CODESIGN hit from the
  registry invalidates the binary's designated requirement and re-triggers macOS
  TCC prompts (#2558) — the rename #5436 had to undo by hand
  ([#5438](https://github.com/bobmatnyc/trusty-tools/issues/5438)).
- `find_project_root` no longer stops at a linked git worktree. Its marker check
  asked only whether `.git` existed, which is true for the pointer FILE git
  writes in a worktree as well as for a checkout's `.git` directory, so a
  worktree answered with its own path while its main checkout answered with the
  checkout — two project roots for one project, against ADR-0012 §1. A `.git`
  file is now followed through its `gitdir:` pointer and the `commondir` file in
  the admin directory it names, and the main checkout is returned. Callers that
  read or lazily WRITE `.trusty-tools/trusty-memory.yaml` from inside a worktree
  now reach the checkout's pin instead of creating a second one on the worktree
  branch. A submodule or `--separate-git-dir` checkout carries a `.git` file of
  the same shape but no `commondir`; those directories are still their own root,
  and any unreadable or unresolvable `.git` file leaves the previous answer
  unchanged. (#5888)
- `symgraph::SymbolGraph` no longer resolves a callee against one global
  bare-name map, first write wins (#6170) — the same defect PR #6169 fixed in
  trusty-search's parallel graph. A definition is now keyed `<file>::<symbol>`,
  and a call becomes an edge only when one scope around the CALLER holds exactly
  one candidate: the caller's own file, then each ancestor directory, then the
  whole corpus. Two crates defining `run` is no longer grounds for an edge to
  either, and a call no longer binds across languages — `.ts` and `.tsx` count
  as one language, so twins in both keep each other ambiguous instead of one
  looking unique. In the reverse direction, a callee beside the caller now wins
  over a same-named definition that was merely registered first — `upsert`
  calling `write` used to land in whichever crate sorted earliest.
- A call no longer resolves to a symbol that cannot be called. The same-file
  shortcut used to answer before the callable check, so a `Calls` edge could
  land on a struct or an import sitting in the caller's own file; two symbols
  sharing one `<file>::<symbol>` key now resolve to neither rather than to
  whichever was inserted last.
- `callers_of`, `callees_of` and `context_for` anchor through that same
  resolution: `<path>::<symbol>` now anchors on the file it names — matched
  against each candidate's own file, so a partial path suffix works too — and a
  bare name that several definitions answer to picks the most-connected one
  rather than the first registered.
- The Jira tickets backend's `get_milestone_issues` now resolves a milestone id
  to its version name before querying (#6198). JQL matches a quoted
  `fixVersion = "…"` term against the version NAME; only the unquoted form
  matches a numeric version id. The injection fix quoted every JQL term, so a
  milestone-by-id lookup silently returned no issues — or, worse, the issues of
  a version whose name happened to equal the id. The backend now reads
  `GET /project/{key}/versions`, maps the id to that version's name, and builds
  the same escaped, quoted term from the name. A caller that already passes a
  name still works, and an id matching no version is a hard error rather than an
  empty issue list, which would be indistinguishable from a real but empty
  milestone. Unquoting was never an option: it would reopen the injection.
- The GitHub tickets backend's `search_issues` no longer lets a caller-supplied
  filter inject a second search qualifier (#6216). GitHub separates issue-search
  qualifiers by whitespace, so an `assignee` or free-text `query` containing a
  space could add a live `is:`, `archived:` or `repo:` qualifier and change
  which issues came back. Verified against the live API: searching
  `repo:torvalds/linux bug repo:microsoft/vscode` returned 111,406 issues drawn
  from vscode, and `crash is:closed` versus `crash is:open` split 48,001 against
  3,592. Free-text terms are now quoted individually, so an embedded qualifier
  matches as literal text (both cases return 0 and 2 respectively) while
  independent-term matching is unaffected — `crash startup` returns the same
  1,663 issues it did before. `assignee` is validated against the GitHub
  username grammar (plus the `*` and `@me` sentinels) because that qualifier
  takes a bare value, and a `label` is checked for the characters that would
  close its `label:"..."` wrapper.
- A `query` or `label` carrying a `"` or a control character, and an `assignee`
  that is not username-shaped, are now rejected with a specific error rather
  than escaped: GitHub documents backslash escaping only for code search and
  states that the syntax for issues is not the same, and a trailing backslash
  before a closing quote was confirmed live to have no escaping effect. A
  backslash is left alone, being an ordinary literal in this grammar.
- `search_issues`'s MCP tool description now states these matching semantics, so
  callers can tell that `query` takes literal terms rather than search syntax.
- **Events emitted while the activity stream was down reached neither the stream nor the poll.** The tick that noticed a dead feed also re-opened it, and the poll then judged itself against the re-opened feed — which is live — so it discarded that tick's events while advancing its cursor past them. A re-subscribed `broadcast::Receiver` replays nothing, so the death window was simply lost. The decision now reads the feed's state from the start of the tick, and `rotate_feed` returns that captured value so the ordering cannot be expressed wrongly ([#6286](https://github.com/bobmatnyc/trusty-tools/issues/6286))
- **A lag notice on a live feed never rendered.** The daemon tells a reader that fell behind how many events it dropped, but the TUI read that slot only when the stream had already died — so on a working feed the hole stayed invisible. It is taken on every tick now, and taking clears it, so each notice renders exactly once
- **The monitor's memory panel could show more palaces than it had rows for.** `MemoryClient::palaces` fanned out one `memory.palace_get` per id and dropped a palace whose call failed at `debug!`, so "12 palaces" over nine rows was a reachable state with nothing saying which three were missing or why. It makes one `memory.palaces_list` call now, and a row the daemon could not read is rendered with `counts_unknown` and the daemon's reason rather than skipped ([#6286](https://github.com/bobmatnyc/trusty-tools/issues/6286))
- `evict_legacy` discarded `bootout()`'s error and read a failed `remove_file`
  as "nothing was there" (#6290), so a unit that would not go down was
  indistinguishable from one that was never there. It now verifies launchd
  actually let go after `bootout` instead of trusting its exit code.
- Seven broken intra-doc links that failed the pre-publish rustdoc gate
  (`scripts/check_rustdoc_links.sh`) and, because `lib.rs` carries
  `#![deny(rustdoc::broken_intra_doc_links)]`, failed `cargo doc -p
  trusty-common` outright — which also took down the pre-publish contract gate,
  since it reads rustdoc JSON from the same build. `gui_mcp_client` and
  `redb_open` each carry an outer `///` doc on their `pub mod` line in `lib.rs`
  and an inner `//!` block in their own file; rustdoc resolves the whole
  combined doc in the outer attribute's scope, so the inner block's bare
  `[\`running_binary_path\`]`, `[\`build_entry\`]`, `[\`configure\`]`,
  `[\`is_incompatible_format\`]`, `[\`INCOMPATIBLE_SUFFIX\`]`,
  `[\`incompatible_backup_path\`]` and `[\`backup_incompatible_file\`]` were
  looked up at the crate root and found nothing. All seven are now
  `crate::`-qualified, which resolves from either scope.
- An idle-exiting UDS server now drains the kernel accept backlog for 50ms
  before giving up its listener, so a client that connected microseconds before
  the idle window elapsed is served rather than reset (#6350).
- **A write can no longer hold a palace's write mutex without a ceiling.** `PalaceHandle::remember_with_options` acquired the per-palace write mutex and then ran embed → vector upsert → KG persist → L1 snapshot → closet rebuild with nothing bounding that work. [#4002](https://github.com/bobmatnyc/trusty-tools/issues/4002) bounded only the two waits *before* the mutex is held, so a slow commit held it for as long as it took and every other writer on that palace queued behind it — three `memory_note` calls were aborted client-side after 1800 s while the daemon stayed healthy and kept serving reads. The pipeline now runs under `write_pipeline_timeout()` (`TRUSTY_WRITE_PIPELINE_TIMEOUT_SECS`, default 240 s, a `const`-asserted margin above the 180 s + 30 s embedder legs it contains). On expiry the pipeline future is dropped, which releases the mutex, and the caller gets an error naming the palace, the ceiling, the `kg.redb` size, and the override knob. A write that completes but exceeds `TRUSTY_SLOW_WRITE_WARN_SECS` (default 5 s) logs the same detail at `warn` — the 1800 s window in the report left nothing at all in `stderr.log` ([#6366](https://github.com/bobmatnyc/trusty-tools/issues/6366))
- `SearchClient::fetch_all` (the monitor dashboard's trusty-search poller) no
  longer GETs `/indexes/:id/communities` — trusty-search has never served that
  route (the Louvain community-detection pipeline was retired server-side in
  v0.10.0, issue #152), so every call 404'd. `index_communities` and its
  `CommunitiesWire` wire struct are removed; `IndexRow.community_count` /
  `.modularity` stay on the struct (existing TUI tests exercise them directly)
  but nothing populates them from the daemon. (#6382)
- `resolve_palace` / `resolve_palace_with_remote` no longer return a pin file's
  `palace` field unvalidated. The env-override, git `owner/repo`, and
  `parent/dir` levels all run their result through `clamp_palace_id`, so each
  returns an id `palace_id_is_valid` accepts; the pin level returned its field
  verbatim, which was the one way an id the daemon's creation gate would refuse —
  a dotted `tripbot.tours`, a `../evil` traversal shape, an over-long slug —
  could reach a palace directory name and a Unix-socket filename. The pin's value
  is now trimmed and checked before any level decides, and an id that fails the
  check is reported as the new `PalaceResolveError::PinInvalid`, naming the pin
  file and the rejected value. The pin is never rewritten to a different palace:
  an untrustworthy pin fails closed here exactly as an unparseable or empty one
  already did. Every well-formed pin resolves unchanged. (#6418)
- **An abandoned write can no longer leave two live claimants on one Tier C `fact_key`.** Bounding the write pipeline released the palace write mutex on expiry, but dropping the pipeline future stopped neither the `spawn_blocking` redb transaction in `upsert_drawers_atomic` nor an op already queued to the `KgWriter` actor. The durable commit therefore landed while its in-memory mirror never ran, and the next writer — reading a `DRAWERS_BY_FACT_KEY` index that had already moved but a drawer table that had not — took `persist_with_retirement`'s "incumbent absent from the in-memory table" fallback and wrote its newcomer *without* retiring the previous one, leaving two drawer rows carrying one live slot. The durable commit and its mirror are now one step: they run in a task the caller's timeout cannot cancel, under a per-palace commit-order guard that is deliberately narrower than the write mutex and outlives it. A write abandoned mid-commit still lands in redb and in the drawer table together, and the writer behind it retires it normally ([#6366](https://github.com/bobmatnyc/trusty-tools/issues/6366))
- **`TRUSTY_WRITE_PIPELINE_TIMEOUT_SECS` below the embedder legs is clamped, not honoured.** `0` — or any value under the 180 s + 30 s the pipeline contains — parsed straight through, so every write on every palace failed with nothing at startup saying why; the `const` assertion protecting the compiled-in default never saw the override. Such a value now clamps to the default and logs a `warn` naming the configured value, the floor, and what was applied ([#6366](https://github.com/bobmatnyc/trusty-tools/issues/6366))

### Changed

- The monitor's activity log no longer shows an event up to a tick late, and no longer misses one evicted from the activity log between two ticks. A daemon that predates `memory.activity_stream` still works: the failed open is reported and the poll carries the log
- The monitor TUI's activity log polls `memory.activity` on its 2-second tick instead of subscribing to the daemon's `/sse` stream, which #6286 retired. An event appears on the next tick rather than as it happens, and the first read seeds the cursor rather than replaying history into the log (`MemoryClient::recent_events`)
- The monitor's palace table asks `palace_list` for the ids and then `memory.palace_get` per palace, because no method answers the bulk list with counts. The rows are real measurements rather than the placeholder zeros the peek-based route reported for an unresident palace (#4682); the first poll pays one cold open per palace
- Version 0.45.3. The `trusty-common-v0.45.2` tag is stranded at `e8a74389f`,
  the commit these links are broken on, and release tags here are immutable
  (#6178), so 0.45.2 is spent and 0.45.3 supersedes it.
- `launchd_labels` splits its registry in two: `SERVICES` is what an install
  writes, `RETIRED_SERVICES` is what an upgrade must clear. `com.trusty.analyze`
  moves to the second table — named so a migration can still evict a unit an
  older installer left loaded, separate so nothing installs it again.
  `retired_labels_for_member` returns that eviction set, canonical label first
  (#6350).

### Documentation

- `launchd_labels`'s module header links `RETIRED_SERVICES` again. The header is
  merged with the `///` doc on `pub mod launchd_labels;` in `lib.rs`, so rustdoc
  resolves it in the crate root, where a bare `RETIRED_SERVICES` does not exist —
  the link rendered as dead literal text and denied the crate's `cargo doc` build.
  It now has the same `crate::`-rooted reference definition `SERVICES` and
  `canonical_label` were given in #5753.

## [0.43.0] — 2026-08-23

### Breaking

- **`trusty_common::mcp` is gone, and there is no re-export shim** — the MCP protocol primitives now live in the new `trusty-mcp` crate. A consumer that used `trusty_common::mcp::{Request, Response, error_codes, initialize_response, run_stdio_loop, ServiceDescriptor, OpenRpcBuilder, ensure_daemon_up, ensure_daemon_up_single_flight, StartLock}` depends on `trusty-mcp` and imports `trusty_mcp::…` instead ([#5803](https://github.com/bobmatnyc/trusty-tools/issues/5803), ADR-0040)
- **The `mcp` feature is replaced by `memory-rpc`**, which gates what stayed: `trusty_common::memory_rpc`, the discovery-based JSON-RPC client for the trusty-memory daemon — formerly `trusty_common::mcp::memory_rpc`. It stayed because it resolves the daemon's address through `trusty_common::daemon_addr` rather than owning any wire types
- **`catchup` now implies `memory-rpc`** instead of `mcp`, and **`tickets` now pulls in `trusty-mcp`** for its stdio loop

### Added

- `env_vars::ENV_AUDIT_INVESTIGATE_MAX_FILES` and
  `ENV_AUDIT_INVESTIGATE_MAX_BYTES`. `trusty-audit` writes these variables into
  the `tga audit` child's environment and `trusty-review` reads them, so the two
  spellings have to agree and neither crate may hold a literal of its own.
- `inference::shape` (feature `inference-client`): `classify_model_shape`
  answers which provider a model id belongs to from its spelling, and how
  strongly. `accounts/fireworks/models/…` is Fireworks, any other
  `vendor/model` slug is OpenRouter, and a region-scoped inference profile is
  Bedrock — all `ShapeEvidence::Conclusive`, because each belongs to exactly one
  catalogue. A dotted `vendor.model` id whose first segment is a known Bedrock
  vendor is `Probable`: a vendor-name guess, not a catalogue fact.
  `infer_provider_from_model_shape` is the same answer with the evidence
  dropped, and returns `None` for an id that could be several providers'.
  Two reconciliation checks read that: `shape_mismatch` reports any disagreement
  with the provider about to execute the call, and `conclusive_shape_mismatch`
  reports only the catalogue-fact kind. Which to call depends on where the
  provider came from — a standing config default loses to any shape, while an
  explicit per-call routing prefix is a human's statement about that call and
  loses only to a catalogue fact. Call either only after stripping your own
  routing prefixes; the same `anthropic/…` string is an OpenRouter slug to this
  module and the Anthropic first-party family to `ProviderId::from_slug_prefix`.
  `BEDROCK_INFERENCE_PROFILE_PREFIXES` moves here so trusty-review's Bedrock
  model-id validator and this inference cannot disagree about the same string.
- `derive_checkout_index_id` derives a collision-resistant trusty-search index
  id for one checkout: the slugified basename plus 8 hex digits over the
  canonical path, e.g. `trusty-tools-3fa9c1d2`. `derive_index_id` is the bare
  basename, so two checkouts of one repository — an audit engagement's clone and
  the operator's own tree — collide on a single id, and trusty-search's registry
  is one `root_path` per id: the second checkout is silently served the first
  one's content. It is deliberately pure, a function of the path and nothing
  else, because `trusty-audit`, `trusty-review` and `tga` each derive this id in
  a separate process and a component read from live git state (as
  `derive_project_index_id` reads origin and operator) would let two of them
  disagree. A path that cannot be canonicalised is normalised through
  `Path::components`, so a trailing separator and a `path = "."` entry's
  `<base>/.` still name one tree. `None` for a path with no final component.

### Fixed

- `compact_orphans` now re-confirms each candidate's liveness with a
  per-candidate point lookup rather than a full `VECTOR_KEYS` scan inside the
  delete transaction, so the write-lock hold stays O(candidates) instead of
  O(live-count) — it no longer blocks concurrent upserts for a full live-table
  scan on large palaces while still closing the #6195 TOCTOU.
- `compact_orphans` no longer deletes a concurrently-upserted vector row as a
  false orphan. It re-checks each candidate's liveness inside the delete
  transaction, so a `VECTORS` row that is live at the moment of deletion is
  never removed — closing a TOCTOU window where a drawer's embedding could be
  dropped and the drawer left permanently unsearchable (#6195).
- `ChatSessionStore` no longer silently discards a corrupt `history` blob as an
  empty conversation (#6196). All three load paths previously did
  `serde_json::from_str(...).unwrap_or_default()`, so a corrupt session was
  indistinguishable from a genuinely-empty one — `get_session` returned
  `Ok(Some(session))` with `history: []` and a chat-resume caller saw a normal
  new session. Now `get_session` and `append_message`/`append_messages` return
  the new `ChatSessionStoreError::CorruptHistory { id, source }` (append aborts
  its write transaction, so the corrupt row is left intact for recovery rather
  than clobbered), and `list_sessions` skips a corrupt row with a warn and a
  count instead of listing it as a valid empty session.
- The JIRA tickets backend no longer interpolates filter values into JQL
  unescaped (#6198). Four methods built the `jql` string with raw `format!`:
  `search_issues` (`query`, `assignee`, `labels`, `priority`) and `list_issues`
  (`assignee`, `labels`) quoted their terms but did not escape, so a value with
  a `"` closed the term and injected clauses; `get_milestone_issues`
  (`fixVersion = {id}`) and `get_epic_issues` (`parent = {epic_id}`) were worse
  — unquoted, so an `id`/`epic_id` of `1 OR project = SECRET` injected a live
  clause with no quote-breakout needed, reading issues from a project the caller
  could not otherwise reach. All four now build via pure `build_*_jql` helpers
  that route every attacker-controlled value through a new `escape_jql_string`
  (escapes backslash, double quote, and control characters) and quote every
  term. `list_epics`' config-derived project key is escaped too for uniformity.
  `state` was never affected — it maps through a closed match to fixed literals.
- `FilterConfig` with a non-default `reject_patterns` set no longer recompiles
  and `Box::leak`s its regex set on every `apply` call (#6199). A custom set is
  now memoised process-wide keyed by its pattern strings, so each distinct set
  compiles exactly once and callers get a cheap `Regex` clone — the default set
  keeps its own shared cache. `Box::leak` is gone from the gate entirely. The
  credential detector moved to a `filter::secret` submodule so the gate module
  stays under the SLOC cap after the fix; behaviour is unchanged.
- `PalaceHandle` now records when its drawer table loaded incompletely (#6201).
  When `open_with_intent` fails open on drawer-load trouble the palace still
  opens, but the returned handle was previously indistinguishable from a
  genuinely-empty or fully-loaded palace, so a caller had no signal it was
  missing corpus. The new `PalaceHandle::drawer_load_degraded` field is `true`
  whenever any drawer row failed to load — both the whole-table Err path (empty
  fallback) and the more common per-row-skip path, where `load_drawers` drops an
  undecodable row (bad key, malformed value, invalid room_id/timestamp) and
  returns the rest. `KnowledgeGraph::load_drawers_with_skipped` threads the
  skipped-row count out for the open to see; `load_drawers` keeps its bare
  `Vec<Drawer>` return, and the existing per-row and whole-table `warn!` logs are
  kept.
- Vector reclamation no longer deletes the vector of a drawer whose `remember`
  is still in flight. A remember upserts the new drawer's vector before it
  registers the drawer, and three reclamation paths snapshotted the valid-drawer
  set and reclaimed "orphans" without the palace write lock: `palace_compact`,
  the idle dream cycle's `compact_pass`, and its fallback index rebuild
  (`rebuild_index_from_drawers`, which `reset()`s the whole index and re-adds
  only the snapshotted drawers). A reclamation landing in the upsert→register
  window saw the vector with no matching drawer and dropped it permanently. All
  three now hold the write mutex across the snapshot and the reclamation
  (`palace_compact` via the new `PalaceHandle::compact_vector_orphans`), so a
  mid-flight drawer's vector can never be dropped under any interleaving (#6208).

### Changed

- `PayloadStore` now has a genuinely lazy read path (#6200). New public
  `try_for_each_row(segment_filter, f)` decodes one row immediately before
  handing it to the callback and pulls the next entry from redb only if the
  callback continues, so an early `ControlFlow::Break` (or `Err`) reads and
  decodes nothing past it. `load_all` becomes a thin wrapper that collects the
  stream, so its behavior and signature are unchanged. The internal segment
  scan behind `lookup_id_for_uuid` and `list_segment` no longer pre-collects the
  whole segment into an owned `Vec`, and `lookup_id_for_uuid` now stops at the
  first uuid match instead of always scanning the rest of the segment. This
  removes the whole-table materialization a large palace incurred at startup
  hydration.

### Documentation

- `http_client`'s module docs no longer break `cargo doc` for the whole
  workspace (#6027). The module carries docs in two places — the `//!` header in
  `http_client.rs` and the `///` block on `pub mod http_client;` in `lib.rs` —
  and rustdoc merges both into one doc string whose link-resolution scope comes
  from the first fragment, the `lib.rs` one. Every bare `[`loopback_client`]`-style
  link in the `//!` header therefore resolved against the crate root and was not
  found, and `#![deny(rustdoc::broken_intra_doc_links)]` turned that into
  `error: could not document trusty-common`. The five links are now
  crate-absolute; `blocking_loopback_client_builder` is intentionally left
  unlinked because it does not exist when the `blocking-http` feature is off.
- `memory_rpc`'s own module doc (`//!`) no longer breaks `cargo doc` for the
  whole workspace. As with #6027's `http_client` fix, `memory_rpc.rs` carries
  docs in two places — the `//!` header in the file and the `///` block on
  `pub mod memory_rpc;` in `lib.rs` — and rustdoc merges both into one doc
  string whose link-resolution scope comes from the first fragment, the
  `lib.rs` one. The four bare `[`resolve_memory_base_url`]`-style links in the
  `//!` header therefore resolved against the crate root and were not found,
  which `#![deny(rustdoc::broken_intra_doc_links)]` turned into
  `error: could not document trusty-common` under the full-feature build
  `check_contracts.sh` runs. The four links are now crate-absolute
  (`memory_rpc::…`).

## [0.39.0] — 2026-08-19

### Breaking

- The public `bm25_client` module and the `bm25-client` feature that gated it
  are removed (#5329). Callers lose `Bm25Client`, its `new` / `for_palace`
  constructors, the `index` / `search` / `delete` / `stats` / `missing_docs`
  operations, and the `socket_path_for_palace` resolver. It was the UDS
  JSON-RPC client for the `trusty-bm25-daemon` subprocess, whose sole consumer
  was trusty-memory; #5329 moved that index in-process, so there is no socket,
  no wire protocol, and no binary to locate. A dependent that enables
  `bm25-client` no longer builds: switch to the `bm25` feature, which is the
  index itself (`BM25Index`) and needs no client. There is no deprecation
  period and no drop-in replacement for the remote-access shape — an in-process
  index is the only lexical lane now. The `uds` module and its `supervisor`
  submodule are untouched: trusty-console and trusty-agents supervise
  trusty-review and trusty-analyze through them. This is why `trusty-common`
  moves to `0.35.0` under Cargo's 0.x rule, where a breaking change bumps the
  MINOR position.

### Added

- `mcp::ensure_daemon_up_single_flight` and `mcp::StartLock`: start a daemon at
  most once across concurrent processes, using an exclusive `flock(2)` that the
  kernel releases if the starter dies. Additive — `DaemonBridgeConfig` and
  `ensure_daemon_up` are unchanged.
- Public API items now carry machine-readable `# Code Contract` blocks stating preconditions, postconditions, and invariants, extracted to a checked-in `contracts.json` artifact and each enforced by a test. Ten items are contracted in this first pass, selected by measured break history and cross-crate reach: `latest_trusty_mpm_snapshot`, `filter_sessions_since`, `PausedSession::sort_key`, `resolve_bedrock_region`, `redact_secret`, `scrub_secrets`, `retry_on_etxtbsy`, `retry_on_etxtbsy_async`, `KgStoreRedb::count_active_triples`, `read_daemon_addr`, and `resolve_daemon_base_url`. See ADR-0047.
- `palace_alias::alias_target_if_absent` names the palace an alias redirects to, and only when the redirect actually fires. `memory_core::registry` now reads this rule from there instead of implementing it privately.
- `index_id::identifies_same_path` — the one implementation of "do these two paths name the same directory tree?", comparing `(dev, ino)` when both exist and falling back to path equality otherwise. On case-insensitive APFS `canonicalize` preserves the spelling it was given rather than normalising it, so two cases of one directory compare unequal as strings; both registration guards now route through this rather than carrying separate copies of that rule. Filesystem-only, so a non-git tree compares exactly like a checkout ([#5827](https://github.com/bobmatnyc/trusty-tools/issues/5827))
- `memory_core::content_hash`: one content-addressed identity for memory bodies, with a versioned normalization contract (NFC, LF line endings, per-line trailing-whitespace trim, collapsed trailing newlines) so two machines that recorded the same fact produce the same digest. Normalization applies to hashing only — stored content is untouched (#5902).
- `Drawer::content_hash`, derived from `Drawer::content` at every point a drawer enters memory, plus `Drawer::set_content` and `Drawer::refresh_content_hash` to keep it in step. `Drawer::id` is unchanged and stays the vector-store, KG-subject, and slot-index key.
- `memory_core::share`: a palace-targeted JSONL export/import primitive keyed on the content hash. Importing the same export twice is a no-op, importing a superset adds only what is new, two machines' overlapping exports converge to one memory, and a merge keeps the earlier `created_at`. Exports carry memory bodies and metadata only — no embedding vector, no index data of any kind — and exclude expired and Tier C drawers; the room travels as its label so both machines mint the same UUIDv5 room id. Import re-embeds and fails closed: if the embedder is unavailable the record is skipped and nothing is written, so an import never leaves a durable memory that recall cannot find.
- `memory_core::share::supersede`: the `superseded_by` KG-triple writer, now shared with the dream cycle so both paths assert one edge shape and the #1713 guarantee (an original is only retirable once its provenance write is durable) lives in one place.
- `DrawerType::from_tag`, the inverse of `DrawerType::as_str`. `store::kg_redb`'s private `parse_drawer_type` delegates to it.

Notes

- The export path does NOT screen content for secrets — `filter::check_secret` is write-time only. Safe for a local file; a workflow that commits an export to a repository must re-scan first. See `docs/reference/shared-memory-identity.md`.
- `inference::ModelTier` maps a capability tier plus a `ProviderId` to a
  concrete model id, so a consumer asks for the class of model its work needs
  instead of pinning a version-stamped string that never moves when the model
  behind a role moves. Three tiers: `Analysis`, `Interaction`, `Haiku`. Analysis
  and Interaction both resolve to Opus 4.8 today and stay separate variants so
  they can diverge later.
- `ModelTier::resolve` returns `Option`, not `Result`. A provider with no
  verified id for a tier returns `None`, which means "no tier default here" and
  leaves the caller on whatever default it already had. AWS Bedrock's opus tiers
  are deliberately unmapped: the inference-profile id could not be verified, and
  its shape is not derivable from the family name — this table shows both
  directions, with Sonnet 4.6 working bare while Haiku 4.5 needs a date stamp
  and a `-v1:0` suffix.

### Fixed

- Palace-id derivation now produces ids trusty-memory's creation gate accepts. `derive_palace_id` had no length bound while the daemon rejects any slug over 63 bytes, so a project under a long directory or repo name derived an id `palace_create` refused — and trusty-code's turn recorder, which calls it on its first turn, then recorded nothing for that project and only warned. `palace_id_is_valid` and `PALACE_ID_MAX_LEN` state the daemon's rule once (trusty-memory's `validate_slug_format` now calls them instead of restating the shape), and every precedence level — env override, git `owner/repo`, and `parent/dir` — runs its result through the new `clamp_palace_id`. Clamping keeps a 54-byte prefix and appends an FNV-1a suffix rather than truncating, so two long projects sharing a prefix do not collapse onto one palace ([#2443](https://github.com/bobmatnyc/trusty-tools/issues/2443))
- The embedder supervision loop no longer busy-spins when the sidecar
  client's `unhealthy_signal` sender drops without ever firing. A closed
  `watch` channel makes `changed()` resolve `Ready(Err(_))` on every poll,
  and the old `Err` arm logged and looped back around — re-arming the same
  immediately-ready future and monopolising a tokio worker for the rest of
  the child's life (88,897 loop passes in 300ms, measured). The branch is
  now excluded from the `select!` while the channel is closed, so the loop
  keeps supervising through `child.wait()` and `shutdown_rx` alone. Unlike
  the sibling `shutdown_rx` fix (#3023), the disabled state is recomputed
  per iteration rather than latched, because a successful respawn replaces
  the receiver and the new sidecar's health must be watched again (#3026).
- Tests no longer inherit the machine's real `.env.local` credentials.
  `credentials::redact`'s `resolved_secret_values` test fired the process-wide
  `.env.local` loader while holding no lock, republishing a real
  `OPENROUTER_API_KEY` mid-assertion in `credentials::resolver`'s tests; it now
  joins the `dotenv_credential_env` serial group. The `memory_core::dream`
  dedup, prune, stats and recall tests built on `DreamConfig::default()`, whose
  empty key resolves against that same environment — with one present they
  built a live OpenRouter backend and issued billed LLM calls whose merge
  actions moved the drawer counts they assert on, which is why
  `dream_cycle_merges_duplicates` and
  `dream_cycle_compression_ratio_nonzero_after_dedup` failed intermittently.
  Those tests now disable the semantic phase explicitly and read no credential
  environment variable (#3451).
- `memory_core::timeouts` gains `OpBudget` and `write_op_budget()` (`TRUSTY_WRITE_OP_BUDGET_SECS`, 60 s), one wall-clock ceiling an operation stamps once and spends across every wait inside it. `write_lock_timeout` and `open_queue_timeout` each opened their own full window, so a caller that exhausted both waited their sum — 60 s for the per-palace write mutex, then another ~63 s to enter the open queue — before any error surfaced. `OpBudget::leg` clamps a leg to `min(configured, remaining)`, so it can only shorten a wait, never extend one, and an exhausted budget leaves a later leg a non-blocking attempt rather than an unconditional failure. `PalaceRegistry::open_palace_within` takes the caller's residual budget; `open_palace` is unchanged and still spends its full configured queue timeout ([#4002](https://github.com/bobmatnyc/trusty-tools/issues/4002))
- Loopback daemon calls no longer go through an exported `HTTP_PROXY` /
  `http_proxy` / `ALL_PROXY`. reqwest 0.12 routes `127.0.0.1` through the proxy
  — hyper-util's matcher has no loopback exemption — so on a machine with a
  proxy configured every daemon call failed and the caller reported a healthy
  daemon as down. The new `http_client` module is the one entry point that
  applies `.no_proxy()`: `loopback_client_builder` (proxies off, caller keeps
  its own timeouts), `loopback_client` (plus 2s connect / 5s request bounds),
  and `blocking_loopback_client_builder` behind the new `blocking-http` feature.
  `daemon_http_client`, `health_probe`, `daemon_guard`, `mcp::daemon_bridge`,
  `mcp::memory_rpc`, `search_index`, `search_readiness`, the monitor search and
  memory clients (request and SSE), and `embedder_client::RemoteEmbedderClient`
  all route through it. Public-internet clients — `update`, `chat`,
  `inference`, `openrouter_legacy` — deliberately still honour the operator's
  proxy (#4392).
- `cargo test -p trusty-common` no longer reports success over modules it never compiled. `default = []` gates 25+ modules, so the feature-less form ran 328 of the crate's ~2062 tests and exited 0 — including with a `memory_core` file that did not compile. A new `build.rs` detects the zero-feature build and `lib.rs` turns it into a `compile_error!` naming the right command; `cargo build` / `cargo check` and all 20 consumer crates are unaffected because the guard is `cfg(test)`-scoped. New no-dependency `unconditional-only` feature names a run that deliberately covers only the always-compiled surface ([#4901](https://github.com/bobmatnyc/trusty-tools/issues/4901))
- Qualified the `docgen` module's own doc links to `assert_region` and
  `sync_region`, which rustdoc could not resolve as bare names. #5744's
  `#![deny(rustdoc::broken_intra_doc_links)]` turned them into errors, and
  because the `docgen` feature is enabled only from `[dev-dependencies]` the
  workspace-wide link gate never documented the module — so the two broke
  `scripts/check_contracts.sh` on `main` for everyone instead.
- Stopped six doc comments in non-gated code from linking to macOS-gated items
  (`physical_footprint_mb`, `launchd`), which rustdoc could not resolve on
  Linux. #5744 measured the link count on macOS only, so these never appeared
  in its baseline and left the pre-publish contract gate red on `main`.
- `cargo install` invocations (`perform_upgrade` / `perform_upgrade_captured`,
  and everything routed through them — the installer's fallback paths, the
  in-daemon `upgrade` commands, and both MCP `upgrade` tools) now run under a
  cargo ownership guard: any cargo-untracked binary already sitting at the
  destination is atomically renamed aside first, restored on cargo failure,
  and restored when cargo's already-installed skip writes nothing. Without
  the guard, a downloader-placed binary makes `cargo install` exit 101 with
  "binary already exists in destination" (#5777, #4964 Phase 2). The guard
  threads each crate's FULL binary set via the new canonical
  `bin_resolve::installed_binaries` table, so alias and multi-binary crates
  (`tctl`, `tm`, `trusty-embedderd`, `tagent`, …) are covered — not just the
  binary named after the crate.
- The cargo ownership guard is now infallible-by-construction when
  interrupted: a guard dropped without settling (the daemon's detached
  `tokio::spawn` upgrade tasks dying on shutdown, a panic unwind, or a
  Ctrl-C abort mid-`cargo install`) restores its moved-aside binaries from
  `Drop`, and `move_aside` sweeps stale `.{name}.pre-cargo.*` asides whose
  owning pid is dead — restoring the aside when the destination is missing
  (SIGKILL, where `Drop` never runs) and deleting it otherwise. Previously
  an interrupted upgrade could leave the destination empty with the only
  copy stranded under a hidden aside name, breaking the next launchd
  respawn (#5777, code-critic round on PR #5778).
- The stale-aside sweep no longer silently discards additional stranded
  copies: when the destination is missing and MORE than one dead-pid aside
  exists for the same binary, the first (sorted) aside is restored and every
  later one is deleted with an explicit warning naming the file. Previously
  the later copies — whose contents may differ from the restored one — were
  destroyed with no distinct trace, purely because the first restore made the
  destination exist (#5777, trusty-review round on PR #5778).
- The stale-aside sweep's delete branch now logs "deleted stale pre-cargo
  aside litter" instead of reusing the restore branch's "recovered" message,
  so an operator reading the logs can tell a restore from a deletion
  (#5777, trusty-review round on PR #5778).
- `pid_is_alive` converts the aside's pid with `try_from` instead of a bare
  `as` cast: a pid above `i32::MAX` no longer wraps negative — where
  `kill(-n, 0)` would probe a process GROUP — and the (today unreachable)
  overflow maps to `kill(-1, 0)`, which reads as alive and keeps the sweep
  fail-closed (#5778).
- New `palace_resolve` module (feature `palace-resolve`) is now the single entry point for "which trusty-memory palace does this project use?". `derive_palace_id` covered three of the four precedence levels — the committed `.trusty-tools/trusty-memory.yaml` pin needs filesystem I/O and lived above it in one caller — so the other four callers answered without the pin, and trusty-mpm's pin-blind answer became `TRUSTY_MEMORY_PALACE`, which outranks the pin. Three behaviour fixes ship with the consolidation: the `parent/dir` fallback now keys on the MAIN worktree root (`git rev-parse --git-common-dir`) so a worktree and its main checkout resolve identically instead of `worktrees-agent-x` versus `<parent>-<dir>`; a pin file that exists but cannot be parsed or read is an error rather than a silent fallthrough to a derived name; and `PalaceSource` reports which level decided. `catchup`'s `derive_palace_id_for` routes through it ([#5811](https://github.com/bobmatnyc/trusty-tools/issues/5811))
- `palace_resolve::main_worktree_root` now returns `None` when the path it derived cannot be confirmed as a working tree of the same repository. It took `git rev-parse --git-common-dir` and returned that path's parent unchecked, which is the main worktree only when the common dir is `<root>/.git`. Inside a submodule — or any repo created with `--separate-git-dir` — the common dir is `<outer>/.git/modules/<name>`, so it returned `<outer>/.git/modules`: a git internals directory, named confidently, that no checkout sits under. A second `git rev-parse --show-toplevel --git-common-dir` run under the derived path now has to agree on both before it is returned, so an answer that cannot be reconciled produces `None` and every caller falls back rather than trusting a wrong path. Consumers affected: `resolve_palace`'s `parent/dir` fallback, `palace_alias`, and trusty-memory's prompt-context project-scope filter, which dropped every provenance-tagged drawer when handed the internals path ([#5819](https://github.com/bobmatnyc/trusty-tools/issues/5819))
- `ensure_project_indexed` no longer reports a successful registration when the daemon already holds that index id pointed at a different directory tree. `best_effort_create_index` read only the HTTP status, so `200 {created: false, reason: "already exists"}` was indistinguishable from a real create — the caller pinned the id and every later search was answered from the other checkout, with no error. It now reads the registered `root_path` out of the response and withholds confirmation when it names a different tree. A daemon that does not report `root_path` leaves the verdict unchanged ([#5827](https://github.com/bobmatnyc/trusty-tools/issues/5827))

### Changed

- Consolidated the three independent `EnvVarGuard` test helpers
  (`credentials::resolver`, `memory_core::dream`, `memory_core::semantic_consolidation`)
  into one shared `credentials::env_guard::EnvVarGuard`. All three restored a
  variable's prior value (or absence) identically on drop and relied on the
  same external `#[serial(dotenv_credential_env)]` group; the only difference
  was `semantic_consolidation`'s method being named `clear` instead of
  `remove`, now unified. One implementation around the process-env mutation
  race tracked in #3451, instead of three that could drift apart.
- **`embedder_client::uds` now sends and receives through `uds::rpc`, the
  shared framing entry point, instead of its own copy.** ADR-0034 §4 decided
  every UDS client routes through one module. #5169 landed the dial half
  (`connect_hardened`); the framing half did not, so `send_framed_request` had
  exactly one consumer while this client kept a private `write_all` +
  `BufReader::read_line` + `serde_json::from_str` sequence. The wire bytes are
  unchanged — `embed_batch_sends_one_newline_framed_jsonrpc_frame` asserts the
  raw request frame against a stub listener and fails if the framing drifts
  (#5180)
- **The client gained a wall-clock bound where it had none.** A daemon that
  accepted the connection and then wedged used to hold the caller open forever.
  Embed exchanges are now bounded at 600 s — far above anything that completes
  today. The point is that the wait is finite, not that it is short (#5180)
- `uds::rpc` grew three additions the migration needed:
  `send_framed_request_capped` (the response-size budget as a caller argument),
  `send_framed_notification` (one frame out, no reply — for a peer that never
  writes back), and `write_frame` / `encode_frame` (the write half alone, for
  streaming NDJSON senders). `send_framed_request` is unchanged and still
  defaults to `MAX_FRAME_BYTES` (#5180)
- The embedder client passes a 256 MiB response budget rather than the shared
  8 MiB default. An embed reply is bulk data — roughly 12 bytes per
  JSON-encoded `f32`, so ~9.5 KB per 768-dimension vector — and the dream-dedup
  pass embeds every drawer in a palace in a single batch, crossing 8 MiB at
  around 900 drawers. The shared default would have turned a working dream
  cycle into a hard failure (#5180)
- `candidate_bin_dirs` (the install-dir list behind
  `verify_installed_binary`) now returns the single canonical cargo bin dir
  (`$CARGO_HOME/bin`, falling back to `~/.cargo/bin`). `~/.local/bin` is no
  longer consulted as an install destination — with every write path flipped
  onto the canonical dir (#4964 Phase 3), a stale legacy copy there must not
  satisfy the post-upgrade health gate. Legacy copies on `PATH` are still
  found via the `which` fallback (#5777).
- `Drawer` is now `#[non_exhaustive]`, and `Drawer::content` / `Drawer::content_hash` are private behind `Drawer::content()` and `Drawer::content_hash()`. The digest is derived from the body, so a struct literal or a field assignment outside this module could mint a drawer whose digest describes text it no longer holds; `Drawer::new` and `Drawer::set_content` are now the only ways to set a body. Breaking for any consumer that read those fields directly (#5902).
- `content_hash::normalize_for_hash` strips U+200B, U+200C, U+200D and U+FEFF, and folds U+00A0 to a space, before hashing. NFC does not touch those codepoints, so the same fact pasted from a webpage and typed by hand used to produce two hashes, two memories, and no convergence. `CONTENT_HASH_VERSION` stays 1: nothing has shipped, so there is no prior state to migrate. Bidi marks are deliberately left alone (#5902).
- `share::import` takes the embedder as a parameter internally, so a test can drive an import through a failing embedder. That proves the embed runs before the durable write and aborts the insert with nothing written — previously an inspection claim with no coverage (#5902).
- `share::import` resolves the embedder once per run instead of once per inserted record. A resolution failure now aborts the whole import with an error, where before each record retried it and was counted as skipped. Both fail closed; a per-record embed failure or timeout is still skipped and the run still continues (#5902).
- `ModelTier::Interaction` resolves `us.anthropic.claude-sonnet-4-6` on AWS
  Bedrock instead of returning `None`. The analysis tier stays unmapped there:
  its Opus 4.8 inference-profile id could not be verified, and the Sonnet
  profile's shape does not predict it.
- `ModelTier::Interaction` resolves Claude Sonnet 4.6 instead of Opus 4.8, on both OpenRouter (`anthropic/claude-sonnet-4.6`) and the Anthropic first-party API (`claude-sonnet-4-6`). Bedrock's opus arms stay deliberately unmapped. See #5987.
- **Breaking:** `ModelTier::Haiku` is renamed to `ModelTier::Classification`, so the tier names its purpose rather than the model it currently resolves to. The mapped value is unchanged at Haiku 4.5 on every provider. See #5987.

### Security

- `credentials::resolver`'s precedence tests no longer print a resolved
  credential when they fail. The env tier reads real credential variables, so
  a bare `assert_eq!` on the result echoed whatever the process held — which
  is how a live OpenRouter key reached test output. Actual values now render
  through `redact_secret`, and a test provokes the failure path to prove it
  (#3451).
- `inference::types::SecretString`'s `Debug` and `Display` no longer disclose
  the first four characters of the wrapped credential, nor its byte length.
  Both now write the fixed constant `SecretString(<redacted>)`, computed from
  no part of the value, which is what DOC-45 `C-8.2` requires. Anything that
  derives `Debug` and holds a `SecretString` — `ResolvedProvider`, whose own
  doc comment promised `Debug` was safe to log — printed a live API key's head
  before this. Two property tests pin the guarantee: the rendering never varies
  with the value, and it contains no substring of it (#4632).

### Documentation

- Repaired every broken rustdoc intra-doc link in this crate and added
  `#![deny(rustdoc::broken_intra_doc_links)]` to its crate root(s), so a new
  one fails the build instead of shipping as dead text on docs.rs (#5744).

## [0.34.0] — 2026-08-14

### Added

- `search_index::index_drop_stats` (and `IndexDropStats`) report how much
  incremental index work this process has lost and how long ago
  ([#2798](https://github.com/bobmatnyc/trusty-tools/issues/2798)), so a
  saturation episode is readable state rather than only a `warn!` line. The two
  losses are separate numbers because they need different fixes:
  `dropped_batches` counts batches the pool refused at submission (none of the
  batch ran), `truncated_batches` counts batches it accepted and started and
  then cut short at the 30s budget (part of the batch landed, the rest was
  abandoned). Reporting only drops would read `0` throughout an episode in which
  every batch is accepted and then truncated. `0` means that loss has never
  happened; each `seconds_since_last_*` is `None` until the first one of its
  kind. trusty-code's `GET /health` publishes all four. `IndexDropStats` is
  `#[non_exhaustive]`, so the two added fields are not a breaking change.
- `gh::GhCommand` — the workspace's single entry point for invoking the GitHub
  CLI ([#5475](https://github.com/bobmatnyc/trusty-tools/issues/5475)), behind
  the new `gh-cli` feature (implied by `tickets`). It renders `gh <args>` with
  an optional `--repo`, working directory, and environment overlay/removals,
  and runs it blocking, on tokio, or hands back the unspawned
  `std::process::Command` for call sites with their own timeout machinery.
  Every runner returns the full exit/stdout/stderr triple in `GhOutput` and
  never decides that a non-zero exit is fatal — `gh pr checks` reports check
  state through its exit code, so that policy stays at the call site.
  `GhOutput::ok`, `nonempty_stdout`, `json`, and `gh_available` are the shared
  policies on top; a missing binary is classified as `GhError::NotInstalled`
  with the `gh auth login` hint rather than an opaque IO error.
- `tickets`' GitHub backend resolves its `gh auth token` fallback through that
  entry point. Behaviour is unchanged, including the post-trim blank-output
  rejection: `gh auth token` exits non-zero when no account is logged in, but
  with `GH_TOKEN="   "` it exits ZERO printing whitespace, which a status-only
  check would pass on as a credential.
- `PalaceRegistry::open_error_is_absent` answers whether an `open_palace` failure means the palace is genuinely not there. `open_palace` returns `anyhow::Error`, which flattens a missing `palace.json` together with a denied read, a transient `EIO`/`ESTALE`, undecodable metadata, an open-queue timeout, and a redb write-lock conflict — so callers that mapped `Err` to "not found" reported a palace they could not read as one that does not exist. The classification lives next to `open_palace` because that is the only place that knows its failure modes (#5549, ADR-0045).
- `daemon_guard::DaemonAddrLayout` resolves a daemon's base URL from its
  on-disk discovery files
  ([#5670](https://github.com/bobmatnyc/trusty-tools/issues/5670)). The logic
  was private to trusty-search's CLI, so a crate that has to probe that daemon
  without depending on it — `tga` — had no way to ask. `resolve_base_url()`
  prefers the `host:port` address file, proving it reachable over TCP first
  (#117), falls back to the port-only file, and finally to the layout's default
  port; the address file is refreshed when the fallback address answers.
  `DaemonAddrLayout::TRUSTY_SEARCH` is the shipped layout, and
  `discovery_file_path()` / `port_file_path()` expose the two paths on their
  own. Behaviour is unchanged from the trusty-search original, including the
  asymmetric fallback directories: with the isolation env var unset the address
  file sits under `$HOME` and the port file under the platform data-local dir.
- `daemon_guard::write_addr_file_atomic` writes a discovery line via
  tmp-file + fsync + rename, so a reader never observes a torn file. It is the
  one writer behind both the daemon's own write and the resolver's stale-file
  refresh.
- `daemon_guard::spawn_detached(program, args)` spawns any named binary as a detached background process with all stdio null-ed. A guard does not always boot its own binary — `tga audit` has to start `trusty-analyze`, a sibling it resolves by env override or PATH (#5670) — and the alternative was a second copy of the `Command::new(…).stdin(null)…` dance in another crate. `spawn_current_exe` is now that call with `current_exe()` resolved first, so the detached-spawn capability keeps exactly one implementation.

### Fixed

- `search_index::index_files_best_effort` no longer spawns an unbounded number
  of detached OS threads
  ([#2798](https://github.com/bobmatnyc/trusty-tools/issues/2798)). Every
  incremental index batch now goes through one shared pool: at most 4 run
  concurrently, at most 64 more queue behind them. Against a degraded but
  reachable trusty-search daemon — where #2785's retry lets a single file take
  up to ~6.2s — threads used to pile up faster than they drained, with nothing
  pushing back. At saturation a batch is DROPPED rather than blocked or queued
  without limit: blocking would stall the agent task the fail-open contract
  exists to protect. The caller contract is unchanged — still non-blocking,
  still fail-open.
- A batch also stops after a 30s budget. A `write_files` call has no size limit,
  so one large scaffold write is a single job; without the budget it would hold
  a worker for minutes and the queue would never turn over. The files the batch
  had not reached when the budget ran out are ABANDONED — nothing records which
  paths were skipped, so they are never retried from here. They become
  searchable again only when something unrelated covers them: the next write to
  the same file, a full reindex, or trusty-search's own file watcher where one
  is running for that index. The stop is counted as a truncation (see below),
  not only logged.
- `claude_config::write_json_atomic` no longer stages through the fixed
  `<path>.tmp`. Two concurrent writers — `tm launch` and the daemon are the
  real pair, and no in-process mutex can cover them — both truncated and
  filled that one file, so whichever renamed first published whatever bytes
  happened to be in it: the other writer's payload, or half of it. A reader
  watching the target during an 8-writer storm observed 128 spliced snapshots
  before the fix and none after. Staging is now `<path>.tmp.<pid>.<seq>`, a
  name no other live writer can hold (#4077).
- The backup carried the same defect: two `fs::copy` calls into one
  `<path>.bak` interleaved into a torn backup, corrupting the recovery artifact
  at the moment it is needed (1188 spliced snapshots observed pre-fix). It is
  now staged and published by rename like the target.
- A write or rename that fails removes its own staging file, so a failed call
  leaves the target byte-for-byte as it was and drops no litter.
- A failed staging write now reports `fill staging file <path>` instead of
  `publish <path> onto <dest>`, which named a rename that was never attempted.
- Drawer listings no longer let `limit` cut on drawer-UUID order, which hid the newest drawers from `memory_list` ([#4836](https://github.com/bobmatnyc/trusty-tools/issues/4836))
  - `PalaceHandle::list_drawers` and `list_drawers_in_wing` ranked on `importance` alone before truncating. Rust's sort is stable, so drawers tied on importance kept the drawer table's own order — UUID ascending, as the store iterates it — and `limit` cut on that. Importance is effectively bimodal in a live palace (1.0 for curated facts, 0.5 for everything else), so the tie-break decided almost every listing.
  - Measured on the `trusty-tools` palace: `memory_list(tag = "pre-authorized", limit = 12)` matched 94 drawers and returned the 12 with the smallest UUIDs. All nine drawers written that day fell outside the window, including the one the caller was looking for, at index 62 of 94.
  - All four sites now share one comparator, `drawer_listing_order`: `importance` descending, then `created_at` descending, then `id` ascending. Importance stays the primary key, so curated essentials still lead; recency only breaks ties, and the trailing `id` makes the order total so equal drawers cannot swap between calls.
  - The same fix reaches L1 selection, which is what a prompt actually sees. `PalaceHandle::refresh_l1` and `L1Cache::save_l1_cache` carried the same importance-only sort, and there the sort is a selection, not a display order: both truncate to 15, `open_with_intent` hydrates `l1_drawers` verbatim from the persisted snapshot, and `retrieve_l0_l1` seeds `retrieve_l2` from it. A palace with more than 15 drawers at one importance therefore filled L1 without reference to age, so recent memories could not reach a prompt even when recall ranked them well.
  - `dedup_gate` in `trusty-memory` is fixed by the same change. It asked `list_drawers` for "recent drawers" to compare against a 10-minute window, and was handed an arbitrary UUID-ordered slice that mostly predated the window, so near-duplicate detection degraded on any palace larger than its scan limit.
- `OpenIntent::ReadOnlyClient` no longer renames a palace's redb store aside and substitutes an empty database. The #702 incompatible-format recovery — `backup_incompatible_file` then a fresh `Database::create` at the original path — used to run on the first `Database::create` error regardless of intent, so a caller that declared read-only intent could relocate an operator's live store and get back an empty palace. It is now gated on `OpenIntent::Writer`; a read-only-intent open returns an error naming the path, the redb error, and the writer-intent open that can perform the recovery, and leaves the file byte-identical. Writer behaviour is unchanged (#4911).
- The `KgStoreRedb::open_with_intent` and `open_or_get_cached_db` retry loops no longer spend their backoff window on that refusal. Both retried on any error, because every failure they were written for was a transient lock or TOCTOU race; an incompatible on-disk format never resolves by waiting, so retrying it only delayed the failure by 162 ms and logged the same refusal five times (#4911).
- `PalaceRegistry::open` no longer drops a palace it cannot hydrate. It still logs a warning and keeps going, so one bad palace does not fail the whole registry open, but the skip is now recorded and readable via the new `PalaceRegistry::unopenable` / `unopenable_reason`. Previously the palace was simply absent from the registry afterwards — indistinguishable from one that never existed, which turned the refusal above into silent invisibility for the palace it was protecting (#4911).
- New `PalaceRegistry::record_unopenable`, so a host that runs its own hydration walk can file a skip into the same record. `PalaceRegistry::open` is not the path any shipped binary takes — the trusty-memory daemon walks the registry root itself — so without this the record would have stayed empty in production no matter what read it. `register_arc` clears the entry when the palace later opens, so a record cannot outlive its condition (#4911).
- New `PalaceStore::metadata_present`, the single entry point for "does this palace exist on disk". It answers with `try_exists`, so a stat the caller is DENIED reports an error rather than the `false` that `exists()` returned — the #5549 / ADR-0045 defect, in the direction that loses data, since an open-or-create caller reads `false` as permission to overwrite (#4911).
- Memory secret scanner: a `/`-bearing base64 blob is no longer exempted as a slash path. Every `/`-separated run of standard base64 is pure alphanumeric, so the charset-only segment test called it a path and let credentials — including a canonical AWS secret access key — store unredacted (#4977).
- Memory secret scanner: a bare, userinfo-free URL such as a GitHub issue or PR link no longer fails a write. Its path digits used to satisfy the base64 branch's entropy floor; the URL is now decomposed and decided segment by segment, so a URL whose path IS the secret stays blocked (#5513).
- `catchup::session_finder::parse_filename_timestamp` no longer panics on a
  session filename stem containing a multi-byte UTF-8 character
  ([#5294](https://github.com/bobmatnyc/trusty-tools/issues/5294)). Its
  length guards checked byte length, not char count, so a stem like
  `"123é456-142030"` could pass the `len() == 15` / `len() == 8` checks while
  a fixed-byte-offset slice still landed mid-character and panicked. The
  function now rejects any stem whose date/time parts are not all ASCII
  digits before slicing.
- A KG retraction that committed to redb no longer reads back as one that never
  happened ([#5424](https://github.com/bobmatnyc/trusty-tools/issues/5424)).
  `retract_triple`, `cascade_delete_by_drawer`, `retract` and `assert` commit
  before updating the in-memory adjacency; when that second step failed on a
  poisoned lock they returned a bare `kg adjacency lock poisoned` error, and a
  retry then read `Ok(0)` from storage — indistinguishable from "that fact was
  never here", with the opposite remediation. They now return the new
  `memory_core::store::kg::AdjacencyDesync` error: `CommittedButStale` names
  the operation and the rows storage already made durable, and every later
  mutation on the handle stops with `HandleStale` instead of answering a
  plausible `0`. `KnowledgeGraph::adjacency_desynced()` reports the state, which
  is sticky for the life of the handle — redb stays authoritative and the
  adjacency is rebuilt by reopening the palace.
- `PalaceStore::list_palaces` no longer reports a registry it cannot stat as an empty one ([#5532](https://github.com/bobmatnyc/trusty-tools/issues/5532))
  - The absence guard used `Path::exists`, which is `fs::metadata(..).is_ok()` and coerces every stat failure — `EACCES` from an unsearchable parent directory, `EIO`, `ELOOP` — to `false`. The function then returned `Ok(vec![])` without reaching `read_dir`, so the error propagation added in #5488 and #5526 never ran and the destructive callers (`purge_palaces`, `rebuild_palaces`, `merge_palaces`) reported a clean zero-palace run over data they never read.
  - It now uses `try_exists`, which keeps "absent" (`Ok(false)`) distinct from "cannot determine" (`Err`). A data root that does not exist yet — including one whose parents are missing, and a broken symlink — still returns an empty list, so first run is unchanged.
  - A macOS TCC denial is NOT this trigger: measured against real TCC-protected directories, TCC permits `stat` and denies only enumeration, so `read_dir` was always reached and the #5488/#5526 fixes fire as intended.
- `PalaceStore::list_palaces` no longer returns a short list and reports success when it cannot classify an entry. A denied stat on a registry child, a `palace.json` it cannot stat, an undecodable `palace.json`, and a directory entry that fails mid-enumeration now propagate an error naming the offending path instead of dropping that palace from the listing. Genuine absence — a subdirectory holding no `palace.json`, a dangling symlink, an entry unlinked mid-walk — still skips silently. The destructive callers (`purge_palaces`, `rebuild_palaces`, `merge_palaces`) already propagate, so they no longer report a clean pass over a palace they never read (#5543).
- `PalaceStore::load_palace` no longer reports a palace it cannot stat as one that is not there. Its absence guard was `Path::exists`, which is `fs::metadata(..).is_ok()` and so collapses a permission denial into `NotFound` — the one error `list_palaces` treats as benign and skips, so a palace whose permissions changed mid-walk dropped out of the listing the destructive passes act on. A denied or otherwise undeterminable probe now propagates an `Io` error naming `palace.json`; genuine absence still returns `NotFound` and still skips silently (#5549, ADR-0045).
- `PalaceStore::load_identity` keeps its `exists()` guard and now says why: an unreadable `identity.txt` reads as absent, the consumer falls back to a default prompt, and nothing destructive or enumerating branches on the answer. Marked `// intentional fail-open` per ADR-0045 decision 4 (#5549).
- `PalaceRegistry::resolve_palace_alias` probed for `palace.json` with `Path::exists()`, so an alias target it was denied to stat read as a target that is not there. The redirect was dropped and `load_palace` then ran against the alias id's own genuinely-absent directory, returning `NotFound` for the wrong palace — which `open_error_is_absent` classifies as absence, so an aliased palace that exists and merely could not be verified still reached the HTTP callers as 404. The probe is now `try_exists`, with only `Ok(false)` counting as absent; an undeterminable target keeps its redirect and `load_palace` classifies the denial one call later (#5592, ADR-0045).
- `bedrock_region_resolution` no longer fails when `AWS_REGION` is set in the
  ambient environment
  ([#5652](https://github.com/bobmatnyc/trusty-tools/issues/5652)). The test
  asserted that an empty explicit region reaches `us-east-1`, which skips the
  `TRUSTY_AWS_REGION` and `AWS_REGION` tiers that `resolve_bedrock_region` is
  documented to consult first. The precedence walk moved into a pure
  `resolve_region_from(explicit, trusty_env, aws_env)` helper that the test
  drives directly, so every tier is covered without reading or mutating
  process-wide env vars. `resolve_bedrock_region`'s behaviour is unchanged.

### Removed

- The `memory-core-kuzu` feature and the `memory_core::store::kuzu` module it
  gated ([#5695](https://github.com/bobmatnyc/trusty-tools/issues/5695)). No
  workspace member enabled the feature, so it was reachable only through
  `--all-features` — the path `cargo-semver-checks` takes — where it forced a
  cmake source build of `kuzu` and stopped the SemVer gate from running at all.
  Nothing was lost with it: the feature-gated body was a single `warn!()` behind
  a `TODO(kuzu)`, `query()` and `recall()` returned an empty vec whether or not
  the feature was on, and no `use kuzu::` existed anywhere in the tree.
  `KuzuSource`, `KuzuDatabase`, and the unconditional `discover()` /
  `default_roots()` scanners go with the module; they had no caller outside the
  module's own tests and were never re-exported from `store`.
- The `kuzu` workspace dependency, now that nothing declares it.

### Documentation

- Corrected `#4868` issue citations in `launchd_labels`, `launchd`,
  `launchd_activate`, and this crate's module index to `#4919` — the actual
  origin of the launchd-label registry work
  ([#5449](https://github.com/bobmatnyc/trusty-tools/issues/5449)). `#4868` is
  an unrelated trusty-search shutdown-flush-budget fix; three genuine
  backward-references to that real fix (its `ExitTimeOut` plist key) are
  unchanged.

## [0.30.0] — 2026-08-10

### Breaking

- `catchup::session_finder::latest_trusty_mpm_snapshot` no longer resolves across session boundaries ([#5272](https://github.com/bobmatnyc/trusty-tools/issues/5272))
  - it now requires a session id and resolves only snapshots that `sessions-log.jsonl` attributes to it, via the new `session_log::resolve_session_snapshot`. Passing `None` returns `None` instead of the newest snapshot overall
  - `session_log::resolve_latest_snapshot` keeps the session-blind fallback chain but is now used only by the legacy claude-mpm JSON store
  - `catchup::pause::write_pause_snapshot` writes under `sessions/<session-id>/` and records the snapshot path relative to the store root, so one containment-checked join serves both the new and the pre-#5272 flat layout
  - `find_paused_sessions` scans per-session directories in addition to the store root
  - a log entry whose `snapshot` escapes the store (absolute path or `..`) is refused rather than read

### Added

- `credentials::scrub_secrets(text, secrets)` removes known credential values from text this process did not author — a provider's non-2xx response body, a child process's stderr — replacing each occurrence with `[REDACTED]`, longest value first so an overlapping pair cannot leave a tail behind. `credentials::resolved_secret_values()` collects the values to scrub, walking the provider registry through the usual env > `.env.local` > secure-store resolver so a newly registered provider is covered without the caller changing. Values under 8 characters, including the empty string, are skipped: an unset or placeholder credential must not blank the message it appears in. This promotes the scrub that was private to `config keys test`, which now routes through it, so redaction has one implementation. It removes only values the caller already holds — a secret this process never resolved (one a child read from its own config, one quoted inside a provider's error body) still passes through, so scrubbed text is lower-risk, not proven secret-free ([#4321](https://github.com/bobmatnyc/trusty-tools/issues/4321))
- `panic_hook::install_panic_logger` — a process-wide panic hook that emits the
  panic payload, source location, thread name, and a force-captured backtrace
  as one `tracing::error!` before delegating to the previously installed hook.
  macOS `.ips` crash reports carry mangled Rust symbols but not the panic
  message, which left the literal cause of #4764's daemon aborts unrecoverable
  in production (#4764)
- Rooms are a real, persisted, enumerable entity (ADR-0027 T1/T2/T4). Two new
  redb tables in each palace's `kg.db` — `rooms` and `room_keys` — give every
  room a durable id, a first-seen label, and a canonical `(wing, label)` key.
  Ids are now READ from that table rather than recomputed: legacy rooms keep
  the exact `room_to_uuid` value already stamped on their drawers, and new
  rooms mint a UUIDv5, which removes the structured-collision class the old
  16-byte fold admitted for any custom room name of 9+ characters.
  - An additive backfill runs at palace open and registers a row for every
    room the palace's drawers already use. It is insert-only, so it is
    idempotent and a later rename survives every reopen; it is fail-open, so a
    registry problem degrades room listing rather than blocking the palace; and
    it is per-palace on demand, with no sweep across the whole data root.
    **It writes zero `DRAWERS` rows** — existing drawers are named, never
    reclassified or moved.
  - Labels are recovered in four steps: a rainbow table over the nine built-in
    variants, direct inversion of the fold for short labels, a dictionary
    match against the palace's own KG `room:` subjects, and a non-lossy
    `unresolved-<first8>` fallback flagged `resolved: false` for a human to
    rename.
  - `wing_id` is reserved on every room row and defaults to a per-palace
    `DEFAULT_WING_ID`. The Wing entity itself is not implemented (ADR-0027 T9,
    gated on its #3064 consumer).
- Room registry surface backing the new MCP room tools (ADR-0027 T6):
  `create_room` (idempotent — a racing second caller reads the winner's id back
  out of `ROOM_KEYS` rather than minting a second room), `rename_room`,
  `list_room_summaries`, `resolve_room_selector` (a room id or a
  case-insensitive label), and `parse_room_preserving_case`, which classifies a
  caller-typed name through the one `RoomType::parse` while keeping the
  capitalisation a human chose for the stored label.
  - `rename_room` is the ONLY code in the room registry that rewrites a row.
    It touches `ROOMS` / `ROOM_KEYS` only and provably changes zero `DRAWERS`
    bytes; it refuses to take a name already owned by another room, because
    merging two rooms is ADR-0027 D5 and is deliberately deferred.
- Room-scoped recall entry points `recall_in_room` and `recall_deep_in_room`
  (ADR-0027 T7). `retrieve_l2` has enforced a room filter since #3274 but no
  recall entry point exposed it, so a room scope was unreachable from the
  recall path. L0/L1 stay unfiltered — they are the palace's always-on identity
  and essential grounding, not search results.
- `store::room_plan::plan_rooms` — the read-only plan of what a room backfill
  would write (ADR-0027 T10), behind the new `trusty-memory rooms backfill
  --dry-run`. `backfill_rooms` now executes exactly this plan rather than
  re-deriving it, so the audit an operator approves and the write that follows
  cannot disagree. Planning opens read transactions only and is proven not to
  change one byte of `ROOMS`, `ROOM_KEYS`, or `DRAWERS`.
- Wings are a real, persisted, enumerable scope over rooms (ADR-0027 D2, ticket T9, closes [#4809](https://github.com/bobmatnyc/trusty-tools/issues/4809))
  - a Wing is the "who" axis (scope/ownership); a Room stays the "what" axis (topic).
    `engineer`/`Planning` and `pm`/`Planning` are now two distinct rooms, with no
    `Custom("engineer-planning")` name mangling
  - new `WINGS` / `WING_KEYS` redb tables in the palace's `kg.db`, initialised in the
    same transaction as `DRAWERS` and `ROOMS` so the schema is never half-present
  - every palace gets a `default` wing, seeded at open. **Wing is never required of a
    caller**: `wing_id` defaults to the default wing on every write and read, so a
    caller that never mentions a wing behaves exactly as it did before
  - existing rooms land in the default wing by NAMING, never reclassification — every
    `RoomRecord` has carried `DEFAULT_WING_ID` since T1, so the migration writes one
    wing row and changes zero drawer rows and zero room rows (proven byte-for-byte by
    `seeding_the_default_wing_changes_no_room_or_drawer_rows`)
  - seeding is insert-only and probes by id, so it is idempotent and a wing renamed
    between palace opens keeps its new name
  - `RecallScope` (`All` / `Room` / `Wing`) plus `retrieve_l2_scoped`, `recall_scoped`,
    and `list_drawers_in_wing` give wing-scoped recall and listing. A wing scope
    resolves **fail-closed** — an unresolvable scope admits nothing rather than
    everything, because a scope boundary that fails open is a leak (the #3064
    "two agent types cannot accidentally read/write the same room" criterion)
  - `resolve_or_create_room_in_wing` lets a write place a room in a named wing;
    without it a non-default wing could never receive a drawer
  - a wing rename reads the row, checks the new label is free, rewrites the row,
    points the new key at it, and retires the old key — all in ONE redb write
    transaction. No crash can leave the retired label resolving as a stale alias,
    and a concurrent `wing_create` cannot claim the new label between the check
    and the write. A rejected rename writes nothing at all
  - `retrieve_l3` / `recall_deep` gained the same `RecallScope` generalisation as
    L2, so `memory_recall_deep` honours a wing instead of ignoring it
- `retrieval::shared_embedder_initialized()` reports whether the process-wide embedder cell is live, without triggering a cold init ([#4836](https://github.com/bobmatnyc/trusty-tools/issues/4836))
  - lets a caller distinguish "the embedder is genuinely still warming" from "a startup flag was never cleared", instead of degrading on a stale signal
- `Drawer.fact_key` and the `DRAWERS_BY_FACT_KEY` redb index — storage groundwork for ADR-0028 D5's "one slot, one live fact" model, where a Tier C fact claims a namespaced slot (`pr:4818/state`) and writing that slot retires its prior occupant. `KgStoreRedb::drawer_id_for_fact_key()` answers "who holds this slot?" with a point lookup instead of a full drawer scan; the index is maintained inside the same write transaction as the row it describes, on the single-op, batch, and import paths alike, and a delete releases the slot only when the departing drawer still owns it. Purely additive: no existing `DRAWERS` row is rewritten, rows written before the field decode with `fact_key = None` through a new `PreFactKeyDrawerRecord` fallback that preserves the `completed_at` an unlinked chain would have dropped, and nothing writes a non-`None` value until the Tier C write path lands (closes [#4884](https://github.com/bobmatnyc/trusty-tools/issues/4884))
- ADR-0028 Tier C write path — `RememberOptions` now carries `fact_key` and `expires_at`, and `PalaceHandle::remember_with_options` is the single admission point for both. Naming a slot makes a write a Tier C ("current fact") write: writing a slot another drawer already holds atomically retires that incumbent, so `pr:4818/state` can be written fifty times and still occupy one slot. Admission fails closed per D4 — a key that breaks the `<domain>:<id>/<aspect>` grammar, or an `expires_at` that has already elapsed, is refused Tier C and the drawer is written exactly as it would have been before, never admitted-with-a-warning; a slot with no explicit expiry takes a 24-hour default, so an admitted Tier C fact always declares how it ends. The incumbent's retirement and the newcomer's arrival commit in ONE redb transaction (`KnowledgeGraph::upsert_drawers_atomic`), under the existing per-palace write mutex, so a concurrent writer on the same slot can neither leave two drawers claiming it nor retire an incumbent without a replacement landing (closes [#4886](https://github.com/bobmatnyc/trusty-tools/issues/4886))
- `bm25_client::Bm25Client::stats` and `Bm25Stats` — a caller can now ask a BM25
  daemon how much corpus it is serving. Without it an empty search result was
  ambiguous between "the query matched nothing" and "nothing is indexed", so a
  partially-backfilled palace served partial content while looking healthy.
- `sys_metrics::process_rss_mb` — resident memory of an arbitrary pid (macOS
  `phys_footprint`, Linux `/proc/<pid>/status` `VmRSS`). The one entry point
  every trusty-* supervisor uses to enforce a child-memory limit, so #2846's
  declared-but-never-compared `rss_limit_mb` cannot recur per-crate. `None`
  means "cannot measure", never "measured zero".
- **A relevance floor for recall results ([#5037](https://github.com/bobmatnyc/trusty-tools/issues/5037)).** `DEFAULT_RELEVANCE_FLOOR`,
  `FloorOutcome`, and `apply_relevance_floor` in a new
  `memory_core::retrieval::relevance` module. Every retrieval path in `layers.rs`
  ended in `truncate(top_k)` and nothing else, so a query with no good answer
  still returned a full `top_k` of whatever ranked highest — including L1
  drawers scoring `importance * L1_NO_SIMILARITY_PENALTY`, at most `0.15`.
  `apply_relevance_floor` is the one implementation of "below the floor, it is
  not shown", and it returns the count of what it dropped so a caller can say so
  rather than going silent. An item whose score is unknown is kept, never
  dropped.

  The default is `0.35`, picked from measured distributions against the live
  1,332-drawer `trusty-tools` palace rather than guessed: 150 candidates from 15
  off-topic prompts span 0.1500–0.3439 (75 of them at exactly 0.1500, the L1
  penalty), while 57 self-retrieval correct-drawer hits span 0.4844–0.9743 and
  1,200 candidates from real logged hook prompts span 0.4042–0.7527. `0.35` is
  the smallest swept value at which no off-topic candidate survives.

  `recall`/`recall_scoped` are deliberately unchanged: `truncate(top_k)` stays a
  length cap, and gating inside it would change every MCP and CLI recall
  caller's contract. Callers that must not show a weak match apply the floor to
  what comes back.
- `Bm25Client::missing_docs` asks the daemon which of a set of doc ids it does
  not hold — the only call that establishes coverage. `Bm25RpcError` and
  `is_method_not_found` let a caller tell a daemon that predates a method from
  one that is unreachable; both fail closed but need different operator action.
- **`same_origin_cors` and `with_guarded_middleware_same_origin_cors`** — the
  standard daemon middleware stack with the permissive CORS policy swapped for
  one that reflects only same-machine origins: loopback,
  a local webview shell (`origin_is_local_webview`), or the daemon's own
  resolved non-loopback bind ([#5052](https://github.com/bobmatnyc/trusty-tools/issues/5052)).
  `with_guarded_middleware`'s write guard is method-gated, so it never covered
  cross-origin READS; a daemon whose GET surface carries sensitive content opts
  into this variant instead. trusty-agents is the first consumer; the other
  daemons keep `with_guarded_middleware` until each is reviewed on its own.
- `search_index::IndexOptions` and `ensure_project_indexed_with`, so a caller can register a trusty-search index with its vector lane suppressed (`skip_vector: true` — BM25 and KG only, no embeddings) ([#5060](https://github.com/bobmatnyc/trusty-tools/issues/5060))
  - `ensure_project_indexed` is now a one-line wrapper over it; `IndexOptions::default()` reproduces the previous behaviour exactly, so no existing caller changes
  - `POST /indexes` now always carries a `skip_vector` field; `false` is equivalent to omitting it
- `search_index::ensure_project_indexed_reporting` returns the derived index id alongside an `IndexRegistration` saying what the daemon actually did — `Confirmed`, `NotConfirmed`, `DaemonUnreachable`, or `SkippedUnderTest`. The id-only entry points cannot distinguish a confirmed registration from a silent no-op against a down daemon, which let callers log a success they never observed. The fail-open contract is unchanged: the id is still always returned and nothing propagates (refs [#5060](https://github.com/bobmatnyc/trusty-tools/issues/5060))
- `IndexOptions` is now `#[non_exhaustive]`. The daemon already carries a third orthogonal flag this bag does not expose (`skip_kg`), so adding a field later would otherwise break external struct-literal construction in a published crate (refs [#5060](https://github.com/bobmatnyc/trusty-tools/issues/5060))
- `uds::rpc::send_framed_request` — the shared one-request/one-response,
  newline-framed JSON transport over a hardened Unix socket (ADR-0034 §4,
  #5089 step 3). Dials through `connect_hardened`, so the socket's `0700`
  directory and `0600` mode are verified before a byte is written; caps the
  response at `MAX_FRAME_BYTES` and bounds the whole exchange with a
  caller-supplied timeout. Errors are a `UdsRpcError` variant per failure
  point, and none of them may be read as an acknowledgement. The four existing
  hand-rolled clients (`embedder_client/uds.rs`, `bm25_client.rs`, and
  trusty-agents' `ctrl/socket.rs` and `bus`) migrate onto it in a follow-up
- `webhook_hmac` (feature `webhook-hmac`) — the single GitHub
  `X-Hub-Signature-256` verifier. `verify_github_signature` returns a
  three-state `SignatureVerdict` rather than a `bool`, so "no secret is
  configured" cannot be collapsed into "the signature is wrong" and silently
  become permission to proceed — the shape of trusty-analyze's live fail-open
  (ADR-0034 §3). `sign_github_body` is the matching test-harness helper.
  trusty-analyze's and trusty-review's copies are retired in #5089 step 4
- `webhook_relay` (feature `webhook-relay`) — the console→target relay wire
  contract: `RELAY_METHOD`, the borrowed `RelayFrame` the sender writes, the
  owned `RelayRequest` a receiver reads, `Provenance`, and `RelayResponse`.
  It lives here rather than in trusty-console because step 4's receivers are
  trusty-review and trusty-analyze, which cannot depend on the console — a
  contract held by one half only is two copies waiting to drift.
  `RelayResult::ack` is `#[serde(default)]` and `RelayResponse::is_ack` is the
  only predicate a deletion path may consult, so a receiver that answers with
  an empty result object has not acknowledged
- `uds::supervisor::UdsServiceSupervisor`, behind the new `uds-supervisor`
  feature: the on-demand spawn supervisor generalised out of `trusty-memory`'s
  `Bm25Supervisor`, so `trusty-console` can start `trusty-review` /
  `trusty-analyze` at webhook-delivery time without either being resident
  (ADR-0034 §1, milestone `tm 1.3.5` criterion (c)). It carries the whole state
  machine that crate had already hardened: spawn-gate serialisation against
  double-spawn and against a fan-out that satisfies the cap per-caller,
  adoption of a socket another process bound, an LRU cap on live children, an
  RSS ceiling compared against a real measurement, exponential-backoff socket
  probing, `kill_on_drop`, and SIGTERM→SIGKILL with a patience window (#5089)
- Liveness is decided by the socket, never by `try_wait()`. `SocketVerdict` is
  three-state and only ENOENT / ECONNREFUSED mean `NotServing`; a timeout or any
  other errno is `Inconclusive` and leaves the child alone, so load cannot turn
  into a respawn storm. A child evicted while still alive goes onto a `doomed`
  queue drained under the spawn gate — SIGTERM plus socket unlink, in that order
  — rather than being dropped onto `kill_on_drop`'s SIGKILL, because the doomed
  child unlinks the shared socket path as the last step of its own shutdown and
  a concurrent termination could land that unlink after the replacement bound
  the same path (#5085, #5119, #5089)
- `ServiceTimeouts` makes the spawn-probe budget, the child's own shutdown-flush
  budget and the SIGTERM patience per-service values rather than constants. Its
  constructor is a `const fn` whose assert enforces `sigterm_patience >
  shutdown_flush`, so a service that declares its timeouts as a `const` gets the
  same compile-time failure `bm25_supervisor.rs`'s `const _: () = assert!(…)`
  gave — now bound to the value actually passed to the supervisor rather than to
  a free-standing constant (#5089)
- Socket adoption is verified, not assumed: a socket that answers but fails
  `verify_socket_for_connect` is refused with `SupervisorError::UntrustedSocket`
  instead of being adopted silently or falling through to a spawn that dies on
  EADDRINUSE. This is the one path where the target's own `bind_hardened` never
  runs, which ADR-0034 §3 makes the permission bits load-bearing for (#5099,
  #5089)
- Every new public enum and struct is `#[non_exhaustive]` while the crate is
  unpublished at 0.30.0 against a released 0.28.1 (#5089)
- `ServiceTimeouts::try_new` is the fallible sibling of the `const fn`
  constructor, for a service deriving its timeouts from config rather than
  declaring them as a `const`. `#[non_exhaustive]` left no other way to build
  the value, so without it the runtime case could only panic. The type also now
  documents the sourcing rule the assert cannot check: `shutdown_flush` must be
  the supervised binary's own flush constant, imported, not a literal that
  happens to match it today (#5089)
- **New `uds` module: the `0600` socket permission ADR-0031 and ADR-0032 both
  cite as an existing property** ([#5099](https://github.com/bobmatnyc/trusty-tools/issues/5099)).
  No production code in the workspace set permissions on any socket — every
  `set_permissions` / `PermissionsExt` hit was a test fixture — so sockets were
  created at the process umask (commonly `0755`). `uds::bind_hardened` is the
  single entry point every bind site now routes through: it creates the
  containing directory at `0700` via `DirBuilder::mode()` (passed to `mkdir(2)`,
  so the directory is never observable at a wider mode) and narrows the socket
  to `0600` before the caller's first `accept`. `uds::ensure_peer_is_self`
  refuses any connection whose uid is not this process's own, via `SO_PEERCRED`
  on Linux and `getpeereid` on macOS/BSD, which is what makes the permission
  bits an enforced boundary rather than a documented intention. Gated behind a
  new `uds` feature, implied by `bm25-client` and `embedder-client`; adds no new
  dependency (`libc` moves from a macOS-only to a `cfg(unix)` target dependency).
- **`uds::connect_hardened` — the dialer's half of the same contract.** Hardening
  only the bind side left every client trusting whatever sat at the path: a
  daemon predating the change still answers, and `Bm25Supervisor` adopts an
  existing socket rather than spawning, so the daemon's own ownership check may
  never run. `connect_hardened` refuses unless the containing directory is a
  non-symlink `0700` directory owned by this uid and the socket is a non-symlink
  socket owned by this uid at `0600`. `bm25_client` and `UdsEmbedderClient` now
  dial through it.
- **`uds::check_sun_path_budget`** turns the kernel's bare `invalid argument`
  into a diagnostic naming the platform's `sun_path` capacity (104 on macOS, 108
  on Linux), the actual byte length, and the offending path.
- **`UdsSecurityError` is `#[non_exhaustive]`.** It gained two variants across
  two review rounds of this PR alone and will keep growing as the checks
  tighten. The attribute is free while this crate is unpublished at 0.30.0
  against a published 0.28.1, and stops being free once 0.30.0 ships — after
  which each variant would be a break. On an enum it constrains matching only
  (external crates need a wildcard arm), not construction; every in-tree
  consumer converts the error rather than matching it, so nothing changed.
  Matches `DedupError` (#5112) and `IndexOptions` (#5065).
- `tmux::scrollback_option_commands` and `tmux::managed_session_commands` now emit an `alternate-screen` entry alongside `history-limit` and `mouse`, and both take an `alternate_screen: bool` parameter ([#5151](https://github.com/bobmatnyc/trusty-tools/issues/5151)). `DEFAULT_TMUX_ALTERNATE_SCREEN` is `true` — tmux's own factory value — so nothing changes until a consumer passes `false`.
- Two `TmuxCommand` variants for the window option scope: `SetWindowGlobalOption` (`set-option -wg`) and `ShowWindowGlobalOption` (`show-options -wg -v`). `alternate-screen` is a pane option inheriting from the window scope, not a server option like `history-limit`. Measured against tmux 3.6b, `set-option -pg alternate-screen off` and `set-option -s alternate-screen off` both exit 0, a same-flag readback reports `off`, and the pane still enters the alternate screen; only the window scope takes effect. Pairing the two variants keeps a caller's set and its verification probe on the same scope.
- The receive half of the console→target webhook relay: `webhook_relay::Inbox` (a durable, fsync-before-return delivery store that reads the held copy back before treating a repeat as already-owned), `webhook_relay::serve` (the `webhook.deliver` listener, which acknowledges only after the inbox has taken ownership, refuses any other method by name, and distinguishes a supervisor liveness probe from a dropped delivery), and `webhook_relay::WebhookListener` (bind, serve, exit on SIGTERM, unlink before closing). Socket and inbox paths for both targets resolve from `webhook_relay::{review_socket_path, analyze_socket_path, socket_path_for, inbox_root_for}` instead of a literal in each crate, and `webhook_relay::held_count` lets `trusty-console` meter an undrained backlog without touching another service's directory. `uds::bind_singleton_hardened` takes over a socket file only on a proved `SocketVerdict::NotServing`, and that classification moved from `uds::supervisor::probe` to `uds::probe` so both callers share it (re-exported, so no existing path changes). The `webhook-relay` feature now implies `uds`.
- `uds::send_framed_request` now reports a target that hangs up without answering as `UdsRpcError::NoResponse` whichever way the platform delivers it. Closing a Unix socket that still holds unread bytes makes Linux reset the peer where macOS sends a clean EOF, so the same refusal — `webhook_relay::serve` dropping an over-long frame after reading its first bytes — used to arrive as `NoResponse` on macOS and `Read`/`ECONNRESET` on Linux. A reset that arrives after part of a frame has landed is still `Read`, since bytes did come back. Both variants were, and remain, errors that no caller may read as an acknowledgement.
- `webhook_relay::drain_once` reads a receiver's inbox back out and drives a `DeliveryProcessor`, removing an entry only after the pipeline accepted it. Exclusive per-entry claims use an `flock` the kernel releases on process death, so a drainer killed mid-processing leaves the delivery claimable rather than stranded.
- A delivery is recorded in a `<inbox>/processed/` ledger before its entry is removed, and the ledger is consulted before any processor runs — so a drainer that dies between accepting a delivery and unlinking it cannot cause the work to be repeated. The `delivery_id` deduplication the relay contract requires now lives in the drain rather than in each receiver. Markers are pruned after 30 days.
- Processing failures are counted in a durable sidecar, bounded, and quarantined under `<inbox>/quarantine/` rather than deleted; `quarantined_count` exposes that to `trusty-console`.
- `WebhookListener::with_processor` and `run_until_signal_with_processor` run the drain at startup, on every accepted delivery, and on a 30-second backstop (#5192).
- `workspace_layout` — the one resolver for trusty-mpm's managed workspace root and session-worktree base name, so the four crates that hardcoded `~/trusty-mpm-projects` and `.worktrees` independently now read the same configured values (#5203, #5204). A configured worktree base is rejected back to `.worktrees` if it is not a single path component or collides with a reserved name (`worktrees`, `.git`, `.claude`, `.base`), which keeps Claude Code's `.claude/worktrees/` agent store outside trusty-mpm's ownership predicate.
- `docgen` feature (off by default, test-facing): marker-delimited generated
  documentation regions. Renders MCP tool tables and counts from a crate's real
  descriptor function into `<!-- BEGIN GENERATED: <id> -->` regions in markdown,
  then asserts the checked-in copy matches — or rewrites it under
  `UPDATE_DOCS=1`. Rows sort by tool name so no map or source ordering reaches a
  committed file, and the `descriptor_source!` macro makes the cited symbol a
  compile-time reference rather than a hand-typed string. Adds no dependency
  (#5205)

### Fixed

- Updated doc comments and Cargo.toml that still named `open-mpm` as a
  consumer crate to say `trusty-agents` (renamed in #831), and corrected the
  `symgraph::SymbolRegistry` on-disk path from the stale, hardcoded
  `.open-mpm/state/symbol-registry.json` to `.trusty-agents/state/…`,
  matching the rest of trusty-agents's config-dir convention. The registry is
  a regenerable content-addressed cache, so existing installs simply rebuild
  it under the new path. Genuine back-compat (`OPEN_MPM_*` env-var fallbacks
  and the `.open-mpm` legacy-dir migration) is unchanged. `KuzuSource`'s
  `~/.open-mpm/memory` root is left alone too, but it is not back-compat: it
  has zero callers, its feature is enabled by nobody, and the real migrator
  (`trusty-memory`'s `kuzu_migrate`) takes a mandatory `--from <store.redb>`
  instead of discovering that path.
- `search_index`'s two mutating entry points (`ensure_project_indexed`, `index_files_best_effort`) no longer reach a live trusty-search daemon from a `cargo test` process, so a `tempfile` fixture root can no longer be registered in the operator's `indexes.toml` (closes [#4255](https://github.com/bobmatnyc/trusty-tools/issues/4255))
  - new `test_harness::running_under_test_harness()` detects a cargo test binary at runtime, which — unlike `cfg(test)` — also covers `tests/` and `[[bin]]` targets and the cross-process case where the write lands in a different process
  - `TRUSTY_ALLOW_PRODUCTION_STATE=1` is the explicit opt-in for a test that deliberately drives a real daemon; `TRUSTY_TEST_HARNESS=1` forces detection on for a child process a test spawns
  - reads are unaffected — only the writes are gated
- the memory secret detector no longer rejects ordinary Markdown-shaped prose — file:line citations, cargo feature lists, hyphenated English, decorated paths, issue/PR lists, and most bare URLs (refs [#4312](https://github.com/bobmatnyc/trusty-tools/issues/4312))
  - root cause: the base64 branch of `looks_like_secret` fired on any token of 20 chars or more containing a `/` plus one letter, whenever a segment fell outside `is_word_segment`'s deliberately narrow charset. Every Markdown decoration — backtick, `**`, `"`, `'`, `[`, `(`, `|`, `%`, `,` — put prose on the credential path. That is the single cause the four previous per-shape exemptions ([#1667](https://github.com/bobmatnyc/trusty-tools/issues/1667), [#2800](https://github.com/bobmatnyc/trusty-tools/issues/2800), [#4216](https://github.com/bobmatnyc/trusty-tools/issues/4216), #4312) each patched one symptom of
  - the branch is now gated on the charset a real blob is made of, plus an entropy floor: base64 encodes bytes, so an encoded run of that length carries an uppercase letter or a digit, while an all-lowercase run is English. Credential-bearing URLs (`scheme://user:pass@host`) are exempted from the floor by shape rather than entropy, so `postgres://user:password@host/database` is still caught while a bare documentation link is not
  - `find_secret_token` additionally treats the backtick as a token delimiter, so adjacent inline-code spans joined by a bare `/` are no longer read as one token
  - measured against `origin/main` over 18 prose shapes, 14 URL-shaped prose shapes, and 30 credential shapes: prose false positives 17 to 0 and 14 to 4. Detection is tightened in one place — a credential written flush against a backtick was previously missed
  - known limitations, all documented and pinned by tests. A backtick inside a connection-string password splits the token and that credential is missed (machine-generated credentials cannot contain a backtick; user-chosen passwords can). Four URL-shaped prose tokens carrying a digit or capital, including a bare GitHub issue link, are still flagged — exempting bare URLs outright would lose a `…/services/<id>/<id>/<token>` webhook secret, so that shape needs its own change. And requiring `user:pass@` for the URL exemption gives up one class this branch previously caught: a userinfo-free URL whose path secret is entirely lowercase and digit-free now reads as English to the entropy floor. Real webhook tokens are near-universally mixed-case or digit-bearing and stay caught
- Generated LaunchAgent plists now declare `ExitTimeOut`. Without the key
  launchd applies its "system-defined" default, which measures 5 s on macOS —
  SIGTERM, then SIGKILL 5 s later on every `launchctl bootout`, `kickstart -k`,
  logout and reboot. That is shorter than the shutdown work several trusty-*
  daemons do; trusty-search's index flush alone floors at 30 s per index, so it
  was cut off mid-write every time. The rendered window comes from the new
  `shutdown::TERMINATION_GRACE_SECS` (60 s), which `trusty-search stop` and its
  orphan reaper now wait as well, so the window a daemon plans for and the
  window its terminator grants cannot drift apart. **Already-installed agents
  keep launchd's 5 s default until their plist is regenerated** (#4393)
- memory TUI no longer hides palaces whose counts the daemon never measured — `palace_has_content()` now reads the `Option<u64>` accessors instead of the raw zeroed fields, so *unknown* counts keep a palace visible (rendered as `—`) while a measured-empty palace stays filtered out (closes [#4690](https://github.com/bobmatnyc/trusty-tools/issues/4690))
- Secret detector no longer flags dotted or underscored filenames that carry a capital letter (closes [#4739](https://github.com/bobmatnyc/trusty-tools/issues/4739))
  - `Agents.app.bak-20260729-000028` and shapes like it reached the mixed-case branch, which #4723's base64-branch narrowing never covered
  - `is_structural_token`'s segmented-identifier branch now splits on `.` and `_` as well as `-`, and accepts a `Capitalized` segment alongside `lowercase` and `UPPERCASE`
  - Measured over a 36-shape prose battery and a 30-shape credential battery: prose false positives 17 → 2, credential misses 0 → 0
  - CamelCase segments (`TrustyMemory.app.bak-…`) are a stated known bound, not fixed: admitting them would lose delimiter-segmented mixed-case credentials
- `sys_metrics::dir_size_bytes` can no longer abort the calling process. The
  walk was recursive, so descending N levels held N `ReadDir` handles open at
  once; when `std`'s `impl Drop for DirStream` hit a failing `closedir(3)` and
  panicked, the unwind ran the enclosing handles' destructors, a second
  `closedir` failed the same way, and a panic raised during unwinding is a
  non-unwinding panic Rust aborts on unconditionally. The walk is now
  iterative and holds at most one directory handle at a time — removing the
  second destructor from the unwind path — and is additionally wrapped in
  `catch_unwind`, which returns the partial byte total instead of propagating.
  This took down the `trusty-search` daemon 40 times in a week, roughly every
  7 minutes under load (#4764)
- The size walk is now bounded: it refuses to descend past 64 levels and
  abandons a walk that exceeds a 30 s wall-clock budget, reporting the partial
  total in both cases. A best-effort disk figure should never become an
  unbounded sweep of an actively-mutating tree (#4764)
- `install_and_activate` gained a forced variant. A deploy replaces the binary
  behind a byte-identical plist, so the unchanged-unit skip that removes the
  reinstall outage would have let `make deploy` finish without ever activating
  what it built — launchd kept running the old image (#4868)
- Rollback no longer reports success it did not achieve, and no longer takes
  down a daemon it should have left alone. Liveness is captured before the plist
  is overwritten, because launchd keeps a job registered after its plist file is
  deleted — so "no previous plist" never meant "nothing was running". The
  restoring bootstrap's result is now checked, and a failed restore says the
  service is down instead of claiming it was preserved (#4868)
- `launchd_labels` is now the one definition of every trusty-* LaunchAgent's
  label, and each daemon crate, the installer, and `tctl` read it instead of
  restating their own literal. They had drifted: `trusty-search service install`
  wrote and bootstrapped `com.trusty.trusty-search` while the unit launchd
  actually had loaded was `com.trusty.search`, so the install evicted nothing,
  started a second daemon contending for :7878 and the index locks (#2938), and
  left #4393's `ExitTimeOut` in a plist launchd never reads. `trusty-console`
  had the same divergence (`com.trusty.trusty-console` in code,
  `com.trusty.console` loaded). The canonical form is `com.trusty.<member with
  its `trusty-` prefix stripped>`, which every loaded unit on a real host obeys;
  `canonical_label` is that rule as code and the registry table is checked
  against it. Correcting one literal is what was done for #2827, and the defect
  came back — so the second copy is gone rather than corrected (#4868)
- `LaunchdConfig::install_and_activate` replaces the bare `install()` +
  `bootstrap()` pair for service installs. It boots out the service's recorded
  legacy labels and deletes their plists first, so an upgrade cannot leave the
  old unit running beside the new one; skips the reload entirely when the
  rendered plist matches what is installed and the label is already loaded,
  which is where the ~1 minute of release downtime came from; verifies the label
  actually came up rather than trusting `launchctl bootstrap`'s exit code
  (#2498); and restores plus re-bootstraps the previous plist if activation
  fails, so a failed install no longer leaves the service down (#4868)
- A workspace-scanning test now fails on any `com.trusty.*` / `com.bobmatnyc.*`
  label literal in production source that the registry does not own. Codesign
  identifiers (`macos_signing`) are exempt — they are a different namespace and
  renaming one invalidates a binary's designated requirement (#2558) (#4868)
- The launchd-label drift guard no longer skips production code. Four holes, each
  proven by planting a literal that passed: `#[cfg(not(test))]` and
  `#[cfg(any(…, test))]` gate PRODUCTION code but were treated as test items, so
  the scan skipped exactly what it should read (eight such sites exist);
  `strip_comment` blanked any line starting with `*`, so a deref assignment
  `*target = "…"` was read as a comment while the identical `let` form was not;
  `#[cfg(test)] use std::fmt;` puts attribute and item on one line, so consuming
  the NEXT line ate production code; and the codesign exemption was whole-line,
  so a launchd label sharing a line with a `*_IDENTIFIER` assignment was skipped
  along with it. Polarity is now checked rather than token presence, block-comment
  state is tracked across lines, a self-contained attribute line consumes nothing
  further, and only the identifier token adjacent to the marker is exempt. A
  build file may name a legacy label on a `bootout`/`unload` line — evicting an
  old label is the migration, not the drift (#4868)
- Rollback no longer reports success while the service is down. `bootstrap`
  boots out first, so on the "no previous plist but the label was loaded" path
  the running job is already gone by the time rollback executes — deleting the
  plist and returning "nothing was taken down" produced service down, plist
  gone, and a message denying both. That path now keeps the plist just written
  and bootstraps it, because the displaced job had no plist on disk and cannot be
  reconstructed; a failed revival reports the outage instead of swallowing it.
  The effects are injected so the outcome is asserted rather than the plan value,
  which is why the previous tests passed while the goal was unmet (#4868)
- `LaunchdConfig` renders a `WorkingDirectory` when one is set, so a regenerated
  unit can preserve the installed one's (#4868)
- `evict_legacy` is public, so `service uninstall` can remove a unit registered
  under an old label rather than reporting "nothing to do" (#4868)
- recall no longer serves a drawer past its `expires_at`. Expiry used to be consulted only when a palace was opened, and the daemon opens once as `OpenIntent::Writer` and holds that handle for its whole life — so a drawer that expired mid-session kept being injected until the daemon restarted. `retrieve_l0_l1`, `retrieve_l2_scoped`, and `retrieve_l3_scoped` now drop expired drawers on every read (ADR-0028 D4), which also closes a second gap: `l1_drawers` is filled from the L1 cache snapshot, which the open-time sweep never pruned, so an expired L1 drawer survived even a reopen. The read paths filter without deleting — reclamation stays with `purge_expired` and the open-time sweep, so a recall can never fail because a cleanup failed. All three sites plus the sweep now share one predicate, `Drawer::is_expired_at`, instead of hand-copying the comparison (closes [#4885](https://github.com/bobmatnyc/trusty-tools/issues/4885))
- memory secret-scanner no longer rejects ordinary prose, branch names, or short tokens as credentials (closes [#4898](https://github.com/bobmatnyc/trusty-tools/issues/4898))
  - a `+`-joined English phrase (`PM+instructions+subagents`) is recognised as prose instead of base64; `+` no longer disqualifies a token outright, and each segment must be character-class-uniform so encoder output like `j1u7nJd+tvZers+wdZyr` stays flagged
  - a delimiter segment may carry one capital anywhere, not only in first position, so a branch name like `fix-3696-slice1-gapA-emit` is a human identifier again
  - the 20-character length floor now runs before the credential-prefix test, so a 4-character token (`Asia`) can no longer match `AKIA`/`ASIA`; AWS key ids are matched by the all-uppercase shape of their first 20 bytes, which keeps `AKIAIOSFODNN7EXAMPLE-old` and a key-id/secret-key pair flagged while letting `ASIA-PACIFIC-ROLLOUT-NOTES` through
  - added a deterministic generated-encoder corpus as a ratchet on base64 and base64url miss rates
- memory recall ranks by relevance again: L2/L3 scored a candidate `eff_importance * similarity`, but inside one candidate pool `eff_importance` spans ~0.44 where similarity spans ~0.07, so the product ranked by importance and discarded the search. Importance now tilts the score by at most 5% (`IMPORTANCE_TILT`), which is the tiebreaker role its own docs described. Measured on a 1,272-drawer palace with a 400-drawer self-retrieval probe: recall@5 295/400 → 351/400, recall@1 102/400 → 291/400 (closes [#4904](https://github.com/bobmatnyc/trusty-tools/issues/4904))
  - L2 and L3 now share one `rank_score` instead of repeating the expression, so deep recall cannot be left on an older formula
  - every L2 candidate is traced with its score components before the `top_k` truncation, on the `memory_recall_rank` target — the pre-truncation view that tells "never a candidate" apart from "ranked below the cutoff"
- deferred embedding no longer drops failures silently — a drawer can no longer be stored, durable, and permanently unfindable (closes [#4906](https://github.com/bobmatnyc/trusty-tools/issues/4906))
  - the background embed lane retries transient failures with bounded exponential backoff instead of giving up on the first error
  - a final failure writes a durable row to the palace's `embed_failures.json` ledger, so the loss outlives the `warn!` that used to be its only trace — serialised through `json_rmw`, so a burst of concurrent failures keeps every row instead of only the last writer's
  - "no embedder on this host" is separated from "the embedder is here and this drawer failed"; only the second marks a drawer, so a machine with no model downloaded is not reported as having thousands of broken drawers
  - new `PalaceHandle::embed_health()` answers "which drawers have no vector" by set-differencing the drawer table against the vector index, replacing a self-retrieval guess
  - new `PalaceHandle::backfill_missing_vectors()` re-embeds drawers that already lack a vector — idempotent, safe to re-run, and a no-op on a healthy palace (it does not even resolve an embedder when there is nothing to repair)
- one failing embedder test no longer cascades into seven. `ENV_LOCK.lock().unwrap()` poisoned the shared `Mutex<()>` when the ONNX accuracy gate panicked, so the six `resolve_*` tests — pure model/provider/cache-dir resolution that never touches fastembed — failed with `PoisonError` and buried the real cause. Call sites now go through `test_env::env_lock()`, which recovers via `PoisonError::into_inner`; the lock guards no data, and `EnvVarGuard::drop` restores the environment during the panicking test's unwind (closes [#4940](https://github.com/bobmatnyc/trusty-tools/issues/4940))
- `HnswStore` no longer aliases vector ids across two live stores over one palace file, which silently overwrote one drawer's embedding with another's (closes [#5005](https://github.com/bobmatnyc/trusty-tools/issues/5005))
  - the vector-id counter now lives in redb (`vector_id_seq`) and is reserved inside the same write transaction as the insert, so every writer on the file serialises against it; an existing palace has its counter seeded to the file's high-water mark on open, and re-raised on every subsequent open so a rolling upgrade cannot leave it behind
  - `upsert` refuses an id that already has a `VECTORS` row: it allocates past it, or fails with `IdAllocationFailed` — it never overwrites
  - `PalaceHandle::embed_health` and `palace_reembed` now carry an `AliasAudit`: key presence alone reported a false all-clear for this class, and `is_healthy()` is now false when any drawer is aliased
  - an alias audit that could not run is `AliasAudit::Unavailable`, not zeros; `is_healthy()` is false for it, so a failed scan can never be read as a clean palace
  - new `PalaceHandle::repair_aliases`: the operator surface for the repair, which had no caller at all. Dry-run by default; a real run frees the whole collision group and then re-audits, and reports `Repaired` only when that verification ran and came back clean. `Partial` and `Unavailable` are distinct outcomes and neither is a success
  - `UsearchStore::unalias` now returns `UnaliasOutcome`, carrying the keys it freed but could not parse back into a drawer id instead of dropping them — those drawers would otherwise be missing from the operator's re-embed worklist inside a reported success
  - `alias_audit` no longer drops collision-group keys that are not uuids, and `AliasAudit::is_clean` now consults `key_rows` vs `distinct_vector_ids` rather than the id list alone. Two `VECTOR_KEYS` rows on one `vector_id` with non-uuid keys previously reported `is_clean() == true`, `is_healthy() == true`, and a `clean` repair while leaving the collision in place — the counts come straight off the table and no parse can shrink them, so they are the signal that cannot be fooled
- Secret detector no longer flags `::`-joined Rust symbol paths (closes [#5043](https://github.com/bobmatnyc/trusty-tools/issues/5043))
  - `Bm25Index::queryTopK`, `Sha256Hasher::finalizeInto`, `OAuth2Client::refreshToken` and `Utf8Error::validUpTo` all reached the mixed-case branch and blocked memory writes; `check_secret` runs even under `force`, so only `allow_secret_like` got past it
  - Root cause is the CamelCase rule, not the delimiter set: a segment with two capitals fails `is_human_word_segment` however the token is split, so adding `:` to `IDENTIFIER_DELIMITERS` — the fix the issue proposed — changes nothing
  - `is_symbol_path` decomposes on `::` and decides each segment on its CamelCase word structure: at most one digit run and one stray single letter per word, and a longest word of five letters — three when the segment is 8 bytes or shorter, a graduated floor rather than an exemption
  - The relaxation is keyed on `::` because it appears in no encoder alphabet; `-` and `_` are base64url's own symbols and `.` is the JWT separator, so relaxing the case rule for those measurably widens base64url misses on tokens with no colon at all, and still does not fix this issue
  - A segment too short to hold a three-letter word (`io`, `rc`, `rt`, `os`) is decided on case uniformity instead, so ordinary two-letter module names do not flag the path they sit in
  - Generated-encoder ceilings are unmoved; the measured price is credentials a human writes in path syntax (`secretKey::<blob>`, 1017 → 2022 misses per 30k) plus 37 per 20k at one chunk width, pinned as ratchets alongside a second ratchet for `::`-chunked blobs
- Added a consolidated recurrence corpus covering all seven cycles (#1667, #1676, #2800/#4216, #4312, #4739, #4898, #5043) — 26 false positives and 22 credential shapes in two tables, walked by two tests, so the next change sees the whole accumulated obligation instead of six scattered batteries
- `Bm25Stats` no longer carries `#[serde(default)]` on its fields. A daemon-side
  field rename decoded as `doc_count: 0`, which reads exactly like an empty
  palace; it now fails the decode.
- Catch-up no longer returns only the one paused session it cannot date ([#5072](https://github.com/bobmatnyc/trusty-tools/issues/5072))
  - `session_finder::parse_trusty_mpm_session` derived `paused_at` from the `session-YYYYMMDD-HHMMSS.md` filename alone, so a hand-written snapshot such as `session-20260730-bounce.md` had no timestamp. The watermark filter — `s.sort_key().is_none_or(|ts| ts > wm)`, duplicated verbatim in `catchup/mod.rs` and `catchup/json.rs` — reads an unknown key as "newer than the watermark", so that one undatable record was admitted by every watermark while all 99 well-formed snapshots in the same directory were correctly dropped
  - both `PausedSession` arms now fall back to the file's mtime when the recorded timestamp is missing or unparseable: an undated `.md` filename, and a claude-mpm JSON carrying only `session_id` (whose `paused_at` defaults to `None`). Symmetry matters because the filter is now fail-closed — rescuing one arm alone would have retired the other
  - the duplicated predicate is one `session_finder::filter_sessions_since` returning a `FilteredSessions` receipt. A session with no derivable pause instant is withheld rather than admitted unconditionally, and the count comes back in the return value: the watermark advances past a withheld session and never returns for it, so "nothing paused since last catch-up" and "N sessions existed but could not be dated" must not read alike. `full` still returns everything
- **`prepare_socket_dir` followed symlinks, which defeated the whole scheme**
  ([#5099](https://github.com/bobmatnyc/trusty-tools/issues/5099) review finding
  1). `std::fs::metadata` and `set_permissions` both resolve links, so when the
  socket directory already existed as a symlink the owner and mode checks read
  the *target's* inode and the chmod retargeted it. An attacker who pre-created
  `trusty-<uid>` as a link to any directory the running user owns passed the
  ownership check outright — verified on macOS: `mkdir` returned `EEXIST`,
  `metadata()` reported uid 502 / mode 0777 from the target, and
  `set_permissions` chmod'd the target to 0700. Directory verification now uses
  `symlink_metadata` and refuses a symlink before considering owner or mode. The
  residual post-check swap race is not closed — it needs `openat`/`fchmod` on a
  directory fd, and `/tmp`'s sticky bit makes it impractical — and the module
  documentation now states that boundary instead of claiming more than it holds.
- **A non-directory at the socket-directory path got chmod'd to `0700`.**
  `classify_existing_dir` asserted symlink and ownership but never the file
  type, so a regular file owned by this uid was classified `Narrow`, had its
  mode rewritten, and only then failed `ENOTDIR` at `bind` — mangling a file
  this process did not create and naming neither the cause nor what was
  actually there. It now refuses with `NotADirectory`, which reports the type
  `lstat` found, before anything can chmod it. Both `prepare_socket_dir` and
  `connect_hardened` apply the check.
- **A dialer reported "create socket directory …" while creating nothing.** A
  failed `symlink_metadata` on the connect path mapped to `CreateDir`; it now
  uses a dedicated `StatForConnect` variant.
- `HnswStore::search` now ranks by scanning every point when the index holds
  256 or fewer, instead of traversing the HNSW graph. The traversal returned
  only what was reachable from its descent pivot along pruned layer-0 neighbour
  lists, so a genuinely relevant drawer could be absent from the candidate
  pool — and because `hnsw_rs` seeds its level RNG from OS entropy, *which*
  drawer went missing changed on every palace open. Measured against
  brute-force truth on real 384-dim palace embeddings, 2–4% of queries lost a
  true top-5 neighbour at 6–16 points; recall is now exact below the threshold.
  The scan is also faster than the traversal it replaces at these sizes
  (27µs vs 34µs at 64 points, 45µs vs 56µs at 128); at 256 it costs 5% more.
  Palaces above 256 drawers keep the graph path and its recall loss, which is
  larger there, not smaller — 8.4% of queries lost a true top-5 neighbour at
  1024 points, and 1.8% lost the nearest one. That residual is unchanged by
  this fix (#5171)
- `HnswStore::search` now scores a re-embedded drawer against the vector
  `VECTORS` currently holds for it. Because `hnsw_rs` cannot remove a point, a
  re-upsert leaves the old embedding in the graph until the next palace open,
  and the drawer was ranked by whichever copy was closer — so a query matching
  text the drawer no longer holds came back at distance 0.0, which
  `VectorStore::search` reports as similarity 1.0. `palace_reembed` creates
  that state in bulk. The drawer also no longer occupies two result slots
  (#5171)
- `HnswStore::search` selects the exact path on the live drawer count rather
  than the graph's point count, so deletes and re-embeds accumulating within a
  session can no longer push a small palace back onto the approximate path
  (#5171)
- Below the threshold, `HnswStore::search` no longer trims its candidate list
  before re-scoring re-embedded drawers. A drawer that has been re-embedded is
  ranked provisionally by whichever of its two embeddings is nearer, and
  trimming on that optimistic score let a drawer whose SUPERSEDED vector sat
  near the query push a genuinely nearer drawer out of the results entirely —
  the same lost-neighbour symptom this fix exists to remove, reached through
  re-embedding rather than through the graph. `palace_reembed` puts every
  drawer in that state (#5171)
- the dream cycle no longer panics when it caps drawer text that contains multi-byte UTF-8 — CJK, Cyrillic, emoji, or accented Latin (refs [#5187](https://github.com/bobmatnyc/trusty-tools/issues/5187))
  - root cause: `merge_into` capped merged drawer content with `String::truncate(500)`. `truncate` asserts its argument is a char boundary, so whenever byte 500 of the merged string landed inside a multi-byte char it panicked with `assertion failed: self.is_char_boundary(new_len)`, killing a `tokio-rt-worker` inside the shipped `com.trusty.memory` daemon mid-consolidation
  - the same defect was present a second time in the semantic pass: the failure log for a canonical drawer sliced `&content[..content.len().min(80)]`, so an error-path log statement could itself panic the pass
  - both sites now route through one `char_safe_prefix` helper that rounds the cap DOWN to the nearest char boundary via `str::floor_char_boundary`. The cut is char-aligned, never grapheme-aligned — a combining mark can be separated from its base letter, which stays valid UTF-8 and cannot panic
- `PalaceHandle::forget` now returns `ForgetOutcome` (`Deleted` / `NotFound`) instead of `Result<()>`, so a caller can tell a real delete from a no-op. `drawers.retain` never reports whether it matched, so forgetting a drawer id that was never stored was indistinguishable from deleting one (closes [#5231](https://github.com/bobmatnyc/trusty-tools/issues/5231))
  - a failed drawer-metadata delete is now an error rather than a `warn!` when the drawer existed: redb is what `PalaceHandle::open` reloads the drawer table from, so a surviving row resurrects the drawer on the next open. The metadata delete also runs first, so that failure leaves the drawer wholly intact instead of half-deleted. Vector and KG-triple removal stay best-effort — survivors are orphans reclaimed by `palace_compact`, not undead drawers
  - `purge_expired` and the dream `prune_pass` / `content_prune_pass` / `dream_consolidate_room` counters now report drawers actually removed rather than candidates attempted; the content-prune count could also exceed reality by exiting early on its wall-clock budget

### Changed

- AtlasCloud's seeded `default_model` is now `deepseek-ai/deepseek-v4-flash`,
  replacing `openai/gpt-5.6-sol`
  ([#3765](https://github.com/bobmatnyc/trusty-tools/issues/3765)).
  A live probe found AtlasCloud gates its catalog by account PLAN, not only by
  key validity: a Coding-Plan key answers `403 invalid token for coding plan`
  for `openai/gpt-5.6-sol` and most of the catalog even though `GET /v1/models`
  lists them, so "just pick AtlasCloud" failed on a valid key. The replacement
  was verified live on such a key — a real completion and a real OpenAI-style
  `tool_calls` response — and has a 1,048,576-token context with the cheapest
  rates of the callable set. It is Coding-Plan-informed, which the seed comment
  records; `max_context_window` is unchanged at 1,050,000 because it is the
  provider-level fallback, not this model's own window.
- `bin_resolve::resolve_binary` now delegates to an internal
  `resolve_binary_in`, which takes the well-known-directory fallback list as a
  parameter. Behaviour is identical; the seam exists so the fallback branch —
  "find a binary the process `PATH` does not list", the branch a launchd-spawned
  daemon depends on — can be tested without mutating the process-global `PATH`
  (#4125)
- The memory write path resolves a drawer's `room_id` through the new room
  registry instead of hashing a `RoomType`'s `Debug` string, and the room
  filters on `list_drawers` / `retrieve_l2` resolve the same way. Both fall
  back to the legacy fold when a palace has no registry row, so filtering on an
  un-backfilled palace is byte-identical to before. Room selection remains
  caller-supplied-or-`General`: content and tag inference are deliberately not
  implemented, because a mis-inferred room fails invisibly (ADR-0027 D4.4).
- The documented palace model is `Palace -> Wing -> Room -> Drawer`. A *closet*
  is not a hierarchy level — it is the many-to-many keyword -> drawer-ids
  inverted index on `PalaceHandle`, and the field keeps its name (ADR-0027 D3).
- Room-filter resolution is performed before the drawer (and closet) read guards
  are acquired on the `list_drawers` and `retrieve_l2` paths, so the redb read
  transaction no longer runs while a palace lock is held.
- `retrieve_l3` takes an optional `room_filter`, matching `retrieve_l2`
  (ADR-0027 T7). Deep recall was the one retrieval path a room scope could not
  reach, so a caller narrowing to one room silently got every room back. Callers
  pass `None` for the previous behaviour, which is byte-identical; when a filter
  is set the search over-fetches so filtered-out neighbours do not eat the
  `top_k` budget.
- `RememberOptions` gains a `wing_id: Option<Uuid>` field (ADR-0027 T9, [#4809](https://github.com/bobmatnyc/trusty-tools/issues/4809))
  - `None` (the default) resolves the room in the palace's default wing, which is
    byte-identical to the previous behaviour — every in-tree call site constructs
    `RememberOptions` with `..Default::default()` and is unaffected
  - external callers that build the struct with an exhaustive literal will need to add
    the field; note this when cutting the next release of this crate
- A displaced Tier C drawer now has its own `fact_key` cleared, not just its index entry moved. #4884's storage layer deliberately left the field reading the old slot name, which was correct while nothing read it as a liveness signal; with a write path it would let `load_drawers()` show two drawers claiming one slot. `expires_at` is cleared with it — on a Tier C drawer that field IS the retirement condition D4 demanded, and supersession has discharged it, so the demoted record becomes an ordinary permanent Tier E drawer rather than self-destructing at the next sweep
- The expiry sweeps (`PalaceHandle::open_with_intent`, `purge_expired`) skip drawers holding a Tier C slot. Read-time expiry (#4885) already stops an expired current fact being served, which is the demotion D6 asks for; hard-deleting the row on top of that would destroy the corrected record D6 preserves and orphan the supersession pointer #4887 will hang off it
- **MSRV raised to Rust 1.94** (was 1.91). `aws-config` >= 1.9.0 and
  `aws-sdk-bedrockruntime` >= 1.136.0, published 2026-07-08, declare
  `rust-version = "1.94.1"`; because those are unpinned caret ranges in the
  workspace manifest, `cargo install` **without `--locked`** re-resolves into
  them and then refuses to build on rustc below 1.94.1 — the reported
  `cargo install trusty-code` failure on rustc 1.91.1. Users on rustc
  1.91-1.93 must `rustup update` before installing any `trusty-*` crate. See
  [ADR-0029](../../docs/adr/0029-msrv-1-94-and-edition-policy.md)
  ([#4928](https://github.com/bobmatnyc/trusty-tools/pull/4928))
- `PalaceHandle::embed_health` states its liveness filter as
  `!expired || tier_c` instead of `!(expired && !tier_c)`. Same drawers, same
  order — De Morgan on the guard clippy flagged as `nonminimal_bool`, which
  broke `cargo clippy -p trusty-common --features memory-core --all-targets
  -- -D warnings` on `main`. The new form also reads as the doc comment already
  described it: keep a drawer unless it is expired and not Tier C
- **BM25 and embedder sockets move into a per-uid directory**
  ([#5099](https://github.com/bobmatnyc/trusty-tools/issues/5099)).
  `bm25_client::socket_path_for_palace` and `UdsEmbedderClient::default_path`
  resolved to `$TMPDIR`, falling back to `/tmp` when `TMPDIR` was unset — mode
  `1777` and owned by root on a Linux host, so the socket was reachable by every
  local user and the directory could be neither narrowed nor trusted. Both now
  resolve under `uds::scratch_socket_dir()` — `<$TMPDIR or /tmp>/trusty-<uid>` —
  which the daemon holds at `0700`. **A running daemon must be restarted to be
  found at the new path**; the client and daemon resolvers changed together.
  The extra path segment costs 11 bytes of the kernel's `sun_path` budget (104
  on macOS, where `$TMPDIR` alone is ~50), narrowing the usable palace-name
  length from roughly 37 characters to roughly 26.

## [0.28.0] — 2026-08-03

### Added

- **`inference::streaming::StreamAssembly` — rebuild a `ChatResponse` from
  streamed events (issue #4425).** The inverse of the existing
  `buffered_stream`: push `ChatStreamEvent`s in arrival order, then
  `into_response()` yields the same response the buffered `chat()` path would
  have returned for that turn — text concatenated, tool-call fragments merged
  by `index`, finish reason and usage carried from the terminal `Done`. It is a
  pure synchronous accumulator taking no callback, so the caller keeps its poll
  loop and may `await` arbitrary work (rendering a delta to a UI) between
  pushes. Without it, every consumer adopting `chat_stream` had to hand-roll
  the same three-part bookkeeping — the reason trusty-code's streaming
  migration looked like an agent-loop rewrite rather than one swapped call.
- **`InferenceError::MissingConfig(String)` (issue #4425).**
  `MissingCredential` can only name a `ProviderId` — it carries no
  operator-actionable message and cannot describe a missing NON-credential
  setting (an unset region, an unconfigured model slug). trusty-code's
  migration onto this enum would otherwise have had to flatten those messages
  into `Unsupported`, whose display text ("unsupported inference capability:
  OPENROUTER_API_KEY not set") actively misleads. Classifies as an alarm and
  never as retryable, matching `MissingCredential`. **Breaking for exhaustive
  matches** over `InferenceError` (the enum is not `#[non_exhaustive]`);
  in-tree consumers were verified to build.
- **`PromptTokensDetails` and `UsageBlock` are re-exported at the `inference`
  root.** A consumer that owns a `ChatResponse` owns its wire usage block;
  reading it previously meant reaching into `inference::types::usage`.
- **`InferenceAdapter::capabilities_for(model)` — the model-aware capability
  accessor (issue #4425).** `capabilities()` assumes one adapter serves one
  provider, but a ROUTING adapter picks its backend per request from the model
  slug (trusty-code's `OpenAiCompatClient` spans OpenRouter / Fireworks /
  Together / AtlasCloud; its `DispatchingLlmClient` adds Bedrock). Such an
  adapter could only answer with one hard-wired provider's profile, which is
  silently wrong for every other backend it serves — the OpenRouter-only usage
  directive, `cache_control` support, the tool dialect, and the context-window
  fallback tier all differ. `capabilities_for` defaults to `capabilities()`, so
  every single-provider adapter is unaffected; a routing adapter overrides it to
  resolve through the same gate its `chat`/`chat_stream` use.
  **`context_window`'s default now derives its provider tier from
  `capabilities_for(model)`** rather than `capabilities()` — a behaviour change
  only for adapters that override `capabilities_for` (none did before this
  release). Not a breaking change: both are defaulted trait methods.
- **`trusty_common::supervision::launchd_supervision()` answers in THREE states**, because "launchd does not run this PID" and "launchd could not be asked" have opposite consequences and must never be conflated. An unspawnable `launchctl`, a non-zero exit, or a table with no parseable rows reports `Unknown` — never a confident `Supervised`. `is_launchd_supervised()` is kept as the boolean adapter for the post-upgrade self-restart decision and maps `Unknown` to `false`, the conservative direction there ([#4469](https://github.com/bobmatnyc/trusty-tools/issues/4469)).

- **The `launchctl` query is bounded by a 5-second timeout.** It runs on the daemon-start path, so an unbounded wait would let a wedged or saturated launchd hang startup indefinitely — an availability bug introduced by a diagnostic. The child is killed and reaped on expiry, and the timeout surfaces as `Unknown`, which every consumer already handles ([#4469](https://github.com/bobmatnyc/trusty-tools/issues/4469)).
- **`claude_config::quarantine_path`** — computes a unique, timestamped
  quarantine name (`<path>.corrupt-<UTC stamp>`) for a corrupt config file
  ([#4206](https://github.com/bobmatnyc/trusty-tools/issues/4206)). Two
  independent trusty-mpm writers previously renamed a malformed `.claude.json`
  to the same fixed `.claude.json.corrupt`, so a second quarantine silently
  destroyed the first one's bytes. Purely additive: no existing behaviour
  changes.

- `json_rmw`: cross-process locked read-modify-write for whole-file JSON
  documents — the single implementation of the load → mutate → save critical
  section that `trusty-mpm`'s `projects.json`, `trusty-gworkspace`'s
  `tokens.json` (#3502) and the epic #4207 worktree registry all need.
  `json_rmw::update` takes an exclusive advisory lock on a `<path>.lock`
  sidecar, re-reads the document under that lock (never trusting a caller's
  stale copy), applies the mutation, and publishes atomically via a
  per-writer-unique temp file + `fsync` + `rename` + directory `fsync`. Never
  fails open: a failed lock, read, parse or write returns `Err` with the
  document byte-for-byte unchanged, and only a genuinely absent file starts
  from `Default`. Adds `fd-lock` as an unconditional dependency.

- **`project_index_id` — project-derived trusty-search index identity (#4207).**
  New `ProjectIdentity` (origin + root + operator) with a pure, deterministic
  `index_id()`, plus `derive_project_index_id()` and
  `resolve_operator_identity()`. Unlike
  the basename rule in `index_id` (which collides for unrelated checkouts sharing
  a directory name) and the session-worktree UUID (which binds service identity to
  ephemeral writer isolation), this id *partitions*: the canonical content-tree
  root is a hashed component, so sibling clones, linked worktrees, and differing
  accounts derive distinct ids by construction. Derivation only — nothing is wired
  into `ensure_project_indexed`, `trusty-search serve`, or the daemon's resolution
  path; registry reconciliation and migration of existing indexes are separate
  slices of #4207. No behaviour change for any existing caller.

  Derivation reads no environment variable of its own, but it is NOT fully
  hermetic (corrected, #4269): `resolve_operator_identity` shells out to `git
  config`, so two callers on one tree CAN derive different ids when `HOME` or
  `GIT_CONFIG_GLOBAL` differ and the repo sets no local `user.email` — see
  `project_index_id.rs`'s own note. The launchd daemon and a shell CLI are
  precisely that pair, since the daemon runs under a plist environment while CLI
  invocations inherit the shell's. Set a repo-local `user.email` to pin it. The
  `index_id()` docs enumerate exactly which inputs are mutable — `origin` moves on
  the first commit, on `git remote add origin`, and on a new root commit — each
  pinned by a test, so the migration slice inherits a true guarantee rather than an
  assumption of permanence.

---
- **`inference::bedrock` streams natively via `ConverseStream` (issue #4426).**
  `BedrockAdapter` now overrides `InferenceAdapter::chat_stream` with AWS's
  real streaming operation instead of inheriting the trait's buffered fallback,
  so a `bedrock/*` turn arrives token-by-token rather than as one delta emitted
  after the model already finished. The event handling is ported from the
  implementation proven in production on `chat::bedrock_impl` (#3767) and
  extended: `ContentBlockDelta::Text` → `ChatStreamEvent::Delta`, tool-use
  block starts and partial-JSON argument fragments → `ChatStreamEvent::ToolCall`
  (which the `chat::ChatProvider` path never supported), `MessageStop` +
  `Metadata` folded into the single terminal `Done` carrying the finish reason
  and token tally, and a mid-stream failure surfacing as a terminal `Err` and
  never as a `Done`. Both transports build their request from ONE shared
  conversion (`build_converse_parts`), so streamed and buffered turns cannot
  disagree about messages, sampling, tool config, or the reported
  `finish_reason`. Consumers that delegate `chat_stream` to the shared adapter —
  trusty-code's `BedrockChatClient` — get this with no change of their own.
- 13 credential environment variables that a census of production source found
  in use but that the registry could not name, so no consumer could route them
  through the env → `.env.local` → store precedence even if it wanted to:
  `GITHUB_TOKEN`, `GH_TOKEN`, `GITHUB_APP_PRIVATE_KEY`, `GITHUB_WEBHOOK_SECRET`,
  `JIRA_TOKEN`, `JIRA_API_TOKEN`, `LINEAR_API_KEY`, `BITBUCKET_TOKEN`,
  `BITBUCKET_APP_PASSWORD`, `BRAVE_API_KEY`, `GOOGLE_OAUTH_CLIENT_SECRET`,
  `SLACK_APP_TOKEN`, `TAGENT_API_TOKEN`. `SLACK_APP_TOKEN` was the sharpest gap
  — it sat unmapped between its two mapped siblings `SLACK_BOT_TOKEN` and
  `SLACK_USER_TOKEN`. The registry now covers all 23 censused names, pinned by
  `registry_covers_the_full_census`, which fails in both directions so neither
  the table nor the census can drift alone. Registering a name grants nothing
  and migrates no call site: authorization is
  [#4566](https://github.com/bobmatnyc/trusty-tools/issues/4566) and the
  consumer migration is
  [#4571](https://github.com/bobmatnyc/trusty-tools/issues/4571). Three of the
  new entries (`JIRA_TOKEN`, `JIRA_API_TOKEN`, `LINEAR_API_KEY`) are what makes
  [#4478](https://github.com/bobmatnyc/trusty-tools/issues/4478) question (b)
  answerable.
- `credentials::CredentialRef` — the opaque, durable, **non-secret** handle that
  names a credential without carrying it (closes
  [#4565](https://github.com/bobmatnyc/trusty-tools/issues/4565), epic
  [#4040](https://github.com/bobmatnyc/trusty-tools/issues/4040), DOC-45
  `C-2.1`–`C-2.7`). `credential_ref` had zero hits under `crates/*/src/**`
  despite being an acceptance bullet of the closed-as-completed #2808, so
  anything that needed to *refer* to a credential had to *hold* one — which is
  why `McpService.env` is a map of literal API keys in a hand-editable TOML. A
  ref is safe in a git-tracked file, a config row, a log line, an audit record,
  and a model-visible tool result: its grammar is lowercase-kebab segments,
  ≤ 64 bytes, at most one `/`, which no realistic API key, JWT, OAuth token, or
  PEM body can satisfy. Pinned by
  `realistic_credentials_are_rejected_by_the_grammar` against specimens shaped
  like every credential format the registry names. Stable across rotation, and
  shape-agnostic: one type, one entry point, and no code path that exists only
  for OAuth or only for a plain API key.
- `credentials::Secret<T>` — the wrapper a resolved credential comes back in.
  Its `Debug`/`Display` render a constant that is not merely redacted but
  *independent of the value* (the impls carry no `T: Debug` bound, so they
  cannot read it), and it implements neither `Serialize`, `Deserialize`,
  `Clone`, `Deref`, nor `PartialEq`. Each omission is a closed leak path; the
  absent `Serialize` is the load-bearing one, because every config struct in the
  workspace derives it, so a `Secret` cannot compile inside one. Three
  compile-time assertions (the `assert_not_impl` coherence trick, inlined rather
  than adding a dependency) fail the build if any of the three traits is ever
  added.
- `credentials::resolve(&CredentialRef, &Principal, &Scope) -> Result<Secret<String>, CredentialError>`
  — the single resolution entry point, called where the credential is consumed
  rather than at config load (`C-3.3`, `C-8.4`). `resolve_client` is the same
  entry point with the value consumed in place, handing back an
  already-authenticated handle so the caller never sees the string (`C-3.4`,
  DOC-63 `S-5.1`). A ref naming a provider absent from the registry fails with
  `Missing` carrying a remediation that names the registry (`C-2.7`).
- `credentials::CredentialError` — `Missing` / `Denied` / `Expired` /
  `ZeroScope` / `ScopeUnavailable`. Every variant is recoverable, carries the
  `CredentialRef` and the `Principal`, renders an actionable remediation, and
  can hold no secret material by construction. The fifth variant is DOC-45
  `C-5.5`'s deliberate addition to #4040's stated four, kept distinct from
  `ZeroScope` by `C-5.6` because "widen the grant" is advice that cannot be
  followed for a provider that has no such scope.
- `credentials::Principal`, `ServiceId`, `Scope`, `Access` — the vocabulary
  `resolve`'s final signature is written in. `Principal` is a closed,
  `#[non_exhaustive]` enumeration carrying `Operator` and `Service` only:
  DOC-45 `C-1.3` is PROVISIONAL pending owner question Q-B and says in terms
  not to implement the `Assistant` variant until it is answered, so #4566 adds
  `Assistant` and `SubAgent` without a breaking change.
- `SecretString::into_secret` — the one-line migration from the older inference
  wrapper to the canonical `Secret<String>`.
- **`KnowledgeGraph::top_degree_subgraph` and `KnowledgeGraph::expand_neighbors`
  (issue #4670).** Two progressive-exploration primitives over the already-
  resident `petgraph::StableGraph`, backing the palace graph view's bounded
  first paint and click-to-expand. `top_degree_subgraph(limit)` returns the
  highest-degree entities (ties broken by name, so repeated calls are
  byte-identical) plus the induced edges among them, in O(V log V + E).
  `expand_neighbors(entity, direction, max_hops)` runs a direction-aware
  (`ExpandDirection::{In, Out, Both}`), hop-bounded BFS and returns the reached
  nodes — origin first, each carrying its graph-wide degree rather than its
  degree within the fragment — plus every traversed edge. Both emit edges as
  `Triple`s so callers need no second wire format. Neither touches disk.

### Fixed

- `semantic_consolidation::inference_available_false_without_key` no longer
  fails on any machine that exports a real `OPENROUTER_API_KEY` (refs [#4407](https://github.com/bobmatnyc/trusty-tools/issues/4407), [#3451](https://github.com/bobmatnyc/trusty-tools/issues/3451)).
  The test asserts the inference gate stays closed with no key configured, but
  `inference_available("", false)` falls back to reading that variable from the
  process environment — so "absent from the ambient shell" was an unstated
  precondition, and its `#[serial]` group excluded concurrent test writers while
  doing nothing about the environment the suite inherits. It now CLEARS the
  variable for its body via an `EnvVarGuard::clear` (restored on drop), which is
  what it always claimed to test.
- **`is_launchd_supervised()` was an environment-variable heuristic an unsupervised child could satisfy, so it self-reported as supervised** ([#4469](https://github.com/bobmatnyc/trusty-tools/issues/4469)). It returned `true` whenever `XPC_SERVICE_NAME` was set and `TERM_PROGRAM` was not — a condition every child inherits for free — with a `getppid() == 1` fallback that any orphan whose parent exited also satisfies. A `tm daemon` child could therefore pass the [#4230](https://github.com/bobmatnyc/trusty-tools/issues/4230) callee-side guard and publish `supervised: true` on `/health`, making the documented `curl /health | jq '.supervised'` restart verification unsound in exactly the case it exists to catch. The answer now comes from launchd itself: the new `trusty_common::supervision` module matches `std::process::id()` against the PID column of `launchctl list`. It is an EXACT PID match, never an ancestor walk — `Terminal.app` is itself a launchd job, so walking the tree would reintroduce the same false positive.
- **The `memory_remember` secret scanner no longer false-positives on
  slash-separated issue/PR-number lists (issue #2800).** A checkpoint
  enumerating tickets as `#2763/#2774/#2780/#2782/#2790` was rejected as a
  "likely secret/credential token": the `/` separators set the base64-symbol
  flag and the digits set the digit flag, so the base64-blob branch of
  `looks_like_secret` fired on a token containing no letters at all. Observed
  live twice; agents worked around it by rewording or dropping detail, silently
  degrading session-checkpoint fidelity. `looks_like_secret` now allowlists
  tokens built only from `#`, `/`, and ASCII digits, alongside the existing
  git-SHA carve-out. The exemption is charset-scoped and strictly narrower than
  the SHA allowlist — a single alphabetic character, or a `+`, takes a token
  back onto the normal heuristic path, so every credential shape the module
  already blocked stays blocked.

- **`project_index_id` documentation corrected**
  ([#4269](https://github.com/bobmatnyc/trusty-tools/issues/4269), amended under
  [#4288](https://github.com/bobmatnyc/trusty-tools/issues/4288)). The module
  stated without qualification that `root` is immutable and recommended that the
  wiring/migration slice "reconcile on `root`". Four routine actions move it —
  `mv proj`, a GitHub repo rename, a repo transfer, and `git remote remove
  origin` — and reconciling on it would reintroduce the silent-orphan class the
  identity work exists to remove. The immutability claims are now qualified
  ("under ordinary git operations"), the four movers are documented, and the
  recommendation points at a git-maintained anchor instead. The CHANGELOG's
  hermeticity claim is likewise corrected: two callers CAN derive different ids
  when `HOME`/`GIT_CONFIG_GLOBAL` differ and the repo sets no local
  `user.email`. Documentation only — no code change.
- `bin_resolve::is_ephemeral_build_path` now also rejects any path under a system temp root (`/tmp`, `/private/tmp`, `/var/tmp`, macOS `/var/folders`, and the live `std::env::temp_dir()`), matched as component-wise path prefixes rather than substrings. Previously the guard enumerated only `target/debug`, `target/release` and the two worktree layouts, so a scratch binary under an agent harness's temp scratchpad read as an ordinary installed path and was accepted as stable (#4485).
- A model slug's provider prefix no longer reaches a direct provider on the wire
  (closes [#4493](https://github.com/bobmatnyc/trusty-tools/issues/4493)).
  `provider_for` CONSUMES the `<prefix>/` marker to route — so with an
  `OPENAI_API_KEY` present, `openai/gpt-4o-mini` routed to OpenAI-direct — but the
  slug then travelled into the request body unchanged, and `api.openai.com` 400s
  on a model id it does not publish. The new `ProviderId::wire_model_id` removes
  exactly one leading marker, and only when it names that provider, so a slash
  inside a real model id survives (`accounts/fireworks/models/…`,
  `meta-llama/…`) and a nested vendor segment does too
  (`atlascloud/openai/gpt-5.6-sol` → `openai/gpt-5.6-sol`). OpenRouter is exempt
  and still transmits the full `vendor/model` slug verbatim — it routes by that
  slug and serves first-party models under a genuine `openrouter/` vendor. The
  two adapters that had each hand-rolled this strip for one provider
  (Bedrock, Anthropic-direct) now delegate to the shared rule.
- `PalaceRow` now distinguishes an unknown count from a zero one ([#4682](https://github.com/bobmatnyc/trusty-tools/issues/4682))
  - `GET /api/v1/palaces` returns `cached: false` with all counts zeroed for any palace whose handle is not resident (2,180 of 2,183 on a live daemon); those zeros mean *unknown*, not *empty*
  - rows parsed from an uncached entry are flagged `counts_unknown`, and the new `vectors()` / `drawers()` / `kg_triples()` / `nodes()` / `edges()` accessors return `Option<u64>` so a renderer cannot print a placeholder as a measurement
  - the dashboard memory panel, the `trusty-memory monitor palaces` CLI, and the `/ui` web dashboard render `—` for those counts and sum only measured ones
  - a daemon that omits `cached` entirely (pre-#4640) is still trusted, so counts do not regress to `—` against an older daemon
  - `MemoryClient::fetch_palace()` hits `GET /api/v1/palaces/{id}` to fetch live counts for a single palace, alongside the new `parse_palace_detail()` and `format_opt_count()` helpers

### Changed

- `credentials` is now a top-level module, `trusty_common::credentials`, rather
  than a submodule of `inference` (closes
  [#4564](https://github.com/bobmatnyc/trusty-tools/issues/4564), epic
  [#4040](https://github.com/bobmatnyc/trusty-tools/issues/4040), DOC-45). The
  resolver was never inference-specific — four of its ten registry entries were
  Slack, Slack-user, Telegram and `claude-code` tokens, and its own doc comment
  already said *"Not limited to inference providers"* — so the path was actively
  misleading consumers into adding a raw `std::env::var` read instead of finding
  it. `trusty_common::inference::credentials` remains as a `#[deprecated]`
  re-export for one release; every in-tree consumer moved to the new path in the
  same change. The `credentials` cargo feature is unchanged and still builds
  without `inference-client`.
- The provider registry moved to `credentials::registry` and is now a
  `REGISTRY` table rather than a `match`, so it can be enumerated and asserted
  complete. `env_var_for` keeps its signature and its case-insensitive lookup;
  `registered_providers()` is new.
- `inference::types::SecretString` is documented as superseded by
  `credentials::Secret`. Its behaviour is unchanged; note that its
  four-character head preview does **not** meet DOC-45 `C-8.2`, and collapsing
  the two types is left to a follow-up because it requires changing the existing
  test that pins that preview's shape.

Note: this change adds **no authorization**. `resolve` accepts a `Principal` and
checks no grant against it — grants, the ACL, default-deny and the code-owned
floor are [#4566](https://github.com/bobmatnyc/trusty-tools/issues/4566). The
signature is final so no consumer is migrated twice.
- **`bin_resolve::is_under_system_temp` is now public (issue #4638).** Promoted
  from a private helper of `is_ephemeral_build_path` so trusty-code's turn
  recorder can ask the one question it needs — "is this project root under a
  system temp root?" — without duplicating the #4485 temp-root prefix,
  `TMPDIR`, and macOS symlink-alias logic. Behavior is unchanged; this is a
  visibility change only.
  - Callers deciding whether a PROJECT root is durable must use this rather
    than `is_ephemeral_build_path`, whose `EPHEMERAL_PATH_SEGMENTS` half also
    flags `.claude/worktrees/` — an ephemeral BINARY location but a durable
    project checkout that carries the repo's git remote. A new test
    (`is_under_system_temp_is_true_for_temp_and_false_for_worktrees`) pins that
    distinction so the two predicates cannot quietly converge.

## [0.27.0] — 2026-07-27

MINOR, not patch — deliberately. `ChatEvent::Usage` (added below) is a new
variant on an enum that was neither `#[non_exhaustive]` nor private, so every
downstream exhaustive `match` over it stops compiling with E0004; five
in-workspace consumers had to gain an arm. Shipping that as 0.26.3 would have
let `^0.26` re-resolve the ALREADY-PUBLISHED, arm-less consumer sources onto
the new variant and hard-fail `cargo install` — the exact failure that forced
`trusty-analyze` 0.7.3 to be yanked on 2026-07-27. `^0.26` excludes 0.27.0, so
published consumers keep resolving to 0.26.2 and stay installable.

### Changed

- **`chat::ChatEvent` is now `#[non_exhaustive]`.** Downstream `match`es must
  carry a wildcard arm. This is itself the breaking change that the MINOR bump
  covers, and it is an ADDITION to that bump rather than a substitute for it:
  it does nothing for consumers published before it landed, it only stops the
  *next* variant addition from repeating the break.

### Added

- **`chat::BedrockProvider` now streams via `ConverseStream` instead of
  buffering a full `Converse` reply into a single delta (issue #3767).**
  `chat_stream` drives Bedrock's binary event-stream framing: `ContentBlockDelta`
  text fragments become incremental `ChatEvent::Delta`s, mid-stream failures
  (throttling, validation, transport errors) emit `ChatEvent::Error` and
  return `Err` — mirroring the OpenAI-compatible SSE pump's #3757 dual-channel
  failure contract — and the terminal `Metadata` event's token tally becomes
  a new `ChatEvent::Usage` (Bedrock reports usage exactly once, never
  per-delta, so it needed its own event to avoid being silently dropped).
  `BedrockProvider` also gained `with_sampling` (parity with
  `OpenRouterProvider::with_sampling`, #3758) so a Bedrock-routed streamed
  turn honours the same temperature/token-ceiling/stop-sequences as the
  blocking path.
- **`chat::ChatEvent::Usage(ChatUsage)`** — a new event variant carrying
  prompt/completion/cache token counts for providers that report usage
  out-of-band from text deltas. `ChatUsage` is re-exported from the crate
  root alongside `ChatEvent`.

---
## [0.26.2] — 2026-07-26

### Added

- **`chat::SamplingParams` — sampling parity for streamed turns** (issue
  #3758): the OpenAI-compatible streaming request wire sent only
  `model`/`messages`/`tools`, so a streamed reply silently ran on provider
  defaults while the blocking path for the same turn sent the caller's
  configured temperature, token ceiling, and stop sequences — a documented
  contract (`LlmConfig::stop_sequences` claims to be forwarded on the
  OpenRouter path) that the streaming path was not honouring.
  `OpenRouterProvider::with_sampling` / `OllamaProvider::with_sampling` attach
  `temperature`, `max_tokens`, and `stop` to every request. All three fields
  are omitted when absent (an empty `stop` array is never sent — some servers
  reject `"stop": []`, the same trap an empty `tools` array has), so a caller
  that does not opt in produces a byte-identical request body to before.

### Fixed

- **`PalaceRegistry::open_palace` no longer queues callers indefinitely
  behind sustained redb writer-lock contention** (issue #3992): the
  per-palace `open_lock` that serialises concurrent opens of the same
  palace id was acquired with an unbounded `Mutex::lock()`. Each individual
  `try_open_or_snapshot` retry under `OpenIntent::Writer` was already
  bounded (~1.55s), but a failed Writer open is never cached, so every
  caller queued behind the lock repeated that bounded dance from scratch —
  the Nth queued caller waited for N-1 earlier callers' own attempts to
  finish first, with no ceiling on the total. Reproduced live: 5 concurrent
  openers against a genuinely held lock made the 5th caller wait 9.86s, and
  this exact linear-with-queue-depth pattern is how a single
  `memory_remember` call was observed to hang for 1800s under sustained
  multi-process contention. `open_palace` now acquires the lock via
  `try_lock_for` with a new, independently-tunable
  `memory_core::timeouts::open_queue_timeout()` (default 60s,
  `TRUSTY_OPEN_QUEUE_TIMEOUT_SECS`), returning a clear error instead of
  hanging once the deadline elapses.

- **`default_model_matches_sentence_transformers_reference` no longer
  misreports a wrong-model load as an fp32 accuracy failure** (issue #3711):
  the merge-gate flake that failed at `mean_cosine=0.990649` vs `>= 0.999` was
  never numeric drift — a correctly loaded fp32 `all-MiniLM-L6-v2` measures
  1.000000 against the reference vectors, and float re-association across
  runners/microkernels moves that by ~1e-6, so a sub-0.999 result is only
  reachable by the INT8 `all-MiniLM-L6-v2-int8` variant (reproduced locally at
  0.995703 by loading INT8 under the pre-fix test, with the identical
  misleading "accuracy" message). Two paths could substitute INT8 unnoticed:
  the test read `TRUSTY_EMBEDDER_MODEL` through `FastEmbedder::new()` while
  holding no `ENV_LOCK`, so the sibling
  `resolve_default_embedding_model_int8_opt_in` could have `int8` set
  process-globally at that instant; and `FastEmbedder::with_cache_size`'s
  two-model robustness net silently loads INT8 when the fp32 primary fails to
  initialise (plausible on a disk- and memory-tight CI runner). The test now
  pins `TRUSTY_EMBEDDER_MODEL` unset under `ENV_LOCK` for the whole
  construct-and-embed window — which also serialises the `TRUSTY_DEVICE` write
  the CPU-fallback path performs — and asserts `model_name()` reports the fp32
  variant *before* the cosine gate, so a substituted model fails as "the fp32
  primary never loaded" with the tracing warning to check. The 0.999 threshold
  is deliberately unchanged and now carries its justification in
  `REFERENCE_MIN_MEAN_COSINE`'s doc comment, stated as deficit-from-perfect
  ratios: the 1e-3 budget is ~1000x larger than fp32's ~1e-6 drift, while INT8
  misses it by ~10x (#3486's 0.9897) or ~4x (the 0.995703 reproduced here) —
  a single order of magnitude, which is exactly why the wrong-model
  discriminator is the `model_name()` assertion rather than the threshold.
  Loosening it would have deleted the test's diagnostic value while leaving
  both causes in place. Not `#[ignore]`d.

- **The `embedder` module tree now has ONE env lock, not two** (issue #3711):
  `provider_tests.rs` declared its own independent `tokio::sync::Mutex`
  `ENV_LOCK`, separate from `mod.rs`'s `std::sync::Mutex`, so its
  `TRUSTY_DEVICE` / `TRUSTY_EMBEDDER_MODEL` mutations did not serialise against
  the tests in `mod.rs` — two locks guard nothing from each other, leaving the
  same wrong-model race open (on macOS, or the moment either `#[ignore]` there
  is lifted) and making `mod.rs`'s "one shared lock across all env-touching
  tests in this binary" claim false crate-wide. Both are now hoisted to a
  shared `embedder::test_env` module holding the single lock and RAII guard;
  the four tests in `provider_tests.rs` became synchronous so they can take it,
  building an explicit current-thread runtime where they need one.

- **Chat SSE pump surfaces stream failures instead of ending them as `Done`**
  (issue #3757): `chat::openai_compat`'s shared pump never emitted
  `ChatEvent::Error`, so a mid-stream `{"error": {...}}` frame, a stream cut off
  mid-frame, and a 200 answered with a non-SSE body ALL arrived at the consumer
  as a clean `ChatEvent::Done` — a partial answer rendered as a complete one,
  and `trusty-agents`' blocking fallback never engaged. The pump now mirrors the
  three guards `inference::streaming` shipped in #3751: an in-band error probe
  that reads a numeric (`429`) or string (`"insufficient_quota"`) `code`;
  incomplete-frame detection at EOF (bytes still buffered mid-frame is a
  truncation, while a clean boundary without `[DONE]` remains a normal finish,
  since not every provider sends the sentinel); and a `Content-Type` guard.
  Failures are reported BOTH as `ChatEvent::Error` and as an `Err` return,
  because consumers are split between watching the channel (trusty-memory,
  trusty-analyze) and joining the pump task (trusty-agents, trusty-search,
  trusty-mpm's activity monitor).

  Three refinements from review: the frame decoder distinguishes a FAILED stop
  from a normal one, so an error frame returns `Err` instead of the `Ok(())` an
  earlier revision returned (which silently broke the both-channels contract
  for consumers that only join the task); a present-but-null `"error": null`
  key — a real wire shape for providers that always include the field — is not
  treated as a failure; and the truncation detector now decodes the residual
  tail first, so a final frame missing only its trailing newline (including a
  bare `data: [DONE]`) still completes cleanly rather than flipping a working
  stream to an error and costing the caller a second blocking LLM call.

- **A non-SSE streaming response degrades instead of vanishing** (issue #3757):
  a gateway that strips streaming and returns a buffered 200 previously decoded
  to zero deltas plus `Done`, dropping the whole answer. Such a body is now
  replayed as its `message.content` + `message.tool_calls`; a body that still
  carries `data:` frames under the wrong `Content-Type` is decoded as SSE
  anyway, so a mislabelled-but-valid stream keeps working; and only a body with
  nothing renderable becomes an error.

- **A chunk boundary splitting a multi-byte UTF-8 character no longer discards
  the chunk** (issue #3757): the pump decoded each raw chunk with
  `str::from_utf8` and skipped the entire chunk on failure, silently losing
  text whenever a character straddled a socket read. It now buffers bytes and
  decodes per complete line.

- **`catchup::session_finder::extract_section` no longer absorbs trailing
  header text** (issue #3901): a substring match on `## <header>` treated a
  hand-written header like `## Next Steps (all Bob's call — none required)`
  as a match for `"Next Steps"`, silently prepending the trailing annotation
  into the parsed section body — a real corruption reproduced from this
  project's own `.trusty-mpm/sessions/session-20260721-020826.md`. The
  matcher now skips past the entire header LINE (through its own newline)
  before capturing the body, regardless of what follows the header text on
  that line, so the trailing annotation never leaks in. An earlier draft of
  this fix instead rejected any header with trailing text outright
  (fail-closed, returning `None` for the whole section) — code review caught
  that this was a worse regression than the bug it fixed: annotated headers
  (`## In Progress (BACKGROUND AGENTS DIE AT PAUSE — …)`, `## Next Steps
  (RESUME PLAYBOOK)`) were this project's own standard hand-written
  convention for weeks before the native `pause.rs` writer existed, not an
  isolated incident, and `render_session` silently omits a `None` section
  with no warning. Simulated against this project's own 50-file
  `.trusty-mpm/sessions/*.md` archive (07-06 through 07-24, 300 section
  extractions): the fail-closed draft regressed 64 from present-content to
  `None`; the shipped line-skip fix regresses zero and additionally corrects
  64 sections that previously carried leaked annotation-text prefixes.
  Regression tests added, including a representative sample of the corpus's
  annotated-header styles.

---
## [0.26.1] — 2026-07-24

### Added

- `update::perform_upgrade_captured` (#3830): a sibling of `perform_upgrade`
  that CAPTURES the `cargo install` subprocess's stdout/stderr instead of
  inheriting them, for a caller that may be driving its own live terminal
  display concurrently (trusty-installer's `LiveChecklist`) — an inherited
  child writing straight to that terminal corrupts an active
  `indicatif::MultiProgress` redraw. `perform_upgrade` itself is unchanged
  (still inherits, for trusty-memory's/trusty-search's own `upgrade`
  commands, which intentionally want cargo's live build output visible).

### Fixed

- **`room_filter` silent no-op in `retrieve_l2`** (#3274): a caller-supplied
  `room_filter` was accepted but never applied — an empty if-body silently
  dropped it, so results always included every room regardless of the
  filter. Now enforced: `drawer.room_id` is compared against
  `room_to_uuid(&filter)`, the same deterministic hash `list_drawers` already
  uses to filter by room (no real Room table is wired yet, but the mapping
  was already available at this call site).
- **`update::tests::cache_fresh_returns_some_when_newer` deflaked (issue
  #3689).** `check_throttled_skips_when_no_update_check_set` /
  `check_throttled_skips_when_ci_set` mutate `NO_UPDATE_CHECK_ENV`/`CI_ENV`
  for the duration of their own `check_throttled(...).await` (deliberately
  outliving the brief `ENV_LOCK` critical sections around the set/remove
  calls), so a concurrently-scheduled `cache_fresh_returns_some_when_newer`
  could observe the stray var and flip an expected `Some` to `None`. All
  three tests now share `#[serial(update_check_throttled_env)]`, matching
  the crate's existing named-group convention (#3608/#3629).

---
## [0.26.0] — 2026-07-23

### Added

- **`InferenceAdapter::chat_stream` + OpenAI-compat token streaming** (epic
  #3696, Gap B — OpenAI-compat lane): real incremental token streaming for
  every OpenAI-dialect provider (OpenRouter foremost) through the unified
  inference adapter. Adds the `chat_stream` trait method (with a buffering
  default impl that replays a completed `chat()` response, so every adapter is
  stream-callable), the provider-neutral event model (`ChatStreamEvent`,
  `ToolCallDelta`, `StreamCompletion`, `ChatStream`), and the
  partial-UTF-8-safe `SseDecoder` + `decode_event_stream` / `buffered_stream`
  adapters in the new `inference::streaming` module. `OpenAiCompatAdapter`
  overrides `chat_stream` with a real SSE transport (`stream:true` +
  `stream_options.include_usage`), yielding ordered text/tool deltas followed
  by one terminal event carrying the finish reason + usage. Handles
  keep-alives, split-mid-token / mid-codepoint chunks, CRLF line endings,
  `[DONE]`, and cancellation (dropping the stream aborts the request).
  Fail-loud on the failure modes a naive decoder silently completes: in-band
  error chunks with either a numeric OR a string `code`
  (`"insufficient_quota"`) surface as a terminal `Err`; a stream truncated
  mid-frame at EOF surfaces an incomplete-frame `Err` (not a clean `Done`); a
  non-2xx `stream=true` handshake surfaces as an `Err` the caller can retry
  non-streaming; and a 2xx response whose body is NOT `text/event-stream` (a
  buffering gateway/LB) degrades gracefully — the buffered body is parsed and
  replayed — rather than being dropped as zero deltas. The non-streaming
  `chat()` path is unchanged, and `ChatRequest` gains no new field (the
  `stream` flag is injected only on the streaming wire body).
- **`TmuxCommand::StartServer` / `TmuxCommand::ShowGlobalOption`** (trusty-mpm
  issue #3386): two new shared `tmux` command variants — `start-server`
  (idempotent server-existence guarantee) and `show-options -g -v <name>`
  (read back a global option's current value) — for consumers that need to
  confirm the tmux server exists (and that a `set-option -g` actually landed)
  before relying on either, since `set-option -g` itself has no
  auto-start-server behavior in tmux.

---
## [0.25.0] — 2026-07-23

### Added

- **`session_naming::dedupe_by_ordinal`** (issue #3692): auto-suffix-on-collision
  name deduplication shared by every trusty-mpm name-allocation site (`rename`,
  `adopt_existing`, `create`'s final safety net) — picks the smallest free `-N`
  ordinal, incrementing an existing trailing ordinal in place rather than
  double-suffixing. Lives in the new `session_naming::dedupe` submodule (split
  out to keep `session_naming` under its 500-SLOC production cap).

- **`Bm25Index::upsert_document_reporting`** (issue #3684, trusty-search
  #3683 slice 1): identical cap/tokenize/insert semantics to
  `upsert_document`, but returns whether the document was accepted or
  dropped by the corpus cap instead of relying on a process-wide log-once
  latch — for bulk rebuild callers (idle-evict rehydrate, warm boot) that
  want a fresh per-rebuild dropped-count. `upsert_document` itself is
  unchanged behaviorally; it now delegates to this method internally.

---
## [0.24.2] — 2026-07-22

Patch release closing unpublished source drift under the already-published
0.24.1 (issue #3366 defect class): five commits landed on `main` *after*
0.24.1 was published to crates.io without a version bump, so the live 0.24.1
tarball does not contain them — most notably the `search_index::ensure_project_indexed`
signature change below, which blocked `trusty-mpm` 0.20.0 from publishing
against the live registry. This release carries all five.

### Fixed

- **Flaky env-mutation-race unit test fixed (#3608), plus an audit sweep
  for the same bug class (#3607/#3608 cross-reference #2718):**
  - `update::tests::verify_installed_binary_finds_binary_via_path` (#3608)
    mutated `PATH` via `unsafe { std::env::set_var(...) }` OUTSIDE any
    `ENV_LOCK` critical section, so both that mutation and the awaited
    `verify_installed_binary` call ran unguarded against the other
    `verify_installed_binary_*` tests in the same file. Now wraps the PATH
    mutation in its own brief `ENV_LOCK` section (matching the file's
    existing convention) AND tags all four `verify_installed_binary_*`
    tests `#[serial(update_verify_installed_binary_env)]` so the whole
    async body — including the `.await` a `std::sync::Mutex` guard can't
    span without tripping `clippy::await_holding_lock` — is isolated from
    sibling tests touching the same `HOME`/`CARGO_HOME`/`PATH` vars.
  - Audit follow-up: `OPENROUTER_API_KEY` was mutated (or read as an
    implicit fallback) by tests in three places using three UNCOORDINATED
    lock groups — `inference::credentials::{resolver,dotenv}::tests` under
    the named `#[serial(dotenv_credential_env)]` group,
    `memory_core::semantic_consolidation::tests::resolve_openrouter_api_key_falls_back_to_env`
    under a bare (unnamed, and therefore different) `#[serial]`, and
    `memory_core::dream::tests`'s five `EnvVarGuard`-based tests under NO
    lock at all. `memory_core::semantic_consolidation::tests::inference_available_false_without_key`
    also implicitly depends on the var being absent (via
    `inference_available`'s env fallback) with no lock whatsoever. All of
    these now share the single `dotenv_credential_env` serial group.

- **`EmbedderSupervisor`'s give-up latch never tripped under a
  crash-loop-after-successful-probe pattern (issue #3635).**
  `consecutive_failures` — the crash-storm counter `should_give_up()` depends
  on — was reset to `0` unconditionally on any successful respawn probe, so a
  subprocess that reliably answered its startup probe and then immediately
  crashed again could never escalate past `max_restarts`: every crash was
  wiped by the next "successful" respawn before it could count. The
  supervision loop now applies the same sustained-health gate
  `consecutive_wedge_restarts` already used (`wedge_counter_should_reset`,
  #1450 HIGH follow-up) to `consecutive_failures` too — evaluated
  immediately after each trigger resolves (not merely at the top of the loop
  before the blocking wait, which would lag a full crash-cycle behind a
  genuine recovery window) — so mere respawn-probe success no longer resets
  it; only `config.wedge_reset_secs` of observed health since the last crash
  does. A transient single crash followed by genuine sustained health still
  resets normally.
  - Test: `supervisor_gives_up_after_max_restarts_flips_has_given_up` (now
    passes deterministically via the crash-storm counter itself, not by
    accident via the sibling wedge counter),
    `supervisor_transient_crash_then_sustained_health_resets_counter_no_premature_give_up`.

- **De-flaked `supervisor_transient_crash_then_sustained_health_resets_counter_no_premature_give_up`
  (test-only follow-up to #3635, no product-code change).** The test added
  above observed the first (deliberate) crash by polling `pid_slot` for a
  zero-crossing under a bounded wall-clock timeout — racing the same
  scheduler-dependent `child.wait()`/reader-task-EOF timing #3635 itself
  documents, and intermittently timed out on a slower/more-contended CI
  runner. It no longer tries to observe that intermediate transition at
  all: since the mock is deterministic by construction (first invocation
  always crashes after its own probe; every later invocation is healthy),
  the test now retries a real `embed_batch` call in a loop until one
  succeeds — a genuine successful response, not a timing-dependent
  observation of an intermediate signal, absorbing any amount of internal
  crash-detection/respawn latency.

- **`search_index::ensure_project_indexed` no longer hardcodes
  `allow_sensitive_path: true` (issue #2914).** The parameter is now explicit
  per caller: trusty-code's task-start caller still opts in (its `directory`
  binding can legitimately live under an OS-temp prefix, issue #2747), but
  trusty-mpm's session-launch caller now passes `false`, since a real session
  workspace is never an OS-temp path — closing the ephemeral test/self-heal
  index leak into the production trusty-search index set.

- **CoreML is now opt-in, not the default, execution provider on Apple
  Silicon (issue #3493 P0 part 2).** CoreML measurably degraded embedding
  accuracy (~0.99 mean cosine similarity vs a genuine
  `sentence-transformers` reference, vs 1.000000 on the CPU EP), silently
  erasing the fp32 default-model accuracy fix from #3486. `FastEmbedder`
  now defaults to CPU on every platform, including Apple Silicon; set
  `TRUSTY_DEVICE=gpu` to explicitly opt back into CoreML acceleration
  (`TRUSTY_COREML_COMPUTE_UNITS` still selects the CoreML variant once
  opted in). `TRUSTY_DEVICE=cpu` keeps working as before. Local
  measurement on Apple Silicon showed no consistent throughput cost from
  the CPU default (CPU and CoreML(ANE) landed within noise of each other,
  ~127-141 texts/sec on a 300-text batch).
- **`default_model_matches_sentence_transformers_reference` is no longer
  `#[ignore]`d (issue #3493 P0 part 2).** This is the correctness gate that
  would have caught the CoreML-default accuracy regression; CI now
  pre-seeds its fp32 `Qdrant/all-MiniLM-L6-v2-onnx` model alongside the
  existing quantized-model pre-seed so it runs on every PR without
  HuggingFace-download flakiness.

---
## [0.24.1] — 2026-07-21

Patch release closing unpublished source drift under the already-published
0.24.0 (issue #3366 defect class): two commits landed on `main` *after*
0.24.0 was published to crates.io (from `831103dd`) without a version bump,
so the live 0.24.0 tarball does not contain them. This release carries both.

## [0.24.0] — 2026-07-21

### Added

- **`EmbedderSupervisor::terminated_signal()` (epic #3524 slice 6 PR-4
  follow-up, code-critic BLOCK on trusty-search PR #3584).** A new
  `Arc<AtomicBool>` accessor, captured the same way `child_pid_slot` is
  captured from `spawn_stdio`'s return tuple — before
  `start_supervisor_task()` consumes `self`. The supervision loop sets it to
  `true` at the exact instant, and ONLY the instant, it decides to give up
  permanently (`should_give_up`: exhausted `max_restarts` or a wedge-restart
  storm) — never on a clean exit, an intentional cooperative `shutdown()`,
  or an ordinary respawn. Gives callers (trusty-search's swap-back watchdog)
  a DEFINITIVE "this supervised process is unrecoverably dead" signal
  instead of inferring it from `child_pid_slot == 0`, which is also `0`
  during an ordinary intentional shutdown and therefore ambiguous on its
  own.
  - Test: `supervisor_terminated_signal_fires_after_exhausting_max_restarts`
    (a real, always-crashing mock child with `max_restarts: 1`),
    `supervisor_terminated_signal_stays_false_on_intentional_shutdown` (a
    real cooperative `shutdown()` must never set it).
- **`monitor::search_client::resolve_search_url` regression coverage (issue
  #3545 follow-up, trusty-search PR #3602 review).** No production behavior
  change in this crate — `resolve_search_url` already discovered a daemon
  registered via `write_daemon_addr("trusty-search", …)`. The trusty-search
  PR #3602 review found that trusty-search's CLI daemon-discovery fix had
  stopped calling `write_daemon_addr` at all, silently starving this
  resolver (and its trusty-search/trusty-installer consumers) of any
  writer. trusty-search restored a writer for the default
  (`TRUSTY_DATA_DIR`-unset) instance; this crate adds
  `resolve_search_url_discovers_non_default_registered_address`, a
  regression test pinning that `resolve_search_url` correctly picks up a
  non-default-port address written that way, so a future regression here
  fails loudly instead of silently breaking `trusty-search monitor
  status`/`monitor indexes`/`monitor tui`'s `[r]` reindex hotkey.
- **`ExecutionProvider::Mps` + `resolve_expected_python_provider` (epic #3524
  slice 6, PR 2/5, refs #3530, #3493 P1)** — a new `Mps` variant on
  `embedder::ExecutionProvider` for the opt-in Python/MPS embedding sidecar
  (`trusty-embedderd-py`), plus a pure `resolve_expected_python_provider()`
  function mirroring the sidecar's own device resolver
  (`trusty_embed_sidecar.model.resolve_device`): `TRUSTY_DEVICE=cpu` → `Cpu`;
  else aarch64-macOS → `Mps`; else an `embedder-cuda` build → `Cuda`; else
  `Cpu`. Lets the parent `trusty-search` process predict the sidecar's
  provider without an RPC round-trip, the same pattern
  `resolve_expected_provider` already uses for the ORT sidecar — fixes
  `/health` reporting `CoreML` for a sidecar that never touches ONNX Runtime.
- **`FastEmbedder::model_name()` (issue #3530 — the `(Q)` observability
  bug)** — `FastEmbedder` now stores the RESOLVED `EmbeddingModel` variant at
  construction (tracking the primary→CPU-retry→fallback-model chain in
  `with_cache_size`) and exposes it via `model_name()` — one of
  `"all-MiniLM-L6-v2"` (fp32 default) or `"all-MiniLM-L6-v2-int8"` (the
  `TRUSTY_EMBEDDER_MODEL=int8` opt-in). Lets `trusty-search` and
  `trusty-embedderd` report the true loaded model instead of the stale
  hardcoded `"AllMiniLML6V2Q"` string that predated the fp32-default flip
  (#3486 / #3493 P0).
- `update::verify_installed_binary_at_path`: health-gates a binary at a KNOWN, CONCRETE path via `--version`, never resolving by name. Complements the existing name-based `verify_installed_binary` (which intentionally searches `$CARGO_HOME/bin`/`~/.cargo/bin` then `~/.local/bin` then `$PATH`) for callers that already know exactly where they just placed a binary — a name-based re-resolution afterward is shadowable by a stale earlier-priority/earlier-PATH copy of the same name (trusty-installer#3554).
- **`EmbedderClient::last_reported_device()`** — a new default-`None` trait
  method for a real (wire-reported) backend device readback, as opposed to
  the build-features/env-predicted `ExecutionProvider` (epic #3524 slice 5,
  issue #3493 P1). `StdioEmbedderClient` overrides it, capturing the optional
  `device` field the Python/MPS sidecar now echoes in its response frames;
  every other transport keeps the `None` default unchanged.
- **`SupervisorHandle::has_given_up()`** — a new non-blocking readback of
  whether `EmbedderSupervisor`'s supervision loop has permanently given up
  respawning its sidecar (crossed `max_restarts` on either the crash-storm or
  wedge-storm counter — see `should_give_up`), exposed via a second one-way
  `watch` channel alongside the existing shutdown signal (PR #3560 review,
  HIGH fix). Lets a caller (trusty-search's `FallbackEmbedderAdapter`)
  observe the supervisor's actual give-up decision instead of reconstructing
  an independent, faster-firing proxy at the request layer.

### Fixed

- **`EmbedderSupervisor` could silently stop supervising, and never give up,
  after a wedge-triggered crash whose respawn attempt then failed** (CI
  follow-up, PR [#3560](https://github.com/bobmatnyc/trusty-tools/pull/3560)):
  `supervision_loop`'s top-of-loop check treated an empty `child_slot` as
  unconditional proof of an explicit cooperative shutdown and returned
  immediately. That is only true for the shutdown path — the `Unhealthy`
  (wedge-kill) branch also empties `child_slot` before attempting a respawn,
  and if that respawn itself failed, the next iteration saw the same empty
  slot and silently exited without ever incrementing `consecutive_failures`
  or reaching `should_give_up`/`gave_up_tx`. A daemon could end up with a
  dead sidecar, no supervision, and no fallback signal ever firing. Added
  `RestartTrigger::RespawnFailed` so an empty slot with no shutdown in flight
  is now treated as one more crash-cycle instead of a silent early return.

## [0.23.7] — 2026-07-21

Publishes the `catchup::{pause, generate_catchup_json}` API to crates.io.
This module was merged to main under PR [#3544](https://github.com/bobmatnyc/trusty-tools/pull/3544)
without a corresponding version bump, so it landed in the `0.23.6` source tree
but is absent from the `0.23.6` package already published on crates.io — the
published `0.23.6` predates this module. That mismatch blocked publishing
`trusty-mpm`, whose `core::catchup` re-exports these symbols. `0.23.7` exists
solely to give the catchup API a real, publishable version.

### Added

- **`catchup::generate_catchup_json` + `catchup::pause` module** ([#3543](https://github.com/bobmatnyc/trusty-tools/issues/3543), [#3544](https://github.com/bobmatnyc/trusty-tools/pull/3544)): a structured (JSON) sibling to `generate_catchup_context`'s markdown digest (`CatchupJson`/`PausedSessionJson`/`RecentMemoryJson`), plus a new `pause::write_pause_snapshot` writer that emits the exact session-snapshot section shape `session_finder` already parses, and a `git::capture_git_status` helper (branch/last-commit/uncommitted-summary) for its `## Git Context` section. Backs trusty-mpm's new `session_context_catchup` / `session_context_pause` MCP tools.

## [0.23.6] — 2026-07-20

Release cut of the two embedding-performance fixes below
([#3500](https://github.com/bobmatnyc/trusty-tools/pull/3500),
[#3511](https://github.com/bobmatnyc/trusty-tools/pull/3511); refs #3486 / #3493)
so the shared embedder-inference path (`trusty-embedderd`, `trusty-search`)
picks them up on rebuild.

### Fixed

- **Performance (PR [#3500](https://github.com/bobmatnyc/trusty-tools/pull/3500)):** `FastEmbedder`'s ORT intra-op thread default is now
  platform/execution-provider-conditional instead of an unconditional `1`.
  The `1` pin was introduced by PR #1668 to fix a real CUDA deferred-embed
  deadlock (AL2023 Linux + CUDA EP + dynamically-loaded ORT,
  code-intelligence #1542) but applied to every build, including the
  CoreML/CPU-EP path used on Apple Silicon where no such deadlock exists —
  throttling macOS embedding throughput ~3.5× for no safety benefit (issue
  #3493 P0). `default_ort_intra_threads()` now resolves to `1` only when the
  `embedder-cuda` feature is compiled in (the only build that can register
  the CUDA EP); every other build resolves to
  `std::thread::available_parallelism()`, matching fastembed's own
  per-session default. `TRUSTY_ORT_INTRA_THREADS` remains the operator
  override for either default. `DEFAULT_ORT_INTRA_THREADS` (a constant) is
  replaced by the `default_ort_intra_threads()` function — the only
  consumer was this crate's own resolver, so no downstream crate references
  it.
- **Performance / accuracy (PR [#3511](https://github.com/bobmatnyc/trusty-tools/pull/3511)):** `FastEmbedder`'s default embedding model is now
  `EmbeddingModel::AllMiniLML6V2` (fp32, fastembed's own natively-shipped
  non-quantized variant), replacing the previous default,
  `AllMiniLML6V2Q` (INT8, dynamically quantised). INT8 was measured to be
  both ~2.1× slower (its dequant/requant ops are themselves expensive on the
  CPU EP this model actually runs on — CoreML rejects the INT8 op set
  outright) and less accurate (0.9897 mean cosine similarity vs a genuine
  `sentence-transformers` reference, vs 1.000000 for fp32 — see issues
  #3486 / #3493 P0). INT8 remains available via
  `TRUSTY_EMBEDDER_MODEL=int8` (or `quantized` / `q`) for operators who need
  the smaller ~23MB on-disk footprint (fp32 is ~87MB) more than speed or
  accuracy; the existing two-model fallback-on-init-failure safety net is
  preserved, just parameterised by the resolved default instead of
  hardcoded. `EMBED_DIM`, `RequireStaticInputShapes`, and all existing batch
  caps are unchanged.

## [0.23.5] — 2026-07-20

### Added

- `BM25Index::score_query_all_with_filter` — same ranking as `score_query_all`,
  but evaluates a caller-supplied `Fn(&str) -> bool` predicate on each
  candidate `doc_id` BEFORE the internal `top_k` truncation, not after
  (trusty-search issue #3401: a scope filter applied only on the already-
  truncated result set can silently drop a genuinely matching, lexically
  relevant document). Purely additive — `score_query_all`'s signature and
  behaviour are unchanged, so existing callers (`trusty-bm25-daemon`) are
  unaffected.

## [0.23.4] — 2026-07-19

### Added

- new `banner` module — `TRUSTY_SPLASH_ART` (the compact block-robot "TRUSTY" wordmark art) and `shade_bucket` (glyph → amber/rust RGB triple), extracted from `tm`'s previously binary-local splash renderer so both `tm` and `trusty-agents`' REPL can render the identical trusty branding without drifting apart again (closes [#3326](https://github.com/bobmatnyc/trusty-tools/issues/3326)). Zero extra dependencies — pure `&str` + `match`.
- register a `local`/OpenAI-compatible inference provider (Ollama by default, `http://localhost:11434/v1`) in the unified inference registry — no external credentials required (`credential_env: None`, Bedrock precedent); base URL overridable via `OLLAMA_HOST`, optional bearer credential via `TRUSTY_LOCAL_API_KEY`; slug prefixes `local/` and `ollama/` both resolve to it (closes [#3247](https://github.com/bobmatnyc/trusty-tools/issues/3247))
- add a `claude-code` → `CLAUDE_CODE_OAUTH_TOKEN` mapping to `inference::credentials::env_var_for`, so trusty-agents' `claude` CLI OAuth routing can resolve through the shared 3-tier credential resolver (part of [#3248](https://github.com/bobmatnyc/trusty-tools/issues/3248))
- **Security:** shared same-origin (CSRF) write guard behind the `axum-server`
  feature — `server::origin_guard` (`SelfOrigins`, `guard_write_origin`,
  `origin_is_loopback`, `origin_matches_self`) lifted verbatim from
  trusty-console's proven implementation (#3268/#3269/#3280), plus
  `server::with_guarded_middleware` which composes it router-wide into the
  standard middleware stack. Lets every trusty-* daemon adopt the guard with a
  one-line change instead of re-implementing it (architecture review tranche 1,
  [#3304](https://github.com/bobmatnyc/trusty-tools/issues/3304)).
- surface index readiness + working-context budget as events (UI Phase-1) ([#2861](https://github.com/bobmatnyc/trusty-tools/pull/2861)) ([`c5d75fc`](https://github.com/bobmatnyc/trusty-tools/commit/c5d75fc86259ac370a07504efd34671c70db9de7))
- adopt DOC-38 policy + sld-lint gate (closes #2853, #2854) ([#2863](https://github.com/bobmatnyc/trusty-tools/pull/2863)) ([`580c9a7`](https://github.com/bobmatnyc/trusty-tools/commit/580c9a7d08e873d9706c6b05cfe83eafb2befbfa))

### Fixed

- EmbedderSupervisor shutdown reachable + no respawn on intentional shutdown ([#3023](https://github.com/bobmatnyc/trusty-tools/pull/3023)) ([`dd5f212`](https://github.com/bobmatnyc/trusty-tools/commit/dd5f212900abff69573121e826028e941188b79a))
- embedder reader-death detection + wedged-sidecar restart ([#2978](https://github.com/bobmatnyc/trusty-tools/pull/2978)) ([`25c56d0`](https://github.com/bobmatnyc/trusty-tools/commit/25c56d0564a281e42719cdd0ea18f03099c47749))
- validate consolidation model at startup, fail loud once instead of per-cycle retry ([#2977](https://github.com/bobmatnyc/trusty-tools/pull/2977)) ([`afcbfce`](https://github.com/bobmatnyc/trusty-tools/commit/afcbfce4638e68d660c2ce21b926051da645b2ff))

### Changed

- single shared tmux library; route trusty-mpm + trusty-agents through it ([#3017](https://github.com/bobmatnyc/trusty-tools/pull/3017)) ([`383b9f4`](https://github.com/bobmatnyc/trusty-tools/commit/383b9f475e781ef6049900f1630875e8ebf68264))
- `sld` module (behind the new lightweight `sld` feature — `regex` + `serde_yaml` + `thiserror`, deliberately NOT the heavy `intent-source`/`tickets` stack): the language-agnostic **Spec-Linked Documentation (DOC-38)** reference grammar — the `SPEC-{SUBSYSTEM}-{NN}~{rev}` id grammar + §2.2 reference regex, the per-extension comment-syntax table, fenced-code-aware inline `# Spec References` block parsing, `spec_refs:` YAML-frontmatter parsing, and `{#SPEC-…}` heading-anchor scanning/resolution. Consolidates `revision_of`/`base_id` here as the single source both this grammar and `intent_source::spec_resolve` share (the `intent-source` feature now enables `sld`), so the new `trusty-sld-lint` gate and the ISR parse ONE grammar (DOC-38 §10 F1) ([#2854](https://github.com/bobmatnyc/trusty-tools/issues/2854))
### Changed

- re-cut to escape crates.io collision with PR #2209's source-deficient 0.22.0; carries PR #2221's chat-session/consolidation hardening (#1712/#1713/#1714)

### Fixed

- auto-fall back to CPU when CoreML embedder init hangs; stop leaking blocked ORT threads ([#2127](https://github.com/bobmatnyc/trusty-tools/pull/2127)) ([`f7dc2dd`](https://github.com/bobmatnyc/trusty-tools/commit/f7dc2dd20524ee9d1a9c6146245aaacc5d1e7b2b))
- reach trusty-memory over discovered JSON-RPC, never a hardcoded port ([#2040](https://github.com/bobmatnyc/trusty-tools/pull/2040)) ([`e0f41c5`](https://github.com/bobmatnyc/trusty-tools/commit/e0f41c51f1baa7ddf0e427cb5c7e86cbe9bba5fa))
- verify_installed_binary checks ~/.local/bin and $CARGO_HOME ([#2042](https://github.com/bobmatnyc/trusty-tools/pull/2042)) ([`e0d2c7b`](https://github.com/bobmatnyc/trusty-tools/commit/e0d2c7bc8dc2c06cd6a004b777454dd129dc7b5b))
## [0.19.0] — 2026-07-03

### Added

- unify session start with protected-path routing, rename sessions->session, bare tm shortcut (closes #1916) ([#1920](https://github.com/bobmatnyc/trusty-tools/pull/1920)) ([`0f40c01`](https://github.com/bobmatnyc/trusty-tools/commit/0f40c01085d15d6ec5f7f2424593640ad11da23e))
- wire trusty-mpm into console reverse proxy ([#1850](https://github.com/bobmatnyc/trusty-tools/pull/1850)) ([`970d297`](https://github.com/bobmatnyc/trusty-tools/commit/970d297bf9448cf74b3117445401524bd17b20e4))
- detach returns to tm picker + daemon/clone cwd hardening ([#1795](https://github.com/bobmatnyc/trusty-tools/pull/1795)) ([`3b0e723`](https://github.com/bobmatnyc/trusty-tools/commit/3b0e7231e85ca8fbc53dbd55bb4968d4d96e811c))

### Fixed

- decouple recall/remember from embedder warm-up (closes #1970) ([#1972](https://github.com/bobmatnyc/trusty-tools/pull/1972)) ([`bb322d4`](https://github.com/bobmatnyc/trusty-tools/commit/bb322d4678f8e167691688e77190b44d9c08627a))
- palace-level alias resolution for claude-mpm parity (owner-repo -> bare palace) ([#1945](https://github.com/bobmatnyc/trusty-tools/pull/1945)) ([`af7f904`](https://github.com/bobmatnyc/trusty-tools/commit/af7f90499402971ac65aed5b104cde251e182599))
- warn on skipped malformed claude-mpm session in catchup ([#1762](https://github.com/bobmatnyc/trusty-tools/pull/1762)) ([#1769](https://github.com/bobmatnyc/trusty-tools/pull/1769)) ([`e0b2e7c`](https://github.com/bobmatnyc/trusty-tools/commit/e0b2e7c47cc426d5dd19df37c08d54b53bd436e3))

### Changed

- extract DOC-28 catch-up engine behind catchup feature (PR1, #1762) ([`addfdbb`](https://github.com/bobmatnyc/trusty-tools/commit/addfdbb04ed78028887a0e782afe7cfe83c10b46))
## [0.18.0] — 2026-06-25

### Added

- `DrawerType::Task` variant (index 5) — privileged drawer type that is exempt from
  dream-cycle eviction and semantic consolidation while `completed_at` is `None` (closes #1722)
- `Drawer::completed_at: Option<DateTime<Utc>>` field — setting this re-enables cleanup
  for Task drawers after work is finished (closes #1722)
- Serialization-safety guarantee for `DrawerType` postcard indices; backward-compat test
  asserts every variant encodes to its expected byte index (closes #1722)
- Task drawer protection end-to-end: `DrawerType::Task.is_protected()` is exercised by
  `task_drawer_survives_dream_cycle` integration test via the `task_add`/`task_list`/
  `task_complete` MCP tools (refs #1722)
- `DrawerType::Task serialization safety — fix index order and add backward-compat test (closes #1722) ([`4646c3e`](https://github.com/bobmatnyc/trusty-tools/commit/4646c3e535a1e1b67aae33ec429f7f0c860e3aca))
- chat session manager MVP — force palaces, chat-session MCP tools, room-scoped consolidation, Task drawers (closes #1700, #1701, #1702, #1703) ([#1710](https://github.com/bobmatnyc/trusty-tools/pull/1710)) ([`dcb31f7`](https://github.com/bobmatnyc/trusty-tools/commit/dcb31f7e6743dda227e79cb8d8a7116440868d10))
- pin trusty-memory palace slug in managed-session MCP injection (closes #1605) ([#1652](https://github.com/bobmatnyc/trusty-tools/pull/1652)) ([`d15c96d`](https://github.com/bobmatnyc/trusty-tools/commit/d15c96dc846e805f2ddf6549d157d2719afd4e9a))

### Fixed

- accept key=value secret-filter tokens with slash-path values (closes #1676) ([#1678](https://github.com/bobmatnyc/trusty-tools/pull/1678)) ([`b236744`](https://github.com/bobmatnyc/trusty-tools/commit/b236744ad5e4ca931f777815fb4ff41e3a6d7b7b))
- stop secret filter false-flagging path/slug technical tokens (closes #1667) ([#1669](https://github.com/bobmatnyc/trusty-tools/pull/1669)) ([`16b5eee`](https://github.com/bobmatnyc/trusty-tools/commit/16b5eeea015e143ccbeb05f9f0c9fe4224d625c6))
- pin ORT intra-op to 1 + disable spinning to break CUDA deferred-embed deadlock ([#1668](https://github.com/bobmatnyc/trusty-tools/pull/1668)) ([`1b65d16`](https://github.com/bobmatnyc/trusty-tools/commit/1b65d16e94f4a4e6020af194c87a9a4a8d45428b))

### Documentation

- correct stale SQLite references to redb in comments and README ([#1704](https://github.com/bobmatnyc/trusty-tools/pull/1704)) ([`63645b3`](https://github.com/bobmatnyc/trusty-tools/commit/63645b3d3028940299dd6f9a4b09310ac5ee5f00))
# Changelog — trusty-common

## [0.17.0] — 2026-06-17

### Added (refs #1373)

- **`index_id` module: `derive_index_id` + `resolve_project_root`.** The single
  source of truth for deriving a trusty-search index id from a project path
  (the path basename, preserved verbatim for backward-compatibility) and for
  walking up to the git root. Both trusty-search (`detect_project`, serve pin)
  and trusty-mpm (register-and-pin at session launch) call these so they cannot
  drift. Re-exported at the crate root as `trusty_common::derive_index_id` and
  `trusty_common::resolve_project_root`.

## [0.16.0] — 2026-06-16

### Changed (refs #1361, PR #1371)

- **SLD spec-resolver hardening (C4).** Strengthened the Spec-Linked
  Documentation spec resolver so traceability survives realistic doc drift:
  - **Block-scoped `# Spec References` parsing** — references are now collected
    from a delimited block rather than scanned line-by-line across the whole
    file, so stray matches outside the references block no longer pollute the
    resolved set.
  - **Revision-tolerant section matching** — section lookups tolerate revision
    suffixes / minor heading reformatting, so a spec section still resolves when
    its heading has been lightly edited.
  - **Drift flagging** — references that no longer resolve to a live spec section
    are surfaced as drift rather than silently dropped, giving CI a signal to act
    on instead of a false pass.

## [0.15.3] — 2026-06-16

### Changed (closes #1326)

- **`StdioEmbedderClient` reader: down-level benign `timed_out_id=None` timeout to `debug!`** — when the timeout fires with no in-flight request (empty pending map, a periodic idle re-arm while the embedder is healthy), the log is now `debug!` instead of `warn!`. The `warn!` path is preserved for `timed_out_id=Some(id)`, where a real in-flight request actually stalled. Eliminates ~2,800 spurious WARN lines/day during normal operation.

## [0.14.0] — 2026-06-04

### Changed (closes #753)

- **`StdioEmbedderClient` rewritten as multi-flight pipelined client** — the
  previous implementation held a single `Mutex` for the entire
  write→wait→read round-trip, allowing only one batch in flight at a time.
  The new implementation splits into: (1) a write-only stdin `Mutex` held
  only for `write_all + flush`, (2) a dedicated reader task that owns stdout
  and dispatches responses via a FIFO `VecDeque<oneshot::Sender>` (no id
  lookup needed — the sidecar never re-orders responses), and (3) an
  `inflight` semaphore capping concurrent requests at `TRUSTY_EMBED_INFLIGHT`
  (default 2, max 4). Crash/restart: EOF or IO error drains all pending
  oneshots with an error so callers return immediately.
- New env var: `TRUSTY_EMBED_INFLIGHT` — controls the semaphore depth.

## [0.13.0] — 2026-06-04

### Added (closes #747 Fix C)

- **`sidecar_batch_size` helper + `SupervisorConfig::sidecar_batch_size` field** —
  `EmbedderSupervisor` now accepts an optional resolved ONNX batch size in its
  config and forwards it as `TRUSTY_EMBED_BATCH_SIZE` to the `trusty-embedderd`
  child process at spawn time (and on crash-restart). Previously the sidecar
  always defaulted to 32 chunks per ONNX call regardless of what the parent
  daemon had computed via memory-tier autosizing, leaving significant throughput
  on the table (e.g. a Medium-tier host with CoreML computed 256 while the sidecar
  ran at 32). A CoreML memory-safety cap (`min(resolved, coreml_cap)`) is applied
  to prevent oversized unified-memory tensor allocations from triggering macOS
  jetsam SIGKILL.

## [0.12.0] — 2026-06-03

### Changed

- **redb 2.6 → 4.1 upgrade** (#702) — all stores upgraded to redb 4.x API.
  Graceful old-format recovery at every store open: existing `.redb` files
  written by redb 2.x are detected as incompatible, backed up to
  `*.v2-incompatible`, and recreated automatically. No manual intervention
  required.

- **Memory recall ranked by similarity score** (#633) — recall results are
  now sorted by embedding similarity score (descending) rather than insertion
  order, surfacing the most relevant memories first.

> **OPERATOR NOTE:** Existing palace `.redb` files are detected as incompatible
> on first open, backed up to `*.v2-incompatible`, and recreated empty.
> Re-populating palace data requires re-importing or re-creating memories.

## [0.11.1] — 2026-06-02

### Fixed

- **CUDA arena VRAM OOM prevention (issue #600)** — `embedder-cuda` builds now
  configure ORT's BFCArena with `arena_extend_strategy = kSameAsRequested` and an
  explicit `gpu_mem_limit` (default 12 GiB, tunable via `TRUSTY_GPU_MEM_LIMIT_BYTES`
  / `TRUSTY_GPU_MEM_LIMIT_MB`) so the arena no longer grows by `kNextPowerOfTwo`
  and over-reserves device VRAM. Eliminates the OOM failure on 16 GB Tesla T4 GPUs
  without requiring the `TRUSTY_MAX_BATCH_SIZE=32` workaround.

- **Accurate `/health` provider reporting (issue #604)** — the `provider` field in
  `/health` responses now reflects the actual ORT execution provider in use (e.g.
  `CUDA`, `CoreML`, `CPU`) rather than always reporting `CPU`.

## [0.5.0] — 2026-05-26

### Added

- **`UdsEmbedderClient`** in `trusty_common::embedder_client` — a new third impl
  of the `EmbedderClient` trait that communicates with `trusty-embedderd` over a
  Unix Domain Socket using newline-framed JSON-RPC 2.0 (issue #164, Step A).
  Provides sub-millisecond in-host embedding without TCP overhead. Re-exported
  as `pub use uds::UdsEmbedderClient` from the module root.

- **`EmbedderError::Uds(String)`** variant — added to cover UDS transport
  failures (connect refused, broken pipe, decode error) distinctly from the
  existing `Transport(reqwest::Error)` HTTP variant.

### Breaking changes

- **`embed-client` feature removed** — the `embed-client` feature flag (and
  the underlying `trusty_common::embed_client` module) that provided the old
  `EmbedClient` UDS-only struct have been deleted (issue #164, Step C). The
  retired `trusty-embed-daemon` binary (PR #157) is also deleted. **Migration**:
  replace `trusty_common::embed_client::EmbedClient` with
  `trusty_common::embedder_client::UdsEmbedderClient`. The wire protocol is
  identical; the main difference is that `UdsEmbedderClient::embed_batch` now
  implements the `EmbedderClient` trait and returns `EmbedderError` instead of
  `anyhow::Error`.

### Changed

- Updated `embedder_client` module doc-comment to reflect the three-impl unified
  surface (InProcess, HTTP, UDS). Removed the "Issue #164 will reconcile" note.

## [0.4.23] — 2026-05-26

### Added

- **`embedder-client` feature** — moves the former `trusty-embedder-client` crate
  (issue #110 Phase 1) into `trusty-common` as a feature-gated module
  `trusty_common::embedder_client`. Reduces workspace crate count by one and aligns
  the client library under Elastic-2.0 licensing to match the rest of the
  trusty-* ecosystem (the originating PR #163 shipped it as MIT temporarily).

  The new module exposes:
  - `EmbedderClient` trait (async `embed_batch`)
  - `InProcessEmbedderClient` (wraps `FastEmbedder` for zero-config backwards compat)
  - `RemoteEmbedderClient` (HTTP JSON client for a running `trusty-embedderd`)
  - `EmbedRequest` / `EmbedResponse` wire types
  - `EmbedderError` (`thiserror`-derived)

  The module name is `embedder_client` (with `er`) to distinguish from the
  existing `embed_client` (UDS, PR #157). Issue #164 will reconcile the two
  embed-client modules into a unified interface.

  Enable with:
  ```toml
  trusty-common = { version = "0.4.23", features = ["embedder-client"] }
  ```
  Note: `embedder-client` implies `embedder` (and `embedder-bundled-ort` by
  extension of the embedder feature chain) because `InProcessEmbedderClient`
  wraps `FastEmbedder`. Callers that only need the remote HTTP path and wish
  to skip fastembed/ORT compilation are served by `embed-client` (UDS, #157).
  Issue #164 will provide a unified single-feature entry point.

### Changed

- No existing APIs modified. All changes are additive behind the new feature flag.
