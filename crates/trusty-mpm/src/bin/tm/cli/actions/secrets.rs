//! `tm secrets` — the CLI over the trusty-secrets socket (#7521, DOC-74 §9).
//!
//! Why: owner rulings of 2026-09-17 make `set` the one upsert verb, with the
//! value read from the clipboard and never from argv; ruling 24 makes every
//! verb a client of the trusty-secrets on-demand socket.
//! What: [`SecretsAction`] and [`ArgText`], the redacting argument type.
//! Test: `cli_parses_every_secrets_verb`,
//! `parsed_set_arguments_never_show_in_debug`.

use std::convert::Infallible;
use std::fmt;
use std::path::PathBuf;
use std::str::FromStr;

use clap::Subcommand;

/// Which parser `import` runs.
// See G0b secrets JSON import.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub(crate) enum ImportFormat {
    /// `KEY=value` lines.
    Dotenv,
    /// A JSON object, flattened to `KEY_PATH` names.
    Json,
    /// A Google OAuth client JSON (`installed` or `web`).
    GoogleOauth,
}

/// Which of the checkout's trusty vaults a vault verb covers (#14103).
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub(crate) enum VaultScopeArg {
    /// The project vault, `trusty/<owner>/<repo>`.
    Project,
    /// The owner vault, `trusty/<owner>`.
    Group,
}

/// A free-text argument of `set`, redacted in `Debug`.
///
/// Why: a caller who types the secret on the command line by mistake —
/// `set KEY:value`, `set KEY grp value`, `--value value` — must not see it
/// again in a `Debug` dump of the parsed command line.
/// What: the raw text, read with [`ArgText::text`]; parsing never fails, so
/// clap never quotes the argument in a usage error.
/// Test: `parsed_set_arguments_never_show_in_debug`.
#[derive(Clone)]
pub(crate) struct ArgText(String);

impl ArgText {
    /// The argument as typed.
    pub(crate) fn text(&self) -> &str {
        &self.0
    }
}

impl FromStr for ArgText {
    type Err = Infallible;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        Ok(Self(raw.to_owned()))
    }
}

impl fmt::Debug for ArgText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ArgText(<redacted>)")
    }
}

// #14103: Architect ruling 2026-12-23; asserted by `set_exit_precedence_is_4_5_3_6`.
/// The exit statuses of `set`, shown under its `--help`.
const SET_EXIT_HELP: &str = "Exit status:
  0  every store confirmed (saved, updated, exists_same); also a single-store set
  3  a store holds a different value (conflict); nothing was written to it
  4  reconciliation_needed: the stores disagree; reconcile by hand
  5  a store failed, including a partial write (one written, one failed)
  6  stopped: nothing was written
  1  client or daemon error
  2  usage error
When several apply, the first of 4, 5, 3, 6 wins.";

// #14103: asserted by `vault_cli_tests.rs`.
/// The exit statuses of `vault-preview`.
const PREVIEW_EXIT_HELP: &str = "Exit status:
  0  the preview was read, whatever each row's status
  1  client or daemon error
  2  usage error";

/// The exit statuses of `vault-apply`.
const APPLY_EXIT_HELP: &str = "Exit status:
  0  every selected vault was created
  5  a selected vault was not created; each row names its reason
  1  client or daemon error, e.g. vault_apply is off in the machine config
  2  usage error, including a missing --yes; nothing was sent";

/// Actions for the `secrets` subcommand.
///
/// Every verb resolves the project from the working directory's git
/// checkout (`assign` writes to the project it names) and prints names
/// only, never a value.
#[derive(Debug, Subcommand)]
pub(crate) enum SecretsAction {
    /// Add or replace one key of the project scope. The value comes from the
    /// clipboard.
    ///
    /// An empty clipboard is an error and stores nothing. `--value -` reads
    /// stdin instead; a value is never an argument. The confirmation shows
    /// the first 4 and last 5 characters and the length for a value of 16
    /// characters or more, the last 5 and the length for 10 to 15, and only
    /// the length under 10.
    ///
    /// When the daemon mirrors the set to 1Password, one line per store
    /// comes first, and the set succeeds only when both stores confirm.
    #[command(after_help = SET_EXIT_HELP)]
    Set {
        /// The key name.
        key: ArgText,
        /// Optional label; the key is stored as `<group>.<KEY>`.
        group: Option<ArgText>,
        /// Only `-` (read stdin) is accepted.
        #[arg(long, value_name = "-")]
        value: Option<ArgText>,
        /// Refused: the value never goes on the command line.
        #[arg(hide = true)]
        extra: Vec<ArgText>,
        // #14103: the bridge-script contract.
        /// Print one JSON object (`key`, `ok`, `outcome`,
        /// `reconciliation_needed`, `exit`, `backends`); never a value or mask.
        #[arg(long)]
        json: bool,
    },
    /// Print the key names of the project and owner scopes, never a value.
    List,
    // #7521: slice 2 — remove, import and copy, project scope only.
    /// Remove one key of the project scope.
    ///
    /// A key the project scope does not hold is an error (exit 1).
    Remove {
        /// The key name.
        key: ArgText,
        /// The label the key was set with.
        group: Option<ArgText>,
    },
    /// Load every `KEY=value` of a dotenv file into the project scope.
    ///
    /// Prints key names only. `secret://` references are skipped and named.
    /// A syntax error names the line number, never its text, and stores
    /// nothing. Any key that fails makes the exit status 1. The file is left
    /// in place.
    ///
    /// A `.json` file, or `--format json`, is a JSON object: nested keys
    /// join with `_` and upper-case (`DB_PASSWORD`); an array or null is
    /// refused by key name. A Google OAuth client JSON (`installed` or `web`
    /// at the top), or `--google-oauth`, stores `client_id`, `client_secret`
    /// and `project_id` as `google-oauth.<project_id>.CLIENT_ID` and so on.
    Import {
        /// The dotenv, JSON or Google OAuth client file.
        path: PathBuf,
        /// Optional label applied to every key (`<group>.<KEY>`).
        group: Option<ArgText>,
        // See G0b secrets JSON import.
        /// The file format; default: by extension and content.
        #[arg(long, value_enum, conflicts_with = "google_oauth")]
        format: Option<ImportFormat>,
        /// The file is a Google OAuth client JSON (`--format google-oauth`).
        #[arg(long)]
        google_oauth: bool,
    },
    /// Copy keys into this project's scope from a backend.
    ///
    /// Copies the named keys, or every key of the project scope when none is
    /// named, between backends. With `--from-service`/`--from-account` (a
    /// Keychain item, `--from keychain`) or `--from-vault`/`--from-key` (a
    /// key of any trusty vault, e.g. the owner vault), copies that one value
    /// into the project scope as the single KEY given. The value never
    /// reaches tm; prints names only. Any key not copied makes the exit
    /// status 1.
    Copy {
        /// Source backend id, e.g. `keychain`.
        #[arg(long)]
        from: String,
        /// Destination backend id.
        #[arg(long)]
        to: String,
        // #10998: a named source — a Keychain item or another vault's key.
        /// Source Keychain item's service (with `--from keychain`).
        #[arg(long, requires = "from_account", conflicts_with_all = ["from_vault", "from_key"])]
        from_service: Option<String>,
        /// Source Keychain item's account.
        #[arg(long, requires = "from_service")]
        from_account: Option<String>,
        /// Source vault, e.g. `trusty/<owner>`; read on the `--from` backend.
        #[arg(long, requires = "from_key")]
        from_vault: Option<String>,
        /// Source key in `--from-vault`.
        #[arg(long, requires = "from_vault")]
        from_key: Option<String>,
        /// Stored key names (`<group>.<KEY>` for a grouped key); none means
        /// all. With a named source, exactly one: the destination key.
        keys: Vec<ArgText>,
    },
    // #11015: copy one vault key into another project's scope.
    /// Copy one key of any trusty vault into a named project's scope.
    ///
    /// SRC is `trusty/<owner>[/<repo>]:KEY` or
    /// `secret://<owner>[/<repo>]/KEY`. The destination is the project
    /// `--project owner/repo` names, under the source's key name or `--as`.
    /// The project must share the source vault's owner. Under Claude Code,
    /// any session but the Architect's may name only this checkout's own
    /// project. A re-run replaces the
    /// destination value, as `copy` does. The value never reaches tm; prints
    /// names only.
    Assign {
        /// The source key: `trusty/<owner>[/<repo>]:KEY` or a `secret://`
        /// reference naming its vault.
        src: ArgText,
        /// The destination project, `owner/repo`.
        #[arg(long)]
        project: String,
        /// The destination key name; defaults to the source key's name.
        #[arg(long = "as", value_name = "DEST_KEY")]
        dest: Option<String>,
        /// Backend the source is read from.
        #[arg(long, default_value = "keychain")]
        from_backend: String,
        /// Backend the destination is written to.
        #[arg(long, default_value = "keychain")]
        to_backend: String,
    },
    // #14103: design §2.9, the vault organization preview and apply.
    /// List, per trusty vault of this checkout, whether 1Password has it.
    ///
    /// Read-only. Prints a preview id for `vault-apply`. Without `--scope`
    /// it covers the project vault and the owner vault.
    #[command(after_help = PREVIEW_EXIT_HELP)]
    VaultPreview {
        /// The vaults covered.
        #[arg(long, value_enum)]
        scope: Option<VaultScopeArg>,
        /// Print the preview as one JSON object (`preview_id`, `rows`).
        #[arg(long)]
        json: bool,
    },
    /// Create the selected missing 1Password vaults of one preview.
    ///
    /// Each `--vault` must be a `missing` row of the preview that
    /// `--preview-id` names; there is no "all". Sends nothing without
    /// `--yes`. The daemon refuses unless the account's machine config sets
    /// `vault_apply: true`.
    #[command(after_help = APPLY_EXIT_HELP)]
    VaultApply {
        /// The preview's id, from `vault-preview`.
        #[arg(long)]
        preview_id: String,
        /// A vault to create. Repeatable; at least one.
        #[arg(long = "vault", value_name = "NAME", required = true)]
        vaults: Vec<String>,
        /// The scope the preview covered.
        #[arg(long, value_enum)]
        scope: Option<VaultScopeArg>,
        /// Confirm the creation.
        #[arg(long)]
        yes: bool,
        /// Print the result as one JSON object (`preview_id`, `ok`, `rows`).
        #[arg(long)]
        json: bool,
    },
    /// Report socket and backend reachability, never a value.
    Doctor,
    // #10524: the 8 h unlock grant (owner ruling Dd5).
    /// Approve once, with Touch ID or the login password, so Keychain and
    /// 1Password reads raise no prompt for 8 h.
    ///
    /// The grant lives only in the running trusty-secrets server. It ends
    /// after 8 h, on system sleep, at logout, on `tm secrets lock`, or when
    /// the server exits; it never survives a restart. Refused under an agent.
    Unlock,
    /// End the unlock grant now; the next read prompts again.
    Lock,
    // #10524: the vault blob (owner ruling 2026-11-19).
    /// Move every trusty Keychain item into one Keychain item, so
    /// `tm secrets unlock` prompts once.
    ///
    /// Plain `migrate` writes a verified backup item, then the blob, and
    /// keeps the old items. `--finish` deletes the old items once the blob and
    /// backup exist. `--rollback` writes every item back to its own Keychain
    /// item, then deletes the blob. `--dry-run` reports counts and key names
    /// and writes nothing. Never prints a value. Refused under an agent.
    Migrate {
        /// Report what the step would do; write nothing.
        #[arg(long)]
        dry_run: bool,
        /// Delete the old per-item Keychain items after a migration.
        #[arg(long, conflicts_with = "rollback")]
        finish: bool,
        /// Restore the per-item layout and delete the blob.
        #[arg(long)]
        rollback: bool,
    },
    // #9072: tier 3 of DOC-74 §15.8 for any language, on the command line.
    /// Print one key's value inside a `tm secrets exec` grant.
    ///
    /// Reads the grant token from the fd that `TRUSTY_SECRETS_TOKEN_FD`
    /// names and asks the running trusty-secrets server for `KEY`. On
    /// success stdout holds the value and nothing else, with no trailing
    /// newline. No grant, a bad token, a refused key or a server that is not
    /// running exits 1 with a fixed message on stderr and nothing on stdout.
    /// Never starts a server.
    Resolve {
        /// The key name, as granted by `tm secrets exec`.
        key: ArgText,
    },
    // #9621: tier 1 of DOC-74 §15.8 — `--env` and `--stdin`; no `--dotenv`.
    /// Run a command with project keys in its environment or on its stdin.
    ///
    /// Each `--env NAME=KEY` sets `NAME` to the value of `KEY`; `--stdin KEY`
    /// writes the value of `KEY` to the command's stdin and closes it. A value
    /// never goes on any command line. Any key that does not resolve runs
    /// nothing and exits 1. Exit status is the command's, or 128 + signal.
    ///
    /// When stdout is not a terminal, stdout and stderr are scrubbed of every
    /// injected value of 8 characters or more. On a terminal nothing is
    /// scrubbed. Known limits: any process of the same user can read the
    /// command's environment (`ps eww`, `/proc/<pid>/environ`); the grant
    /// lasts at most 3600 s and is not renewed; when tm is killed with
    /// SIGKILL the grant lives until the server prunes it or it expires.
    Exec {
        /// `NAME=KEY`: set variable `NAME` to the value of `KEY`. Repeatable.
        #[arg(long = "env", value_name = "NAME=KEY")]
        env: Vec<ArgText>,
        /// Write the value of `KEY` to the command's stdin.
        #[arg(long, value_name = "KEY")]
        stdin: Option<ArgText>,
        /// The command and its arguments, after `--`.
        #[arg(last = true, required = true, value_name = "COMMAND")]
        command: Vec<String>,
    },
    /// The helper `exec` runs as its child; never run by hand.
    ///
    /// It reads the grant token from `--token-fd`, resolves each key, reports
    /// the values to tm on `--report-fd`, and execs the command in place.
    #[command(name = "__exec-stub", hide = true)]
    ExecStub {
        /// The trusty-secrets socket tm granted on.
        #[arg(long)]
        socket: PathBuf,
        /// The inherited pipe that carries the token.
        #[arg(long)]
        token_fd: i32,
        /// The inherited pipe the values go back to tm on.
        #[arg(long)]
        report_fd: i32,
        /// `NAME=KEY`, as given to `exec`.
        #[arg(long = "env", value_name = "NAME=KEY")]
        env: Vec<ArgText>,
        /// The `--stdin` key, as given to `exec`.
        #[arg(long, value_name = "KEY")]
        stdin: Option<ArgText>,
        /// The command and its arguments.
        #[arg(last = true, required = true)]
        command: Vec<String>,
    },
}
