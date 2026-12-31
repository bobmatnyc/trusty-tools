# trusty-assistants

`trusty-assistants` (binary `ta`) is the assistant core: channels, listeners, memory, knowledge and OKG, with a stdio MCP dispatch surface.

Set it up and configure it through the Architect: run the installer, then `tm architect`. The commands below are the manual route, kept for reference.

Formerly `trusty-agents`. The binary is `ta`; `tagent` stays as a deprecated
alias for one release.

The assistant core of the trusty-* tools: per-assistant homes and OKG stores,
channels and listeners, memory and knowledge, plus one serving surface — a
stdio MCP server.

The crate has no agent harness. It has no PM orchestrator and
CTRL controller, sub-agent subprocesses and their NDJSON IPC, the REPL, the
workflow engine, the tmux manager, the HTTP API (`tagent --api`, `--serve`,
`--port`), its Svelte/Tauri desktop UI, the Slack and Telegram bot gateways,
and the coding tools (shell, git, filesystem, AST, ticketing). Coding work
belongs to `trusty-code`; multi-project orchestration belongs to `trusty-mpm`.

## The binary

```
ta --version             Print the version and the commit that built it
ta --help                Print the usage text
ta list                  List the assistant instances `ask` accepts
ta ask <instance> <question…>
                         Ask an instance; prints the answer on stdout
ta handoff <instance> --to tm|tc [--key <key>] [--] <task…>
                         Hand a task to trusty-mpm or trusty-code
ta config <verb> …       Manage inference provider credentials (API keys)
ta config profile <verb> Show or set the user profile
ta mcp-serve             Serve chat and dispatch_task as a stdio MCP server
```

`ta <verb> --help` (or `-h`) prints that verb's usage and exits 0.

`ta` opens no network listener. `tests/no_network_listener.rs` fails on any
non-test TCP or UDP bind in `src/`.

## First steps

An instance is a directory `~/trusty-agents/<id>/` that holds
`instructions.md`. `ta` does not create instances. A machine where the older
`tagent` ran may already have homes for its shipped assistants, such as `izzie` and
`assistant`.

1. List the instances:

   ```bash
   ta list
   ```

   With none, `ta list` prints one line naming the directory it searched.
2. If the list is empty, create one. The id is lowercase letters, digits,
   `-`, `_` or `.`:

   ```bash
   mkdir -p ~/trusty-agents/izzie
   printf 'You are izzie, a personal assistant.\n' > ~/trusty-agents/izzie/instructions.md
   ```

3. Ask it a question. The words after the instance are one question:

   ```bash
   ta ask izzie "what is on my list today?"
   ```

The model call needs an inference provider key; `ta config keys --help` shows
how to set one. An unknown instance is an error that names the instances that
exist.

## `ta ask`

`ta ask <instance> <question…>` prints the instance's answer on stdout and
nothing else, so a script can capture it. The first ask starts the instance's
daemon (`ta ask-daemon <instance>`), which takes about 10 s; during that start
`ta` prints one line on stderr, `ta: starting <instance> assistant…`. Later
asks reuse the running daemon and print no progress line. The daemon exits
when idle. Each turn is appended to `~/trusty-agents/<id>/stores/ask-turns.jsonl`.

The instance `architect` is reached only through the Architect chat's relay
(#14124). `ta ask`, `/code`, the console ask route (409 `relay_only`), MCP
`chat` and `post_decision`, and scheduled plan posts refuse it before a daemon
starts. `ta list` still names it.

Exit codes of `ta ask-daemon <instance>` (#13116): 0 when idle, when another
daemon already serves the instance, or when the instance has a recorded stop
(the refusal is on stderr, nothing is bound); 1 when the stop marker is
unreadable or corrupt (same refusal, but launchd retries); 143 when SIGTERM or
SIGINT ends it. Under a LaunchAgent with `KeepAlive {SuccessfulExit=false}`
only a non-zero exit brings it back, so a recorded stop stays down. To load a new binary,
run `launchctl kickstart -k gui/<uid>/com.trusty.assistants.ask.<instance>`.

The daemon rotates its own log (#12745). When its stderr is
`~/Library/Logs/trusty-assistants/ask-daemon-<instance>.log` (the LaunchAgent's)
or `<data dir>/trusty-agents-<instance>.log` (a spawned daemon's), it checks the
size at start and every 10 s. Past 8 MiB it renames `.1` to `.2` and the log to
`.1`, then writes to a fresh log; no line is lost and two generations are kept.
A file can pass 8 MiB by what one start or one check interval writes. `ta ask`
appends to the spawned log and never truncates it.

To answer through an AMD Lemonade Server, set a `lemonade/<id>` model and the
server's API root in the instance's `config.toml`. The address is used as
written, with `/chat/completions` added; each instance has its own, and no
API key is read. A `lemonade/` model without `base_url` is refused, and so is a
`base_url` with no `lemonade/` model or with a user name or password in it. A
failed request names the address tried. `brief_model` may be a `lemonade/`
model too and uses the same address.

```toml
[ask]
model = "lemonade/Qwen3-4B-GGUF"
base_url = "http://127.0.0.1:8000/api/v1"
```

MCP clients can call `chat` with `{"instance":"izzie","question":"What did we decide?"}`. It uses the same instance history as `ta ask` and the console API.
The Architect can call `post_decision` with `{"origin":"architect","instance":"izzie","key":"<key>","decision":"…"}`; each key gets one thread in `stores/threads/`, and a repeat returns the stored reply.

An ask can call the read-only `service_directory` tool. It takes no arguments.
For each local Trusty service it gives the id, the everyday names ("event
service" is `trusty-events`), a one-line purpose, its health and what this
assistant may do with it. The event bus's health is read in that call through
`events.health` (a version that is not a short plain token prints as
`unreadable`); the other services come second-hand from `console.fleet_status`.
Each failure is named: no socket, connect refused, peer hung up, directory mode,
timeout, RPC error, or a reply that does not decode. The output says when the
data directory is overridden, and names a socket only relative to the data
directory. The "may do" part lists the turn's registered tools for that service.

### Write classes

The `[write_classes]` table of an instance's `config.toml` decides how each
outside write runs: `free` runs it, `approve` records it until the owner runs
`ta approve <instance> <id> --yes` (with Touch ID), and `refused` never runs it.
The file is read on every call, so a change applies to the next one.

In the owner's chat, verified by the console, a `yes <wa-id>` reply also
approves a gated write: the assistant shows a Touch ID or password prompt at
this Mac and runs the write once, only after the prompt is answered. A pending
write action (`pa-` id) is still approved with `ta approve` only. A change to
the assistant's own memory needs no prompt: the owner's typed `yes` is enough.

`own_tasks`, `own_calendar` and `workspace_edit` are classed per action, with a
row for each action. A whole-tool row such as `own_calendar = "free"` refuses
the whole table, and every write with it; the error names the rows to write
instead. This includes a row written before per-action rows: an existing
`own_tasks = "free"` refuses every write of that instance until it is
rewritten per action. An action with no row takes its default, and an action
with neither a row nor a default is refused.

```toml
[write_classes]
gmail_draft = "free"
own_tasks.delete = "free"
"own_calendar.create_with_guests" = "approve"
```

- An `own_calendar` create or update with `attendees` (or any notification
  argument) is the `create_with_guests` or `update_with_guests` action. Guests
  are added to the event, but no invitation email is sent.
- `gmail_draft`, `drive_create` and `workspace_edit` are offered only to an
  instance with a bound `[gworkspace] account` whose `[write_classes]` names
  the tool. `own_tasks` and `own_calendar` still need their `[grants]` row.
- Every Google write runs only as the instance's bound account. An approve-class
  write records that account, and `ta approve` refuses it if the binding has
  changed since.
- A row for a write no tool runs yet (`gmail_send`, `drive_share`,
  `drive_upload`) does nothing.

### Slack read channels

An instance whose `[mcp]` table lists `slack-mcp` can read every public or
private channel the Slack bot can list, but never a direct message. A
`[slack_read]` table in its `config.toml` limits it to the channels named
there (#13538):

```toml
[slack_read]
channels = ["CEXAMPLEAAA"]
```

- Only `slack_read_channel` and `slack_read_thread` are offered. The search,
  list and user tools are not registered.
- A read of any other channel is refused with an error before Slack is
  called. A thread is readable only in a listed channel.
- `channels = []` reads no channel.
- A channel id must start with `C` or `G`, followed by upper-case letters and
  digits. A bad id, a missing or non-list `channels`, or any other key in the
  table refuses every Slack read until it is fixed. The error is in the log
  and in each refusal.
- With no `[slack_read]` table, the seven read tools work as before.

## `ta runner`

`ta runner run` serves every assistant instance in one process (#12951). It
binds each non-stopped instance's existing socket, so `ta ask`, the console
and ta-chat reach it unchanged. Each instance starts its MCP servers once,
before the Runner prints `ready`, and never exits idle. An instance that
fails is retried after a delay doubling from 1 s to 60 s; the others keep
serving. Each instance's lines go to its own log in the data directory.
SIGTERM exits 143. Adding, removing or resuming an instance needs a restart.

`ta runner install-agent` writes `~/Library/LaunchAgents/com.trusty.assistants.runner.plist`
(`KeepAlive` on a failed exit) with the live ask agents' data directory, and
loads nothing. Unload the per-instance ask agents before loading it; a socket
another daemon holds is retried until that daemon exits. While the Runner waits
to retry an instance, `ta ask` can still start that instance's own daemon on
demand, which then holds the socket until it exits idle.

A reinstall of this file or of the plan runner's (`ta plan install-agent`)
keeps the environment variables you added to it and prints their names. An
existing file it cannot read or parse, or a symbolic link, stops the install
and is left as it is.

An instance whose serve ends within 60 s of its bind keeps backing off; only a
serve that lasted 60 s resets the delay. A stop does not wait for an MCP start.
launchd discards the Runner's stderr, so a startup failure or a panic is also
written to the instance logs that already exist in the data directory. A line
equal to one of a log's last two lines is not written again, so a restart loop
adds nothing until the state changes.

## `ta handoff`

`ta handoff <instance> --to tm|tc [--key <key>] [--] <task…>` hands one task
from an instance to trusty-mpm (`tm`) or trusty-code (`tc`) and prints one JSON
line with the key, the target and the target's handle.

| Flag | Meaning |
|---|---|
| `--to tm\|tc` | Required; there is no default. `tm` sends into the instance's durable `tm serve --stdio` session, created on the first handoff. `tc` runs `task.run` on the shared tcode socket. |
| `--key <key>` | Idempotency key. The same key again replays the first handoff instead of sending twice. Omitted, a new key is minted and printed. |
| `--` | End of options; every later word is task text. |

Both targets run in the `project_dir` that the instance's `config.toml` names;
without one, `tm` uses the instance home.

```bash
ta handoff izzie --to tc -- "add a --dry-run flag to the export script"
```

An assistant can also propose a handoff to the Architect (`propose_handoff` target `architect`, no `project_dir` needed); `ta approve <instance> <key> --yes` sends it once with the assistant id, thread, channel and the instance's `[architect] authority` (only `advisory`, the default, is accepted; any other value is refused when `config.toml` loads).

#### Messages to the Architect

One assistant can also send the Architect a plain message, without `ta approve`,
when the owner asks for it in the chat ("Ask the Architect whether …"). It is off
in every home until that home's `config.toml` says so:

```toml
[architect]
messages = true
```

`ARCHITECT_PROJECT_DIR` must name the Architect's checkout for the assistant's
launchd job and for `ta plan run`. Without it nothing is sent, and the chat says why.

- `message_architect` exists only in a turn the owner started whose own words ask
  for a message to the Architect: the first line of the question, up to the first
  colon or quote mark. When the owner names the Architect and the tool stays shut,
  the reply says how to ask ("Ask the Architect …"). It sends at most one message per turn, of at most
  2000 characters. The code writes `Task: <id>` or `Task: new` as the first line, and
  adds the exact text and its id under the reply, or that nothing was sent. A
  repeated turn does not send again, and says that the message went earlier.
- `architect_requests` lists that home's own messages with their state: waiting,
  answered, closed, not sent, may have been sent, or not known. It names every file
  it could not read, and any broken lines it skipped. Only a task that the message
  itself named can make it closed. An answer stays in this list when its chat is deleted.

The messages are recorded in the home's `stores/architect-requests.jsonl`. `ta plan
run` looks for answers on every tick and posts each one once into the chat that
asked, as the Architect's text; no model runs for it. It reads only what is new in
the Architect's reply file, and all of it again when that file was cut or replaced.

To refuse a proposal instead, run `ta decline <instance> <key>`, or reply
`decline <key>` or `cancel <key>` in the owner's chat. The decline is
recorded in the instance's approvals ledger, so it holds across a restart.
The proposal is never handed off, and a later `ta approve` of the key is
refused. Declining it again records nothing and prints the same line. A
proposal that was already dispatched cannot be declined.

A pending write action (`pa-` id) is declined the same way: `ta decline
<instance> <pa-id>`, or the chat reply `decline <pa-id>`. The decline is
recorded in the instance's `pending_actions.jsonl`; the write never runs,
and a later `ta approve` of the id is refused. An action that was already
approved cannot be declined.

## Import sent mail into an assistant's OKG

`ta okg import-mail <instance> --account <sign-in>` reads the sent mail of one
Google account and writes the mails, the people they went to (`To` and `Cc`)
and the relation `sent_to` into `<home>/okg`. It needs this table in the
assistant's own `config.toml`:

```toml
[okg.import]
account = "work"               # the sign-in's name; must equal --account
mailbox = "ada@example.com"    # the address that sign-in must open
own = ["ada@example.net"]      # the owner's other addresses; optional
months = 12                    # the window, 1 to 600; optional
```

- Every call to Google is a read. The output is counts, and the entry id of
  each hidden person who comes back; such an id holds a name.
- The command stops before the first listing when the sign-in opens another
  mailbox, and when another assistant already has this account or mailbox.
- A mail from an address the table does not name is left out and counted.
- A second run reads only new mails. A wider window adds; a narrower one
  deletes nothing. An entry changed or removed by hand is left alone.
- A hidden mail (`source_status: deleted`) stays hidden and counts for nobody.
  Each run corrects the count of the people it names. A person without a
  visible mail is not hidden; they are left as they are and counted.
  A hidden person comes back when a new mail names them, but only when a hidden
  mail names them and no visible one does. Any other hidden person stays
  hidden, is counted, and the new mail does not link to them. Nobody comes
  back while the tree has a mail that cannot be read.
- Rate limits are waited out for up to ten minutes per call. After any stop,
  the same command goes on.
- `--dry-run` gives the same counts and writes nothing.
- `--takeover <file>` names a list an earlier import wrote (JSON lines with
  `assistant`, `id`, `sha256`). Give it once per list; for an entry in more
  than one, any listed hash counts. The entries stay as they are, and a person
  among them changes only when a new mail names them.
- An own address also stands for its `+tag` forms.
- An entry whose title is only an address has `name_status: unknown` until a
  mail names the person. A role mailbox (`info@`, `support@`) has the type
  `Mailbox`; one with a personal name stays a `Person`.
- An unsubscribe, bounce, reply-token or no-reply address gets no `Person`, and
  neither does the recipient of the mail Gmail writes for an unsubscribe click.
  The mail stays, without a link to them, and the output counts the addresses
  by kind. An entry that is already in the tree is not changed.

## Import Drive documents into an assistant's OKG

`ta okg import-drive` reads the own documents of one Google Drive and writes one
entry per document into `<home>/okg/documents`. The owner accepts the list of a
dry run, and the real run reads only what stands in it:

```bash
ta okg import-drive <instance> --account <sign-in> --leave-out <list> \
  --dry-run --list-file <file>
ta okg import-drive <instance> --account <sign-in> --leave-out <list> \
  --accepted <file>
```

It uses the `[okg.import]` table of the mail import; `mailbox` is the address the
Drive must belong to.

- It takes own files that changed in the last twelve months and are not in the
  bin: Google documents, sheets and slides, PDF, text, Markdown, CSV, DOCX,
  XLSX and PPTX. Shared drives and files of others are never listed. Every
  call to Google is a read.
- The leave-out list is a private file (mode 600) with one
  `reason<TAB>folder / subfolder` per line, the path from the top of the Drive.
  A folder covers its subfolders; the longest listed path gives the reason.
  Without a readable list nothing is read. A listed folder that matches
  nothing stops the import, since its files would otherwise come in.
- A file whose folders do not lead to the top is left out and counted.
- `--dry-run` lists and counts. It opens no file and writes nothing in the
  tree. `--list-file <path>` writes the files by name to a private file (mode
  600). The list of a dry run ends with a seal over its text, the assistant, the
  account and the leave-out list; the reports of both runs show its start.
- `--accepted <file>` takes that list. A missing or changed one, or another
  leave-out list, stops the run before any call. New and renamed files are
  counted and wait for the next dry run. A folder with another path than in the
  list stops the run.
- Right before a file is opened, its folder, owner, bin and drive are asked for
  again; a file with another place is left out and counted. The folders are read
  again every two minutes, and a renamed or moved one stops the run.
- A PDF or Office file is read in a process of its own with at most 60 seconds
  and 1 GiB of memory. One that breaks or outlasts it is counted as held and not
  opened again until it changes. `--try-again`, given to the dry run and the
  real run, opens it once more.
- An entry holds the name, the sort, the link (`resource`), the date and up to
  64 KiB of text, marked `untrusted-external`. A file over 10 MiB, one without
  text (a scan), one with a password and a damaged one are counted, not
  imported.
- A second run reads only new and changed files. An entry changed or removed
  by hand is left alone, and an entry stays when its file goes.
- A file that fails is counted and the run goes on. A failed sign-in, a
  lasting rate limit or ten failures in a row stop it; the same command goes
  on from there.
- `NOT COMPLETE` and exit 1 mean that a part of the listing could not be shown
  to be whole, that a file failed, or that a listed folder matched nothing.
- An entry whose file is left out now stays. Both runs count it (`left out, but
  an entry stands`), and the list marks it `left-out-entry-stands`.
  `ta okg import-drive <instance> --account <sign-in> --leave-out <list>
  --remove-left-out <file>` removes exactly the marked entries of a dry run's
  list, with an undo list of its own.
- Each run that writes prints the name of its undo list before its first change.
  `ta okg import-drive <instance> --account <sign-in> --undo <name>` puts back
  what that run wrote, except entries changed since.

## Add this Mac's contacts to an assistant's OKG

The Mac app reads Apple Contacts and hands the list to the console, which runs
`ta okg import-contacts state|preview|apply|undo` with the JSON body on stdin. One
assistant takes them, the one whose `config.toml` says so:

```toml
[okg.contacts]
source = "apple"
```

- No such assistant, two of them, or the CTO Assistant: refused.
- `state` takes no body and gives the assistant and its newest run.
- `preview` counts and writes nothing; an empty list is refused. `apply` takes the same list and the
  `accept` seal of the preview; when the list or the tree changed in between, it
  writes nothing. `undo` takes the name of a run.
- A contact joins a person by its ID from an earlier run, an exact address or an
  exact number, never by a name. A contact for two people, or several contacts
  for one person, are left alone and counted.
- The card stands under `contact_cards` of the entry with its source and ID. Its
  name becomes the title only when the entry had none; else it is an alias.
- An entry changed or removed by hand is left alone. A contact deleted on the
  Mac deletes nothing.
- Name, addresses, numbers, organisation and title are taken. A body with any
  other field, such as a note or a birthday, is refused.
- The answer is counts; no output and no error holds a contact.

## Read an assistant's OKG

`ta okg types|list|suggest|search|neighbours|show <instance> …` reads one
assistant's knowledge tree (`<home>/okg`) and writes nothing. `--json` prints
the versioned answer, `--limit` and `--cursor` page it, and each answer counts
the files it left out. Top-level folders starting with `_` or `.` hold ingest
state, are not part of the tree and are not counted.

`show <instance> <id>` prints one whole entry: its properties, text, sources
and relations. A text over 64 KiB is marked as cut; `--cursor` asks for the next
piece. A property is cut at 16 KiB, and those past 64 KiB in all are left out;
`properties_total` counts them all.

No reply is over 1 MiB. A page may hold fewer items than `--limit` and then
leads on with its cursor. An entry shows at most 10 sources and an ambiguous
link at most 10 candidates, with `sources_total` and `candidates_total`. A
title, type, label, link, source field or search hit is cut at 2,000 bytes and
then ends in `…`.

A refused request exits 2, a failed read 1. With `--json` both also print
`{"version", "error": {"kind", "message"}}`. The kinds are `not_found`,
`ambiguous` (the text is no id and several entries have it as a name),
`changed` (the cursor does not fit any more), `invalid_input` and `unreadable`.

## Where it keeps data

The rename did not move any data:

| What | Path |
|---|---|
| Assistant homes | `~/trusty-agents/<id>/`, or `$TA_ASSISTANTS_DIR`, then `$TAGENT_ASSISTANTS_DIR` |
| Config and per-user state | `~/.trusty-agents/` |

## The library

| Module | What it holds |
|---|---|
| `assistants` | Assistant homes, instance ids, roster, provisioning, memory grants and policy |
| `agents` | The assistant manifest (`AgentConfig`) and its loaders |
| `channels`, `listeners`, `operations` | Channel bindings, sends and reads; listener config, event store and filters |
| `kb`, `knowledge`, `stores` | The OKG tree over `trusty-okf`, knowledge pipeline state, store bindings |
| `memory`, `tools` | trusty-memory recall, OKG and search tools, `dispatch_task` (`tools::pm_bridge`), `delegate_to_agent` |
| `intent` | The deterministic tm/tcode routing for `dispatch_task` |
| `mcp`, `plugins`, `rbac`, `rpc`, `usage`, `identity`, `untrusted` | MCP config, plugins, access tiers, OpenRPC discovery, usage ledger, user profile, untrusted-content fencing |

## Install

Install `ta` only, with `scripts/install-trusty-assistants-signed.sh`.
It runs `cargo install ... --bin ta --locked`, signs `ta` alone, and exits 1 if
the `tagent` in the install root changed. Never install the `tagent` alias:
the `tagent` in `~/.cargo/bin` comes from the older `trusty-agents` package and
runs a launchd Slack bot. Sources and signing:
[release-workflow.md](../../docs/reference/release-workflow.md#signed-install-trusty-assistants-4277).

## Sandbox smoke run

`scripts/sandbox_assistants_ask.sh` runs one `ta ask` under `env -i` with a
temporary `HOME` and data directory, then checks that the instance's daemon
exited idle. `--role` writes the instance's `instructions.md` from the
personal or CTO template. Offline, for both instances:

```bash
TCODE_MOCK_LLM=echo scripts/sandbox_assistants_ask.sh --dir "$D" --role personal izzie "hello"
TCODE_MOCK_LLM=echo scripts/sandbox_assistants_ask.sh --dir "$D" --role cto cto-assistant "hello"
```

`--runner OTHER` starts `ta runner run` in the sandbox instead, asks the
instance and OTHER through it, checks that no per-instance daemon started, and
requires exit 143 on TERM. It loads no launchd job.

`scripts/e2e_assistants_recovery.sh` checks that one conversation survives a
switch of transport and a restart. It sends turns through the
console HTTP API and the MCP `chat` tool, restarts the console, the MCP client
and the daemon, and asserts the order of the turn log. It runs offline with
the echo mock, in an empty sandbox. `scripts/e2e_assistants_recovery_selftest.sh`
covers its arguments and refusals without binaries.

```bash
scripts/e2e_assistants_recovery.sh --ta-bin "$T/debug/ta" --console-bin "$T/debug/trusty-console"
```

## Build and test

```bash
cargo check -p trusty-assistants
cargo test -p trusty-assistants --no-fail-fast
cargo clippy -p trusty-assistants --all-targets -- -D warnings
```

## License

MIT.
