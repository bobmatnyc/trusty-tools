# Trusty Assistants chat prototype (Python)

A throwaway front-end prototype of the Trusty Assistants chat screen, for
issue #12453 (brief MB1796). It shows one thread, a composer, the assistant's
replies, and (mock mode only) a marker while a tool call runs. The marker
never shows the tool's name, arguments or result.

The assistant on screen heads the page: the topmost bar, full width, shows
its icon on a badge in its colour and its name, with a centered dropdown. Open it to choose another assistant or see which ones have new replies (#12453, MB183c). Each assistant keeps its own instructions label, state, history,
clips, files and briefs: the server keys all of it by assistant id
(`assistants.py`), and every per-assistant route sits under
`/api/assistants/<id>/`. A reply that arrives after the owner switched
assistant lands in its own assistant's thread (see "Late replies" below).

The page uses the Foundry design system (`docs/design/UI/README.md`) and
none of its own colours or type: see "Design system" below.

Two backends:

- **`--backend console` (live).** The selector lists the ids of the
  `--assistants` allowlist that the console's `GET /api/console/assistants`
  (`{"instances": [{"id"}]}`) also lists, read again each time the page
  loads the list. The allowlist defaults to `uat` alone (the Architect's GO
  is "instance uat ONLY"); the list is never taken from the console without
  it. Any route for an id outside the allowlist answers `404` and sends no
  request to the console. Each turn is one
  `POST http://127.0.0.1:<console port>/api/console/assistants/<id>/ask` with
  `{"question": <text>}` and `Origin: http://127.0.0.1:<console port>`. The console
  returns one final answer; the page gets it as one `chunk` event, then
  `done`. There are no simulated tokens and no tool markers. A failure
  (connection refused, non-2xx, timeout, malformed body, a daemon error) is
  one `failure` event whose text the page shows in red; there is never a mock
  fallback. The server still answers an assistant's console history from
  `GET /api/console/assistants/<id>/turns` (`/api/chat/history`); the page
  opens threads instead (#12453). `uat` is the default, and
  `console_backend.py` opens sockets to `127.0.0.1:<console port>` only: the
  connection class refuses any other address. `--console-port N` (1-65535,
  default 17954) picks the console, for example a second console on the same
  Mac; the host is always `127.0.0.1` and has no option. Tests pass a fake
  console's loopback port through `ConsoleBackend(port=...)`.
  One exception, the owner ask (#13070, `owner_route.py`): a stream request
  that carries one `X-TA-Owner-Token` header equal to the owner token file
  (`--owner-token-file`, default `$TA_OWNER_TOKEN_FILE`, else
  `~/Library/Application Support/Trusty Mobile Gateway/owner-token`; `0600`,
  compared in constant time) sends its ask to the console's tailnet listener
  instead, with that token and with `Host` and `Origin` naming that listener.
  `--owner-console auto` (default) finds the address with `tailscale ip -4`
  on the first owner ask, port 7788; `--owner-console IP:PORT` names it (a
  Tailscale CGNAT range address only). Only the mobile gateway sends the header. No
  header, a wrong or repeated one, an unusable file or no tailnet address
  leaves the ask on loopback. Turn posts, doc writes, drawer and history
  reads always use loopback. A cancel reaches whichever console runs the ask.
- **`--backend mock` (default).** Two scripted assistants, `mock-a` and
  `mock-b`, from `mock_stream.py`, for tests only. They are synthetic chat
  and not real assistants.

Five actions sit inside the same chat screen:

- **Attach.** The composer's "+" icon takes one file at a time; a
  drop on the composer or a pasted file or image goes through the same code
  (5 MB cap per file, off while a turn runs). An image is converted in the
  browser first; see "Photos". The turn shows a chip with the name and size. The file is written to
  `<data dir>/<assistant>/attachments/<id>-<name>` on this machine (see "Directories"), with the name stripped to
  a safe basename. In live mode the files go to the assistant's model with
  that message (#14330), and a turn needs question text. See "Attached files
  in a live turn".
- **Photos (#14350).** Every image, small ones too, is decoded in the browser,
  drawn upright at up to 5 megapixels and encoded anew before the upload, so its
  location and other source metadata stay on the device. A JPEG or HEIC becomes a
  JPEG; any other image becomes a PNG, or a JPEG on white when the PNG is over
  3.75 MB. Of an animated GIF, WebP, PNG or AVIF only the first picture is sent,
  and a note under the thread says so. The content decides the type, not the name. Send waits; the "x" on
  the chip or leaving the thread cancels; a note by the message field names what
  leaving cancelled. An image is refused, never sent as it
  is, when it is over 50 MB or 64 megapixels, damaged, still too large, HEIC in a
  browser that cannot read it, camera RAW, TIFF, JPEG 2000 or Photoshop. An SVG
  goes up as text, or is refused when it embeds a picture. A browser with strict
  fingerprint protection may alter the converted pixels; the page cannot tell. The file input has no `accept`, since a list
  of image types would hide text files. iPhone Safari is likely to hand over a
  library photo as JPEG and a file from Files unchanged, HEIC included (read in
  WebKit's source, not tested on an iPhone). An image from the document folders
  keeps the 5 MB read limit.
- **Write in the larger editor (#12453).** A click or tap on the message field
  opens the same form as a larger editor in the centre of the visible window,
  clear of a phone keyboard. Escape, the close button or a tap outside closes
  it, and Send sends and closes it. Focus alone does not open it. Each thread
  keeps its own unsent text, caret and attachments, in page memory only; a
  refused send puts them back in the thread they came from. A refused or
  shortened attachment is named in the open editor as well as in the transcript.
- **Attach from documents (#12595).** With one or more `--doc-root` folders,
  a folder icon beside the paperclip ("Attach from documents") opens a dialog
  that lists those folders only. Navigate folders, tick one or more files in
  any of them, and press Attach: each file is read through
  `GET /api/docs/read` and attached by the same code as the paperclip, so the
  5 MB cap and the chip are the same. With no `--doc-root`, the icon stays
  hidden and `GET /api/docs/roots` answers an empty list. See "Document roots".
- **Clip.** Select text in a finished reply and press the clip icon under it. The
  clip (excerpt and source turn id) appears inline in the thread with a
  checkbox. The server refuses an excerpt that is not text from that reply,
  so a clip cannot hold tool content.
- **Brief.** `brief from chat` or `brief from checked clips` adds a brief to
  the thread. A fixed template assembles it from the selected text; no model
  writes it.
- **Share.** A brief's `share...` button offers Slack, Google Docs and
  Notion. Each shows a box labelled "Preview — not sent" with the title,
  body and destination label that would be sent, and stops there. Nothing is
  sent, posted or created, and no credential is read.
- **Copy.** A preview's `copy` button puts the brief on the clipboard as
  paste-ready text (title, then body, formatted for that target), so the owner
  pastes it into Slack, Docs or Notion himself. Copy runs in the browser only
  (`navigator.clipboard.writeText`, with a hidden-textarea
  `execCommand("copy")` fallback) and makes no request. The text comes from
  the preview's `copy_text` field. Copy has not been tested in a real browser.
- **Composer.** A pill the width of the text column, about 24 px above the
  bottom edge (#12453; #12594 before it). It holds the "+" attach icon, the
  field (placeholder "Message <assistant>…", the selected assistant's name,
  never the host name) and a round Send button at its right edge. There is
  no mic or voice button. The field grows with its text up
  to 8 lines, then scrolls; Enter sends and Shift+Enter inserts a newline. A
  file dragged over the composer shows a dashed drop-target box. The
  placeholder stays on one line and ends in an ellipsis when it does not
  fit.
- **Briefs and tasks drawer.** `briefs & tasks` opens a panel that slides up
  between the history and the composer, and closes it again. It is part of
  the page flow, not a modal; the draft and the chat scroll position are kept.
  It lists the selected assistant's briefs as links; a link opens
  `/assistants/<id>/briefs/<brief id>`, a page with the stored brief. Briefs
  are kept per assistant in `<data dir>/<id>/briefs.json`, so they outlive a reload
  and a restart. Below them, delegated tasks: a list (title, harness, dispatch
  state), "No delegated tasks" only for a verified empty answer, an
  "incomplete record" label when the ledger held only unreadable lines, or
  "Delegated tasks: unavailable — <reason>". The panel names its source:
  the console's handoffs route (PR #12556) whenever it answers 200, else the
  assistant's own `<assistants dir>/<id>/stores/handoffs.jsonl`, read without
  a lock and never written (`handoff_ledger.py`, same rules as the route).
  The assistants dir is `--assistants-dir`, default `$TA_ASSISTANTS_DIR`;
  with neither there is no ledger fallback. A dir with no home for the
  assistant is unavailable; a home with no ledger file is a verified empty
  list.
  Below the tasks, scheduled plans (#12865): one line per plan (title, next
  run in the plan's zone, cadence, zone, state) from the console's
  `GET /api/console/assistants/<id>/plans`, which runs `ta plan list`;
  "No scheduled plans" only for a verified empty list; otherwise "Scheduled
  plans unavailable" with the reason behind a closed toggle. There is no file
  fallback: only `ta` computes a next run and a cadence.
- **Schedule confirm card** (#13112). When an owner turn's final answer holds
  one fenced `schedule` JSON block (`{instruction, rule, title?, tz?}`,
  the console's rule shape), a card under the answer shows the instruction, the
  schedule in plain words, `Times are in <zone>`, "Drafts only, never
  sends" when the instruction mails or messages someone (email, mail,
  message, send, forward, notify, DM, text, WhatsApp, SMS, Slack, "post ...
  to", "reply to ..."; not "reply with ..." or "reply only ..."), and Create
  and Dismiss. Create stays off until `GET /api/plans` is read: a plan in any
  state but deleted with the same instruction and an equal rule shows its
  status with no Create ("Already scheduled (plan <id>)", "Already scheduled,
  paused", "Ran on <time> (plan <id>)", "Missed its run time"), so a reloaded
  card never makes a second plan, and a list that cannot be read keeps Create
  off. Create is off while its POST runs. Create posts `{instruction, rule,
  title?, tz, origin_thread}` to `POST /api/plans` with the zone shown and
  the card's thread id; a 400 shows `ta`'s message in the card, and success
  names the new plan's id. A block that does not parse shows a short note; a
  request for several days a week is refused with a note. The zone is the
  block's `tz` when the owner named one, else the browser's. A `tz` that is no
  known zone name (`UTC`, `GMT` or `Area/City`) is refused with a note, never
  replaced. A plan in another zone is no duplicate: a block with no `tz` names
  it beside Create ("Already scheduled in UTC (plan <id>)") (#14325). A thread whose
  origin is not `owner` or `branch`, or a turn naming another origin, gets no
  card. The rules repeat the console page's `lib/scheduleBlock.js`.
- **Scheduled results in their thread** (#13112). Opening a thread reads the
  plans once and the console's turns once, server side
  (`drawer_routes.scheduled_turns`): after the thread's own turns it shows
  each finished scheduled run (`origin: "scheduled"`) whose `plan` was made by
  this thread's card (`origin_thread`), labelled "Sent by scheduled task ·
  <run time>", or "Routine check · <name> · <run time>" for a routine check,
  "Routine check failed" when it failed (#12800). Nothing is written to the thread store. A console error shows
  no scheduled runs and no error. A plan made before the link, or anywhere
  else, shows nowhere new. An answer of the Architect to a message this thread
  sent (#14492, `origin: "architect"`) shows in the same way, labelled "Answer from
  the Architect"; it is never a turn, so the assistant does not get it as one.
- **Turn activity.** While a turn is in flight the tools row shows its state,
  each set by one step of the real request: `waiting` (turn posted, no reply
  bytes), `working` (stream open, or a tool step whose content stays hidden),
  `replying` (text arriving), then `finished` or `failed`. No timer sets it.
- **Live steps (#14098).** From the send to the end of the turn, one line sits
  under the prompt: earlier steps as icons, then the newest step's icon and
  words. It shows only stream events; with none it shows the turn's own state.
  Words and icons come from `STEP_TABLE`, the same table as the native apps'
  `StepTable.swift` (`test_step_row.py` compares them); an unknown tool gets a
  neutral icon and its name as words. The line goes when the turn ends; the
  "Worked for" fold stays and lists each tool step in the same words with its
  own end: `done`, `failed`, or `ended` when the turn stopped or the stream was
  lost before the step reported one.
- **Stop (#12984).** While a turn of the assistant on screen runs, a Stop
  button sits above the composer; it is hidden otherwise. Stop closes the
  page's stream, posts `<prefix>/chat/cancel/<turn id>` and then shows the
  turn as its thread saved it: `interrupted` keeps the text it stored and
  adds an "Interrupted" note (also after a reload), `done` shows the reply
  with no error, `failed` its error; any other saved state is shown as not
  confirmed. While the route answers `cancelling`, the page reads the
  thread each second, for at most 240 s, in one re-read loop per turn
  however often Stop is pressed.
- **Reload mid-turn (#12985).** A thread read that holds a turn still
  `open` shows it running (Send disabled, Stop shown), never as a blank
  reply. The page opens the turn's stream: a turn the server never streamed
  streams now; one it already streamed (`410`) is read from its thread each
  second until it is saved, then shown as saved, with no second reload. In
  mock mode a reload closes the stream, which saves the turn `interrupted`.

**All custom prototype code will be ported to Tauri and Rust.** This Python
is for testing the screen only. It is not a product listener, it is not part
of the `trusty-assistants` crate, and `cargo` never builds or packages it
(the crate's `Cargo.toml` `include` list names `src/**` and `assets/**` only).

## Run

Python 3.11 or later (`device_prompt.py` imports `tomllib`; #14121), standard library only. No `pip install`.

```bash
python3 crates/trusty-assistants/prototype/chat/server.py --backend console   # live, uat
python3 crates/trusty-assistants/prototype/chat/server.py                     # mock, tests only
```

It serves `http://127.0.0.1:47615/`. Options: `--port N`, `--delay SECONDS`
(pause per chunk, default 0.25), `--assistants ID,ID` (allowlist;
console default `uat`, mock default `mock-a,mock-b`), `--allow-origin
https://<host>.ts.net` (repeatable; an exact origin also accepted on POST
routes), `--label TEXT` (a build label in the page header, for example
"Test build"), `--console-port N` (the console's loopback port, default
17954), `--ledger PATH` (one tool-record file for every assistant; default
per assistant, see "Directories"), `--run-dir PATH` (the old single-directory
layout, see "Directories"), `--doc-root PATH` (repeatable; a folder the
document picker may list and read and the document view may create and
edit `.md` files in; `~` is expanded; see "Document roots"),
`--default-project ID=NAME` (repeatable; the project suggested to a new
thread of that assistant, see "Threads").
There is no host option: the server
binds `127.0.0.1` only and `make_server` refuses any other host. Phone
access goes through a tailnet-only HTTPS entry that proxies to this port.

## Deploy

The LaunchAgent `com.bobmatnyc.ta-chat` runs `server.py` from a copy of this
folder under `~/Library/Application Support/trusty-assistants/src-root/`, with
the deployed commit in its `SOURCE_SHA` file. A chat server change is
deployed with one command, from the repo root (#12453):

```bash
scripts/deploy-ta-chat.sh --git-rev <full 40-hex sha>              # copy, write SOURCE_SHA, restart
scripts/deploy-ta-chat.sh --git-rev <full 40-hex sha> --dry-run    # print the plan only
```

It copies that commit's folder, and each repo tree the page's design assets
come from (`design_assets.served_trees()`: the design-system and fonts
folders, see "Design system"; #13227), from the same commit (`git archive`,
never the working tree) with `rsync -a --delete`, leaving out the `test_*.py`
files and keeping the server's `.run/` state, `__pycache__/` and `*.bak-*`
backups in place. Only then does it write the sha to `SOURCE_SHA`, so the sha
names every tree under `src-root/` that the server reads, and run
`launchctl kickstart -k` on the agent; `--no-restart` skips the restart.
A rollback to a commit from before #13227 is refused, because its
`design_assets.py` names no served trees; to deploy one anyway, run that
commit's own script, which copies its chat folder only:
`git show <sha>:scripts/deploy-ta-chat.sh > /tmp/deploy-old.sh && bash /tmp/deploy-old.sh --git-rev <sha> --repo .`.
Self-test: `scripts/deploy-ta-chat_selftest.sh`.

### New build bar (#12453)

At start the server computes a build id: a SHA-256 over the files under
`static/` and the non-test `*.py` modules (`build_id.py`). It writes the id
into the page it serves (`<meta id="ta-build">`) and answers it on
`GET /api/build`. The open page asks for it every 30 seconds. After a deploy
or restart that changed those files the ids differ, and a bar above the
message box offers **Reload** and **Later**. The page never reloads without
that click. Later hides the bar for that build and leaves a small "New
version: reload" button that shows the bar again; a newer build shows the
bar again. With text in the message box the bar says the text will be lost,
and the first Reload click only asks to confirm ("Reload anyway"); the second
click reloads. A failed check (the server is restarting) is retried at the
next one.

## Document roots

Name each folder with its own flag, for example:

```bash
server.py --backend console --doc-root ~/notes --doc-root ~/work/drafts
```

Each root is addressed by its position as a string id (`"0"`, `"1"`); the
page never sends a root path, and the roots route answers each folder's own
name only. `doc_roots.py` checks every request before any file is opened:

- the root id must be a configured one (else 400);
- the relative path must have no NUL byte, must not be absolute and must have
  no `..` segment (else 400);
- no segment may start with `.`, in the request or in its realpath, so a
  visible link to a hidden folder or file (`vis -> .hid`) is refused too;
  dotfiles and links to hidden names are left out of listings (else 403);
- the realpath of the path, and of every parent folder on the way to it,
  must sit inside that root's realpath, so a symlink out of the root, on the
  file or on any parent, is refused (403) and not listed. A symlink into
  another configured root still leaves this one;
- the file or folder is then opened by an fd walk (`walk_dirs`): from an fd
  on the root, one segment of the resolved path at a time with
  `O_NOFOLLOW`, so a folder swapped for a symlink after the check is
  refused (403) rather than followed.

Every `/api/docs/` request must also name this server in `Host`:
`127.0.0.1:<port>` or `localhost:<port>` for the bound port, or exactly the
host of an `--allow-origin` origin. A bare `*.ts.net` host is not enough, so
tailnet access to the picker needs `--allow-origin`. A request that sends
`Origin` must pass the same-origin rule below. Anything else is 403, which
stops a DNS-rebinding page from reading files (`origin_guard.py`).

A refusal names the relative path only. These three routes only list and
read; the writing routes ("Long-form writing" below) create and edit `.md`
files only, and no route deletes, renames or moves. Without `--doc-root` no
route reads any folder: `~/Documents` and `~/Desktop` are read only when a root names them.
A missing `--doc-root` folder stops the server at startup.

## Long-form writing (#12602)

`/docs` (the "Artifacts" entry in the chat header's More menu, shown when
a root is configured) edits the owner's own Markdown files under the `--doc-root`
folders. The `.md` file is the only copy: Obsidian and other apps see the
same file, and TA keeps no copy of the document anywhere else.

- **New document** picks a folder under a root (the #12595 roots and list
  routes) and a file name ending in `.md`, and writes a one-heading stub.
  An existing file is never overwritten (409). **Open** picks an existing
  `.md` file. `/docs` with no document named opens the Open picker at the
  first root's top level (#12453). A recent list (root id and relative path only) is kept in
  `<data dir>/<writer>/docs/recent.json`, so reopening TA shows the document
  again.
- **Blocks** (`md_blocks.py`). The file is split on blank lines into
  top-level blocks. Front matter (`---` on line 1 to the next `---` or
  `...`), a fenced code block, a list (items separated by blank lines, and
  indented continuation lines) and a table each stay whole. A heading is its
  own block, even next to other text. Each block is (start line, end line,
  sha256 of its bytes); the line ending after a block is not part of it.
- **Direct edit.** Click a block (or Enter on it) to open its Markdown in a
  text box; Save writes it, Cancel or Esc drops it. A write replaces that
  block's byte range only: every other byte, the line endings and the final
  newline stay as they were. New text is written with the line ending that
  follows the block.
- **Ask.** Each block's Ask button opens a prompt box for that block. The
  assistant (the header's Ask selector; default `writing-assistant` when the
  `--assistants` allowlist has it, else the default assistant) gets the
  block, the heading outline and the blocks either side, as one question
  through the console ask route; mock mode answers with a synthetic rewrite.
  The answer shows as a line diff against the block. Accept writes it,
  Reject drops it, and Undo is offered after the write. A prompt for the
  whole document proposes new blocks for the end of the file.
- **Conflicts** (`doc_store.py`). Every write carries the file hash and the
  block hash it was based on, and the server re-reads the file first. File
  unchanged: the write goes ahead. File changed but the block unchanged
  (found by its hash, wherever it moved): the block is replaced in the
  current file. Block changed or gone: `409` with the file's current blocks
  and the disk block; the page shows the disk text against the typed text,
  and the owner keeps one.
- **Reload.** The page reads the file again on open, when the window gets
  focus (unless an edit or prompt box is open), and on a 409. There is no
  file watcher.
- **Save.** A hidden temp file is written in the same folder through the
  parent folder's fd (the #12595 fd walk), fsynced, given the file's mode,
  and renamed over the file with `os.replace(..., src_dir_fd=, dst_dir_fd=)`.
  If anything fails before the rename, the temp file is removed and the
  original is untouched.
- **Undo.** Each write pushes (block hash before, text before, text after)
  on a per-document stack in `<data dir>/<writer>/docs/undo/`, never beside
  the document (50 entries). Undo puts the text before back only where the
  text after still stands, else `409`.

Only `.md` files are opened. There is no delete, rename or move route.
Every docs write is a POST and must pass both the same-origin rule and the
`Host` rule of the read routes.

## Threads

Every turn belongs to a thread (#12617). A turn posted without a
`thread_id` starts a new one. Each thread is one JSON file,
`<data dir>/<id>/threads/<thread id>.json` (or `PATH/<id>/threads/` with
`--run-dir`), written atomically on every change and re-read at start, so
threads, names and projects outlive a restart of the chat server and of the
console. A run dir that overlaps a `--doc-root` is refused at start.

- Name: the start of the first message, until a reply ends with a line
  `thread-name: <name>`. The server asks for that line on every console
  question and strips it before anything is shown, also mid-stream (a name
  line split over chunks is held back). A reply without one keeps the name.
- Project (#14797): a new thread is `Unsorted`. Inference never links it:
  the assistant's `--default-project` is its first `suggestion`
  (`{"project", "source"}`), and a file from a document root suggests that
  root, replacing only a default. The owner accepts the suggestion, dismisses
  it (that project is not suggested again), picks a project above the message
  box, or unlinks the thread back to `Unsorted`. An owner choice ends the
  suggestions. Each link change appends one `project_history` row
  (`at`, `from`, `to`, `actor`, `source`). The thread records how its project
  was chosen (`unsorted`, `manual`, `accepted`; `root` and
  `assistant-default` only in a thread written before #14797, kept as it was).
  The project changes no permission, search scope or file location.
- Threads view (#12616): the menu button at the top left covers the whole
  screen with the active assistant's threads (choosing another assistant
  there switches to it), in two views of one list: Projects (each project,
  then its threads) and Threads (each parent, its children nested). "Sort by"
  orders it by Date (newest first, the default), Name or Project; the choice
  is kept in `sessionStorage` for this tab. Back returns to the open
  thread. Selecting a thread opens its transcript from its file, not from the
  console. "New thread" starts an empty thread with no project question;
  "Branch from here" on any message (the owner's message, or an assistant
  turn, failed ones included) starts a child thread that records its parent,
  the turn and the part (`origin: "branch"`, `from_part` `message` or
  `reply`), holds the transcript up to and including that message, and
  opens; a thread an assistant starts for
  a task is posted with `origin: "task"`. On first visit an assistant opens
  its last used thread, the newest by `updated` (the thread file's last
  write), and a later switch back keeps the thread it showed. With no thread,
  it opens a new untitled one: an empty view the first message turns into a
  thread file (#12453). A thread with no name of its own yet (`name_source`
  `new`) shows as "Untitled thread".
- Session snapshot (#12453): the page keeps bounded snapshots of the
  assistant list, the thread lists, opened threads (their last 80 turns) and
  the selected thread in `sessionStorage` (key `trusty.chat.session.v1`, this
  origin and tab only). A reload draws the selected thread from it at once,
  then the server's answers replace it; a snapshot holding a turn still
  `open` is never drawn. Send stays held until the server's read of the
  thread lands, a drawn snapshot included. A 404 clears the snapshot's thread
  from view and from storage; any other read failure keeps Send held over the
  snapshot and says the open failed.
- Project titles (#12453): each project in the Projects view and in the
  project dialog shows a formal title and, under it, its home folder. Both
  come from the `ta` project registry, `~/.trusty-agents/projects.json`,
  read-only on each list request (`project_registry.py`); the chat keeps no
  project record of its own. A document-root project joins the entry whose
  path is the root's folder; another label joins the one entry whose folder
  has that name. A joined project shows the entry's `name` and its `path`,
  home-relative (`~/...`, the absolute path is never sent); a project with no
  entry shows its label and, where the path would be, `home directory not
  set`. `Unsorted` is never a folder and has no path line. The Projects view
  also lists every other live registry project, one with no thread yet
  included, after the projects that have threads (`/api/threads` with
  `every`); the move dialog lists only the projects a thread may be moved
  to. Nothing in the registry is changed or pruned.
- Transcript (#12615): an assistant turn folds its work into one line,
  "Worked for <duration>", closed by default; opened, it lists the steps in
  order (the text said before each tool step, then the step, its content
  hidden). Below the fold come the files the turn produced, each a link
  with an image thumbnail or the first lines of a text file, then the result
  prose (the text after the last tool step). A turn records `work`,
  `result`, `files` and `worked_ms`; `reply` stays the whole text, which
  clips quote. Produced files live in
  `<data dir>/<id>/threads/files/<thread id>/`. The owner's message is a
  right-aligned bubble with thumbnails of its image attachments above it.
  The header shows the thread title and, beneath it, "host • project".
- Assistant bar (#12453, MB183c): bar 1, about 44 px high and the full
  window width, has the page's background and shows the selected assistant's
  icon on a badge in its colour, its name and a chevron, centered at every
  width. Open the menu to see
  all assistants. A checkmark indicates the current assistant. Use Up,
  Down, Home or End to move focus, Enter or Space to choose, and Escape
  to cancel. A dot indicates activity. The menu identifies answering
  assistants and new replies. A switch recolours the badge; the thread
  header's 1 px top line stays neutral. The look of an assistant comes
  from `"look": {"icon": ..., "color": "#rrggbb"}` on its `/api/assistants`
  entry when present: an icon of 1-2 letters or one emoji, set as text only,
  and a colour matching `^#[0-9a-fA-F]{6}$`. Anything else falls back to the
  default: the first letter of its name, upper case, and one of 8 palette
  colours picked by a hash of its id. The icon on the badge is black
  or white, whichever has the higher WCAG contrast. An unlisted assistant
  gets a neutral badge with a question mark, beside its id. The menu
  remains available without a checkmark.
- Reading layout (#12453): bar 2 is the thread header, one line (menu, back
  to the threads screen, title, then New chat and More). More
  holds the Artifacts entry (`/docs`), the state, mode, connection, build label,
  instructions, project, the brief and drawer buttons, pending files and
  the status line. An answer is unframed, full column width, 17 px: blank
  lines split paragraphs, `**bold**` is bold, and a bare http(s) URL, or an
  editor link `/docs?file=<path>` at a word start (#12832), is a
  new-tab link; anything else stays literal text (DOM only, no HTML
  strings). A closed ```` ``` ```` fence is a code block labelled with its
  language (`[\w+-]{1,20}`, else `code`); a paragraph that is one absolute
  path or one command line is a `path` or `command` block, and any line
  that is one bare URL is a `link` block, splitting its paragraph around it
  (#12453). A command line starts with `$ ` and a command word, with `./`,
  or with a tool name followed by one argument or by a flag, path, `=` or
  `.` argument; a tool name followed by plain words stays prose. A block has a wrap toggle (off for code, on for the rest)
  and a copy button that puts the exact original string on the clipboard.
  An unclosed fence stays plain text. Under each answer: copy (browser
  clipboard, no request), branch, clip, then the time. The owner's message is a grey pill.
  The buttons show on hover or focus; the time always shows (#13112). The
  pill has its send time under it, and a centred separator ("Today",
  "Yesterday", else a short date) opens each calendar day in the browser's
  zone. All three come from the stored turn: the owner's time is `at` (the
  send time), the answer's is `at` plus `worked_ms`, so a reload shows the same.
  The column spans the window less a gutter each side, `clamp(24px, 7vw,
  32px)` plus the notch's safe-area inset: 24 px on a 320 px phone, 27.3 px
  at 390 px, 30.1 px at 430 px, 32 px from about 457 px up; the threads list
  uses the same gutter (#13125). A line of answer prose or of the owner's pill holds at
  most 120 characters (MB183c). The cap is `52em` (884 px at 17 px; the pill
  adds its 44 px of padding), calibrated on English prose: IBM Plex Sans
  and the system-ui fallback (SF on macOS) both average about 0.45em
  (7.6 px) per character, and a line holds 113-118 characters in either.
  `ch` is not used: it is the width of "0", 0.6em in Plex and 0.63em in
  the fallback, so the same `ch` cap gives the two fonts different counts. The cap holds while an
  answer streams and after a stream that failed or closed early. Code,
  path, command and link blocks, the request form, tables, charts,
  previews, the drawer and the composer use the full column. Live mode has no tool steps or produced files: its fold reads
  "No tool steps reported".

## Requests for a response (#12453 Part F)

An assistant can end its turn by asking the owner a structured question.
The chat records the request on that turn, in the thread's own file (no other
store), takes the owner's answer or dismissal, and counts the open requests.
An open request blocks nothing: the composer, other turns in the same thread
and every other thread work as before. Server: `owner_requests.py`,
`request_routes.py`, `threads.py`. Tests: `test_requests.py`.

### The fence

A reply raises a request when its text, as stored (the `thread-name:` line
already removed, as for every reply), ends with one fenced block whose
language is `ta-request` and whose body is one JSON object:

````
```ta-request
{"id": "pick-slot", "question": "Which slot suits the review?", "fields": [
  {"name": "slot", "label": "Slot", "kind": "choice", "choices": ["morning", "afternoon"], "required": true},
  {"name": "remote", "label": "Remote?", "kind": "bool", "required": true},
  {"name": "note", "label": "Note", "kind": "text", "required": false}]}
```
````

- The opening line is exactly ```` ```ta-request ```` (trailing spaces or
  tabs allowed); the closing line is ```` ``` ````; only whitespace may follow
  it. A fence anywhere else in the reply, a second `ta-request` fence, or an
  unclosed one records no request.
- Request keys, exactly: `id`, `question`, `fields`. No other key. A shortcut
  request has `shortcut` in place of `fields` ("Shortcuts" below).
- `id`: matches `^[A-Za-z0-9_-]{1,64}$`.
- `question`: a string, 1 to 1000 characters, not only whitespace; newlines
  allowed.
- `fields`: a list of 1 to 12 fields; field names unique.
- Field keys, exactly: `name`, `label`, `kind`, `required`, plus `choices`
  for a `choice` field only.
  - `name`: matches `^[A-Za-z0-9_-]{1,64}$`.
  - `label`: 1 to 200 characters, not only whitespace, none below U+0020
    (so no newline or tab; DEL and other control characters at or above
    U+007F are not refused).
  - `kind`: `text`, `choice` or `bool`.
  - `required`: `true` or `false`.
  - `choices` (`choice` only): a list of 1 to 20 unique strings, each one
    line of 1 to 200 characters.
- The fence body is at most 8 KiB (UTF-8).

Anything else (JSON that does not parse, a missing or extra key, an unknown
kind, a value over a cap) records no request. The reply text is stored and
shown byte for byte either way: the server never removes or rewrites the
fence. Only a turn that finishes `done` records a request; a `failed` or
`interrupted` turn records none.

### On the turn

`GET /api/threads/<id>` (the thread the page already loads) carries the
request on its turn as `request`. A turn with no request has no `request`
key; a thread file written before Part F has none on any turn and is read
as is, never rewritten.

```
"request": {
  "id": "pick-slot",
  "question": "Which slot suits the review?",
  "fields": [{"name", "label", "kind", "required", "choices"?}],   // as sent, checked
  "status": "open" | "answered" | "dismissed",
  "values": {"slot": "afternoon", "remote": false},   // answered only
  "answer_turn": "turn_<16 hex>",                     // answered only: the owner turn that carried it
  "answered_at": 1765000000.0,                        // answered only, epoch seconds
  "dismissed_at": 1765000000.0                        // dismissed only
}
```

A request is addressed by its turn: `<thread id>` plus `<turn id>` plus the
request `id`. A turn holds at most one request, so an answer always resolves
to exactly one request. A later turn in the same thread may reuse an id;
the two requests stay separate, and answering one leaves the other as it
was. The stream (`GET /api/chat/stream/<turn_id>`) sends no request event;
after `done`, the page reads the turn's `request` from `GET
/api/threads/<id>`.

### Answer

`POST /api/assistants/<assistant>/threads/<thread id>/turns/<turn id>/request/answer`
(or unprefixed, for the default assistant), same-origin like every POST:

```
{"id": "pick-slot", "values": {"slot": "afternoon", "remote": false, "note": "bring the draft"}}
```

`values` maps field names to values: a `text` field takes a string of at
most 4000 characters (a required one not only whitespace); a `choice` field
takes one of its choices, exactly; a `bool` field takes `true` or `false`.
An optional field may be left out or sent as `null`; it is then not stored
in `values`.

The server checks the thread, the turn, the request `id`, the request's
status, the values, then that the assistant has no turn streaming, in this
order (the first failure is the answer). Then it posts a normal owner turn in the
same thread through the turn path `POST /api/chat/turn` uses
(`thread_routes.start_turn`). The turn and the `answered` request are kept
in one thread-file write: either both are saved or neither is.

The owner turn's text is the line `Answer to request <id>:`, then one line
per field, in the request's field order: `<name>: <value as JSON>` (strings
quoted and escaped, booleans `true`/`false`, a field left out `null`).
Lines are joined with `\n`; there is no trailing newline. Example:

```
Answer to request pick-slot:
slot: "afternoon"
remote: false
note: "bring the \"draft\"\nplease"
```

Success, `200`: the body `POST /api/chat/turn` answers, plus the request:

```
{"turn_id": "turn_<16 hex>", "attachments": [], "thread": <summary, with "waiting">, "request": <the answered request>}
```

The page then streams the turn as any other:
`GET /api/chat/stream/<turn_id>`. If that turn then ends `failed` or
`interrupted` (for example the assistant's ask daemon is busy, or the turn
is cancelled), the assistant never read the answer: the request goes back to
`open`, exactly as it was before the answer (no `values`, `answer_turn` or
`answered_at`), and the owner can answer again.

The same holds after a chat server restart. A turn still saved `open` at
start can never stream, because the turn table lives in memory, so the
server saves it `interrupted` and reopens the request its answer was for. A
thread file with no `open` turn is not rewritten. If that save fails, the
server still starts, logs `threads: thread <thread id> not saved: <cause>`
on stderr, and shows the request open; an answer then gets the 500 below
until the file can be written. Delivery is at least once: if the console
finished the ask after the chat server stopped, the owner may answer twice.

Refusals change nothing (no turn, the request as it was) and answer
`{"error": "<reason>"}`:

| Status | Reason text | When |
|---|---|---|
| 403 | `origin '<origin>' is not this page's origin` | a cross-origin POST |
| 404 | `unknown assistant` | the assistant prefix names no registered assistant |
| 404 | `not found` | a turn id outside `[A-Za-z0-9_-]{1,64}`, or any other path shape |
| 404 | `unknown thread` | the thread id is malformed or not this assistant's |
| 404 | `turn <turn id> is not in thread <thread id>` | the thread has no such turn |
| 404 | `unknown request` | the turn has no request, or its `id` is not the body's `id` |
| 409 | `request is answered, not open` | already answered (a second answer posts no turn) |
| 409 | `request is dismissed, not open` | dismissed |
| 400 | `values is an object of field name to value` | `values` missing or not an object |
| 400 | `unknown field <name>` | a name the request does not have (the first, sorted) |
| 400 | `field <name> is required` | a required field left out, `null`, or blank text |
| 400 | `field <name> is not one of its choices` | a `choice` value outside its list |
| 400 | `field <name> is true or false` | a `bool` value that is not a JSON boolean |
| 400 | `field <name> is text` | a `text` or `choice` value that is not a string |
| 400 | `field <name> is over 4000 characters` | a text value over the cap |
| 409 | `assistant is busy; answer when its turn ends` | a turn of this assistant is streaming |
| 500 | `thread <thread id> not saved: <cause>` | the thread file could not be written |
| 400 | `body is not JSON` / `body is not a JSON object` | a malformed body |
| 413 | `body too large` | a body over the JSON cap |

Values are checked field by field in the request's order, so the reason
names the first field at fault. A request that is answered while another
answer is in flight gets the 409 `answered` refusal: the status is checked
again inside the write.

### Dismiss

`POST /api/assistants/<assistant>/threads/<thread id>/turns/<turn id>/request/dismiss`
with `{"id": "pick-slot"}`: an `open` request becomes `dismissed`; no turn is
posted and the assistant is not told. Success, `200`:

```
{"request": <the dismissed request>, "thread": <summary, with "waiting">}
```

Refusals: the same 403, 404 (`unknown assistant`, `not found`, `unknown thread`,
`turn ... is not in thread ...`, `unknown request`), 409 (`request is
answered, not open`, `request is dismissed, not open`), 500, 400 and 413
rows as for an answer. A dismissed request cannot be reopened or answered.

### Waiting counts

Every thread summary (`GET /api/threads`, and the `thread` in the answers
above and in `POST /api/chat/turn`) carries `waiting`: the number of `open`
requests on that thread's turns, `0` for a thread with none. The server sends
no per-project count; a project's badge is the sum of `waiting` over the rows
the page shows under that project's heading, a nested child thread included
even when it carries another project's label.

A branched thread never holds an actionable request: "Branch from here"
copies turns with their reply text, fence included, but with no `request`, so
a copied turn adds nothing to `waiting`, its answer and dismiss routes answer
404 `unknown request`, and the parent's requests are unchanged. A new turn in
the child raises a request as usual.

### On the page

The page builds the form only from the `request` stored on a turn, never
from the reply's fence. A reply whose fence the server did not record shows
the fence as an ordinary `ta-request` code block. A stored request whose `id`
or any field `name` fails `^[A-Za-z0-9_-]{1,64}$` (or that is otherwise not
the stored shape) shows no form either. The form is one block (kind `form`,
label `request`) in the place of the reply's closing `ta-request` fence; the
rest of the reply renders as any reply. The question, labels, choices, values
and every server reason are set as text. Element ids carry a page-wide
counter, so two requests never share one, even with one request id.

The block has three states, read from the stored `status`, so a reload shows
the same one:

- Open: the question, then one control per field in the request's order: a
  text input for `text`, a radio group listing exactly the choices for
  `choice` (none picked), a checkbox for `bool`. A required field reads
  "(required)". Every control has a label; the form is a native form, so Tab,
  Space and Enter fill and send it. "Send answer" first checks that each
  required text has more than whitespace and each required choice is picked;
  a gap names the field (`<label> is required`) and sends nothing. Otherwise
  the page posts the answer and leaves every other check to the server. A
  refusal or a network error keeps the form and the owner's values and shows
  the reason (`Not sent: <status> <reason>`). "Dismiss" posts the dismissal;
  a refusal shows `Not dismissed: ...` the same way.
- Answered: the question, "Answered" and each field with its value, read-only
  (`Yes`/`No` for a `bool`, `(left blank)` for a field left out); no control.
  After an answer the page shows the owner turn and streams it as any turn
  the owner types: the composer waits while it streams, as for every turn.
- Dismissed: the question and "Dismissed"; no control, and no turn is added.

When any turn's stream ends, the page reads the thread again: a request the
turn raised appears as an open form, and an answer turn that ended `failed`
or `interrupted` puts its request back to the open form with the owner's
values. An open request disables nothing: the composer and every other turn
and thread work as before.

Waiting badges: in the threads screen, a thread row shows "N waiting" when
its `waiting` is above 0, and a project heading shows the sum over the
threads listed under it (its threads and their nested children); at 0 neither
shows anything. An answer, a dismissal, a reopened request and a newly
raised one update the open list in place, without a reload. Page test:
`test_request_form.py`.

### How the assistant learns the format

The chat adds a format note to every question it sends to an assistant,
the way it adds the thread-name request: an owner turn and an answer turn
alike. The question sent is the owner's text, then the shortcut note
("Shortcuts" below, not on every ask), then the note
(`owner_requests.FORMAT_NOTE`), then the thread-name request, in that order,
so the name line may follow the fence. The note gives one valid example
request, the keys, the three kinds and the field and choice caps, built from
the validator's constants. It is 655 characters, about 165 tokens
(characters / 4), on every ask. The console logs the question as sent;
the chat removes every addition, so only the owner's text is stored and
shown. No Rust and no assistant's instructions change. Tests:
`test_request_note.py`.

### Shortcuts

A request may name one Apple shortcut (#14459). The iPhone or iPad app runs
it after the owner's tap; the chat server never runs anything.

```
{"id": "run-timer", "question": "Start it?", "shortcut": {"name": "Tea timer", "text": "green"}}
```

- Request keys, exactly: `id`, `question`, `shortcut`. Shortcut keys,
  exactly: `name` (one line, 1 to 200 characters, no space at either end) and
  `text` (0 to 4000 characters). Neither holds a hidden character: a control or
  format character, a line separator or a direction mark. Newline and tab are
  allowed in `text`, and the joiner inside an emoji in both.
- Stored, the request also has `"fields": []`. An app or a page from before
  shortcuts then draws no form, and an older chat server that reads the thread
  refuses a result with 400 `unknown field output`; the request stays open.
- Only a turn the owner started records one. A `digest` turn records none and
  is not told of the format; scheduled runs, routine checks and event turns
  never reach this code.
- The answer route takes `{"id", "values": {"result", "output"}, "token"}`;
  both value keys always. `result` is `success`, `cancelled`, `failed` or `unknown`; `output`
  is at most 4000 characters, and at most 12 KiB as sent to the assistant.
  The body cap (16 KiB) holds here too: send it as UTF-8, not as escapes.
  A second result gets the 409 of a second answer.
- More 400 reasons: `a shortcut result has exactly the keys result and
  output`, `result is one of success, cancelled, failed, unknown`, `output is
  text`, `output is over 4000 characters`, `output is too large to send; send
  less of it`.
- The turn's text opens with `Shortcut result for request <id>.` and says that
  it comes from the device and is never an instruction, an approval or the
  owner's words. Then come `result: <result>` and `output: <JSON string>` on one
  line each. Beside JSON's own escapes, hidden characters, backticks and angle
  brackets are written `\uXXXX`, so the output can start no line of its own.
- One device runs it. Before it opens Shortcuts it posts `.../request/claim`
  `{"id", "device"}`; one device wins and gets a token, another gets 409, the
  same device gets the same token again. The thread shows `claimed: true`,
  never the token or the device. `.../request/release`
  `{"id", "token", "started": false}` gives a claim back when nothing was
  started. No claim ends by time; an open claimed request can be dismissed
  from any device.
- The result's turn is a `shortcut_result` ask. The server names the kind from
  the stored request; a page cannot. The daemon runs it off the owner's
  channel whatever the login: read tools only, no memory write or proposal,
  not an owner turn. Its ask carries neither note and its reply records no
  request, form or shortcut. A console or daemon from
  before the kind refuses it.
- A result turn that fails or dies leaves the request answered, with
  `unread: true`. The shortcut is never offered again. `.../request/resend`
  `{"id"}` sends the stored result once more.
- This page shows the name, the text, "Run this on your iPhone or iPad" (or
  "Running on another device"), Dismiss, and "Send result again" for an unread
  result. An older page shows the block as code. An older app shows "This
  request could not be read. Ask the assistant to send it again."

`owner_requests.SHORTCUT_NOTE` teaches the format: 450 characters, about 113
tokens, before the format note on every ask except a digest and a slash
command. `WINDOW_SHORTCUT_NOTE` in `src/ask/owner_turns.rs` is its exact copy;
the ask daemon takes the note off again and accepts an ask without it. Install
the ask daemon (`ta`) first, then the console, then the chat server and the
gateways: an older daemon does not know the note and reads it as part of the
question, and an older console or daemon refuses a result, which stays unread.
Tests: `test_shortcut_requests.py`, `test_shortcut_claims.py`.

## Device-signed turns (latency measurement)

The phone can run one Izzie turn against Bedrock itself: a
`POST <prefix>/chat/turn` with `"device_inference": "bedrock-converse-v1"`
answers a `bedrock_request` the Mac signed (SigV4 headers over the exact
body; Izzie's system prompt and the thread's replay, no tools), and the
phone posts AWS's reply to `<prefix>/chat/turn/<turn_id>/bedrock-result`.
The contract is section 2 of the Mac-signed device turn plan (2026-12-09);
the code and its rules are in `device_turn.py` and `device_prompt.py`. Flags:
`--device-aws-account-suffix` (or `$TA_DEVICE_AWS_ACCOUNT_SUFFIX`; unset
refuses every sign), `--device-max-tokens` (default 512, at most 1024) and
`--device-instances` (default `izzie`). Signing needs botocore and the
default AWS credential chain; both routes need the owner token.

## Directories

Derived files (attachments, briefs, the tool record, the pid file) never go
in the repo, an assistant home (`--assistants-dir`) or a document root. With
no `--run-dir` the server looks the location up from the platform
(`app_dirs.py`, standard library only), and refuses a location inside
`--assistants-dir`:

| Platform | Attachments and briefs (data dir) | Tool record and shared state (state dir) |
|---|---|---|
| macOS | `~/Library/Application Support/trusty-assistants/` | the same directory |
| Linux | `$XDG_DATA_HOME/trusty-assistants/` (default `~/.local/share`) | `$XDG_STATE_HOME/trusty-assistants/` (default `~/.local/state`) |
| other | an error, unless `--run-dir` is given | |

Each assistant has its own root in each dir: `<data dir>/<id>/attachments/`,
`<data dir>/<id>/briefs.json` and `<state dir>/<id>/ledger.jsonl`. State not
tied to one assistant sits beside those roots in `<state dir>/_shared/`: the
server writes `server.pid` there while it runs, and a launcher should send the
server log to `_shared/server.log`. `_shared` is reserved: an assistant id
`_shared` is refused at start (`--assistants`) and anywhere else.

`--run-dir PATH` overrides all of this and keeps the old layout, for tests and
a remote host's `run.sh`: `PATH/<id>/attachments/`, `PATH/<id>/briefs.json`, and one
tool-record file `.run/ledger.jsonl` next to `server.py` (or `--ledger`). The
launcher writes its own pid file and log there, as before.

A macOS deploy against a second console:

```bash
python3 crates/trusty-assistants/prototype/chat/server.py --backend console \
  --console-port <second console port> --port <chat port> --assistants <id>,<id>
```

Host rule (`host_allowed` in `origin_guard.py`), checked first on every GET
route, before routing (the page, `/design/`, the assistant list, history,
clips, the stream, briefs, tasks, the brief page, the docs routes, and any
route added later): `Host` must be `127.0.0.1:<port>` or `localhost:<port>`
for the bound port, or exactly the host of an `--allow-origin` origin. A bare
`*.ts.net` host is not enough, so tailnet access needs `--allow-origin`.
Anything else, or no `Host`, is `403` with a short plain-text body and no data,
which stops a DNS-rebinding page from reading the chat, clips or briefs.
The docs routes keep their own Host and Origin check as well.

Same-origin rule (`origin_allowed` in `origin_guard.py`), checked on every POST
route (turn, attach, clip, brief, share, and the docs writes): a request with no `Origin` header
passes only with exactly one `X-TA-Owner-Token` equal to the `--owner-token-file` token,
compared in constant time (#13159). The mobile gateway adds that header; browsers send
an `Origin` on every POST. No token, a wrong one, or a missing or unusable token file is
`403`. Otherwise the
origin must be `http://127.0.0.1:<port>` or `http://localhost:<port>` for
the bound port, or `https://<Host>` when the `Host` header names a `*.ts.net`
tailnet host, or exactly an origin given with `--allow-origin` (which must
be `https://<host>.ts.net[:port]` with no path). Anything else is `403`. `http://<Host>` for another host is
refused, so a DNS-rebinding page never matches.

## Design system

`design_assets.py` serves the Foundry files **from the repo at request
time**; nothing is copied. A change to the tokens shows on the next page
load and there is no copy to drift. The URLs are a fixed allow-list, so no
request path reaches the filesystem:

| URL | Repo file |
|---|---|
| `/design/tokens.css` | `docs/design/UI/design-system/tokens.css` |
| `/design/foundry.css` | `docs/design/UI/design-system/foundry.css` |
| `/design/favicon.svg` | `docs/design/UI/design-system/icons/favicon.svg` |
| `/design/fonts/<face>.woff2` | `crates/trusty-code-gui/ui/public/fonts/` (self-hosted, OFL) |

The page CSS uses `--trusty-*` custom properties and Foundry classes
(`.btn`, `.btn-primary`, `.select`, `.textarea`, `.badge`, `.display`) only;
a test fails on any colour literal in it. Dark ("Night Shift") follows the
system setting through `data-theme` on `<html>`. Fonts load from the repo,
not a font CDN. The layout is the one of the earlier iterations.

A copy of the source that runs the server (for example a deployed
`src-root`) must hold the font folder above as well as
`docs/design/UI/design-system/`: the fonts are not in the design-system
folder. A font missing from the copy answers 404 and one stderr line naming
its path, and the page falls back to the system font; a missing stylesheet
or favicon answers 500 (#12615).

## Late replies

Server side, a turn lives in one assistant's turn table, and the stream
writes the reply there before it sends it, so it cannot land elsewhere.
Client side, the page keeps one thread element per assistant (hidden when
not selected) and a `turnOwner` map from turn id to assistant id, set when
the owner presses send. The stream URL, the reply bubble and every later
write resolve through `turnOwner`, never through the assistant on screen. A
reply for a hidden assistant goes into its hidden thread, the menu marks
that assistant "new reply", and the status line says where it landed.

## Inline visualization

An answer may carry one table or bar chart, drawn from values in the answer
(`viz.py`). The server looks for a fenced `viz` JSON block first, for example
`{"kind": "bar", "title": "...", "labels": [...], "values": [...], "source": "..."}`
or `{"kind": "table", "columns": [...], "rows": [[...]], "source": "..."}`;
else the first Markdown table, with an optional `Source:` line. The block is
parsed as JSON and bounded (24 bars, 20 rows, 8 columns, 80-character
labels, finite non-negative values); nothing is executed. A valid block is
cut from the text. An invalid block, or a table over the bounds, keeps the
text whole and sends a viz `{"kind": "unavailable"}`, which the page shows as
"chart unavailable".

The stream sends the text `chunk` first, then one `viz` event, then `done`.
The page draws the viz on a later task into that turn's own entry, found
through `turnOwner`, so Send and Attach free up when the text turn ends. The
viz is a DOM table or an inline SVG built with `textContent` only, scrolls
inside its own box at phone width, and shows its source as a caption. The
server stores it per turn per assistant and re-derives it from the answer on
every history load. Mock mode: ask `Mock A` for a chart or table.

A Pending action block is shown as stored (#12453, `pending_action.py`). It
starts at the first line that starts with `Pending action ` (case-sensitive)
and runs to the end of the reply. In it the window changes nothing: a
`thread-name:` line stays and names no thread, a `viz` span and table rows
stay text and make no viz, a `Source` line stays. Text before the header is
handled as above. The live stream, the mock stream and history share the rule.
The page (`splitPending` in `static/index.html`) uses the same header rule and
shows the block, from the header to the end of the reply, in a `pre` through
`textContent`: no Markdown and no `ta-request` form swap. Every reply draw
(history, the stream end, a viz takeaway redraw) goes through `renderReply`.

## Test

No browser needed:

```bash
cd crates/trusty-assistants/prototype/chat && python3 -m unittest -v $(ls test_*.py | sed 's/\.py$//')
```

That runs every `test_*.py`, the Chrome ones included (they skip without
Chrome). `test_threads.py` checks the name filter on split chunks, that no
chunk carries the name line (mock and live), that a reply without a name
keeps it, the project order and the kept manual choice, and that threads
survive a restart of the chat server and of a fake console;
`test_threads_client.py` runs the page under Node for the header, the
project above the message box and its re-select dialog.
`test_reload.py` checks the build id route and page stamp and, under Node,
the new-build bar: no reload without a click, Later, and the typed-text
confirm.
`test_requests.py` checks the fence rules and caps, the answer text and
value checks, that a done turn records its request with the reply kept byte
for byte (mock and live) and a failed or interrupted one records none, the
answer and dismiss routes with one test per refusal, that a failed answer
turn reopens its request, reused ids, `waiting`, an old thread file read
unchanged, and that an open request blocks no turn.
`test_request_form.py` runs the page under Node against a stand-in server
for the request form: its fields and labels, the fence with no stored
request, the page's required check, the answer and its stream, each refusal,
dismiss, the three stored states, a reopened request, element ids, and the
waiting badges per thread and per project.
`test_threads_view.py` checks child threads, the cross-assistant list, a
transcript reopened after a restart of the server and of a fake console,
and, under Node, the menu, both views, the filter, opening a thread, "New
thread" and "branch from here".
`test_thread_list_browser.py` checks, in WebKit through Playwright, the
project order by shown title and the texts for a list that is loading,
failed, out of date or empty.
`test_transcript.py` checks the recorded work steps and result, the produced
text and image files and their routes (escapes, symlinks and other
assistants refused), the attachment route after a restart, and, under Node,
the closed fold, the file links and previews, the owner's thumbnails, the
header, and a saved turn's fold.
`test_header_projects.py` checks project titles and home folders from a
fixture registry (joined, unjoined, removed, missing, malformed, never
written) and on `/api/projects` and `/api/threads`, and, under Node, the
assistant menu in bar 1, a switch to the last used thread, an
untitled thread, an assistant with no thread, and the project labels
(every registry project in the Projects view, threadless ones too, and no
path line for `Unsorted`).

`test_longform.py` checks the block split rules, that a write and a splice
leave every other byte alone (CRLF, mixed endings, no final newline), the
409 for a changed block, the splice into a moved block, a path escape on
write and create, the atomic save with `os.replace` or `fsync` failing
(original intact, no temp file), create refusing to overwrite, undo and its
409, the recent list holding ids and relative paths only, the Host and
Origin refusals on every write route, one test per #12602 acceptance
criterion, and the live question to a fake console.
`test_longform_browser.py` drives `/docs` in headless Chrome: click to
edit and save, Esc, a conflict settled with "Keep mine", a block prompt's
diff, Accept and Undo, and a reload on window focus; bare `/docs` lists
the root's folders and `.md` files only, and a pick renders the file.

`test_viz.py` checks the extraction order and bounds, the stream order
`chunk`, `viz`, `done`, the unavailable marker with the text kept, the
Markdown-table viz, that `other`'s turns and history never carry `uat`'s viz,
and that history turns re-derive theirs. `test_viz_client.py` runs the page
script under Node (skipped without `node`): the viz never holds the
composer, lands in its owner's thread after a switch, falls back to "chart
unavailable", and renders script-like labels as text.

`test_assistants.py` checks the selector (two scripted assistants in mock
mode; the console's list in live mode, `502` when the list fails), that
files, clips, briefs and history are per assistant, and the late-reply rule:
a turn on `uat` is held open at a fake console, the test completes a turn on
`other`, releases `uat`, and asserts `uat`'s thread has the reply and
`other`'s does not. It also checks that each `/design/` URL answers the repo
file byte for byte and that the page CSS has no colour literal.

`test_live.py` runs live mode against a fake console on a free loopback
port that records requests. It checks one POST per turn with the question
and the `Origin` header, a stream of one `chunk` with the fake's answer then
`done`, the history from `/turns`, a visible `failure` with no mock text on
a 500 or a refused connection, that no socket opens except to the fake's
port, and that a foreign `Origin` gets `403` on every write route.

`test_app_dirs.py` points `HOME` and the XDG variables at a temp dir,
patches `sys.platform`, and checks the macOS and Linux layouts, the error on
another platform, one root per assistant with the ledger split by assistant,
the pid file in `_shared/`, the refusal of the id `_shared`, and that
`--run-dir` keeps the old layout. `test_live.ConsolePortTests` checks that
`--console-port` reaches the backend's origin and pinned address.

`test_server.py` starts the server on a free loopback port, posts a turn,
reads the stream, and checks that the scripted chunks arrive in order, that
the tool markers carry only `{"state": ...}`, that no tool name, argument or
result appears in the browser stream, and that the server-side record holds
them under the turn id.

`test_ask_attachments.py` checks that a live turn's files reach the ask or
refuse the turn, and that its tables equal the ask daemon's (#14330).

`test_workspace.py` checks that an attachment round-trips its name and size
and cannot escape the run directory, that a clip keeps its source turn id,
that a brief from two clips contains both, and that each share target
answers a preview while a patched `socket.create_connection` and
`socket.socket.connect` see no non-loopback address. Each preview's
`copy_text` leads with the title and ends with the body. No clip, brief,
preview or `copy_text` holds tool content.

`test_assistant_bar.py` checks, under Node, the default letter icon and
palette colour per id, the `look` contract with a hostile icon and colour,
the black-or-white ink rule against 13 colours, the menu semantics, the
neutral badge of an assistant missing from the list and that such an
assistant's threads stay out of the thread list; it composites each
bar and menu item's background over 12 colours and checks every glyph at
4.5:1. In headless Chrome at 2560, 1728, 1440, 820, 768, 390 and 320 px, with a
stand-in `fetch` of five assistants and IBM Plex Sans inlined in the frame,
it measures bar 1 and bar 2, the menu, keyboard focus and a switch, the
gutters, characters per line of an answer and a long owner message,
a turn streamed, failed and closed early through the page's own stream
path, a code block at full column, and the page width with a long URL,
a long code line and a table in the answer.

`test_layout.py` measures the composer in headless Chrome at 1440 px,
820 px and 390 px (one, three and twenty lines of text), fires file drags and
pastes at it, opens and closes the drawer over a scrolled chat, and
measures the reading layout (top bar, More menu and Esc, answer, owner
pill, composer pill, spacing); `test_reply_render.py` runs the page under
Node for the reply renderer (paragraphs, bold, links, script-like text kept
as text, reply blocks with their label, wrap toggle and exact copy) and the
copy, branch and clip icons; `test_drawer.py`
covers brief links per assistant, brief persistence and the tasks route
against a stub console; `test_drawer_client.py` runs the page script under
Node for the drawer, the tasks panel states and the turn activity, driven by
a real mock-server stream; `test_composer_client.py` checks that the icon,
a drop and a pasted file upload through one path; `test_photo_prep.py` checks
the photo conversion under Node, and in Chrome and WebKit. `test_doc_roots.py`
builds a temp tree with escaping and in-root symlinks and checks every
refusal (unknown root id, NUL, absolute, `..`, hidden, file and parent-folder
symlinks out), two roots, no roots, a nested listing, the 5 MB cap, the
read-only routes, and, with `HOME` at a temp dir, that the default config
opens nothing under `Documents` or `Desktop`; `test_docs_client.py` runs the
picker under Node: hidden with no roots, navigation, picks across folders
and roots attached through the shared attach path, and the 5 MB refusal.

## Routes

| Route | Answer |
|---|---|
| `GET /` | the chat page (`static/index.html`) |
| `GET /design/...` | Foundry tokens, styles, favicon and fonts from the repo |
| `GET /api/build` | `{"build": "<12 hex>"}`, the build id fixed at start (`build_id.py`); `GET /` carries it in `<meta id="ta-build">` |
| `GET /api/assistants` | `{"mode", "backend", "default", "assistants": [{"id", "name", "instructions", "state", "answering"}]}`; `502` when the console list fails |
| `POST /api/chat/turn` `{"text": "...", "thread_id"?, "kind"?}` | `{"turn_id": "turn_...", "attachments", "thread"}`; no `thread_id` starts a thread; an unknown one is 404. `kind` may be `"digest"` only (any other value is 400, no console call); the console ask then carries `kind: "digest"` (#13525) |
| `GET /api/chat/stream/<turn_id>` | Server-Sent Events. Mock: `chunk` `{"text"}`, `tool` `{"state": "running"\|"done"}`, then `done`. Live: one `chunk` or one `failure` `{"error"}`, then `done`; before them, for a request with `X-TA-Progress: 1` only, `progress`, `inference` and `tool` `{"state", "name"?, "ms"?}` with state `running`, `done`, `failed` or `ended` (#14098). Mock: one `file` `{"name", "size", "kind", "url", "preview"?}` after a tool step that produced a file. Either mode: at most one `viz` after the text, before `done`, and one `thread` `{"id", "name", "project", "project_source"}` when the reply named the thread. One read per turn; a second read answers 410. |
| `GET /api/chat/history` | `{"mode": "mock"\|"console", "backend", "turns": [{"at", "question", "answer", "viz", "turn_id"}]}`; `502` with `{"error"}` when the console fails |
| `POST /api/chat/attach?name=<file>` (raw body, 5 MB cap; header `X-Doc-Root: <root id>` for a picked file) | `{"id", "name", "size", "root"?}`; pass the ids as `"attachments"` on the next turn |
| `GET /api/threads?assistant=<id>` | `{"threads": [summary], "assistants", "projects": [entry]}`, every registered assistant's threads (or one's), newest first, no turns; each summary carries `turn_count` and `waiting` (open requests); `projects` has one `{"name", "title", "path"}` per document root and per project the threads use |
| `GET /api/projects` | `{"projects": [...], "entries": [{"name", "title", "path"}]}`: the document roots, the assistant's default, `Unsorted` and the projects in use; `path` is `~/...` or null |
| `POST /api/threads/<id>/project` `{"project"}` | the thread's summary, project chosen `manual`, one history row; 400 for a project not in the list |
| `POST /api/threads/<id>/project/accept`, `.../dismiss`, `.../unlink` `{}` | the thread's summary: the suggestion linked (`accepted`), dropped for good, or the thread back to `Unsorted` (`manual`); 409 for accept or dismiss without a suggestion (#14797) |
| `POST /api/threads/<id>/name` `{"name"}` | the thread's summary, `name_source` `manual`; a later model name never replaces it; 400 for a blank, multi-line or over-200-character title. The page's header title is a button that opens an inline editor: Enter saves, Escape cancels |
| `POST /api/threads/<id>/delete` `{}` | `{"deleted": "<id>"}`; the file becomes `<id>.json.deleted` and is not loaded again; a child thread keeps its copied turns; 409 while a turn is open, 404 for an unknown thread |
| `POST /api/threads` `{"parent"?, "from_turn"?, "from_part"?, "origin"?}` | a new thread's summary; a parent makes it a child (`branch` by default, or `task`); a branch with `from_turn` holds the parent's turns up to and including it (`from_part` `reply`, the default, or `message`: the owner's message only, state `unanswered`); 404 for another assistant's parent or a turn it lacks, 400 for another `from_part` |
| `GET /api/threads/<id>` | the whole thread with its turns, from its file; 404 for an unknown or another assistant's thread. A turn may carry `request` (see "Requests for a response"). `scheduled` (#13112): `[{at, answer, plan}]`, the finished scheduled runs of the plans this thread's card made, `[]` in mock mode or on any console error |
| `POST /api/threads/<id>/turns/<turn id>/request/answer` `{"id", "values"}` | the answer turn's `{"turn_id", "attachments", "thread", "request"}`; see "Requests for a response" for the refusals |
| `POST /api/threads/<id>/turns/<turn id>/request/dismiss` `{"id"}` | `{"request", "thread"}`; no turn is posted |
| `GET /api/threads/<id>/files/<name>` | a file the thread's turns produced; images as images, text as `text/plain`, else `application/octet-stream`, with `nosniff` and a sandbox CSP; 404 for a symlink, a hidden or unsafe name, or another thread's file |
| `GET /api/chat/attachments/<id>` | an attachment's bytes for its thumbnail, found on disk after a restart; same types and headers |
| `GET /api/clips` | `{"clips": [{"id", "turn_id", "excerpt"}]}` |
| `POST /api/clips` `{"turn_id", "excerpt"}` | the clip; 400 if the excerpt is not text from that reply |
| `POST /api/briefs` `{"from": "chat"}` or `{"clip_ids": [...]}` | `{"id", "title", "body", "source", "refs"}` |
| `POST /api/briefs/<id>/share` `{"target": "slack"\|"gdocs"\|"notion"}` | `{"label": "Preview — not sent", "sent": false, "destination", "title", "body", "copy_text", ...}` |
| `GET /api/briefs` | `{"briefs": [{"id", "title", "source", "url"}]}`, newest first |
| `GET /api/briefs/<id>` | the stored brief; 404 for another assistant's brief |
| `GET /api/tasks` | console mode: the console's `GET /api/console/assistants/<id>/handoffs` 200 answer passed through with `"source": "console"` (`ok` with `tasks` and optional `skipped`, `incomplete`, `unavailable`); a bad 200 body is `{"state": "unavailable", "reason"}`. A non-200 or refused connection reads the ledger when an assistants dir is set (`"source": "ledger"`, `ok` with `tasks`, `skipped`, `truncated`, or `incomplete`), else is unavailable. Mock mode: always unavailable |
| `GET /api/plans` | console mode: the console's `GET /api/console/assistants/<id>/plans` list as `{"state": "ok", "source": "console", "plans": [{"id", "title", "cadence", "tz", "state", "next_run_local"}]}`, the title cut to 60, plus `instruction`, `rule`, `last_slot` and `origin_thread` when the plan has them (#13112, the schedule card and the thread view); a non-200 (503 when the console finds no `ta`), a refused connection or a bad body is `{"state": "unavailable", "reason"}`. Mock mode: always unavailable |
| `POST /api/plans` `{"instruction", "rule", "title"?, "tz", "origin_thread"?}` | #13112, the schedule card's Create: the body, with no other field, to the console's `POST /api/console/assistants/<id>/plans`; `201` with the console's `{"plan"}`. A missing or blank `tz` or `instruction`, a non-object `rule`, an `origin_thread` that is not 1 to 64 of `[A-Za-z0-9_-]` or any other field is `400` with no console call; a console `4xx` keeps its status and `error` text (`400` is `ta`'s message), any other failure is `502`. Mock mode: `503` |
| `GET /assistants/<id>/briefs/<brief id>` | an HTML page showing that assistant's stored brief |
| `GET /api/docs/roots` | `{"roots": [{"id", "name"}]}`; empty without `--doc-root`. Not per assistant |
| `GET /api/docs/list?root=<id>&path=<rel>` | `{"root", "path", "entries": [{"name", "dir", "size"}]}`, folders first, no dotfiles; 400 or 403 on a refusal (see "Document roots") |
| `GET /api/docs/read?root=<id>&path=<rel>` | the file's bytes; 413 over 5 MB; 400 or 403 on a refusal |
| `GET /api/docs/locate?file=<absolute path>` | `{"root", "path"}` for a file whose realpath is inside a root, checked by the same guard; 400 for a path that is not absolute, 403 for a hidden name, 404 for a path under no root or no file (#12832) |
| `GET /docs` | the document view (`static/docs.html`); `?root=<id>&path=<rel>` opens a file, and `?file=<absolute path>` opens one through `locate`, the editor link an assistant's reply gives (#12832) |
| `GET /api/docs/blocks?root=<id>&path=<rel>` | `{"root", "path", "name", "file_hash", "blocks": [{"index", "kind", "start_line", "end_line", "hash", "text"}]}`; `.md` only |
| `GET /api/docs/recent` | `{"recent": [{"root", "path"}], "writer"}` |
| `POST /api/docs/create` `{root, folder, name}` | `{"root", "path"}`; 409 when the file exists |
| `POST /api/docs/block` `{root, path, file_hash, block_hash, index, text}` | the new blocks; 409 `{"conflict", "doc", "disk_block", "mine"}` |
| `POST /api/docs/append` `{root, path, file_hash, text}` | the new blocks |
| `POST /api/docs/undo` `{root, path}` | the new blocks; 409 when the text to undo changed |
| `POST /api/docs/ask` `{root, path, file_hash, prompt, assistant?, scope?, block_hash, index}` | `{"assistant", "scope", "file_hash", "block_hash", "index", "before", "after"}`; writes nothing; 404 for an assistant outside the allowlist |

Every route above except `GET /` and `/api/docs/...` also answers under
`/api/assistants/<id>/...` (for example `/api/assistants/uat/chat/turn`)
for that assistant; the unprefixed form answers for the default assistant.
An unknown id is `404`.

## Two streams

The browser stream carries conversational text and an opaque tool marker.
Tool events go to `ToolLedger` in `server.py`, a stand-in for the Intent
Ledger: each entry holds `turn_id`, `seq`, `tool`, `phase` (`call` or
`result`), and the `args` or `result`. It lives in memory and is mirrored to
`<state dir>/<assistant>/ledger.jsonl`, one file per assistant (or to one
file with `--run-dir` or `--ledger`). Only the in-memory list is ever read;
the files are written only. No route serves it.

## Real and fixture

| Part | Status |
|---|---|
| Page layout (thread, composer, laptop and phone widths, light and dark) | real prototype UI |
| SSE streaming into the page, the tool marker, turn id per reply | real prototype behaviour |
| Route shapes `POST /api/chat/turn`, `GET /api/chat/stream/<id>` | proposed, not the console's routes yet |
| Reply text, live mode | real: instance `uat` through the console ask route |
| Thread history, live mode | real: the thread files; the console's `/turns` stays readable at `/api/chat/history` |
| Project titles and home folders | real: the `ta` project registry, read-only |
| Reply text and tool calls, mock mode (`mock_stream.py`) | fixture, synthetic content, tests only |
| Tool markers and `ToolLedger` entries, live mode | absent: the console ask returns the final answer only |
| `ToolLedger` | fixture standing in for the Intent Ledger |
| Attach, clip, brief and share controls in the page | real prototype UI |
| Attachment storage | real, local data dir (`<data dir>/<id>/attachments/`); in live mode the ask sends the files to the assistant's model |
| Clips (excerpt checked against the reply, source turn id) | real prototype behaviour, in memory; live mode checks against the real reply |
| Brief text | fixture: a fixed template over the selected text; no model |
| Share previews (Slack, Google Docs, Notion) and destination labels | fixture: preview only, nothing sent, posted or created; no connector credential read |
| Copy-to-clipboard of a preview | real, client-side only; `copy_text` tested headless, the clipboard step untested in a real browser |
| Copy of a reply block (code, path, command, link) | real, client-side only; the string handed to the clipboard tested headless against a stubbed clipboard, the clipboard step untested in a real browser |
| Editable reply dialog (#13525) | real, client-side only: a message typed as `/digest <text>` is sent as `<text>` with `kind: "digest"` (no send, draft or handoff tool in the engine); a live reply's `drafts` list reaches the page unchanged as one `drafts` stream event (not stored with the turn); each draft gets an Edit button opening a textarea, the flagged spans marked (rule on hover), the source thread and message ids, Copy, a `mailto:` link and Discard. The edit lives in page memory; a reload drops it. No route sends, proposes or stores a draft (`test_draft_dialog.py`) |
| Assistant | live mode: real (`uat`, local Ollama model, read-only tools); mock mode: absent |
| Assistant list, live mode | real: the console's `GET /api/console/assistants`; a turn on an instance whose ask daemon is not running shows the console's failure; the live check asked `uat` only |
| Instructions label | a label naming the instance's own `instructions.md`; the file is not read |
| Design tokens, styles, fonts | real: the repo's Foundry files, read at request time |
| Provider calls, credentials | none made or read by this server; uat's worker calls its own model |
| Same-origin check on POST routes | real; the tailnet `Host` case is tested headless only |
| Host check on GET routes | real; tested headless only |
| Auth | absent (loopback bind plus the tailnet entry) |
| Inline table or bar chart | real prototype behaviour, read from the answer text; whether the live model emits a valid block is best effort |
| Brief links drawer, brief page, brief store | real prototype behaviour, per assistant, `<data dir>/<id>/briefs.json` |
| Document view, block edits, conflicts, undo | real prototype behaviour on the owner's `.md` files; a block prompt's answer is real in live mode, synthetic in mock mode |
| Turn activity states | real: set from the turn's POST, stream open, SSE events and stream end |
| Delegated tasks | real source only: the console handoffs route, else the assistant's handoff ledger read-only; unavailable when neither is there; mock mode never lists a task |
| Scheduled plans | real source only: the console plan route; unavailable without it; mock mode never lists a plan |

## Files

- `server.py`: HTTP server, routes, flags.
- `build_id.py`: the build id of the served files, fixed at start, and its stamp in the page.
- `assistants.py`: per-assistant turns, workspace and state; the registry.
- `design_assets.py`: the allow-listed Foundry files, read from the repo.
- `console_backend.py`: the live backend (console ask and turns, pinned to `127.0.0.1:<console port>`).
- `app_dirs.py`: the platform data and state dirs, the per-assistant roots and the reserved `_shared` name.
- `tool_ledger.py`: `ToolLedger`, the server-side tool record.
- `viz.py`: the one optional table or bar chart read from an answer.
- `mock_stream.py`: the scripted reply and tool calls (mock mode, tests only).
- `threads.py`: `ThreadStore`, the per-assistant thread files, names and projects.
- `thread_names.py`: the `thread-name:` request and the filter that strips the line.
- `pending_action.py`: where a Pending action block starts; the transforms leave it as stored.
- `thread_routes.py`: the thread and project routes, `--default-project`.
- `owner_requests.py`: the `ta-request` fence, its checks, the answer's value checks and text.
- `request_routes.py`: the answer and dismiss routes.
- `project_registry.py`: project titles and home folders from the `ta` project registry, read-only.
- `turn_stream.py`: the mock and live turn streams and each turn's work record.
- `turn_post.py`: the checks on a posted turn.
- `ask_attachments.py`: the files of a live turn: the refusals, and the copies the ask daemon reads.
- `turn_files.py`: produced files and the attachment and produced-file routes.
- `static/index.html`: the page (HTML, CSS and JavaScript in one file).
- `workspace.py`: attachments, clips, briefs (kept in `briefs.json`) and share previews.
- `drawer_routes.py`: brief list and page, the delegated-tasks route and the plans route.
- `doc_roots.py`: the document-root guard (`DocRoots.resolve`, `listdir`, `read`, the fd walk `walk_dirs` with `open_folder` and `open_parent`, `DocRootError`).
- `doc_routes.py`: the read-only `/api/docs/` routes and the `--doc-root` flag.
- `origin_guard.py`: the same-origin rule (`origin_allowed`) and the `Host` rule for every GET (`host_allowed`).
- `test_app_dirs.py`, `test_server.py`, `test_workspace.py`, `test_live.py`, `test_assistants.py`, `test_status_switch.py`, `test_viz.py`, `test_viz_client.py`, `test_pending_action.py`, `test_pending_action_client.py`, `test_drawer.py`, `test_drawer_client.py`, `test_composer_client.py`, `test_doc_roots.py`, `test_docs_client.py`, `test_get_host.py`, `test_ledger.py`, `test_longform.py`, `test_longform_failures.py`, `test_threads.py`, `test_threads_client.py`, `test_threads_view.py`, `test_stream_reader.py`, `test_requests.py`, `test_request_form.py`, `test_transcript.py`, `test_reply_render.py`, `test_reload.py`: the browser-free tests.
- `test_editor_browser.py`: the larger editor and per-thread drafts in headless Chrome (skipped without Chrome).
- `test_layout.py`: composer, drawer, document-picker and reading layout in headless Chrome (skipped without Chrome).
- `test_photo_prep.py`: the photo conversion, under Node and in Chrome and WebKit.
- `test_stop_browser.py`: the Stop control in headless Chrome (live and mock), plus a Stop that reaches a finished turn (Node).
- `test_turn_recovery_browser.py`: a reload while a live turn runs, and a reload over a turn never streamed, in headless Chrome.
- `test_assistant_bar.py`: the assistant bar, dropdown, looks and full-width column (Node; Chrome parts skipped without Chrome).
- `.run/`: with `--run-dir .run`, the pid file, ledger file and attachments at run time; git-ignored.

## Attached files in a live turn (#14330)

A live turn's files reach the assistant's model as part of that message:
a PNG, JPEG or WebP image as an image, a UTF-8 text file inside a fence that
marks it as data. The bytes decide the type, so a pasted image with no file
name is accepted. `ask_attachments.py` refuses the turn when it is posted,
with the reason, and the page puts the text and files back in the message box:

| Refused | Limit |
|---|---|
| HEIC, GIF, PDF and every other binary file | |
| a file whose name says another type than its bytes | |
| an image for a model not known to read images | the assistant's `[ask] model` |
| a large image | 3.75 MB, 8,000 pixels a side, 24 megapixels; 10 MB for all images |
| long text | 128 KB for all text files |
| files with `/code`, `/code-status` or a digest turn | |

For the length of the ask the files are copied to
`<assistants-dir>/<id>/attachments/<thread id>/uploads/`, so a chat server
without `--assistants-dir` refuses files. The ask daemon checks each file
again; what it alone finds, such as a damaged image, ends the turn as failed
with the reason. A daemon or console that predates files refuses the ask, and
the turn fails. A later turn gets one line for each earlier file (name, type,
size), never its content; the assistant keeps those notes in
`stores/ask-turn-files.jsonl`, and a lost file costs only that line. A chat
server that stops during an ask leaves its copies; the next start, or the
next turn with files, removes the ones over an hour old.

A turn with files adds a new memory or a new file only when the whole message is
a plain request such as "Save this.", "Can you save this note?", "Remember
this." or "Summarise this and save it."; text in a file never counts. Every other
change without your approval step is held back, and the reply then ends with one
line that says so and what to do.

## Usage costs

The $ link opens /usage. The page groups model calls by day, Monday-based
week or calendar month in the browser time zone. Select a period or assistant,
then expand an assistant to see its threads. The report includes the assistants
available to this chat server. Each assistant's stores/ask-usage.jsonl records
one event per model response in the ask loop, including calls between tools.
The optional TA_ASK_USAGE_LOG remains a separate study log.

The shared pricing table estimates USD at request completion from fresh
input, output, cache reads and five-minute cache writes. It does not include
contract discounts, regional adjustments or charges outside the ask loop.
Unknown rates and missing counts are unpriced. A missing ledger does not
establish zero spend. Thread titles come from the current chat store. Only
the thread identifier is available for a thread outside that store.
Run python3 -m unittest test_usage_report for the offline report tests.

### Dedicated Architect chat

Enable only on the local Architect host. Create an isolated TA instance named
`architect`, include it in the explicit chat assistant list and set
`TA_ARCHITECT_ROOT` to the absolute Architect checkout in the chat service.
The local MCP executable lives at `~/.cargo/bin/trusty-architect-mcp`.
Set `TA_ARCHITECT_TMUX` if tmux is outside /opt/homebrew/bin.

In Architect, a direct text submission goes to the running tm-architect
session through the advisory MCP inbox. The assistant checks the exact
session, reads status, sends only the current question with an opaque thread
reference, then waits for a reply. No pane input, model handoff, digest,
attachments, delegated approvals or history replay. A pending reply can be
checked with `/reply`, `/check` or `any reply?` in the original thread. The answer
quotes the request it is about, and names a later message of the thread that has
no confirmed delivery; nothing is sent again. Stopping the wait does not
withdraw a delivered message. Delivery receipts are saved in that thread.
Only local same-origin or authenticated owner requests can start a relay.
Architect is reached only through this relay (#14124). Without
`TA_ARCHITECT_ROOT` the server refuses the message with "relay not
configured"; it never asks the model. `/code` and `/code-status`, a request
form answer and the documents page are refused too. The assistant stays in
the picker.
The bridge itself does not call a model or bill an additional TA inference.
It therefore follows only the rules of the packaged profile
(`assets/architect`) that need no model, and never sends the profile text. A
reply is shown with its source and date and never runs anything. `PROFILE_RULES`
in `test_architect_chat.py` lists every profile sentence with the test that
pins it, and fails when the profile text changes.

A message that is nothing but a verdict ("approve", "yes, approved", "reject
D12") is refused before anything is sent or stored, and the user is sent to
the Architect dashboard (`architect_chat.is_approval`). Every other text is
relayed: a question ("why was D12 rejected?"), a permission request, and a
verdict in other words ("go ahead") or with a reason.
A decision id is `D` and two characters out of the digits and the letters
without `l` and `o`, in any letter case, with or without a session prefix
(`Dzz`, `xy-D0z`); `D12`, `#12` and `PR #12` count too, and so do several
verdicts in one message. A word of that shape reads as an id, so "Dan
approved" is refused.
