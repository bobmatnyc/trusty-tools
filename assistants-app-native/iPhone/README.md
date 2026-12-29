# Trusty Assistants for iPhone and iPad

## Install and pair

1. Open TestFlight on the iPhone or iPad using the Apple Account enrolled in the internal beta. Install Trusty Assistants.
2. On the Mac, unlock Trusty Assistants and open **Workspace → Settings → Paired devices**. Choose **Pair device** (called **Pair iPhone** in earlier Mac builds).
3. Scan the code with the iPhone or iPad Camera. Open Trusty Assistants, tap **Pair this device**, and compare the displayed fingerprint with the pending request on the Mac. Approve the matching fingerprint with Touch ID.
4. Unlock Trusty on that device using Face ID or Touch ID. It establishes its own signed session over HTTPS. Each additional device uses a fresh pairing code.

One Face ID or Touch ID lasts while the app is away for less than five minutes at a time, for at most twelve hours. A locked device counts as away, also when the app was open on the screen. If you unlock the device within five minutes, also with its passcode, the app opens without a new sign-in. While the device is locked the app signs and sends nothing, an open file preview is deleted, and the microphone and speech stay off afterwards. The app renews its session with the Mac without a prompt. It locks after five minutes away, after twelve hours, when the device locks during a sign-in or a pairing, when the clock is set back by more than two minutes, and when the Mac declines the session, for example after you revoke the device. Twelve hours after the last Face ID or Touch ID the conversations saved on the device are deleted too, also when the app locked earlier; if the app is not running then, it deletes them at its next start or return. They also go when the clock is set back, or when the time of the last Face ID or Touch ID is missing, unreadable or in the future, and once at the first start after the update to this version. Unsent text stays, and the Mac keeps the conversations. A plain cover hides the app in the app switcher. A reply that was running at a lock of the app or the device is read from the Mac after the next unlock.

The paired device can reconnect over cellular or Wi-Fi while the Mac is awake, online and signed in with the chat service running. Revoke an individual device from **Paired devices**. Pair again after replacing a device or if its biometric key becomes unavailable.

### Photos and files

The paperclip in the message box offers **Choose photos** and **Choose files**. **Choose photos** opens the photo picker of iOS (#14351). The app gets only the photos you choose and asks for no access to the library. A photo without a name is named after the time you chose it. A photo that is still in iCloud is loaded first; if that fails, a message names the photo. A message takes up to five files.

A chosen, pasted or dropped image is made smaller on the device, saved as a JPEG or PNG, and sent without its location, time and camera data. HEIC is converted. The original file is not changed. The message box shows progress and Send waits; only the X, or deleting the conversation, cancels an item. Otherwise it finishes in its own conversation, also after a lock or in another conversation. If iOS ends the app in the background, unsent text and files are lost; for the text during a shortcut see **Shortcuts**. An image that cannot be read, is over 50 MB or is over 64 megapixels is not attached, and a message says why. Of an animation only the first picture is sent, and the message box says so. Other files are sent as they are, up to 5 MB.

A file needs no name. The message box and the sent message show a preview or the kind of file, never its name; VoiceOver reads the name, or the kind, such as “Image attachment”.

### Questions from an assistant

A question in a reply shows as a form in that reply: fill it in and tap **Send answer**, or tap **Dismiss** to close it for good. It works as on the Mac and the web page. The answer goes to the assistant as your next message. A dismissal sends no message. If another device was first, a message says so. An answer never approves a write action. A question that cannot be read shows one line that says so.

### Shortcuts

An assistant can offer one of your Apple shortcuts by name. First add the name in the settings, **Shortcuts**, exactly as it stands in the Shortcuts app; each device has its own list, and the assistant does not see it. The offer shows the name and the whole text that is handed over. Characters that a font does not draw show as their number, such as ⟨U+202E⟩. Nothing runs before you tap **Run shortcut**.

The tap first claims the offer on the Mac, so only one device runs it. With no connection nothing runs. Before Shortcuts opens, the device notes that this offer has started; from then on it never runs again there, and the card can only send a result. Then Shortcuts opens and comes back with the result, which goes to the assistant by itself as data from the device. If you come back and no answer follows within ten seconds, the card says so and sends nothing: **Keep waiting** waits on, **Send as unknown** tells the assistant that no answer came. A late answer still counts until something is sent. An output of more than 4,000 characters is not cut silently: the card offers to send the first part. If the assistant did not read a result, **Send result again** sends the stored one; the shortcut does not run a second time.

Another app that registers the same `trustypair` scheme could catch the answer; a scheme of our own cannot prevent that. The random code in the way back keeps a forged answer out.

The settings show the time, name and result of the last 20 runs, never a text or an output, and can delete them. The list, the runs and an open run are in one protected file that is in no backup. If iOS ends the app during a run, the result still comes back, but an output that was not sent by then is lost, and the card says so.

Unsent text in the message box stays in memory (`DraftBox`). Only while a shortcut runs, the text of that conversation also waits on the device, encrypted and in no backup; it is back in the message box on return, also after iOS ended the app, and the copy is deleted. If you send or change the text during the run, the copy is deleted at once. If the copy cannot be read for the moment, it stays and the app tries again. Attached files are not kept. If the text cannot be saved, the card says so before Shortcuts opens, and you decide whether to run anyway. If you dictate or are in a voice conversation when you tap **Run shortcut**, listening ends first, and the words not yet sent join the text in the message box.

### Voice in the chat composer

Tap the message box to open an editor in the centre of the screen. It starts with three lines and grows with the text; a long text scrolls in it. Tap the close button or outside it to return; the text and files stay.

Tap the microphone to dictate. While it starts you see “Starting microphone…”; speak when the microphone icon is filled and the border is green. The words appear in the message box after any typed text. You can pause as long as you like; tap the microphone again to finish. Nothing is sent until you tap Send; only the voice conversation sends by itself.

Tap the waveform button to enable two-way voice while Trusty is open. Say “Hey Trusty” or tap the microphone to start a conversation. Replies appear in the transcript and play in Marin’s voice. Tap the stop square to interrupt playback. When you answer at the very moment a reply ends, or very quietly, the words wait in the message box with a note, because they could be the reply itself; tap Send. The pause control mutes listening, the active microphone returns to wake-word standby, and the waveform button turns voice conversation off. Hands-free mode uses on-device English speech recognition.

### Mac service

From the project directory, run the following after building the enrolled Mac app and configuring Funnel on the Mac:

```sh
/opt/homebrew/bin/python3 NativeSession/install-mobile-gateway.py
```

The installer registers the mobile gateway as a per-user LaunchAgent. Tailscale Funnel on port 8443 forwards to the mobile gateway on loopback port 47620. The regular TA chat backend stays on its existing route. To disable public mobile access, run `tailscale funnel --https=8443 off` on the Mac. The enrollment database lives under `~/Library/Application Support/Trusty Mobile Gateway`.

The gateway adds the owner token from `owner-token` in that folder to each signed phone write it forwards to the chat service. Without a usable token file (owned by you, mode 0600, not a symlink) it answers 503 and forwards nothing.

Before it sends the token, the gateway asks macOS which process holds the other end of that connection. It must be a process of your account that runs `trusty-assistants/prototype/chat/server.py` by its absolute path. Otherwise the answer is 503, the access log says `owner_upstream`, and stderr names the reason. The Mac app makes the same check and forwards the request without the token. This stops another account that takes the port. It does not stop a program that runs as you.

A paired device can read three settings in its signed session. It cannot change them; changes are made on the Mac.

| Request | Fields in the answer |
| --- | --- |
| `POST /api/usage` with the body `{"zone": "<IANA time zone>"}` | `zone`, `assistants`, `missing`, `excluded`, `unmetered`, `rows` (`day`, `assistant`, `thread`, `title`, `requests`, `tokens`, `nanos`, `unpriced`) |
| `GET /api/console/assistants/settings/profile` | `name`, `email`, `timezone`, `location`, `preferred_model`, `created_at` |
| `GET /api/console/assistants/{id}/sign-ins` | `instance`, `accounts` (`provider`, `identity`, `state`, `cause`) |

These paths are exact, and every other method and configuration path is refused. A request must use the gateway's own address and carry no `Origin`. A failed read answers `{"error", "kind"}` with fixed text: 503 `unavailable`, or 404 `not_found` when the setting does not exist. The rules are in `NativeSession/phone_reads.py`.

#### Knowledge trees

A paired device can browse, search and open the entries of an assistant's knowledge tree when the switch for this device and this assistant is on. Each device has one switch per assistant, and all are off at first. It is turned on at the Mac, in **Paired Devices** or with this command; the id comes from `mobile_gateway.py devices`:

```sh
/opt/homebrew/bin/python3 NativeSession/mobile_gateway.py okg <device id> <assistant> on
```

`off` closes the tree again, also for a read that is running. A device that is approved anew starts with all switches off. The one switch for all assistants of earlier versions counts for nothing, and the first look at the switches deletes it. An older gateway neither reads nor changes the switches per assistant: after a downgrade, a change there and a second update, they are as they were before the downgrade. While the Mac app is newer than the gateway, **Paired Devices** shows no knowledge switch and says that the gateway needs an update, because the device may be able to read every assistant until then. A switch belongs to the name of an assistant: if an assistant is deleted while its switch is on, the device can read a new assistant with the same name. **Paired Devices** still shows such a name and says so; turn it off there. A request without an assistant, as an earlier Mac app sends it, changes nothing: the new Mac app's gateway answers 400, the command ends with status 2, and an earlier Mac app shows that the request failed. No read tells the app the state of a switch: it sends `show` with `{}` for each assistant, and 403 `okg_off` means off, 400 `invalid_input` means on.

Each read is `POST /api/console/assistants/{id}/okg/<read>` with a JSON object of at most 8 KiB. All take `limit` (1 to 200) and `cursor`, the `next_cursor` of the answer before.

| `<read>` | Own fields | `items` |
| --- | --- | --- |
| `types` | | `type`, `count` |
| `list` | `type`, optional | entries |
| `suggest` | `query` | entries |
| `search` | `query` | entries with `passage` (`field`, `before`, `hit`, `after`) or `null` |
| `neighbours` | `id` | `label`, `direction`, `state`, `link`, `entry` or `null`, `candidates`, `candidates_total` |
| `show` | `id` | see below |

Every answer has `version`, `command`, `instance` and `skipped` (`total`, `reasons`). All but `show` have `total`, `limit`, `next_cursor` and `items`; `neighbours` adds `entry`. An entry has `id`, `title`, `type`, `sources` (`source_id`, `kind`, `timestamp`, `trust`) and `sources_total`. `show` has `entry`, `properties` (`name`, `value`, `cut`), `properties_total`, `body` (`text`, `from`, `end`, `total`, `cut`), `links` (`total`, `limit`, `next_cursor`, `items` as in `neighbours`) and `next_cursor` for the next piece of the text. These properties are left out because they name the place or id of a source, also when the owner wrote them: `sources`, `resource`, `source_item_id`, `source_path`, `drive_file_id`, `url`, `thread_id`, `source_revision` and `source_fields`. They can still be part of an entry's `id`, title, links or text: the `id` of an imported file is its path inside the imported folder, and the `id` of an imported mail or Google document contains its thread, message or file id. The properties `from`, `to` and `cc` of a mail entry go to the phone, with the names and mail addresses in them. Because of what is left out, `sources_total` and `properties_total` can be higher than what is shown.

A refusal is `{"error", "kind"}` with fixed text:

| Status | `kind` | What the app does |
| --- | --- | --- |
| 403 | `okg_off` | say that the switch for this assistant is turned on at the Mac |
| 400 | `invalid_input` | correct the request |
| 404 | `not_found` | no such entry |
| 409 | `ambiguous`, `changed` | send an id; start at the first page |
| 409 | `superseded` | send the newest typeahead again after a short pause |
| 429 | `busy` | try again |
| 500 | `unreadable` | the tree or the entry is damaged |
| 503 | `outdated`, `unavailable` | update the Mac; try later |
| 401 | `session` | sign in again |

The checks before the switch (address, session, signature, size) answer with a status and no `kind`, as for the settings. An assistant with a dot in its name has no such route, so the app does not offer it. The rules are in `NativeSession/okg_reads.py` and `NativeSession/okg_switch.py`.

#### Access log

It writes one redacted line per request to `~/Library/Logs/Trusty Mobile Gateway/access.jsonl`. Client addresses are shortened to their /24 (IPv4) or /48 (IPv6) network. `NativeSession/mobile_gateway.py log --since 24h` prints the entries as a table.

## Local simulator pairing

Open `Trusty.xcodeproj` in Xcode, select the **Trusty** scheme and an iPhone simulator, and run. The app reads its default assistant and threads from the local TA chat service. The Mac prototype must already be enrolled for Touch ID and the service must be listening on 127.0.0.1:47617.

To unlock the running simulator app, run this from the project directory with the simulator's UDID:

```sh
/opt/homebrew/bin/python3 iPhone/Tools/pair-simulator.py "$SIMULATOR_UDID"
```

Approve the Touch ID prompt on the Mac. Leave the pairing command running during the session. Five minutes in the background discard the app's signing key. Bring it to the foreground and run the pairing command again for a fresh session. Pairing currently targets Simulator on the same Mac. If the helper is stopped, choose Lock in the app, then background and reopen it before pairing again.

The iPhone holds the session private key in memory. The Mac signs a grant for its public key after Touch ID. The verifier then checks the signature on each chat request. The pairing helper exchanges public data through the simulator app container.

The growing composer keeps a draft per thread. Send changes the composer arrow to a stop square. The surrounding clock sweeps once per minute and shows elapsed time. One line under the prompt shows the turn's steps, from the server's model and tool events only; the words and icons are in `StepTable.swift`. It goes when the turn ends, and the reply keeps its "Worked for" list. Reply chunks appear as they arrive. The console ask currently supplies its final answer in one chunk. Text in the transcript is selectable. Replies show Markdown headings, separators, lists, quotes, tables and code, the same while they arrive and when opened again; the Mac app uses the same code (`ReplyMarkdown.swift`, `ReplyTextView.swift`). List marks and numbers show as written. Copy reply gives the original text. A selection stays within one block, such as a list item or a run of paragraphs; that is the price of the list indents.

To regenerate the Xcode project after changing its structure, run `xcodegen generate` from the project directory.

## How TA features appear on iPhone

The gear at the upper right opens the settings over the chat, in three groups: this device, all assistants, and the assistant of the current conversation. The paired phone can read the profile and the sign-ins; other settings are changed on the Mac. The avatar beside the gear shows your initials, or the picture of a contact you choose. The app keeps only a small copy of it, on the device and not in backups; "Remove picture" and "Forget Mac" delete it. OKG Explorer browses and searches what the assistant knows, read only (#14391). The Mac allows it for each device and assistant: Paired Devices, "Read knowledge (OKG)", off at first. The app offers only the allowed assistants. An entry page can show its relations as a graph (#14439): the entry in the centre, arrows for the direction, a tap to go on; it draws at most 24 and says how many it leaves to the list. What it shows is only in memory and is gone when the app locks. The grid menu opens the conversations, and the threads and files.

The TA API owns assistant selection defaults, thread identity and history, project assignments, branch ancestry, and turn outcomes. The iPhone owns presentation, navigation, input focus, and unsent drafts.

The Conversations sheet groups server threads by project and searches titles, assistants, and projects on the phone. A reply’s action menu can start a new conversation at that reply. The app sends the parent and turn IDs to TA and opens the returned child. Its transcript and link to the original come from the server.

For future features, start with the TA operation and its actual result. Put reply-specific actions on the reply, conversation-wide actions in conversation navigation, and composition actions beside the draft. Indicate success when the API confirms it.

## TestFlight releases

Increment `CURRENT_PROJECT_VERSION` in `project.yml` for each new build and regenerate the Xcode project with `xcodegen generate`. A successful Trusty scheme build queues a Release archive and uploads it to the existing internal TestFlight beta. Builds with an already-uploaded version and number are skipped. Xcode uses the signed-in developer account on this Mac. A checkout with no `DEVELOPMENT_TEAM` in `Config/Local.xcconfig` uploads nothing.

Upload logs and local upload receipts are stored in `build/ios/TestFlight/` in this app directory. To retry a failed upload, run `python3 iPhone/Tools/publish-testflight.py <marketing-version> <build-number>` from this app directory. Confirm Apple has finished processing the build before announcing availability to testers.
