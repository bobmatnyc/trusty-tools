# Trusty Voice for the Mac: transcription for other apps (Apple events)

**Status:** Draft. Only the gate is built: one command that refuses every call. The rest of this page is a proposal.
**Code:** `assistants-app-native/TrustyVoiceMac`.
**Marks:** [D] Apple document or SDK header, [G] assumption that a test must settle.

## Slices

1. A script or app hands over one audio file and gets its text: job id, status, result, cancel. (This page.)
2. Later, off until the user switches it on: start, stop and cancel of a dictation, always visible. No silent recording, no
   access to past texts. It needs its own access group and its own consent.
3. Later: Shortcuts through App Intents, with the same job rules; the file arrives as `IntentFile` and
   [`supportedModes`](https://developer.apple.com/documentation/appintents/appintent/supportedmodes) keeps the app in the
   background [G]. A Services menu entry is possible. A URL scheme is not: no reply and no sure sender. XPC would need a
   launch agent and a client library; not now.

## Decisions

**1. Who calls.** At every call the app reads the sender's audit token from the event (`keySenderAuditTokenAttr`,
`'tokn'`) [D: header `AEDataModel.h`], gets the running code with
`SecCodeCopyGuestWithAttributes(kSecGuestAttributeAudit)` and checks that code against a rule **the app builds itself**.
The caller's own designated requirement is never stored or used.

| Caller, tried in this order | Identity rule |
| --- | --- |
| Apple's own tool | `anchor apple and identifier "…"` |
| Developer-signed app | `anchor apple generic and certificate leaf[subject.OU] = "TEAM" and identifier "…"` |
| Ad hoc | `cdhash H"…"`, the exact code |
| Anything else: unsigned, self-signed, no team (also Store-signed apps, for now) | refused |

Accepted only: an event with source `kAELocalProcess` from the same user. Refused with 10003: no token, another source
or user, `keyActualSenderAuditToken` present and different from `'tokn'`, a caller that has ended. A name or pid sent by
the caller counts for nothing. That Cocoa Scripting's event carries these attributes is [G].

**What macOS Automation does** [D: [usage text](https://developer.apple.com/documentation/bundleresources/information-property-list/nsappleeventsusagedescription),
[entitlement](https://developer.apple.com/documentation/bundleresources/entitlements/com.apple.security.automation.apple-events)]:
it asks once per sending app and target, lists the pair in System Settings, and a refusal is error -1743. It does not say
which commands or files, does not separate jobs, and is not shown in this app. For a script in Terminal it names Terminal
[G], while the event comes from `osascript`. All scripts that run through `osascript` therefore share one identity, and
the consent line says so. The same holds for Script Editor and Shortcuts.

**2. Consent** is kept by the app, per identity, in addition to that of macOS. The first call fails with 10001 at
once. The menu then shows the checked identifier and team, with the caller's own name marked "calls itself". The click
allows exactly the identity shown. No window, no dialog, no focus change. A request expires after 10 minutes; at most
five wait; "Refuse all" drops them. A script (an Apple tool, and by the same rule ad hoc code) is allowed for one
hour; a signed app until removed. For `osascript` the line says that other programs can use it too. Removing a caller
cancels its jobs and drops its results. Stored: identity rule, name, date, end. The consent is meant to prevent
unintended use by other apps. It is no protection against software that already runs with the rights of the user.

**3. Files: one handover folder.** The caller puts a copy of the audio file into
`~/Library/Application Support/io.trusty.voice.mac/Handover/` and passes it as type `file`. So the caller has read the
file itself. The app takes only a file directly in that folder, no link, with exactly one hard link. It never deletes
there; the caller deletes its copy once the job is `working` or has ended. **Sandboxed callers are refused in slice 1**
(10017). How the app reads it:

- Open once, relative to the folder, without following a link and without blocking (`O_NOFOLLOW`, `O_NONBLOCK`).
- Check on the open file: regular file, one hard link, size.
- Copy from that open file into the private folder of the app, stopping at 2 GB, and decode only the copy.
- Every `AVURLAsset` gets `AVURLAssetReferenceRestrictionsKey` = `.forbidAll`, so that only the copy is
  read. Whether the `AVAudioFile` reads need more is [G].

A version of the app for the Mac App Store would be sandboxed. Whether its sandbox then covers a file passed in an event
is [G].

**4. Long files: a job id, not a suspended command.** An event times out after 2 minutes by default, a file may be 3
hours long, and a [suspended command](https://developer.apple.com/documentation/foundation/nsscriptcommand/suspendexecution())
is lost with the caller's timeout. Every command answers at once. The handler does no file work on the main thread.

**5. What happens when**

| Situation | Behaviour |
| --- | --- |
| The user dictates, with any engine | Every job waits. With Apple's engine the word step then starts again |
| The user has a file open | Separate runner, separate temporary folder. The open transcript is never touched, and its file goes first |
| Full or Mini shown | Nothing changes. No window, no activation. Only the menu says "Transcribing for <identifier>", with Cancel |
| App not running | The event launches it [D: Cocoa Scripting]; it opens no window. Arrival before launch ends is [G] |
| Another copy running | A copy started by an event shows no alert and quits [G: detection] |
| The user quits the app | Jobs are cancelled, copies deleted, results gone. A later call answers 10011 |
| A script or installer sends `quit` | Refused only while the user records, never because of a job. Logout, restart and shutdown pass, told by `kAEQuitReason`. The sender, also an installer, sees the refusal |

A job never writes to the clipboard, the history or a text field.

**6. Limits.** At most 2 GB and 3 hours. The private copy is made when the job starts and only if 2 GB stay free. A job
runs at most 1 hour (10018). One job runs; callers take turns. At most 2 jobs per caller and 8 in all, finished results
included, else 10010. A result stays 10 minutes, in memory only. Job ids are random UUIDs. Logs and error replies hold
only fixed codes, never a system message, text or path; logs also hold identity, job id, state and duration. `SoundCopy`
gets its own folder, because `FileTranscriptModel` empties its folder at start and quit.

**7. No engine or language in the call.** Opened files use only Apple's recognition in the Mac's language; Parakeet has
no file path in the app. A later optional parameter does not break callers. Result: plain text, no speaker labels, no
word list applied, no download. Missing speech files give 10009.

## Scripting definition (`Resources/TrustyVoice.sdef`)

```xml
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE dictionary SYSTEM "file://localhost/System/Library/DTDs/sdef.dtd">
<dictionary title="Trusty Voice Terminology">
  <suite name="Trusty Voice Suite" code="TVsc" description="Text from audio files.">
    <access-group identifier="io.trusty.voice.mac.transcribe" access="rw"/>

    <enumeration name="job state" code="TVjs">
      <enumerator name="queued" code="TVjq"/>
      <enumerator name="waiting" code="TVjw" description="Waits for a dictation."/>
      <enumerator name="working" code="TVjr"/>
      <enumerator name="done" code="TVjd"/>
      <enumerator name="failed" code="TVjf"/>
      <enumerator name="cancelled" code="TVjc"/>
    </enumeration>

    <record-type name="transcription report" code="TVrp">
      <property name="progress state" code="TVst" type="job state"><cocoa key="state"/></property>
      <property name="percent done" code="TVpg" type="integer"><cocoa key="percent"/></property>
      <property name="problem number" code="TVer" type="integer" description="0 when there is none."><cocoa key="problem"/></property>
    </record-type>

    <command name="begin transcription" code="TVscBegn" description="Starts a job for one audio file.">
      <cocoa class="TVBeginTranscription"/>
      <access-group identifier="io.trusty.voice.mac.transcribe" access="rw"/>
      <direct-parameter type="file" description="The audio file."/>
      <result type="text" description="The job id."/>
    </command>

    <command name="check transcription" code="TVscChck">
      <cocoa class="TVCheckTranscription"/>
      <access-group identifier="io.trusty.voice.mac.transcribe" access="r"/>
      <direct-parameter type="text" description="The job id."/>
      <result type="transcription report"/>
    </command>

    <command name="fetch transcript" code="TVscFtch">
      <cocoa class="TVFetchTranscript"/>
      <access-group identifier="io.trusty.voice.mac.transcribe" access="r"/>
      <direct-parameter type="text" description="The job id."/>
      <result type="text"/>
    </command>

    <command name="cancel transcription" code="TVscCncl" description="Cancels the job and drops its result.">
      <cocoa class="TVCancelTranscription"/>
      <access-group identifier="io.trusty.voice.mac.transcribe" access="rw"/>
      <direct-parameter type="text" description="The job id."/>
    </command>
  </suite>
</dictionary>
```

No Standard Suite: scripts get no windows or documents. `Info.plist` gets `NSAppleScriptEnabled` and
`OSAScriptingDefinition`.

## Error codes (stable; numbers are never reused)

| Code | Meaning | Code | Meaning |
| --- | --- | --- | --- |
| 10001 | Not allowed yet; the user can allow it in the menu | 10010 | Too many jobs or results |
| 10002 | The user removed or refused this caller | 10011 | No such job (also another caller's job) |
| 10003 | Caller cannot be identified | 10012 | Not finished |
| 10004 | Not a readable file directly in the handover folder | 10013 | Cancelled |
| 10005 | Not a readable audio file | 10014 | Recognition failed |
| 10006 | File too large | 10015 | Not enough disk space |
| 10007 | Sound too long | 10016 | Transcription not possible here or in this language |
| 10008 | No speech found | 10017 | Sandboxed callers are not served yet |
| 10009 | Apple's speech files are missing | 10018 | The job took too long |

## Examples

Both check that the app is running, so that a poll never starts it again after the user quit it. They show the
proposed commands and do not work with the gate alone.

```applescript
set source to "/Users/example/example.m4a"
set folder to (POSIX path of (path to application support folder from user domain)) & "io.trusty.voice.mac/Handover/"
if application id "io.trusty.voice.mac" is not running then error "Start Trusty Voice first."
set handed to folder & (do shell script "uuidgen") & ".m4a"
do shell script "cp " & quoted form of source & " " & quoted form of handed
try
    tell application id "io.trusty.voice.mac"
        set job to begin transcription (POSIX file handed)
        repeat
            if application id "io.trusty.voice.mac" is not running then error "Trusty Voice quit."
            set report to check transcription job
            if progress state of report is in {done, failed, cancelled} then exit repeat
            delay 2
        end repeat
        set theText to fetch transcript job -- raises the job's error number if it failed
    end tell
on error message number n
    do shell script "rm -f " & quoted form of handed
    error message number n
end try
do shell script "rm -f " & quoted form of handed
```

```swift
import AppKit

func code(_ text: String) -> FourCharCode { text.utf8.reduce(0) { $0 << 8 | FourCharCode($1) } }

/// Starts a job and returns its id and the copy, which the caller deletes once the job is `working` or has ended.
func beginTranscription(of source: URL) throws -> (id: String, copy: URL) {
    let bundle = "io.trusty.voice.mac"
    func refused(_ number: Int) -> NSError { NSError(domain: "TrustyVoice", code: number) }
    guard !NSRunningApplication.runningApplications(withBundleIdentifier: bundle).isEmpty else { throw refused(-600) }
    let copy = URL.applicationSupportDirectory.appending(path: "\(bundle)/Handover/\(UUID().uuidString)")
        .appendingPathExtension(source.pathExtension)
    try FileManager.default.copyItem(at: source.resolvingSymlinksInPath(), to: copy)
    var isTaken = false
    defer { if !isTaken { try? FileManager.default.removeItem(at: copy) } }
    let event = NSAppleEventDescriptor.appleEvent(
        withEventClass: code("TVsc"), eventID: code("Begn"),
        targetDescriptor: NSAppleEventDescriptor(bundleIdentifier: bundle),
        returnID: AEReturnID(kAutoGenerateReturnID), transactionID: AETransactionID(kAnyTransactionID))
    event.setParam(NSAppleEventDescriptor(fileURL: copy), forKeyword: code("----"))
    let reply = try event.sendEvent(options: [.waitForReply], timeout: 30)
    if let number = reply.paramDescriptor(forKeyword: code("errn"))?.int32Value, number != 0 { throw refused(Int(number)) }
    guard let id = reply.paramDescriptor(forKeyword: code("----"))?.stringValue else { throw refused(-1) }
    isTaken = true
    return (id, copy)
}
```

## Tests that come before the app reads a file

Rules, with fakes: consent per identity and its end after one hour; a click allows only the shown identity; request
expiry and "Refuse all"; removal cancels and drops; unknown and foreign job both give 10011; turns and limits; result
expiry; time limit; every error maps to its code; no text, path or system message in logs or replies; a job waits for
every dictation; the file that the user opened is never touched; cancel leaves no private copy; quit refused only while recording.
File gate: a symbolic link, a second hard link, a file in a subfolder or outside, a pipe, a file that grows past 2 GB,
and a movie that refers to another file are all refused or end at the copy.

On a Mac with the built app: round trip from `osascript` (10001, allow, text); Automation refused (-1743); removed
(10002); cancel a long job; two signed callers cannot reach each other's job; a sandboxed caller gets 10017; not
running (launch, no window, front app stays); during a dictation with each engine, with a file open, in Full and in
Mini (dictation and transcript unchanged, `quit` refused only while recording; logout works).

## The gate

What is built: the app has a dictionary with one command, `begin transcription`, that always answers 10001 (identified) or
10003 (not). It opens no file, stores no consent, adds no menu item and leaves `quit` as it is.

| File | Content |
| --- | --- |
| `Resources/TrustyVoice.sdef` | The suite above with `begin transcription` only |
| `scripts/Info.plist`, `scripts/build.sh` | `NSAppleScriptEnabled`, `OSAScriptingDefinition`; copy the sdef |
| `Sources/ScriptGate/CallerIdentity.swift` | Pure rule: facts about the event and the code give an identity or 10003 |
| `Sources/ScriptGate/CallerCheck.swift` | Reads the attributes; Security calls; `SecCodeCheckValidity` on the running code |
| `Sources/ScriptGate/ScriptCommands.swift` | The command class; loads the dictionary, then refuses the general events |
| `Tests/ScriptGateTests/` | The rules, with false callers |
| `Sources/GateProbe/`, `scripts/script-gate-check.sh` | The same gate in a small program without a window, tried with real programs |

**General events.** The app's own handler answers -1708 (not handled) to `core` `getd`, `setd`, `cnte`, `crel`, `delo`, `move`,
`clon`, `doex`, `save` and `clos`. The order matters. Measured on macOS 26 in the probe, with events inside one process:

| Order | What answered |
| --- | --- |
| Refusals first, then the dictionary | The first `begin transcription` found no handler. After the first `getd`, Cocoa's own handlers answered get and set, with -1700 or -1728 and without a value |
| Dictionary first, then the refusals | `begin transcription` answered 10003 at once. The app's own handler answered all ten, and `get name` and `get version` |

So `EventGate.close()` loads the dictionary first and then installs the refusals: in both notifications at the start of the
app, and again at the start of each `begin transcription`. If the dictionary does not contain the command, the refusals are
installed all the same, every caller gets 10003, and the app writes one fixed line into the log. Dictation goes on.

**False callers, unit tests (10003):** no token; source remote, unknown or same process; another user; the two tokens
differ; unsigned; self-signed; developer certificate without team; a name that could end the quotation in a rule; a failed
validity check. Ad hoc code with the identifier `com.apple.osascript` gets a hash identity, not Apple's; the same identifier
under another team is another identity; a rebuilt ad hoc caller is a new one; a name in the event changes nothing.

**Test with real programs.** `script-gate-check.sh` never starts Trusty Voice and never makes macOS ask for a permission. It
looks first with `AEDeterminePermissionToAutomateTarget(…, false)`, and every event carries `kAEDoNotPromptForUserConsent`
[D: header `AppleEvents.h`]: macOS then answers -1744 instead of asking.

| Step | What it shows |
| --- | --- |
| Tokens of running programs, read from macOS without an event | `osascript` gets Apple's rule, ad hoc programs their hash, also under a borrowed name, an ended program nothing |
| Events inside one process, at the start and a second later | The command answers 10003 to its own process, and the app's own handler refuses the general events |
| Events from a second program, only if macOS would not ask | The event brings the sender's token, and attributes that the sender wrote itself do not count |

Between two programs macOS would ask for each event tried, so the last step is not proven yet; the script then ends with 3.
With the app open, this line in Terminal tries it, after a click on **Allow** when macOS asks:

`osascript -e 'tell application id "io.trusty.voice.mac" to begin transcription (POSIX file "/nothing-there.m4a")'`

The answer 10001 shows that a real event reaches the command and that its caller is identified.

**Before the app accepts files:** the attributes of real events are tried with several kinds of callers; the identity is read
before the file parameter; the time per call is measured; a call while an alert is open is tried.
