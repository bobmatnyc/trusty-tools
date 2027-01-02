# Trusty Voice for the Mac

Dictation into the active text field with a global shortcut. A menu bar app for macOS 26.
Speech becomes text on the Mac, with Apple's `SpeechTranscriber` or, if chosen, with Parakeet through the
package FluidAudio or with Whisper through WhisperKit. No server; dictation writes no sound file. The app also opens an existing recording and shows its text with
speaker labels, which are an estimate.

```bash
../TrustyVoice/scripts/speaker_models.sh fetch   # once: 21.6 MB, checked; the build does not download them
scripts/build.sh test    # builds dist/test/Trusty Voice.app; opens and installs nothing
open "dist/test/Trusty Voice.app"   # starts it; quit an older copy first
swift test -j 2                     # rules only, with fakes; no microphone, no key press
scripts/remote-program.sh <tar> <sha256> <folder>   # only the program, on another Mac; it prints the build.sh line for here
scripts/remote-test.sh <tar> <sha256>   # the same tests on another Mac; TrustyVoiceParakeet as a third word tests that package
scripts/remote-model-test.sh <tar> <sha256>   # there too, optional: Parakeet and Whisper with their real models, 1.1 GB
scripts/remote-speaker-test.sh <tar> <sha256>   # there too, optional: speaker labels against known turns, 78 MB
```

| Part | Contents |
| --- | --- |
| `Sources/VoiceMacCore` | All rules, behind protocols (`Ports.swift`) |
| `Sources/SpeechEngines` | The engines with a model of their own: Whisper through WhisperKit, and Parakeet, which is with the download in [TrustyVoiceParakeet](../TrustyVoiceParakeet/README.md) |
| `Sources/EngineCheck` | A command line check of the real models; not in the app |
| `Sources/FileTranscript` | Text and estimated speaker labels of a sound file: rules, engines behind protocols, and the view |
| `Sources/SpeakerScore`, `Sources/SpeakerCheck` | Compares speaker labels with known turns; not in the app |
| `Resources` | The icon and the menu mark, made by `scripts/make-icon.sh` |
| `Sources/SoundScope`, `Sources/ScopePreview` | The round and the wide picture of the sound; a tool that draws them into files, not in the app |
| `Sources/ConversationTester`, `Sources/MeetingTester` | The two testers of the Beta section |
| `Sources/GatewayLink` | The assistant and Marin over the phone gateway: pairing, session, turns and sound |
| `Sources/NamedVoices` | Remembered voices: the rules, and the sealed file with its key |
| `Sources/TrustyVoiceMac` | The real shortcut, focus, clipboard, microphone, transcriber and pane |

`SpeechResampler.swift` and `TailDrain.swift` are links to `TrustyVoiceKit`, where they are not public. Only the conversation
tester uses that package as a package.

## Mini and Full

Two views of one `DictationController`, never both at once; `DictationController+Views.swift` says which one is on the
screen, and a change touches nothing else. Mini is a round panel that is never the key window; what a circle cannot say is
in the pane beside it. Full is an ordinary window with a list of its modes. A dictation, a kept text and a message are always seen:

- Full is open: it stays until the user closes it, puts it into the Dock or changes to Mini. No dictation and no other app in front
  changes that or its place among the windows. It can be covered, so the robot in the menu bar gets a red point while it
  records and an orange one for kept text or a message; the menu then has a line that brings Full to the front.
- Full is in the Dock, hidden or on another Space: Mini stands in for it while something happens. The user's choice stays Full.
- The user opens Full in a dictation: it comes without the keyboard. A click on the Dock icon always brings Full back.

A kept text comes into Mini, in the place of the wave and the paste lines: the reason in two short lines, the text,
and Insert, Copy and Discard (`HeldFace`). Mini moves for it only when a part of the face is off the screen. It stays until Insert, Discard or a new recording. Only while Full is open and the user types in
another app, a separate notice shows the same in the upper middle of the screen that they work on; with the keyboard in Full, Full shows it.
`heldPlace` says which one place it is. Insert puts the text into the field that has the focus at the click; where it is missing, because the text
may have arrived or is hidden, a line says so. Neither Mini nor the notice takes the keyboard, and no key belongs to them.
In the first half second after the text appears, clicks on the buttons do nothing. In Mini the buttons have a broken edge until then, and an early
click gets an answer. The buttons in Mini have colours of their own on a solid plate, because macOS can dim its glass in a window that is not active.
When a password field is or may have been near, no window shows the text, also not Full and the list, and it stays hidden; Copy still
works, once: a hidden text goes with its copy. While Mini or the notice shows a text, the app looks twice a second for such a field. Lists and panels open beside Mini as ever, but
not beside the notice. A refused start or quit brings the text to the user again.

Copy leaves the text where it is, so it can be copied any number of times, also after another app changed the clipboard. Each copy is
confirmed beside the buttons, in Mini in the second line, and by VoiceOver: "Copied.", then "Copied 2 times." A copy that failed says so. A copied
text holds up nothing: the shortcut, Start, the menu and a quit work at once. If it is not in Past Transcriptions, it is gone then. After an Insert
that failed it has to be copied again. While it is shown, the notice of a newer build waits; the menu has its line.

Known limit: a lock or the sleep of the Mac does not hide a text that is kept already. It is there again after the unlock, as before it; only a
text whose recording ended by the lock is hidden.

Known limit: the separate notice does not show that its buttons wait, and it gives an early click no answer.

When Full is the active window at the stop, the target field is not, so the text is kept and not inserted. Leaving Full
hides this app, which gives the keyboard back to the app before. `Trace.swift` is the one place that chooses the drawing of
the sound.

While nothing happens, Mini is the lower half of its circle. Its window is only that half too, so clicks above it go to the
app behind. With the press of the shortcut the recording starts, and the face opens because of it; nothing waits for the
window. The panels for engine, shortcut and past
texts slide out at their own button, above the folded face or below the open one, and never cover the wave. With Reduce Motion
all of this happens at once. The open face is moved onto the screen when its place is too near an edge.

Above the large button Mini shows the version and build of the running app, such as "0.1 (18)", folded and open in the same place
(`AppVersion`, `VersionMark`). It takes no click, and a drag there moves Mini. `VersionPictureTests` draws it. Full shows the same number
in its lower left corner, below the list of the modes (`WindowVersion`), in every mode and at every size.

The menu of the robot opens in three more ways: a right click or Control click anywhere on Mini, the round button with three points in
Full, and the VoiceOver action Show Menu on each button of Mini. Mini never has the keyboard; with keys only, Control-F8 reaches the
robot in the menu bar. The menu has the version with its build and Quit. Every quit goes through `prepareToQuit`: a kept text refuses
it, and a dictation or the recording of a meeting is ended only after a question (`QuitQuestion`).
While the question is there, Esc and Return mean "Keep", and neither the shortcut nor a button or menu line changes the work; a yes
counts only for the work it was asked about. A lock or the sleep of the Mac still ends a recording and keeps its text.

"Check for Updates" in that menu looks once into `~/Library/Application Support/io.trusty.voice.mac/Updates`, where each new build is a
signed app in a folder with its own number, such as `build-20`; other names are ignored. `UpdateFolder` offers only a newer number for this processor and this macOS, signed by the
team of the running app and not changed since. It asks no server and installs nothing. When something there is damaged, unreadable or
from another signer and no good build is newer, the check says that it failed; an ad hoc copy has no team, so its check always fails.
A folder that does not answer within 20 seconds is a failed check too, and the main thread never waits for it.

The app also looks by itself, at the start and once an hour. For a newer build it shows one notice (`UpdateNotice`), once for each
number, and only while nothing else happens: no dictation, kept text, tester or open list. The notice says that a restart empties the list of
past texts and that nothing happens by itself. After "Put Away" only a line in the menu is left. That line and "Show Where" check the build
again before they say where it is. A failed look shows no notice.

`scripts/publish-local.sh <stage> <sha256> released` puts a signed build of `dist` into that folder, by hand and only when it is released
for the user. The sum is that of the program after signing. It replaces nothing and does not touch the running app; a build is taken back by
removing its folder.

With Full the app is an ordinary one: the name menu, File with Quit, View with the modes, a Dock icon and a place in the app switcher. With Mini
it is an accessory without them. `isOrdinaryApp` decides, and `Presence` tells macOS. The change can move the keyboard, so it
waits until a dictation has ended: Full opened meanwhile gets its menu bar after the insertion, and after a
change to Mini the Dock icon goes away then. With Full open all the time nothing changes in a dictation. An open file panel counts as Full. Command-W, X, C, V and A are hidden items in File
(`MainMenu`); without them these keys, also the Command-V of dictation, do nothing in the text fields of this app.

The whole face of Mini is one piece of Liquid Glass. The user chooses how much of the desktop comes through its film: in Full,
Voice Typing, Appearance. The slider goes from 20 to 88 percent, because above that the wave is too weak on white; Reset gives 80
(`FaceGlass.clearness`). Two small faces beside it show the result, folded and while recording. Reduce Transparency and Increase
Contrast count more than the slider. `FacePictureTests` draws the face at four values, as `PastePictureTests` does. Words, symbols and the wave have a soft shadow of their own instead of a dark plate;
`FaceGlassTests` says when that gets too weak on white. The wave runs from edge to edge, cut by the circle. In Full it lies on
the window itself, from its left to its right edge, without a ground or a frame, in darker colours in light mode. The buttons, the
time and the status are in a row of their own below it; `FullLayout` has these places. Messages and
a kept text come below that row, above the page, and scroll above 180 points, so a sound file and the text of a meeting fit below them in the smallest window. The notice before
a meeting and Stop in it are always whole: until the end of the meeting a kept text is lower and scrolls. Buttons on the face are light discs, because glass on glass is
hard to read; in Full they are glass. `FaceLayout` has the places: words and wave in the upper half, controls in the lower.
Texts and lists have a plain ground.

### The modes of Full

`FullSection` is the one list of the modes: Voice Typing, Sound File, History, Words, and under the heading "Beta" Conversation and
Meeting. `ModeList` shows it at the left, below the wave, because the wave has the whole width of the window. The list cannot be hidden
and never scrolls. View in the menu bar has the same lines on Command-1 to Command-6 with a check mark. A
dictation shortcut with one of these keys goes first, and View then shows no key at that mode. The arrow keys go through the list. The
row with the keyboard focus has a line inside it, also with Tab. The
mode is saved (`fullSection`) and shown after a restart. A change of the mode stops no dictation, meeting or conversation; it takes away
only the questions before a meeting.

| Window | List | Page |
| --- | --- | --- |
| 720, the smallest | 176 | 543 |
| 760, the first size | 176 | 583 |
| 1200 | 176 | 1023 |
| 720 with the largest letters | 221 | 498 |

A page needs 480 points at most, for a sound file. The list needs 226 points of height, 289 with the largest letters, and the smallest window
leaves 415. The letters follow "Sidebar icon size" in the settings of macOS. The list has colours of its own (`ModeColors`), at least 4.5:1 also in a
window that is not active, and no glass. The version below it has the same colours and needs 28 points of height, 37 with the largest
letters. The only item of the toolbar is the button to Mini, drawn with the outline of Mini (`MiniOutline`).
`FullPictureTests` draws the window with sample pages.

To look at in the real window, at 720, at 760 and wide, in light and dark:

1. The Mini button stands beside the window buttons, there is no "»", and one click changes to Mini, also from behind another app.
2. Six names with symbols are seen, one is marked, and "Beta" stands above the last two.
3. A click, also the first one from another app, Command-1 to Command-6 and the arrow keys each change the mode; View has the check mark at the same one.
4. Start a dictation, go through all modes and stop: the wave reaches both edges, the list does not move, and the text arrives.
5. Record a meeting and go to another mode and back: it goes on. The notice before it is whole at 720 by 560, also with a kept text above it.
6. Click into another app: the names stay easy to read. Then try Increase Contrast, Reduce Transparency and the largest sidebar icon size.
7. With "Keyboard navigation" on in the settings of macOS, Tab goes through the rows, and a line shows where it is.
8. With VoiceOver, "Navigation" has six buttons, and the shown mode is called selected.
9. Quit and start again: the mode is the same.
10. The version stands in the lower left corner in all six modes, in a recording, with a kept text and with the largest letters. VoiceOver reads it once.

### The cue "Ready to dictate"

While the folded Mini is idle and the focus is in a field that takes text, it has a teal rim and a small caret, "Ready to
dictate". `FocusWatcher` hears from macOS when the focus or the app in front changes; no click, key or text is seen for it. The
cue comes only while the app in front tells about its focus, so that it never stays on by mistake. Apps such as Codex and Chrome
hide their fields; the cue asks them once for each launch with the light switches of the table in "Apps with web content". Not proven: whether
Codex answers to these. If it needs `AXEnhancedUserInterface`, which only a dictation uses, the cue stays off there until then.
A field that is unknown, read-only or secure gets no cue, and a dictation works as without it.

## Beta: conversation

Beta is a part of Full only. "Conversation" is the page for a spoken conversation with the assistant in the voice Marin (#14807).
`ConversationView` draws one plain value, `ConversationState`, and hands each button to a closure. It knows no network, no
Keychain and no microphone. `LiveConversation` makes the value and takes the buttons:

- Start works only with a session. The assistant and the gateway are asked first; the microphone opens after both agreed.
- The next turn waits until the one before it has ended at the gateway. Words said meanwhile are joined to it, and so are the words of
  an interrupted turn that was not posted yet, or that the gateway refused. A held "yes", a decline and the app's own voice are shown and never joined.
- Speaking over an answer stops the voice, and the assistant if it still writes.
- Only Marin speaks. If she cannot, the answer is written and its line says why.
- The gateway ends a conversation with Marin after ten minutes without speech. From a minute before that the next turn asks for a new one.
- The first turn after pairing or after the start of the app opens a chat with the default assistant. Each later Start continues it, also after an
  unlock. If the chat was deleted, that turn is refused and the next one opens another.
- Every end closes the microphone, gives it back at `MicrophoneDesk`, and ends the conversation at the gateway. Quit waits at
  most four seconds for this.
- Closing Full, changing to Mini, sleep, a dark or locked screen and another user in front end the session with the assistant, also when no
  conversation runs, and a pairing or a connection that is under way. The next Start needs Touch ID first. A pairing that waited for the
  approval goes on after "Unlock with Touch ID", as long as its code is valid. Quit ends the session too, which is only in memory. Stop and
  the dictation shortcut keep it.
- The price of a turn is not shown: the gateway gives only the sum of the day of all devices.

The page itself:


- Start stands below the lines on where the sound and the texts go and what a turn costs. The state, the microphone and Stop
  are above the part that scrolls.
- `ConversationWords.swift` has the words, the buttons and the symbol of each state; `ConversationColors.swift` has the colours
  as numbers, and a test measures their contrast.
- `ConversationPictureTests` draws each state in light and dark. It writes PNG files when `TRUSTY_VOICE_PICTURES` names a
  folder, and fails on an empty picture always.
- What pairing allows stands once, in `ConversationTexts` (`pairingAllows`); `PairingText.access` is the same text. The page shows it as
  a list above the field for the code. The head, which never scrolls, says whether pairing is possible or why not. When the gateway changes its routes for a paired device, check the list again.
- `MicrophoneDesk` gives the microphone to a dictation or to one tester. The dictation shortcut ends a conversation and starts
  nothing; the next press dictates. Closing or leaving Full, sleep and a locked screen end it too.

The reader of the user's own words, `ConversationTesterModel` with `Talk.swift` and `ReadingPlan.swift`, has no view any more, so
its "Try Again" (`tryAgain`) has no button now. Its rules stay, with their tests:

- A pause of 1.35 seconds ends a turn. `ReadingPlan` cuts the text into pieces with varied pauses. Every word stays, in order.
- Small sounds ("Right.", "Hmm.") are heard and never written: at most one for a text, not for each, never the same twice in a
  row, English only, with a switch.
- A voice pauses the reading at once, and words that are not its own end it. Typed text ends it too.
- macOS removes the app's voice from the microphone's sound. If that does not start, the kit tries once more with another
  sound format; then the user can go on with headphones, or without interruption: the microphone's sound counts as silence while the app reads.
- Before the first reading and during each one the app knows whether the speaker of macOS is muted, at volume zero or gone. It says so with
  the speaker's name, and "Try Again" reads the same text once more. It never changes the volume. "Unknown" stops nothing.
- A turn that the kit marks as a possible echo, and that has at least half of its words from the reading, is shown but not read.

## The way to the assistant

`GatewayLink` makes this app a paired device of the phone gateway, as the iPhone app is. The conversation knows only the
protocol `ConversationLink`; `PairedGateway` is the real one.

- Ten files are links: six of `TrustyVoice/Sources/Assistant`, `MobilePairing.swift`, `PairingWire.swift`,
  `RequestSigning.swift` and `SignInWindow.swift`. A change there changes the other apps too. `StandIns.swift` has what differs on a Mac.
- The key is made in the Secure Enclave and works only with the fingerprints that this Mac has at that time. There is no way
  with a password. The Keychain item is `io.trusty.voice.mac.mobile-pairing`; Trusty Assistants and the iPhone app have others.
- A turn is posted once at most. If the connection fails during the post, the app says "Not confirmed" and never sends it again.
- Build 20 relies on the check in the app against a spoken "yes" until the server has its own (#14811). `SpokenApproval` holds back
  each text that the server takes as an approval, before anything is sent. `SpokenDecline` does the same for "decline", "cancel" or
  "no" with the key of a proposal; "no thanks" is sent. The page says to do that in Trusty Assistants. A key of letters only that an assistant
  chose itself is not recognised; the server then declines, which runs nothing.
- `openConversation` asks before each conversation whether the assistant can tell spoken turns from typed ones. If it can, each turn
  is marked as spoken, and a turn whose receipt does not repeat the mark or the chat is cancelled and gets no stream. If it cannot, the turns go out without a mark,
  as from the iPhone app. The way holds for the whole conversation. An unclear answer starts nothing.
- `MarinConversations` asks the gateway before a conversation with Marin starts, and ends it there. Above the daily limit the
  gateway refuses a new one; a running one finishes. The amounts and the reset time are the gateway's own (#14837).
- No key for OpenAI and no owner token is in this app. It writes nothing about the link, the session or the texts into a log.
- `TEST_KEYS` is set in a debug build only. There a key in memory stands for the Secure Enclave, and `PairedGateway()` refuses to pair.

Hand test with this Mac's microphone and speaker, for each new pair of devices. It is off by default, plays nothing, and the terminal needs
the permission for the microphone. The second line shows a failed first try with the numbers of the formats:

```bash
TRUSTY_VOICE_DEVICES=1 swift test -j 2 --filter echoRemovalStartsOnThisMac
log show --last 5m --predicate 'subsystem == "TrustyVoiceKit" AND category == "conversation"'
```

## Icon

The drawing is `../Artwork/trusty-voice.svg`, the one of the iPhone app. After a change run `scripts/make-icon.sh`
(needs `rsvg-convert`) and commit `Resources`; the build only copies the files, before it signs. `scripts/check-icon.sh`
then checks the finished app, and `scripts/test-check-icon.sh` tests that check. The icon has no 1x pictures for 16 and 32
points: with them macOS 26 draws a grey plate around it at these sizes. A Finder icon on the bundle breaks the signature.

## Open a recording

"Open a recording…" opens a sound file and records nothing. The turns, their numbers, the word times and the
speaker step are the code of the iPhone app: seven files in `Sources/FileTranscript` are links to `TrustyVoice/Sources`,
and `SpeechResampler.swift` is one to `TrustyVoiceKit`. A change there changes both apps. For the Mac, only two
places differ: where the bundle keeps the models, and that macOS has no protection classes.

- The app reads the original only. A copy, 16 kHz mono, is in the temporary folder `io.trusty.voice.mac.recordings`
  until the run ends or is cancelled; the next start deletes what a crash left. The limit is 3 hours, about 345 MB.
- A file that ends more than a second before its stated length keeps its text, with a line that says so.
- The transcript is in memory until the window closes. Core ML keeps its prepared models in its cache, without sound.
- A turn is marked "overlap" when segments of two voices intersect in it. Overlap that the model misses stays
  unmarked. The score of the model is not shown.
- A dictation with Apple's engine goes first: the text step of the file stops and starts again from the beginning.
- A click on a label opens a field for a name. A name is a label by the user: it is part of the transcript in memory,
  ends with it, and never goes over to another run. The app recognizes nobody and keeps nothing about a voice.
- After twelve speakers the colours repeat; the labels do not.

The labels are a help, not a record of who said what. Measured on an Apple M5 Pro with 10 minutes of a meeting of four
people in one room, with the words of the reference:

| Measure | Result |
| --- | --- |
| Words under the right speaker | 1391 of 1701, 81.8 % |
| Real changes of speaker not shown within 1 s | 133 of 153 |
| Shown changes without a real one within 1 s | 14 of 34 |
| Three generated voices, 42.5 s | 2 speakers found, 67.1 % of the words right |
| Speaker step for 3 hours of sound | 51 s, 807 MB at the peak |

With the words of Apple's or Parakeet's recognition it is not measured. A name goes to all turns of a label, wrong ones too.

`speaker-check` prints numbers and sets no limit. Its public sample is a part of the meeting ES2004a of the AMI
Meeting Corpus, CC BY 4.0, https://groups.inf.ed.ac.uk/ami/corpus/. It is never in the repository or the app.

## Meeting tester (Beta)

It records a meeting and writes the text after the user presses Stop. It is in Full only.

- The user chooses the app of the meeting, or “In person”, reads the notice and presses Start. macOS is asked for the
  microphone and for the sound of the app only then. Safari and FaceTime are not offered.
- The microphone is one track and the sound of the app another. In the text the microphone is “You”, and the speakers
  of the other track are told apart. In person, the speakers of the microphone are told apart. Without headphones, the
  words of the others can appear as “You”.
- Everything stays on this Mac. The sound lies in `~/Library/Application Support/io.trusty.voice.mac/Meetings`, only for
  the user's account and excluded from backup, until the user deletes it in the list.
- The text made after Stop is saved in the folder of its recording, as `transcript.json`, with the times and the speaker
  numbers, for the same account only. “Delete…” removes the sound and the text together. It is written whole or not at
  all. After a restart “Show Text” opens it without a new recognition. It holds the id of its recording;
  the text of another one, a link and a file above 20 MB are not read. If it cannot be read, the app says so and offers
  “Make Text”. If it cannot be saved, the app says so and the text stays on the screen.
- The names that the user gives the speakers are saved in the same file with each change. They stay there, also after a
  remembered voice is deleted, until the user changes them, makes the text again or deletes the recording. A text saved
  by build 17 has no names and still opens.
- One text is made at a time. Meanwhile the other text buttons are off, and the list says why. A recording that ends
  meanwhile gets no text by itself; its row says so until the user presses “Make Text”.
- Only one of dictation and the two testers has the microphone. The recording goes on while Full is covered, in the
  Dock or on another desktop, and the robot in the menu bar has its red point. Closing Full, changing to Mini, sleep, a
  dark or locked screen and quitting close the files at once.
- A limit of 3 hours. A start needs 1.2 GB free.
- While a meeting runs and Full is not seen, a small panel with a red point, the time and Stop stays on every desktop,
  also over an app that fills the screen. It takes no keyboard and can be moved.
- With the Parakeet model on this Mac, a preview of the text shows below Stop while the meeting is recorded, whatever
  engine is chosen: “You” and “Others” in one order of time, without names, and the open words in grey italics. Parakeet
  knows English only. Without the model there is no preview, and nothing offers a download.
- “Hide Preview” takes the words off the screen at once, for example while it is shared, and “Show Preview” brings them
  back with what was said meanwhile. The recording goes on. Each recording begins with the preview in view.
- The preview is in memory only and goes at Stop, without a last pass. The text after Stop is made as before and is the only
  one that stays. The preview gets a copy of the sound beside the files (`MeetingCopy`), with the same times. It runs in two
  loops with the one Parakeet of the app, so dictation and preview take turns.
- Its sound lies in temporary files without a name, 230 MB an hour for each track, which macOS frees at the end, also after a
  crash. It needs 2.6 GB free for two tracks and 1.9 GB for one. Below 1 GB it ends before the recording has to.
- A failed preview says “Live text stopped. The recording goes on.”, and starts again only with the next recording.

### Remembered voices

In the text of a meeting the user can tick “Remember for future meetings” for a named speaker, after that person agreed.
The app then asks, and stores a list of numbers made from the voice, the name and the date. From then on it compares
each new meeting text with the stored voices as soon as the text is ready, without a click, also after “Make Text” on an
older recording and when a saved text is opened. (If the voices cannot be opened, it does not try again by itself until the list or a tick of “Remember”
opens them, or the app restarts.) It only suggests: it asks “Sounds like …?”, and a speaker gets a name only after a click. With no
stored voice nothing is compared and the Keychain is not asked. Numbers are stored only after the user confirms. No sound
is stored.

- The file is `~/Library/Application Support/io.trusty.voice.mac/Voices/voices.sealed`, sealed with AES-GCM and excluded
  from the backup. Its key comes from a Secure Enclave key in the login keychain, so it opens on this Mac only. Without
  such a key nothing is stored.
- Each delete writes the file under a new key and destroys every other key. What a crash left goes at the next start if
  the file can be read; otherwise with “Delete All Voices…”, which removes the file and the keys. A disk snapshot can
  still hold an old file together with its key item.
- The limits are in `VoiceRules`: similarity 0.70, a margin of 0.15 and 60 s of own speech. They are careful guesses,
  not proven error rates.
- Deleting a voice leaves its name in the meeting texts, and the question before it says so.
- When the speaker model changes, the stored numbers are deleted; names and dates stay.
- A new Mac cannot read the voices. An ad hoc build can bring a keychain question after each rebuild.

## Speech engines

The pane chooses between Apple, the default, Parakeet and Whisper. Only the chosen engine is in memory. The app never changes the engine by itself.
Selecting, starting and dictating download nothing; a button with the size does, for Apple's model too.
Apple does not tell the size of its model.

Parakeet is NVIDIA's TDT 0.6B v2, English only, 464 MB. `ParakeetModel.current` is the one line that
changes it to v3 with 25 languages, 483 MB; change `../TrustyVoiceParakeet/Licenses/Parakeet-CREDITS.txt` and
`THIRD_PARTY_NOTICES.md` with it. The app checks the SHA-256 of all files after the download and before
each load. They are in `~/Library/Application Support/io.trusty.voice.mac/Models`, outside the backup.
Parakeet and Whisper keep the sound in memory and recognize it after Stop. A recording ends by itself after 60 minutes,
which are 230 MB, and its text is kept and not inserted.

Whisper is OpenAI's large-v3-turbo in the Core ML version of Argmax, 629 MB with its tokenizer. It writes the
language of the Mac and never translates. WhisperKit gets both from checked folders; its own loader would fetch a
missing tokenizer from the network, so the app does not use that loader.

Whisper invents sentences where nobody speaks. These rules stop them:

- WhisperKit's own limits: no-speech probability 0.6, mean log probability -1.0, compression 2.4.
- A recording in which no tenth of a second is louder than 0.003, where the wave is flat too, does not go to
  the model. The pane says that no words were heard.
- A part of the text is dropped when everything from its start to the start of the next part is at or below
  0.003. If only the place that Whisper names is that quiet, the words are kept, but uncertain.
- A part that is only "[Music]", "*sighs*", marks or dots is dropped, and "[Music]" at the start of a part.

Quiet sound never deletes words, it makes the text uncertain. The text is uncertain when nothing in the
recording is louder than 0.02 (the limit of WhisperKit's `EnergyVAD`), when a part is quieter than 0.02 and less
than a tenth of the loudest sound, or when a part is only words in round brackets. An uncertain text is kept, complete,
and not inserted. When the only doubt is quiet sound, the reason is "Too quiet".

There is one exception. The text of a quiet recording goes in without a question when its words are clearly above the background, Whisper was
sure at its first attempt, and there is no other doubt (`QuietSpeech`). It then has the same checks of the password field, the clipboard and the
target field as a loud one. Every other quiet text is kept, also when Whisper gives a number that is missing or makes no sense.
`scripts/remote-model-test.sh measure` prints the numbers for the limits. The rule is for Whisper only: Apple and Parakeet report no doubt, so
their text goes in at every loudness, as before.

Known risk: rarely, a sentence that nobody said can be inserted. Command-Z removes it in most apps.
The limits of the rule are starting values until they are measured with the real Whisper.
A quiet recording over 30 seconds can go in incomplete, because Whisper may leave out an unclear part without telling the app.

Whisper takes 30 seconds at once, and WhisperKit's own cut between two windows can lose a word. So the app cuts a
recording over 30 seconds itself, in the middle of a silent pause: at least 0.2 seconds at or below 0.003. It takes
the widest pause in the second half of each window. If a pause goes on after the 30 seconds, it cuts there.

Known limit: when more than 30 seconds have no such pause, because the user speaks on or the room is louder than 0.003,
WhisperKit cuts this stretch by itself, and a word can be missing. The text is then kept and not inserted, and its reason
says that words may be missing.

Known limit: WhisperKit itself can skip a very unclear stretch of the sound, up to 30 seconds, and it does not
tell the app. Such words are missing without a message.

For another engine, add a case to `EngineID` and to `Engines`, and a `Recognizer` with a `ModelManifest`.

## Own words

`Vocabulary` puts the user's spelling in place of the spoken forms that they entered, for each engine, before the insertion. The
field, the kept text and the past texts get the same text. Nothing is guessed, and the word boosting of FluidAudio is not
used, because it can replace words that nobody entered.

- Only whole words, in any case, in one pass, the longest form first. A hyphen, an apostrophe or a dot inside a word belongs
  to it: "cat" leaves "cat-like" and "cat.com" alone. "cat's" counts as "cat". A phrase also matches over a line break.
- A form that has another meaning, such as "cloud" for "Claude", is replaced everywhere. The app cannot tell the two apart.
- The list is `~/Library/Application Support/io.trusty.voice.mac/Words.json`. When it cannot be read, dictation goes on
  without it and the file stays; "Start a New List" gives it another name and deletes nothing.
- Texts of opened sound files are not changed.

## Calls from other apps

`Resources/TrustyVoice.sdef` has one command, and this build refuses every call: 10001, or 10003 when the caller cannot be
identified. It opens no file. `Sources/ScriptGate` reads from the token of macOS which program sent the event. When the
dictionary cannot be loaded, every caller gets 10003 and the log gets the line `scriptDictionaryMissing`. The design is
`docs/specs/trusty-voice-mac-scripting.md`. `scripts/script-gate-check.sh <tar> <sha256>` tries the gate with real programs
on another Mac; it never starts Trusty Voice and never makes macOS ask.

## Two apps with the same shortcut

Measured on macOS 26.6 with `RegisterEventHotKey` in two processes:

| First app | Second app | Answer to the second app |
| --- | --- | --- |
| ordinary | ordinary | accepted |
| ordinary | exclusive | accepted |
| exclusive | ordinary | accepted |
| exclusive | exclusive | refused, -9878 |

So an app cannot see most clashes. Trusty Voice registers exclusively. Apple's header says that only
the exclusive owner then gets the key; an app that watches the keyboard another way still reacts.

## Insertion

One Command-V, never a second try. The text goes only into the field that had the focus at the start.
When the app in front does not say which field has the focus, it is asked again for up to a second before the key press.
The old clipboard comes back once the field changed, or after five seconds.
It stays on this Mac then, so Universal Clipboard no longer offers it to other devices.

Sleep, a dark or locked screen or another user ends the recording. The text is kept, hidden and not listed, because nobody can tell then whether a password
field had the focus. Copy has it.

The log of macOS, subsystem `io.trusty.voice.mac`, category `dictation`, says why a text was kept: also the cause of a missing
field, each rule that made a text uncertain, and a press of the shortcut that did nothing. It has fixed names and numbers only.
For each dictation with Whisper that has a text, one more event has rounded numbers: how loud the sound and its background were, how sure Whisper was,
whether the text went in, and what the rule for quiet speech says. There is none when a password field was or may have been near.

## The wave

`ScopeTrace` is the picture of the sound for the upper half of Mini; `ScopeWave` is the wide one. Both read `DictationController.scope`.

- The tap copies each buffer once. The recognition gets every copy. The picture has its own task and keeps two waiting
  buffers at most, so it can miss sound but never delay it. It is not part of the recognition.
- `SoundAnalyzer` measures 1024 samples after each 512: loudness and the shares below 500 Hz, up to 2.5 kHz and up to 8 kHz.
- `StandingWave` makes the shape. Louder is larger, on a fixed scale up to a soft limit inside
  the frame: speech at -42 dB fills 31 % of the height, at -34 dB 77 %, at -18 dB 94 %. Low sound is violet with few
  wide arcs, middle sound cyan with more, high sound pink to gold with fine ripples. Room noise is a flat line.
- It draws at most 30 times a second, and not at all in a hidden window or about 0.6 s after the last sound arrived.
- With Reduce Motion it draws once per buffer, without swing or glow. A broken line means that nothing is recorded.

From the end of a recording until the text is pasted, level lines turn in the place of the wave as on a tube that lies on its side
(`PasteBand`). The word is "Writing", and "Pasting" only from the moment macOS took Command-V. The tube has 18 lines and turns once in 2.4 seconds, up at the front. At most nine are drawn: bright and thicker in
the middle, half as bright and thinner at both edges; the far side is not drawn. The lines have the same middle as the wave (`StandingWave.point`). In Full
they are as high as the wave, 64 points; in Mini they have 70 percent of its 82 points, 57.4 (`PasteLines.miniHeight`). In Mini both ends of each line
meet the inner edge of the ring at every height (`FaceLayout.linesRadius`); the wave keeps 5 points more away from it, because of the red edge. The whole tube is there in the first picture after the wave, and it turns on without a new start, however
long the writing takes. Without a paste (a kept text, nothing heard, an error, a cancel) the lines go at once. The Insert button of a
kept text shows them from Command-V on; a copy shows none. The question for a password field at the stop runs beside the main
thread, so an app that hangs does not hold the lines. With Reduce Motion seven lines stand still, from edge to edge.
When the text arrived the app is idle at once, and the last lines rise out within half a second. A new recording ends that.

`PastePictureTests` draws the band while it records, writes and pastes, for a kept text and with Reduce Motion into PNG files, when
`TRUSTY_VOICE_PICTURES` names a folder. Without that it does nothing.

`scripts/remote-scope-preview.sh <tar> <sha256> <new folder>` draws silence, room noise,
quiet, normal and loud speech, a hum and an "s" into two PNG files.

## Past transcriptions

The pane lists finished dictations, also those that were not inserted. They are in memory only: at most
50 texts and 100,000 characters. A cancelled dictation is not listed, nor one where a password field had the focus, or
an app protected the keyboard, at the start, the stop or the insertion. The check at the stop asks macOS twice beside the main
thread. An error, a first answer later than a fifth of a second, a key press or click before it, another field or app at the end, or a recording that ended by sleep, a dark or a locked screen counts as a password field
(`passwordUnknown` in the log): a text that goes in is still inserted, but not listed, and a kept text is hidden and can be copied. An app that
answers that it has no field, as the desktop does, counts as no password field. Each entry shows its engine and the time from Stop to the text. "Copy Last Text" copies the newest entry.

Two exceptions: without an answer the text is still listed when the Accessibility permission is missing, or when the app in front does
not answer in time at the start or just before the insertion. The protected keyboard is read there too, and then the text is private.

Two blind spots: a password field that had the focus only in the middle of the recording, and a field that does not say that it is
one, such as a password prompt in a terminal.

Three rare cases in the moment around the stop are not seen either, unless the keyboard is protected at the stop: an app moves the
focus by itself before the first answer, the user clicks there with another button than left or right, or leaves the field with a key
before this app has handled the stop.

The shortcut starts a new recording while a kept text waits, if that text is in this list at that moment. If it is not,
because a password field was near or the user removed it, nothing starts, and Mini, Full or the notice says so. The Start button and the menu always
ask for the kept text first. A text that was copied with its own Copy button holds up none of them and gets no orange point. The list marks each text that was not inserted. One that made room for a new recording has an orange point
until it is copied or removed: the limits of the list do not touch it, and a quit asks for it. Nothing inserts it later.

## Apps with web content

They show their fields to other programs only when asked. The app's class in its Info.plist
(`NSPrincipalClass`) decides how, so apps built like Chrome, such as Codex, need no entry in a list:

| App class | How it is asked | Longest search |
| --- | --- | --- |
| Chrome's (`BrowserCrApplication`) | its role is read; after 0.6 s without a field `AXEnhancedUserInterface` | 4 s |
| Electron's | `AXManualAccessibility` | 4 s |
| this app | not at all; it reads its own window directly | 1 s |
| any other | as Electron | 1 s |

Chromium waits two seconds after `AXEnhancedUserInterface`. That switch can disturb window managers, so
it comes second. A field that shows after the first second counts only when nobody clicked or typed since
the start. In a window of this app that holds from the first moment, because a click there can open a name
field. When no field is found, the notice, Full and the log name the case without any text of the app; Mini says only that none was found.

## Permissions

The microphone, asked at the first recording. Speech recognition, asked at the first conversation. The sound of another
app, asked when a meeting is first started in the Beta section. Accessibility, which the user switches on in System Settings.
The ad hoc signature changes with each build, so both must be allowed again after a rebuild.
`TRUSTY_VOICE_SIGN=developer scripts/build.sh <stage>` keeps them; macOS may ask once for the key.
