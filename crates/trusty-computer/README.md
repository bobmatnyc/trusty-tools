# trusty-computer

`trusty-computer` is a broker and MCP server that lets local AI agents drive one granted macOS app through a bounded cua-driver daemon.

Set it up and configure it through the Architect: run the installer, then `tm architect`. The commands below are the manual route, kept for reference.

A broker that lets local AI agents drive one operator-granted macOS app
through a bounded [Cua Driver](https://github.com/trycua/cua) 0.23.2 daemon.
An agent reads the app's Accessibility (AX) tree with the menu bar removed and
acts on elements by token. The broker checks, audits and journals every call.
It returns pixels only through `computer_screenshot`: one image of the granted
window, when the grant names `screenshot_window`. The image carries no menu bar
and no AX tree. The broker refuses it while the window shows a password field
or when it cannot rule one out (see "MCP tools"). The read tools never attach
an image.
The clipboard is read only under the `clipboard_read` grant flag, capped at
100 KiB and with passwords, API keys, tokens and private keys replaced by
`[REDACTED]`.

macOS only. Two binaries:

- `trusty-computer` runs the broker and the operator verbs.
- `trusty-computer-mcp` is a stdio MCP server with 30 `computer_*` tools. It
  talks only to the broker.

## What it does: Option B

The trusty-computer spike recommended "Option B": a broker in front of the
driver, with the driver's bounded mode as its daemon-side limit. In detail:

- The broker starts its own Cua Driver daemon through LaunchServices, so the
  daemon inherits `CuaDriver.app`'s macOS grants. The daemon runs in bounded
  mode, with a capability manifest that names the exact pid and window of the
  current grant, on a private socket in the state directory.
- The broker is the only client of that socket. Agents connect to
  `agent.sock`, the operator to `operator.sock`. Both are 0600 in a 0700 state
  directory, and a peer with another uid is refused.
- Each call passes the pipeline: `request_id` journal replay, the policy for
  all 56 driver tools (the driver's own full-display screenshot, zoom, clipboard,
  window-frame, bring-to-front and kill tools are denied; the broker offers a
  bounded form of most of them as a broker tool behind its own grant flag;
  `invoke_menu` needs a grant that names it and takes only a path the
  window's last read listed: never the Apple or app menu, nor Quit, Close,
  Log Out, Shut Down, Restart, Force Quit, Move to Trash, Hide Others,
  Show All, Print, Export, Save As, Services, Open With, Recent Items, Share,
  System Settings or System Preferences; a menu call activates the
  target app, so granting `invoke_menu` lets the agent bring it to the front),
  the grant's scope, the one desktop lease, the element
  token gate, an audit line, the driver call, menu-bar removal, and a
  read-back that confirms a mutating call.
- The audit log is fail-closed JSONL (0600, fsynced). It records argument
  keys and text lengths, never values; an `invoke_menu` line also records
  the menu path and `activates_app: true`.

The broker is a guardrail, not a security boundary. See "Known gaps".

## Prerequisite: Cua Driver and its macOS grants

Install Cua Driver **0.23.2** at `/Applications/CuaDriver.app`. The broker
refuses any other version, and `install-service` checks it.

The macOS grants belong to `CuaDriver.app` (bundle `com.trycua.driver`), not
to trusty-computer. To grant them, quit any running CuaDriver, then run
`cua-driver permissions grant` in Terminal at the Mac. It launches
CuaDriver.app through LaunchServices and shows, in order:

1. The Accessibility prompt ("Cua Driver would like to control this
   computer"). Click Open System Settings and turn Cua Driver on.
2. The Screen & System Audio Recording prompt. Turn it on; macOS may ask to
   quit and reopen the app.
3. On macOS 26, a direct-capture consent dialog, then a capture probe.

If Cua Driver is missing from the Screen Recording list, click **+** and add
`/Applications/CuaDriver.app`. The grants survive a daemon restart, a full
quit and a relaunch.

## Install

```bash
cargo install trusty-computer --version 0.1.0 --locked
trusty-computer install-service
```

`install-service [--state DIR] [--sign-identity ID | --no-sign]`:

1. Refuses a build with the `test-seams` feature, a plist it did not write,
   and a loaded `com.trusty.computer` job whose plist is elsewhere.
2. Signs `trusty-computer` and its sibling `trusty-computer-mcp` with the
   Developer ID of team `4JH68XUHC5`, identifier `com.trusty.computer`,
   `--options runtime`, and verifies both. The identity is `--sign-identity`,
   else `TRUSTY_COMPUTER_SIGN_IDENTITY`, else the one Developer ID Application
   identity of that team in the login keychain. `--no-sign` skips signing
   with a warning.
3. Checks that the installed Cua Driver is 0.23.2.
4. Writes `~/Library/LaunchAgents/com.trusty.computer.plist` (0600) and
   bootstraps it in `gui/<uid>`. The job runs
   `trusty-computer broker --state <dir>` with `KeepAlive`; the default state
   is `~/.trusty/computer`.

If signing, verification or the version check fails, nothing is written.
`uninstall-service [--state DIR]` boots the job out and removes its plist.

Never `cp` the binaries: copy a signed binary and macOS kills the next exec.

Point an MCP client at `trusty-computer-mcp [--state DIR]`.

## Consent and grants

An agent cannot grant itself an app. The operator mints a grant at a terminal:

```bash
trusty-computer grant <bundle-id> --pid N --window N [--ttl 30m] [--idle-ttl 5m] \
    [--tools a,b] [--allow-sensitive]
```

A grant is scoped to one process: the bounded daemon's manifest names the
exact pid and window, never the bundle id. cua-driver 0.23.2 admits a
`bundle_id` entry by the claimed id alone, so any local build reusing the id
would pass. At mint the broker reads the pid's claimed bundle id from
LaunchServices (`lsappinfo`) and refuses a mismatch; it does not verify the
code signature. The operator's choice of pid is the only identity control.
A relaunched app has a new pid and needs a rescope.

1. The CLI opens `/dev/tty` before it contacts the broker. With no terminal
   it exits 3 and sends nothing, so an agent running the CLI in Bash fails
   here.
2. The broker shows the app, tools, TTL and a six-digit code in an
   `osascript` dialog, run as a separate helper process. The operator clicks
   confirm and types the code at the terminal. A denied, timed-out or failed
   dialog, a wrong code or an expired code refuses.
3. The CLI prints a one-use `tc-` grant code (120 random bits, valid 300 s).
   The agent redeems it with `computer_connect`. A session reaches only the
   grants it redeemed.
4. Five bad codes in 60 s lock out minting and redeeming.

An agent can also ask the person at the Mac directly (#13489). The MCP tool
`computer_request_access` (bundle id, pid, window id, optional `ttl` and
`tools`) makes the broker show a dialog naming the requesting session (the
broker's own session id, never a name the agent sends), the app, pid, window,
duration and tools. Deny is the default button. Allow mints the grant, binds
it to that session and takes the lease; no code is shown or relayed. Deny, a
timeout, a closed dialog and a failed helper answer `access_denied`,
`access_timeout`, `access_dismissed` and `access_failed`; nothing is minted.
The request can ask for no more than an operator grant with defaults: `ttl` at
most 1800 s, the default idle TTL and action cap, tools from the same list,
and no sensitive app (those still need the operator's `--allow-sensitive`).
Any other key is refused `bad_request`. Agent dialogs are limited to 3 per
session and 6 broker-wide per 10 minutes, and a denied, closed or unanswered
dialog starts a 60 s cooldown for every session. Closing a connection resets
no budget. A request over a limit is refused `rate_limited` and shows no
dialog.
Only one agent dialog is open at a time (`request_pending`). `abort`,
`revoke`, `lockout` and the action cap apply to these grants as to any other.

A grant covers the default tools only. Every other tool needs its name in
`--tools`. The broker tools are `screenshot_window`, `invoke_menu`, `coordinate_input` (click, drag and
scroll at a coordinate), `window_management` (focus, move, resize),
`clipboard_read`, `clipboard_write`, `clipboard_paste`, `app_quit`, `list_displays` and `zoom_window`. The driver tools are
`type_text`, `press_key`, `hotkey`, `set_value`, `launch_app`, `get_screen_size`,
`get_session`, `list_sessions`, `start_session`, `end_session` and
`check_permissions`. The broker refuses a
grant that names `click_at`, `drag_at`, `scroll_at`, `focus_window`, `move_window`,
`resize_window`, `read_clipboard`, `write_clipboard`, `paste_text` or `quit_app` directly.

Browsers, terminals, Finder, System Settings and password managers need
`--allow-sensitive`. Grants persist in `grants.json` (0600) until they expire
or are revoked. Default TTL 30 min, idle TTL 5 min.

Operator verbs: `grants`, `revoke <grant-id>`, `abort [grant-id]`,
`resume <grant-id>`, `status`, `lease`, and `lockout`.

`abort` is the stop signal (#12940). It ends one grant, or every live grant
when no id is given, through the revoke path. Every later call on an aborted
grant is refused `operator_abort` (not `grant_expired`) and reaches no driver
call. The abort is audited under op `abort` with the session and time, and it
holds even when the audit write fails. The reason is stored in `grants.json`,
so the code survives a broker restart. There is no un-abort: a new grant with
a new dialog code re-enables. No MCP tool reaches `abort`; it exists only on
`operator.sock`.

Handover (#13166): at a sign-in or a captcha the agent calls
`computer_handover` (optional `reason`, at most 200 characters) instead of
typing. The grant is paused: every call, read, replay and `computer_refresh`
on it is refused `grant_paused` with no driver call, and neither the grant's
idle TTL nor the lease's idle expiry runs. The absolute TTL still runs, so a
pause never extends a grant past it. The person acts; the operator runs
`trusty-computer resume <grant-id>`, which restarts the idle clocks. Resume
exists only on `operator.sock`, and `abort` ends a paused grant. The signal and
the resume are audited (op `handover` with the reason, op `resume`); a resume
whose audit line fails is not applied. The pause is stored in `grants.json`, so
it survives a broker restart. `computer_status` and `computer_grants` report
`paused`.

Action cap (#12941): each grant allows a maximum number of counted actions.
The default is 200, set by `DEFAULT_MAX_ACTIONS`; it is provisional, a
judgement of about one action per 9 s over the default TTL, not derived from
audit data. The operator sets another value at grant time with
`--max-actions N` (N of 0 is refused `bad_max_actions`). Counted tools are
every tool except the read-only ones (`list_apps`, `list_windows`,
`get_window_state`, `verify_state`, `get_screen_size`, `get_session`,
`list_sessions`, `check_permissions`, `screenshot_window`, `read_clipboard`,
`list_displays`, `zoom_window`),
which stay usable at the cap. A counted call past the cap is refused
`action_cap_reached`, audited, and reaches no driver call. A replay from the
journal does not count again. The count is written to `grants.json` before the
call runs; if that write fails the call is refused. `computer_status` and
`computer_grants` report `max_actions`, `actions_used` and `actions_remaining`.

`lockout` revokes every grant, drops every code and the lease,
stops the daemon and exits the broker.

## MCP tools

| Tool | What it does |
|---|---|
| `computer_connect` | Redeem a `tc-` code for a grant and ask for the desktop lease (held or queued); with no code, reconnect the grant `computer_request_access` returned. |
| `computer_request_access` | Ask the person at the Mac for one app window through a consent dialog; Allow grants this session and takes the lease. 3 per session and 6 broker-wide per 10 minutes; 60 s cooldown after a refused dialog. |
| `computer_status` | Lease state, queue position, grant TTL, driver version, telemetry state, and per grant the action cap and actions remaining. |
| `computer_release` | Give up the lease for the next grant. |
| `computer_disconnect` | End the session and drop its grant bindings. |
| `computer_grants` | This session's grants (app, tools, expiry, action cap and actions remaining), never other sessions' grants. |
| `computer_apps` | Running pids of the granted app. |
| `computer_windows` | Windows of the granted app. |
| `computer_read` | AX tree of a granted window, menu bar removed, element tokens included; with an `invoke_menu` grant, also the allowed menu paths. |
| `computer_verify` | Check 1 to 8 predicates on the granted window with the driver's `verify_state`; `satisfied`, `unsatisfied` or `unknown`, with a reason per predicate. Uncounted. See "computer_verify" below. |
| `computer_screenshot` | Image of the granted window only (PNG or JPEG, at most 8 MiB base64), when the grant names `screenshot_window`. Returns `window_id`, `pid`, `mime_type`, `width`, `height` and `image`, with no element, token or markdown. Refused when the AX tree is incomplete, a secure text field or a text field with a `value_description` shows, the capture is not proven to be the granted window, or the image is too large. A replay from the journal returns a note, not the image. |
| `computer_click` | Click an element by token in the background; `confirmed` by read-back. |
| `computer_double_click` | As click, double. |
| `computer_right_click` | As click, secondary button. |
| `computer_scroll` | Scroll an element by token, or at a window-local `x`, `y` when the grant names `coordinate_input` (broker tool `scroll_at`). `direction` is `up`, `down`, `left` or `right`; `by` is `line` (wheel notches) or `page`; `amount` 1 to 25. Anything else is refused `bad_scroll`. A coordinate scroll is refused unless the point lies inside the window's frame read just before and the granted window is on top at the point (the drag's gate and codes). An element scroll is refused with the same codes unless no window in front of the granted window overlaps its frame. Counted. |
| `computer_type` | Insert up to 2000 characters into an element by token. |
| `computer_set_value` | Set an AX value on an element by token. |
| `computer_key` | One key to the granted app; quit, close, hide and switch chords refused. |
| `computer_hotkey` | A chord to the granted app, same refusals. |
| `computer_launch` | Launch the granted bundle id in the background. |
| `computer_invoke_menu` | Invoke a menu item by its label path (2 to 16 labels, a menu and an item, each up to 200 characters), when the grant names `invoke_menu`. The path must be one `computer_read` listed; the Apple and app menus and the denied labels are never listed. Activates the target app. |
| `computer_click_at` | Left click at a window-local point (top-left origin), when the grant names `coordinate_input`. Refused unless the point lies inside the window's frame, read just before the click. |
| `computer_drag` | Left-button drag between two window-local points, when the grant names `coordinate_input`. Both points must lie inside the window's frame. Refused `drag_blocked_window_not_on_top` unless the granted window is on screen and nothing is in front of it on the drag path; activates the target app and restores the prior app. See "Known gaps" for notifications. |
| `computer_focus` | Bring the granted window to the front, when the grant names `window_management`. Refused unless the window is the granted one and the daemon lists it under the granted pid. Takes the foreground from the user's current app. |
| `computer_move_window` | Move the granted window's top-left corner to x, y in desktop points (-16384 to 16384), size kept; same grant flag and refusals as `computer_focus`. |
| `computer_resize_window` | Resize the granted window to width x height desktop points (1 to 16384), origin kept; same grant flag and refusals as `computer_focus`. |
| `computer_clipboard_read` | Plain text of the clipboard, when the grant names `clipboard_read`. Refused above 102400 bytes; passwords, API keys, tokens and private keys are replaced with `[REDACTED]`. Text only. |
| `computer_clipboard_write` | Replace the clipboard with plain text, when the grant names `clipboard_write`. Refused above 102400 bytes; never an image or a file. |
| `computer_clipboard_paste` | Paste plain or RTF text (`format`: `plain` or `rtf`) into the granted window, when the grant names `clipboard_paste`. RTF with a field, an OLE object, form-field data, a template or a drawing shape is refused `paste_rtf_active`. Before anything is written, the broker reads the clipboard's type list and refuses `paste_prior_not_text` unless every type is plain text or RTF (`public.utf8-plain-text`, `public.utf16-plain-text`, `public.utf16-external-plain-text`, `public.plain-text`, `public.rtf`, `NSStringPboardType`, `NSRTFPboardType`, `com.apple.traditional-mac-plain-text`); a file, an image, HTML, a browser's source URL or any `dyn.` type could not be restored whole. An empty clipboard, one over 102400 bytes or one that cannot be read is refused too. Before the clipboard is touched, the broker refuses `paste_window_not_front` unless the granted window is its app's front window, and reads the window. When the app is not frontmost, plain text goes through the driver's AX insert (`type_text`, background delivery) with no focus change and no clipboard use, and RTF is refused `paste_rtf_app_not_frontmost`. In the frontmost app the broker writes the text, re-checks the window (`paste_app_not_frontmost` when the app lost the front), sends `cmd+v` with `press_key`, waits 250 ms and writes the previous clipboard back, also when the write, the window check or the key fails. A paste is ok only when one element's value took the whole pasted text (for RTF, its document text); otherwise it answers `paste_unconfirmed`, or `paste_unverifiable` when a window read fails or carries no element list. A failed restore clears the clipboard and answers `clipboard_restore_failed` (`cleared` says whether the clear worked). Limits: the element with focus inside the granted window receives the text, and an app that reads the clipboard later than 250 ms after the key pastes the restored previous content. Counted. |
| `computer_quit` | Ask the granted app to quit gracefully, as its Quit menu item would, when the grant names `app_quit`. Refused unless `pid` and `bundle_id` are the granted ones. Never a signal. `status` is `accepted` or, after 10 s without an answer (typically a save prompt), `pending`; neither means the app exited. |
| `computer_zoom` | JPEG crop of the region `x1,y1`-`x2,y2` of the granted window (window-local, top-left origin, the coordinate space of `computer_screenshot`; the driver pads 20% per side and returns at most 500 wide), when the grant names `zoom_window`. The broker reads the window before the crop and again after it; each read must pass the `computer_screenshot` refusals (incomplete tree, password field, unproven capture), and the region must lie inside the first read's frame (`region_out_of_bounds`, no crop). Returns `window_id`, `pid`, `mime_type`, `region` and `image`; uncounted; a replay returns a note, not the image. The driver's own `zoom` stays denied. |
| `computer_displays` | Each display's id, main flag, origin and size in desktop points, backing size and scale factor, when the grant names `list_displays`. Read by the broker from CoreGraphics (the driver's `get_screen_size` reports the main display only); no argument, no image, uncounted. |
| `computer_permissions` | Accessibility and Screen Recording as the driver holds them, and Event Synthesizing as the broker holds it (`CGPreflightPostEventAccess`; macOS has no public preflight of another process). The broker posts no input, so its Event Synthesizing value does not gate or predict the driver's input; the reply says so in `notes.event_synthesizing`. Each is `granted`, `denied` or `unknown`, when the grant names `check_permissions`. The broker sends the driver `prompt: false` and `probe_direct_capture: false` whatever the agent asks; a prompt flag is refused `tcc_prompt`, any other key `bad_args`. Never shows a prompt; uncounted. |
| `computer_handover` | Hand the granted app to the person (a sign-in, a captcha) and pause the grant until the operator runs `trusty-computer resume`; see "Handover" above. Calls are refused `grant_paused` meanwhile. |
| `computer_wait` | Wait up to 5 s in the broker; keeps the lease. |
| `computer_refresh` | Re-list pids and rescope the daemon after a relaunch or a new window. |

### computer_verify

`computer_verify` calls the driver's `verify_state` for the granted window. It
takes `pid`, `window_id`, `expect`, and optionally `timeout_ms` and
`stable_samples`. `pid` and `window_id` must be the grant's.

`expect` holds 1 to 8 predicates, combined with AND. Each names exactly one of:

- `window`: `exists` (boolean) and/or `bounds` (`x`, `y`, `width`,
  `height`, optional `tolerance_px` 0 to 100, default 1).
- `element`: a `selector` with a required `role` and an optional
  `label_contains` (non-blank, at most 200 characters; `label_contains` is a
  case-insensitive substring of the element's label), plus optional `exists` (`true` only: the driver's
  element walk is not exhaustive, so absence cannot be proven),
  `value_equals` (exact match, at most 2000 characters), `enabled` and
  `selected` (booleans).

The driver samples the window every 100 ms until `stable_samples` (1 to 5,
default 2) consecutive samples are satisfied or `timeout_ms` (0 to 10000,
default 5000) runs out; `timeout_ms` 0 takes one sample and needs
`stable_samples` 1.

The broker checks every key, type and range itself before the driver is
called, because the driver runs a call its own schema forbids. Any other key,
`include_screenshot` and `session` included, an empty selector, a count out of
range or `exists: false` is refused `bad_args`.

The reply carries `status` (`satisfied`, `unsatisfied` or `unknown`),
`stable`, `samples`, `elapsed_ms` and, per predicate, `index`, `status` and
`unknown_reason` (`untrusted_source`, `multi_match`, `target_missing`,
`observation_unavailable`, `stability_unproven`, `invalid_predicate` or
`unsupported_predicate`). `unknown` is never success. The driver's
`observed_json` is dropped: it carries element labels and values the read
redaction would remove. A driver reply that is not a well-formed outcome for
the call's predicates is refused `verify_reply_malformed`, never passed as
satisfied. No image is returned. The call is read-only, uncounted by the
action cap, and audited with its argument keys only.

The driver matches a selector against every element of the app, the menu
bar included, although `computer_read` removes the menu bar. So a selector
must name a `role`, and a menu role (`AXMenuBar`, `AXMenuBarItem`, `AXMenu`,
`AXMenuItem`, compared as the driver compares roles: case, punctuation and an
`AX` prefix ignored) is refused `bad_args` unless the grant names
`invoke_menu`, which already lists the menu paths.

Two limits apply to a recipient check, such as "is the chat open on Alice":

- **Web content is never satisfied.** A match inside a web area, a document
  or embedded content returns `unknown` with `untrusted_source`. A chat app
  whose header is web content (a web or Electron client) cannot be verified
  this way; read the window with `computer_read`.
- **A bare `exists` proves presence, not position.** `label_contains: "Alice"`
  with `exists: true` is satisfied when the name appears anywhere in the
  window, a sidebar row included; it does not prove the name is the chat
  header. Narrow it with `value_equals`, `selected` or a specific `role`.
  Several matches with `value_equals`, `enabled` or `selected` set return
  `unknown` with `multi_match`.

Every action tool takes a `request_id`; the MCP server fills a uuid4 when it
is omitted. A repeated id is answered from the journal and not run again.

## Known gaps

- **An agent with Bash can still call its own `osascript` or
  `screencapture`.** Those run under the agent's own macOS grants, not the
  broker's. Only a sandbox profile for agent processes would narrow this.
- **A same-uid process can start its own unbounded cua-driver daemon.**
  `open -n -g -a CuaDriver` inherits CuaDriver.app's grants, and the driver
  checks only the peer uid. The operator accepted this gap.
- **AX returns no windows while the screen is locked.** Reads and actions
  fail until the operator unlocks the Mac.
- **A notification that stays on screen blocks drags.** A drag is posted as
  screen input, so the broker refuses it while any window covers the drag
  path. When the cover is a macOS notification, the broker re-checks for up to
  8 s and sends the drag once the banner clears. An alert-style notification
  stays until dismissed; the drag is then refused
  `drag_blocked_by_notification`, and an operator must dismiss the
  notification. The agent cannot: the notification belongs to another process.
- **Cua Driver telemetry is on by default.** The broker starts every daemon
  and every `cua-driver` client with `CUA_DRIVER_RS_TELEMETRY_ENABLED=false`,
  `CUA_TELEMETRY_ENABLED=false` and `CUA_DRIVER_RS_UPDATE_CHECK=false`. A
  daemon you start yourself does not get these; run
  `cua-driver telemetry disable` once to persist the setting in
  `~/.cua-driver/config.json`.
- **An agent cannot read text from the screen image.** When the accessibility
  tree misses visible text, the broker has no OCR or Apple Vision fallback.
  Read the accessibility tree with `computer_read`; `computer_screenshot` and
  `computer_zoom` return an image for a human to view. Not planned (owner
  decision, 2026-12-10).
- **An agent cannot select text or perform a secondary accessibility
  action.** `select_text` and `perform_secondary_action` are not in Cua Driver
  0.23.2. Use `computer_set_value` for text entry. Not planned (owner decision,
  2026-12-10).

## Development

Live checks run only through `scripts/sandbox_computer_daemon.sh`, which gives
the broker a temporary HOME, so it never reaches the live `~/.cua-driver`.
Tests drive fakes of `launchctl`, `codesign` and the driver. The build plan is
`docs/plans/trusty-computer-phase2.md`.

## License

MIT
