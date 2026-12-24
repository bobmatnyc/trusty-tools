# Changelog — trusty-browser

All notable changes to trusty-browser are documented in this file.

Format follows [Keep a Changelog](https://keepachangelog.com/en/1.0.0/).

Unreleased changes live as fragments in `changelog.d/`.

---

## [0.13.1] — 2026-12-18

### Fixed

- The Linux glibc 2.17 release builds link again: OS randomness now comes from `getrandom` instead of `getentropy`, which glibc has only from 2.25. An entropy error still fails closed and mints no token (#13675).
- The `trusty-browser-v0.13.0` tag is dead: it has no crates.io publish and no GitHub release. 0.13.1 supersedes it (#13675).

## [0.13.0] — 2026-12-17

### Added

- `page_capture_network` captures a leased tab's network requests and responses, child and cross-origin iframes included, to an owner-only JSONL file and returns only a summary (path, entries, bytes, truncated, redaction counts). Only JSON bodies (`application/json`, `*/*+json`) are kept; every other body is skipped as `not_json`. Secrets are stripped in the extension and again in the broker before the write: credential and secret-named headers, secret-named query values and path parameters, JWTs and opaque tokens anywhere, JSON values under secret names (compared without case or separators; short names only as whole segments; `key`, `code` and `access` only over a non-plain value), name/value pairs, `[name, value]` arrays and JSON inside strings. IDs, dates, numbers and slugs are kept, and a body with nothing masked is kept byte-for-byte. A body is masked whole, then dropped as `too_large` past `max_body_bytes` (up to 2 MiB) rather than cut; an entry over the 1 MiB native frame crosses in parts. A JSON body that does not parse is dropped as `unparsed`, a body read that never settles is marked truncated, a capture whose debugger attachment was replaced is an error, and any error leaves no file; bodies need a `url_filter` (#13580).

### Fixed

- An unexpected exception in a read op is now `BrowserDisconnected` with reason `worker_exception` and the op as `site`, never a bare `BrowserDisconnected`; in `page_capture_network` the site names the capture step (`netcapture.auto_attach`, `netcapture.teardown`, …). Chrome's error text is still never relayed. A capture now ends the tab's debugger turn even when a teardown command throws, so later commands on that tab no longer wait on a turn that never ends, and it puts back Chrome's own `chrome.debugger.detach` once no capture runs (#13580).
- An emulation reset answered `TabNotFound` now drops the closed tab's record instead of retrying it every second; other refused resets retry with a backoff capped at 60 s and log only their first failure (closes [#13605](https://github.com/bobmatnyc/trusty-tools/issues/13605))

## [0.12.0] — 2026-12-14

### Added

- `browser_close_orphans` closes the orphaned tabs of the caller's own profile in one call and reports `closed` and `skipped` tabs; a leased tab is never closed, and an orphan leaves the list only on a confirmed close ([#12977](https://github.com/bobmatnyc/trusty-tools/issues/12977))
- Extension: every tab the agent opens with `page_open_tab` joins one tab group per window, titled `trusty-browser` and coloured orange; the manifest (0.2.2) adds the `tabGroups` permission. A tab the user already had open is never moved, ungrouped or unpinned when the agent acts on it. A group the user removed is made again for the next tab the agent opens, a refused grouping is tried once more after 300 ms and never fails the page op, and a grouping call that hangs is dropped after 1.5 s so it never holds a later `page_open_tab` ([#12983](https://github.com/bobmatnyc/trusty-tools/issues/12983))
- Extension: while the agent works in a tab, the page shows the orange border and a banner saying an agent is working there, in a closed shadow root that takes no pointer events. It comes back after the tab navigates, leaves at grant end, after 60 s without an op, or when the native link closes, and `page_screenshot` hides it for the capture; a hide that is refused or not answered within 1.5 s never fails the capture. Pages the extension cannot draw on are skipped ([#12983](https://github.com/bobmatnyc/trusty-tools/issues/12983))
- Extension: each agent click (`page_click`, `page_click_at`, the script-click fallback) and each type-into (`page_type_at`, `page_type`) shows a pointer and a ring at its point for one second. They take no pointer events, so the input still lands on the page, and `page_screenshot` hides them with the banner ([#12983](https://github.com/bobmatnyc/trusty-tools/issues/12983))
- Broker: an active, paired extension port can send `owner_panel_send{thread, text}`, which appends one `owner-panel` row to the Architect inbox (`pm-messages.jsonl`) as one ASCII-escaped line, with a task id `pn-T<xx>@MMDD` per profile and thread (slots unique per day, and an issued id is never issued again) and a row id, and answers `{ok, task_id, row_id}`. The row's `owner` flag is true only when the paired email is the one address in the local owner list. The inbox and the owner list come only from `<state>/panel.json` (owner-only file); without it the op answers `PanelNotConfigured` and writes nothing ([#13300](https://github.com/bobmatnyc/trusty-tools/issues/13300))
- Broker: `operator.sock` answers `attest_panel_row{row_id, sha256}` with `{ok:true, owner, thread, task_id}` as recorded at write time, only for a row this broker wrote with exactly those bytes, else `NotFound` ([#13300](https://github.com/bobmatnyc/trusty-tools/issues/13300))
- Broker: replies the Architect appends to `panel-replies.jsonl` are pushed to the port of their thread's profile as `panel_reply` frames until the extension acknowledges them with `panel_reply_ack{reply_id}`, so a reply survives a lost port or a broker restart; a reply file replaced by rename is read from its start. `panel_status` reports whether the panel is configured and whether the Architect is live, from `<inbox>/panel-heartbeat` first, then the Architect's status line ([#13300](https://github.com/bobmatnyc/trusty-tools/issues/13300))
- Extension: the popup's Open Architect button opens the Architect side panel in the current tab and puts that tab in a tab group titled "Architect", reusing the group when it exists. The side panel is off by default and enabled only for the tab it was opened in; the manifest adds the `sidePanel` permission ([#13300](https://github.com/bobmatnyc/trusty-tools/issues/13300))
- Extension: the side panel has threads, messages and a composer. Each message shows its state (sending, sent with its task id, answered, or failed with the broker's error code), and replies appear under their own thread, once per `reply_id`. The panel shows one of five connection states (not connected, not configured, Architect not running, Architect status unknown, online) from `panel_status`, polled only while the panel is open, and sends only when connected and configured ([#13300](https://github.com/bobmatnyc/trusty-tools/issues/13300))
- Extension: the worker carries the panel's requests over the paired native port and stores each `panel_reply` push in the extension's local storage before it acknowledges it, so a reply that arrives with no panel open is kept. A broker response to a panel request is no longer echoed back, and a push no longer closes the port ([#13300](https://github.com/bobmatnyc/trusty-tools/issues/13300))
- Extension: the manifest is bumped to 0.2.3 for the new `sidePanel` permission, so Chrome offers it to an installed copy ([#13300](https://github.com/bobmatnyc/trusty-tools/issues/13300))
- Broker: `owner_emails` in `<state>/panel.json` accepts one or more addresses, and a paired profile is the owner when its email matches any of them. An empty list, a non-array value, or any entry that is not a well-formed address string still makes nobody the owner; a repeated address is accepted ([#13300](https://github.com/bobmatnyc/trusty-tools/issues/13300))
- `page_timing` reports a leased page's navigation, paint, largest contentful paint, interaction and layout-shift timings as one read-only `agent.sock` op and MCP tool; settings are data only, focus emulation for a hidden tab is opt-in (`focus_emulation`, default off) and is restored on every exit path, a background-loaded tab reports `background_load` with no largest contentful paint, and the result carries origin plus path and element tag names only ([#13486](https://github.com/bobmatnyc/trusty-tools/issues/13486))

### Fixed

- An `InvalidUrl` refusal from `browser_open_tab` or `page_navigate` now names the policy that refused the URL (`policy: "https_or_loopback_http"`) and how to allow the origin (`next`: serve it over https, or over http on 127.0.0.1 or localhost); the error code stays `InvalidUrl` ([#12639](https://github.com/bobmatnyc/trusty-tools/issues/12639))
- A command on a tab whose page is busy no longer drops the browser link for every session. When the worker did not answer within 8 s, the broker closed the whole worker connection: every session's leases ended, the next `page_read` answered `BrowserDisconnected` and later calls `StaleLease`, and `browser_close_tab` could no longer close a tab the agent had opened. The broker now keeps the connection, drops the late reply (and any reply no command waits for) instead of ending the link, and answers that call with `reason:"reply_timeout"`. A read or a click that timed out keeps its lease; another action that timed out answers `OutcomeUnknown` and drops it. A worker that misses 3 replies in a row, with no reply between them, is disconnected so a wedged browser does not stay connected forever. A click stopped at its 5 s bound (`reason:"timed_out"`) and a reply timeout now both name a `cause` and a `next` step ([#12660](https://github.com/bobmatnyc/trusty-tools/issues/12660)).
- Broker: a session still closes a tab it opened after the extension's worker restarts (Chrome stopping and waking an idle MV3 worker). The broker now links an opened tab to the browser incarnation, which a worker restart keeps and a browser restart replaces, instead of the worker connection, so `browser_close_tab` no longer refuses the agent's own tab ([#13361](https://github.com/bobmatnyc/trusty-tools/issues/13361))

## [0.11.1] — 2026-12-08

### Added

- The extension popup shows the build the Chrome profile has loaded (the manifest `version_name`, or `version` when there is none). While connected it also says whether that build is the one the Trusty Browser service expects, naming both builds when they differ; an unknown expected build makes no claim. The worker returns the stamp from its latest handshake in the popup's `status` reply ([#12982](https://github.com/bobmatnyc/trusty-tools/issues/12982))

### Fixed

- A click that answers `OutcomeUnknown` with a `reason` (for example `timed_out` at `act.bound`) no longer ends its lease, so the next `page_read` or action on that lease can check what the click did instead of answering `StaleLease`. The extension sends such an answer only after it has stopped the action. An `OutcomeUnknown` with no `reason` (a reply that never came) still ends the lease. The click timeout itself is not fixed here ([#12660](https://github.com/bobmatnyc/trusty-tools/issues/12660)).
- After an extension reload, a session that was attached reconnects with `browser_connect` instead of answering `AlreadyConnected` and then `BrowserDisconnected` on every call. The reload brings a new browser incarnation, which ends the grant. A call on the ended grant now answers `GrantEnded` with reason `browser_gone`, and `browser_connect` attaches again once the broker no longer lists the held grant. A session whose grant is still live is still refused with `AlreadyConnected` ([#12761](https://github.com/bobmatnyc/trusty-tools/issues/12761)).

## [0.11.0] — 2026-12-07

### Breaking

- trusty-browser 0.10.1 ships a public-API break under the internal numbering
  policy (docs/reference/semver-gate.md); recorded in `scripts/semver-accepted-breaks/trusty-browser-0.10.1.txt` (Refs #8699).

### Added

- `page_click` and `page_click_at` fall back to a page-script click (the page sees `isTrusted` false) when Chrome refuses the trusted click's debugger attach with `DebuggerBusy` holder `extension-frame` or `unknown`, as on pages where a password manager shows its own frame. The trusted click always runs first; holder `trusty-browser` and an attach Chrome never answered stay refusals. A click reply names its `path` (`trusted` or `script`; a script click adds the refused attach's `holder`), and the `operation` audit line records both. A script click that cannot reach its point answers the original refusal with `fallback` naming why; one sent but not confirmed answers `OutcomeUnknown` at stage `script`. A scoped exception to #11294 ([#12446](https://github.com/bobmatnyc/trusty-tools/issues/12446))
- `browser_tabs` marks a tab with `"orphaned": true` when a session that has ended opened it and left it open. No tab is closed at session end, and a user tab a session only selected is never marked. Every other entry is unchanged. The broker keeps this list in memory, so a broker restart loses it; Chrome tab ids do not survive a browser restart either ([#12716](https://github.com/bobmatnyc/trusty-tools/issues/12716)).

### Fixed

- Chrome enrolment no longer fails with `host_parent_not_chrome` after Chrome updates itself while running. The broker now accepts the parent Chrome's `code_sign_clone` executable path (`/private/var/folders/<a>/<b>/X/com.google.Chrome.code_sign_clone/code_sign_clone.<id>/Google Chrome.app.bundle/Contents/MacOS/Google Chrome`) as well as `/Applications/Google Chrome.app`; the live Chrome code-signature check on the parent still decides identity ([#12436](https://github.com/bobmatnyc/trusty-tools/issues/12436)).
- A `host_parent_not_chrome` refusal in the extension popup now names the cause and the remedy (relaunch Chrome), followed by the reason code ([#12436](https://github.com/bobmatnyc/trusty-tools/issues/12436)).
- When Chrome has an update waiting on disk, Connect is still refused, and the extension popup now says what to do: "Chrome has an update waiting. Relaunch Chrome, then Connect (host_chrome_update_pending)". Before, the popup showed only `host_codesign`. Every other code-signature failure keeps `host_codesign` ([#12436](https://github.com/bobmatnyc/trusty-tools/issues/12436)).
- A Chrome profile upgraded from a build with per-site access no longer keeps it: at every start the extension removes each host permission its manifest does not declare (for example `https://intranet.example/*`), unregisters leftover `site-*` scripts and deletes the dead workflow `pending` record. The optional `https://*/*` that Connect requests stays. A step that fails is logged to the extension console and never stops the extension from starting ([#12437](https://github.com/bobmatnyc/trusty-tools/issues/12437)).
- A click whose `chrome.debugger.attach` Chrome never answers is refused `DebuggerBusy` (holder `unknown`, with the cause and a next step) after 2 s, instead of waiting out the broker's 8 s and answering `OutcomeUnknown`. The tab's turn is released, so later clicks no longer read holder `trusty-browser` until the worker restarts, and an attachment that lands after the refusal is detached. The `extension-frame` next step now names the extension's popup as well as its in-page menu, and the `operation` audit line of a refused click records the holder (`trusty-browser`, `extension-frame` or `unknown`). A click's refusal or `OutcomeUnknown` names the `stage` it reached (`attach` through `input_check` before any input, `dispatch` and later after), in the reply and in the audit line. A late attachment that lands while a newer, refused claim holds the tab's turn is detached once that turn ends ([#12438](https://github.com/bobmatnyc/trusty-tools/issues/12438))
- `page_read` of a background tab returns a streamed page's rendered content, not its loading fallback: a hidden tab draws no frames, so a Suspense swap waiting on one never ran. The read now forces one frame with a discarded CDP capture first, without activating the tab. When it cannot, it still reads and the reply names why in `unpainted` (`debugger_busy`, `timed_out` or `capture_failed`) (Refs #12440).
- One Connect click now reaches loopback http pages as well as https ones: the extension declares `http://127.0.0.1/*` and `http://localhost/*` beside `https://*/*`, the popup requests all three in the Connect click, and page ops on `http://127.0.0.1:<port>` and `http://localhost:<port>` no longer refuse `PermissionNeeded`. `page_navigate` and `browser_open_tab` now accept `http://localhost` on any port, as they accept `http://127.0.0.1`. Other http hosts, `localhost.<domain>`, `<name>.localhost` and URLs with credentials stay refused. A profile that connected before this release gets the loopback reach at its next Connect click. Disconnect and the end of the profile's last grant remove all three patterns ([#12619](https://github.com/bobmatnyc/trusty-tools/issues/12619)).
- An installed extension now gets the loopback http hosts. The previous release added `http://127.0.0.1/*` and `http://localhost/*` to the manifest but kept its version at 0.2.0, so Chrome treated an installed 0.2.0 as current, never offered the new hosts, and every loopback page answered `access:false`. The manifest is now 0.2.1, and a test fails when the manifest's permissions change while its version does not. A `PermissionNeeded` refusal, and an `access:false` reply from `browser_open_tab`, `browser_select`, or a `page_navigate`, `page_back`, `page_forward` or `page_reload` that settled, now carry `next` with the remedy: reload the Trusty Browser extension in chrome://extensions, then click Connect in its popup. The broker adds it when an older extension sends `PermissionNeeded` without it ([#12639](https://github.com/bobmatnyc/trusty-tools/issues/12639)).
- A connected profile keeps its access across a release install. When the broker reports new extension assets, the extension reloads itself. That reload clears Chrome's session storage, and the extension's grant table went with it. The broker still held the grant, so the next page op answered `UnknownGrant`. The broker then ended the grant, the extension removed its host reach from every tab, and each tab an agent opened afterwards had `access:false` until the owner clicked Connect again. The reload now hands the grant table over with the browser incarnation (#11363), so existing and new tabs keep their access with no click. A handoff older than 60 seconds, as after a browser restart, restores nothing ([#12639](https://github.com/bobmatnyc/trusty-tools/issues/12639)).
- `page_click`, `page_click_at` and `page_type_at` now land in a tab the agent opened with `browser_open_tab`, instead of timing out with `OutcomeUnknown` at stage `dispatch`. Such a tab is a background tab and draws no frames, and Chrome confirms each trusted mouse event only at a frame. While a click in a hidden tab holds the debugger, the extension turns on focus emulation, so the page draws. The tab is not activated and its window keeps its focus. A visible tab is clicked as before ([#12660](https://github.com/bobmatnyc/trusty-tools/issues/12660)).
- `browser_close_tab` closes a tab the session opened even after the tab's 60-second lease expired. It used to answer `TabNotLeased`, and the tab stayed open with no way to close it. A tab this session did not open, or one another session now leases, is still refused `TabNotLeased` ([#12716](https://github.com/bobmatnyc/trusty-tools/issues/12716)).
- `page_find` with `role` or `name` now returns a shown container (an open `<dialog>`, `role=dialog` or `role=alertdialog`, and the other kinds a match's `in` names: list, row, form, navigation, main), with its ref. A focusable or clickable container, such as `<dialog open tabindex="0">` or `<tr onclick>`, is matched the same way and keeps its `hint`. Its role is its role attribute, else its kind, and `role` matches either; its name is its aria-label or aria-labelledby, else its first heading, legend or caption. A row's own text is not its name, so `name` does not return every row that contains the text; `text` still matches it. A closed or hidden dialog is not returned. Before, a dialog appeared only as a match's `in`, so `page_find role=dialog` answered no matches. `page_read` and a find with neither `role` nor `name` are unchanged ([#12776](https://github.com/bobmatnyc/trusty-tools/issues/12776)).
- An upgraded broker now reaches Chrome without a manual `trusty-browser extension-path` run. `serve` publishes the embedded extension into the state directory before its sockets bind, so the worker's handshake reports the new asset stamp and the extension reloads itself. Before, only `extension-path` and `install-service` published, so a restarted daemon kept serving the old copy and its old stamp. If the publish fails, `serve` still starts, prints a warning naming the cause and both stamps, and the handshake keeps reporting the stamp on disk ([#12851](https://github.com/bobmatnyc/trusty-tools/issues/12851)).

### Changed

- A connected Chrome profile now types into password, new-password and one-time-code fields on any site with no extra click: `page_type`, `page_type_at` and `page_press` no longer refuse a secret field. The per-site typing grant is removed: the popup's "Allow on this site" button and grant list, the `typing_grant`, `typing_grants`, `revoke_typing_grant` and `revoke_typing_grants` verbs on every socket, the broker's in-memory grant state, the `secret_origins` command key and the `typing_grant` and `typing_revoke` audit lines. A typing command that carries `secret_origins` now answers `InvalidRequest` ([#12437](https://github.com/bobmatnyc/trusty-tools/issues/12437)).
- `NotTypable` now answers only when the focus is somewhere no key can reach: a frame owner whose document is unreadable, or, for `page_type_at`, a focus that does not hold the click point. Its refusal carries `tab` and no longer carries `origin` ([#12437](https://github.com/bobmatnyc/trusty-tools/issues/12437)).
- `page_read` and `page_find` still never report the value of a secret field, and a `TextDropped` reply that touched a secret field still carries an empty `entered` ([#12437](https://github.com/bobmatnyc/trusty-tools/issues/12437)).
- The extension popup is compact. A one-row header shows the title and a Connected or Not connected badge, with the account email under it; the large mascot is gone. One button shows at a time: Connect, or Disconnect. A successful Connect or Disconnect no longer repeats the state as a second line, so the status line carries only errors and the Retry path. The "Forget this profile" link is removed; `trusty-browser unpair <profile>` still removes a pairing ([#12838](https://github.com/bobmatnyc/trusty-tools/issues/12838)).

## [0.10.1] — 2026-11-30

### Added

- `page_read` and `page_find` list elements with an `onclick` attribute, a `tabindex` of 0 or more, or a `cursor:pointer` they set themselves, marked `hint: "clickable"`. Entries report `hidden` (`aria-hidden`, `inert`, `opacity` or `clipped`) and `covered: true` when `elementFromPoint` at the element's centre answers another element (#11359)

### Fixed

- A standing grant no longer ends with `browser_gone` when Chrome stops the idle MV3 extension worker while the browser stays open. The 45 s reconnect grace is gone: a grant whose worker left waits with no deadline, ops answer `BrowserDisconnected` meanwhile, and the grant ends only on revoke, unenroll, or a worker hello from a new browser incarnation (a browser restart). Grants restored after a broker restart follow the same rule. The extension worker no longer empties its grant table and drops the `https://*/*` permission after 105 s without a broker answer; the broker's next acknowledgement is the only prune (#11570)
- A Keychain read that raises a prompt nobody answers no longer hangs the broker sockets: the read fails with a named `KeychainTimeout` error after 10 s, a second read while it is still blocked fails at once with `KeychainBusy`, and the socket answers its usual error (#12110)
- `page_click` and the other trusted-input actions, `page_screenshot` and `page_emulate` no longer answer a bare `DebuggerBusy` when Chrome refuses the debugger attach. A leftover attachment of Trusty Browser's own is detached and the attach retried once, and two commands on one tab take turns (a later one waits up to 2 s) instead of the second being refused. Any refusal that remains names its `holder` (`trusty-browser`, `extension-frame` for a page that carries another extension's frame, such as a password manager's menu on a sign-in page, or `unknown`), Chrome's `cause` with any URL removed, and a `next` step (#12244)
- `page_click` on an element in a cross-origin child frame waits, up to 1 s, for the child to draw two frames of its own and reads the owner's position again before the first input event, so a cold start no longer sends the click before the browser can route it to the child. A child that draws nothing in that time is refused `Obscured` with no input sent (#12255)
- Every `OutcomeUnknown` from the extension names a `reason` and the `site` that raised it, plus the `frame` for a frame action, and the broker relays them. A click the child frame did not see adds `landed` (`owner`, `top`, `none` or `unknown`), so a click the top page received instead is reported (#12255)

### Security

- Typing into password, new-password and one-time-code fields (`page_type`, `page_type_at` and character `page_press`) now answers `NotTypable` with `tab` and `origin` unless the owner allowed typing for that exact site from the extension popup. Grants live in broker memory and end with Disconnect or a browser restart; no agent, operator or MCP request can create one (#12246).
- `page_read` and `page_find` no longer report the value of a field whose `autocomplete` is `current-password`, `new-password` or `one-time-code`, in any frame, and no element name, `text` match or `include_text` text carries the content of such a field (#12246).
- `page_type_at` classifies the field its click focused in the top document and in same-origin child frames as the last step before any text is sent, and answers `NotTypable` with a null `origin` when the focused element does not hold the click point. A click on a `label` that focuses its control, and a click under a `delegatesFocus` shadow host whose tree holds the focus, type as before; a wrapper that moves focus with a script `focus()` call refuses. Focus on a cross-origin child frame, an `embed`, an `object` holding another origin, or a `fencedframe` answers `NotTypable` with a null `origin` for `page_type_at` and for `page_press` with a null `ref`; an `embed` refuses whatever its origin. In `page_type_at` any exception refuses the same way. Null-ref `page_press` with focus in a cross-origin child changed from `NotEditable` to `NotTypable` for every key, Enter included. Typing into cross-origin child frames through focus is left to #12311 (#12246).
- `page_type` and `page_press` through a frame-scoped ref classify the field in the child frame's own document: a secret field there answers `NotTypable` naming the child's origin unless the owner granted that exact origin; a grant for the top site does not cover it (#12246).

## [0.10.0] — 2026-11-28

### Added

- `browser_open_tab` opens a background tab at an allowed URL and returns it already leased to the session; `browser_close_tab` closes only a tab the session opened, answering `TabNotOpened` for a user tab leased with `browser_select` and `TabNotLeased` for a tab the session does not lease (#11208)
- `page_screenshot` returns the viewport as a PNG image block with a `capture_id`, the image size, the captured region and the viewport metrics (CSS size, devicePixelRatio, zoom, scroll), captured with CDP `Page.captureScreenshot` over the existing `debugger` permission; a capture over the size budget answers `CaptureTooLarge` and is never downscaled (#11211)
- `page_click_at` and `page_type_at` take image pixels of a capture, map them to CSS pixels and dispatch trusted CDP input; they answer `StaleCapture` for a capture older than 5 s or a changed viewport, and `OutOfViewport` for a point outside it (#11211)
- A screenshot whose image aspect ratio differs from its region by more than 2% (the viewport resized mid-capture) answers `StaleCapture`; an `open_tab` or `close_tab` with an unknown outcome is journaled, so a retry with the same `request_id` never opens a second tab, and a tab the extension created but could not finish is closed (#11211)

## [0.9.0] — 2026-11-27

### Fixed

- `trusty-browser --version` and `trusty-browser-mcp --version` now print the crate version and exit 0; both were refused as an unexpected argument (#11802).
- `install-host`, `install-service` and `launchd-plist` never record a cargo build-directory binary: they register the `cargo install` binary instead, or refuse with the rejected path and the install command ([#11927](https://github.com/bobmatnyc/trusty-tools/issues/11927))
- The native-host launchers answer a missing binary with an error naming its path and the repair step, so the popup's Retry shows it instead of "Native host has exited" ([#11927](https://github.com/bobmatnyc/trusty-tools/issues/11927))
- `install-service` and `uninstall-service` take over a launcher or plist whose binary is gone (not found; an unreadable binary still counts as present), and the launcher form 0.8.2 wrote, instead of refusing them as unrelated ([#11927](https://github.com/bobmatnyc/trusty-tools/issues/11927))
- `uninstall-service` run from a build binary also matches the registration of the installed binary it would substitute, and its own ([#11927](https://github.com/bobmatnyc/trusty-tools/issues/11927))
- A binary in any cargo profile directory (such as `target/ci-smoke/`) counts as a build path; a `debug` or `release` segment deeper under a `target` directory no longer does ([#11927](https://github.com/bobmatnyc/trusty-tools/issues/11927))

## [0.8.2] — 2026-11-27

### Breaking

- trusty-browser 0.8.1 ships a public-API break under the internal numbering
  policy (docs/reference/semver-gate.md); recorded in `scripts/semver-accepted-breaks/trusty-browser-0.8.1.txt` (Refs #8699).

### Added

- `page_click`, `page_hover`, `page_type`, `page_press`, `page_select` and `page_scroll` act inside cross-origin child frames, addressed by the frame-scoped refs (`<frame>:<epoch>.<n>`) that `page_read` and `page_find` return. Tool names and inputs are unchanged. The action runs only in the child document the read recorded, under the lease's current top document, and only while the extension holds host permission for the child's own origin; otherwise it answers `DocumentChanged`, `StaleElement` or `PermissionNeeded` (with the child's `origin`) and never falls back to the top frame. A click stays trusted CDP input: the child's point maps through its owner iframe's transformed content quad from the top debugger session (no page-visible message places it) once that quad holds still across drawn frames, so a scroll the action itself causes cannot misdirect the press, an ambiguous, covered or perspective-transformed owner answers `Obscured`, and a click the child did not see arrive answers `OutcomeUnknown`. A `page_press` with no `ref` while focus is inside a cross-origin child answers `NotEditable`. The reply, and every refusal raised after the child resolved, adds `frame` (`id`, `origin`), and the `operation` audit line lists the child's host in `frames` for a success and a refusal alike ([#11808](https://github.com/bobmatnyc/trusty-tools/issues/11808)).

### Fixed

- `page_find` with only `role`, only `name`, or both no longer answers `InvalidRequest`; the broker refused the null `text` the MCP server sends for an unused term. A refused `page_find` now names the argument in `field` (Refs #11860).

## [0.8.1] — 2026-11-24

### Added

- `page_emulate` disables JavaScript, forces `prefers-color-scheme` light or dark, and sets the viewport size of a leased tab; a call with the defaults resets it. The emulation resets when the lease ends: release, expiry, session close, grant end, a dropped native port or a worker restart, and before a new lease's first probe; a reset the worker refuses is retried, and until it lands `select` refuses the tab with the retryable `EmulationResetPending` (#11371).

### Fixed

- `page_read` with `include_text` keeps up to half of `max_chars` for the page text, so a link-heavy page no longer returns empty text, and granted cross-origin child frames now contribute their text under a `[frame <id>]` marker (#11284).
- `trusty-browser install-service` restarts an already-loaded broker (`launchctl kickstart -k`), so an upgrade serves the new binary and extension asset stamp. A failed restart exits non-zero with the launchctl error.
- Grants survive a broker restart. The broker keeps `grants.json` in its state directory (0600, atomic write; grant id, scope, profile id and browser incarnation only, never a key or ticket) and restores it at start, still subject to the 45 s reconnect grace and the incarnation rule. A symlink, a non-owner-only mode, bad JSON or a malformed entry rejects the whole file and restores nothing. Every grant end rewrites the file, and a failed rewrite deletes it. When the rewrite and the delete both fail, the stale file may still name a revoked grant, so the broker refuses every new grant connect (`GrantStoreStale`) until a later persist succeeds; it retries at each grant end and at each connect attempt. Known gap: a broker restart while that stale file is still on disk can restore a revoked grant within the reconnect grace; a follow-up closes it.
- A stale extension worker recovers when its pairing handshake fails. The broker's refusal frame on `service.sock` now carries the published asset stamp, so the worker reloads on a mismatch. A handshake timeout, or a disconnect before the acknowledgement, shows "Pairing timed out" or "Pairing failed" in the popup status instead of failing silently.
- A broker restart no longer restores a grant that has a `grant_end` row in the audit log, so a stale grant store left by a failed rewrite and delete cannot bring back a revoked grant. An audit log that cannot be read restores no grants.

### Changed

- `peer`, `private`, `codesign`, `launchd`, `install_host` and `audit` now use the shared `trusty-daemon-common` crate for the peer uid read, owner-only file checks, signing, the plist writer, owned-file writes and audit rotation; public items keep their paths and signatures, and `write_owned` now fsyncs before linking (#11692).

## [0.8.0] — 2026-11-19

### Added

- `page_read` and `page_find` read cross-origin child iframes, read-only, when the extension holds host permission for the child's own origin and the tab is in the grant's scope. Results add a `frames` table and `denied_frames` (with a reason code), every entry names its `frame`, child refs are frame-scoped (`<frame>:<epoch>.<n>`) and answer `StaleElement` once the frame navigated, and the audit line lists the child hosts read ([#11301](https://github.com/bobmatnyc/trusty-tools/issues/11301))

## [0.7.0] — 2026-11-18

### Added

- `install-service` and `install-host` sign the installed `trusty-browser` binary in place with the team-4JH68XUHC5 Developer ID and identifier `com.trusty.browser` when it does not already satisfy that requirement, verify it, and write no plist or manifest if signing or verification fails
- `--sign-identity` and `TRUSTY_BROWSER_SIGN_IDENTITY` choose the identity; otherwise the one valid team-4JH68XUHC5 Developer ID Application identity is used, and none or several is a refusal
- `--no-sign` registers the binary unsigned, with a warning that every upgrade brings back the Keychain prompt
- Both install verbs also sign and verify the `trusty-browser-mcp` beside the installed `trusty-browser`, with the same identity and identifier, and register nothing if it fails; a missing `trusty-browser-mcp` is an error unless `--no-sign` is given
- An end-to-end smoke test drives the real `trusty-browser` and `trusty-browser-mcp` binaries in temp directories through serve, native-host pairing, connect, `tools/list`, one page op over a fake worker and a clean shutdown; a `test-seams` build of `serve` reads `TRUSTY_BROWSER_TEST_SEAMS=1` to use an in-memory key store and an open enrollment check, and a release build has no such switch
- New `trusty-browser` crate skeleton (0.7.0) with parity fixtures captured from the Python 0.7.0 broker and MCP server, and a test target that parses every fixture
- Library layer of the `trusty-browser` port: Python-exact JSON (`pyjson`), the length-framed codec, refusal types, the pairing HMAC proof, the `audit.jsonl` writer with 5 MiB rotation, the `registry.sqlite3` schema and pairing rows, and the AES-GCM vault with a pluggable Keychain store; parity tests compare each against the Python 0.7.0 fixtures byte for byte
- Broker of the `trusty-browser` port: the four Unix sockets with Python's paths, 0600 modes and `service.lock`, same-user peer authentication (`LOCAL_PEERCRED`/`SO_PEERCRED`) and the Darwin enrollment checks (libproc, `KERN_PROCARGS2`, live `codesign`), the pairing handshake, pair/unpair/connect/grants/revoke and operator ops, standing grants with the 45 s reconnect grace, and the `native-host` subcommand; replies, audit lines and registry rows replay byte-identically against the Python 0.7.0 capture
- Email case folding now matches Python `str.casefold` on every code point (full Unicode table generated from Python 3.12)
- Page ops of the `trusty-browser` port: tab leases with the 60 s TTL, the per-session request journal, and every agent op (`tabs`, `select`, each `page_*` op, `release`, `switch`) with Python's validation, result shapes, worker-refusal fate, `request_id` refusals, `TabClaimed` and `StaleLease`; the `lease_show`/`lease_clear` indicator command; a mutating op whose grant ends mid-flight answers a journaled `OutcomeUnknown`; replies and audit lines replay byte-identically against a new Python 0.7.0 page-op capture, including the asset stamp in the hello acknowledgement
- MCP server of the `trusty-browser` port: a `trusty-browser-mcp` binary serving stdio MCP in connect mode and workflow mode on the shared `trusty-mcp` envelope types, with static `tools/list` schemas, FastMCP's argument pre-parse and pydantic's lax coercion and error text, the `agent.sock` client with Python's frames and refusals (`NotConnected`, `AlreadyConnected`, `ServiceUnavailable`, `GrantEnded`), and the `--upload-root` checks with Python's MIME guesses; `initialize`, `tools/list`, every tool call and every frame replay byte-identically against a new Python 0.7.0 MCP capture
- Phase 4 of the `trusty-browser` port: the Chrome extension is embedded byte for byte (extension id `jabfhcolknbbdajilgpficniedhcfahc`) and `extension-path` publishes it into `state/extension` with Python's `version_name` stamp, file modes, stale-file pruning and `assets/<hash>` symlink migration; the published tree is byte-identical to Python 0.7.0's
- `install-host` writes Python's two Chrome native-messaging manifests and launchers, with the launchers running `trusty-browser native-host`; `launchd-plist`, `install-service` and `uninstall-service` manage the `com.trusty.browser` launchd job running `trusty-browser --state <dir> serve`, and accept the exact files Python 0.7.0 wrote so the cutover needs no hand edits
- The operator verbs `grants`, `revoke-grant`, `revoke-grants`, `pairings`, `unpair` and the legacy `revoke` with Python's frames, messages, output and exit codes
- `migrate-keychain --from-stdin` takes over the Keychain wrapping key: it reads the key from stdin only, proves it by unsealing every pairing, then deletes the old item, writes its own and reads it back

### Fixed

- The crate builds clean on Linux: the Darwin-only peer imports are gated with the code that uses them, and the launchd label comes from the shared `trusty_common::launchd_labels::BROWSER` registry entry (same `com.trusty.browser` value)
- A persistent accept error (EMFILE, ENFILE, ENOBUFS, ENOMEM) makes the broker wait 1 s before it accepts again, as Python asyncio does, instead of spinning
- `install-service` over a loaded Python broker job boots it out and bootstraps the new plist, so the Python broker no longer keeps running
- A `test-seams` build (any `cargo test` or `--all-targets` binary) refuses `install-host` and `install-service` with "test build; refusing to register", and its `serve` prints a stderr banner when the seams are active

### Security

- The enrollment check refuses unsafe Chrome switches given with one dash (`-load-extension=...`, `-user-data-dir=...`) as well as two, including after a bare `--` separator; `--remote-debugging-address`, `--enable-automation` and `--remote-allow-origins` are now unsafe too
- The native host re-reads the broker's peer PID after its executable and argv checks, closing a PID-reuse window
- The argv[0] pin compares strings before it canonicalizes a peer-chosen path
- The enrollment `HostCheck` seam and `BrokerOptions::host_check` exist only under the `test-seams` feature, so a release build cannot install an open check

### Documentation

- Rewrite the crate README for crates.io: summary, install, the consent and grant model, every MCP tool in both modes, a short Python cutover and a sourced comparison with Claude in Chrome, Playwright MCP, Browserbase/Stagehand, browser-use and Chrome DevTools MCP

