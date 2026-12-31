# Trusty Voice

A small iOS app on top of [TrustyVoiceKit](../TrustyVoiceKit/README.md). It is a proof of concept with three modes:

- **Dictation:** speech becomes text that you can edit, copy and share.
- **Conversation:** after Start you only speak. Each finished turn is sent once, by itself. The reply comes from your
  default assistant on your Mac. Without a paired Mac this mode does not listen; it says how to pair.
- **Meetings:** records a meeting to files on the phone, to play or delete there. On iOS 26 and
  later it can make a transcript with speaker labels.

Speech is recognised on the device only. The app uses the network only to reach a Mac that you paired. If you turn on
the Marin voice, that Mac sends the text of the answers to OpenAI, which makes the voice. The only
download is one that you tap: iOS then gets Apple's speech files for transcripts. Dictation and conversation save
no sound and stop when the app leaves the screen. A meeting goes on then, and with a locked screen.
It needs iOS 18; transcripts need iOS 26. It depends on TrustyVoiceKit and, for speaker labels, on FluidAudio. It also
compiles four files of Trusty Assistants unchanged: pairing, request signing, sign-in window and identifiers (see
`project.yml`).

## Build

Needs Xcode and [XcodeGen](https://github.com/yonaskolb/XcodeGen). Run in this directory:

```bash
scripts/speaker_models.sh fetch   # see "Speaker models"
xcodegen generate
xcodebuild build -project TrustyVoice.xcodeproj -scheme TrustyVoice \
  -destination 'platform=iOS Simulator,name=iPhone 17' -derivedDataPath <dir>
xcodebuild test -project TrustyVoice.xcodeproj -scheme TrustyVoice \
  -destination 'platform=iOS Simulator,name=iPhone 17' -derivedDataPath <dir>
```

The first build needs a network for FluidAudio. These tests use fakes, except that `FluidSpeakerSourceTests` runs the
real speaker models on generated sound; it needs a simulator with iOS 26 or later. Do not tap Start in the simulator: opening the microphone there can end the app.

One UI test, `MeetingUITests`, does open the simulator's microphone. It needs an iPhone simulator in English and a
fresh install. It answers the microphone question if iOS asks it:

```bash
xcrun simctl uninstall <simulator id> com.example.trusty-voice   # or your TV_BUNDLE_ID
xcodebuild test -project TrustyVoice.xcodeproj -scheme TrustyVoiceUI \
  -destination 'platform=iOS Simulator,id=<simulator id>' -parallel-testing-enabled NO -derivedDataPath <dir>
```

For a device, put `DEVELOPMENT_TEAM = <Apple Team ID>` in the untracked `Config/Local.xcconfig` and run the
`TrustyVoice` scheme from Xcode. `TV_BUNDLE_ID` in `Config/Shared.xcconfig` is a placeholder. An upload to
TestFlight needs `TV_BUNDLE_ID = <real id>` in `Config/Local.xcconfig` too; without it the archive builds with
the placeholder and Apple refuses it.

The app icon comes from [trusty-voice.svg](../Artwork/trusty-voice.svg). After a change, make the PNG again.
It must stay without an alpha channel:

```bash
rsvg-convert -w 1024 -h 1024 ../Artwork/trusty-voice.svg \
  | magick - -alpha off -strip PNG24:Assets.xcassets/AppIcon.appiconset/Voice.png
```

## Conversation

- A turn ends after 1.8 s of silence (`ConversationModel.turnSilence`). This value is to be tuned on a real iPhone.
- These turns are not sent by themselves. They stay as cards with Send and Discard: an incomplete turn, a possible echo,
  a turn that repeats the reply, and a turn that came or still waited when the conversation ended.
- A card is sent only by a tap, also after a new start.
- Turns are sent in order, one at a time. The next one is sent when the answer before it is here or has failed. An answer
  that is being spoken is heard first, unless you interrupt it.
- New words replace an answer that has not begun to play. It stays as text with the line "Not spoken, because you went on.
  An action already started for it is not undone." Only the answer to your newest turn is spoken. Nothing is cancelled on
  the Mac. A noise or a card does not replace an answer.
- A turn that is "yes", or "yes" and one more word, or a decline with the key of a proposal, does not replace an answer
  that has not begun to play: the answer is spoken, and the turn becomes a card with "Not sent: said before the question".
- A tap on Send stops an answer that the voice already has. An answer that is still awaited is spoken first.
- Stop gives up on a missing answer at once, and the app does it after 5 minutes (`ConversationModel.answerLimit`). The
  task of the `ReplySource` is cancelled, and an answer that comes later is ignored.
- When no answer comes, the turn becomes a card. The card says "Sent, but no answer came" if the turn was sent or may
  have been, otherwise "Not sent". It is not sent again by itself.
- A paired Mac that is locked is unlocked at Start, before the microphone opens. If that fails, it stays closed.
- When a turn finds the link to the Mac locked or lost, listening ends with one message. The turns that wait stay as cards.
- A lock closes the microphone at once, also while nobody speaks and during a wait. One message says why, and the words stay.
- Without a paired Mac the screen says how to pair, and "Pair with your Mac" takes the place of Start and Start waiting.
  The microphone stays closed, and the app never answers with your own words.
- When the pairing is removed during a conversation or a wait, listening ends with one message. The words stay.
- Answers are spoken by Marin, an AI voice from OpenAI, if you said yes to it. See [The Marin voice](#the-marin-voice).
- If you choose the Apple voice, the best one that is installed for your region speaks: Premium, then Enhanced, then the default.
  Without one, another region of the language is used (not for Chinese). Without any, answers stay text.
  The screen names it. The app downloads no voice; iOS Settings > Accessibility > Read & Speak > Voices does (Spoken
  Content before iOS 26). A voice that was removed gives way to the next best one.
- Listening goes on until Stop, an error, another tab, or the app leaves the screen.

## The Marin voice

- **Your word first:** before the first start the app asks once. Without a yes it sends no request for a voice. The switch
  "Marin voice" on the page "Your Mac" changes it at any time; the change counts from the next answer on.
- **What goes where:** the app sends the text of the answer to your Mac, and your Mac sends it to OpenAI. The key for OpenAI
  stays on the Mac. The sound of your own voice stays on this device.
- **Voice settings** (page "Your Mac", only with Marin). "Set exactly": the pace, 80 to 120 %, which is a faster or slower playback of
  the finished sound and does not change how Marin composes a sentence; and an extra pause between sentences, 0 to 1000 ms.
  "Asked of Marin, not certain": the tone. A change counts from the next answer on, the values stay after a restart of the
  app, and "Reset all to today" takes them back. With nothing changed the request is byte for byte the one without settings.
- The Mac's voice service must know the settings. The app asks it (`GET /api/speech/controls`) when a changed setting or the
  page first needs it in a session, and sends only what the Mac named. When the service is too old or does not answer, the settings are off, a line
  says why, and Marin speaks as before. To update the service, run its installer on the Mac again (see
  [Mac service](../iPhone/README.md#mac-service)). After a missing answer only opening the page asks again.
  A saved value that the Mac does not offer is named on the page and not sent.
- **Compare** plays one fixed phrase twice: as today, then with your settings. Both sounds are loaded first. It makes two voice
  requests, no turn, and does not open the microphone. It needs your yes to Marin and the unlock, and it ends with Stop, when
  you leave the page, when something starts to listen, or with a lock. The sounds are deleted at its end,
  and after a crash at the next start of the app. A sound longer than 60 s ends it.
- **One request for each answer** (`POST /api/speech`), signed as the turns are. When a turn is sent, the app also asks the Mac to
  get a connection ready (`/api/speech/prepare`, without any text); the Mac drops it after 30 s.
- The screen says that the answer is being prepared until the first sound. New words replace it as before.
- **After your yes only Marin speaks.** The app never changes to an Apple voice by itself. The line on the Conversation
  screen names the voice.
- When there is an error or no sound within 6 s (`AnswerVoice.patience`), nothing speaks. A message says why and offers
  "Retry", the text stays, and listening goes on. Retry makes one request for the voice; the assistant gets no new turn.
  Nothing repeats by itself, and a new question takes the place of the answer.
- The Mac makes two spoken answers at a time for all devices; when it is busy, the app tries once more within the 6 s, unless
  you turned Marin off meanwhile.
- If the sound breaks off or has a gap, a line under the answer says "Part was not spoken. Read it above." When the sound is over,
  a message offers "Play from the start".
- Stop, an interruption or a replaced answer closes the request. The next one starts only after that.
- If the session with the Mac has ended, the app locks and listening ends. Retry then asks for the unlock, starts the
  conversation again and plays the answer. Words that you were saying become a card.
  A tap on Retry closes an open page, such as "Your Mac". In another tab it opens the Conversation tab first and ends a dictation, whose words stay. During a meeting
  the conversation does not start; the meeting goes on, and Retry stays.
- An answer over 9000 bytes of text, about ten minutes of speech, is not spoken. The message asks you to read it, without a
  Retry. The reason is the cost of the voice, and the memory: the sound of ten minutes takes about 58 MB.
- When the app is locked or leaves the screen while an answer is prepared, nobody speaks it. Its text stays.

## Wake phrase

"Wait for “Hey Trusty”" on the Conversation screen is off until you turn it on. It then shows "Start waiting".

- **One tap, one wait.** Only a tap on Start waiting opens the microphone. After the conversation, or after anything that
  ends the wait, the microphone stays closed until the next tap.
- A locked Mac is unlocked before the wait starts.
- While it waits, the top bar says "Microphone on, waiting for “Hey Trusty”". Nothing said before the phrase is shown,
  kept, logged or sent. Speech is recognised on the device only; if that is not possible, a message says so and the microphone stays closed.
- Say the phrase after a short pause, not inside a sentence. "Hey Trusty, what is on my calendar" is sent as "what is on my
  calendar". From then on the rules above apply to each turn.
- The first turn is sent by itself only when the recognizer's final result still holds the phrase. Otherwise it is a card.
- **After the phrase the app listens until Stop**, an error, another tab or leaving the app. There is no time limit, and
  the screen stays on meanwhile. Tap Stop if the conversation starts when you do not want it.
- The phrase is not tied to one voice. This app is silent during the wait.
- The app keeps the screen on from the tap until the microphone closes, because a locked screen would end the wait. This
  uses battery.
- Stop, another tab, leaving the app, an interruption or a lost audio device ends the wait. A message says why,
  except after Stop or a change of the tab.
- The session with the Mac still ends after an hour. A first turn after that becomes a card, and listening ends.
- The phrase is English. With another device language it may not be recognised.
- [TrustyVoiceKit](../TrustyVoiceKit/README.md#wake-phrase) lists what a long wait can miss.

## Audio log

About > Audio log shows the reason of each route change and the cause of each end of listening, since the app was opened.
Share sends the lines. The system log has the same lines, in the category `audio`. They hold no spoken words and
no names of audio devices, only their kinds. The names are on the screen only, because they can name a person.

"The audio device changed while listening" shows only for the mode that listened. A route change by the app's own
category, or one that leaves no input, does not set it.

## Your Mac and its assistant

- **Pair:** on the Mac, open Paired Devices in Trusty Assistants and tap Pair device. In Trusty Voice, tap the Mac
  symbol, then scan the code or paste it. The app shows the address in the code. It stores and sends nothing before you
  confirm that address; pair only if it is your Mac's. Compare the characters and approve on the Mac. Do not use the
  Camera app: the code is a `trustypair://` link, and that belongs to Trusty Assistants. The Mac app shows the code only as a
  picture; `mobile_gateway.py invite` prints it as text.
- **Unlock:** Face ID or Touch ID, once for each session. The app locks when it leaves the screen, and a session ends
  after an hour. After that, tap Unlock or start a conversation.
- **Stored:** one Keychain item of this app, only on this device: the address of the Mac, the key (bound to the Secure
  Enclave) and, while the pairing is not finished, the token of the code. Remove the pairing to delete it, and
  revoke the device in Paired Devices on the Mac.
- **Sent:** the text of a turn, when it ends or after a tap on Send, and with Marin the text of each answer and the voice settings that you changed; never sound. The app makes one new chat with the assistant that
  the Mac names as `default`, and uses it until the app ends or the pairing is removed.
- **Once only:** a turn is posted at most once. If the connection fails during the post, the app says "Not confirmed".
  If it fails later, or is silent for a minute, the app says that no complete answer came back. The Mac itself gives up
  on an answer after 3 minutes and says so.
- **Cancel the request**, Stop, the limit for an answer and leaving the app stop the assistant on the Mac too. When the
  app leaves the screen, it locks at once and asks iOS for up to 3 s to send the cancel. Without a connection, or if iOS
  gives less time, the assistant can work on. Lock does not cancel: the answer is then in
  Trusty Assistants.
- **Approvals:** spoken approval is off. The app does not send a turn that is "yes", or "yes" and one more word. Nor does
  it send "decline", "cancel" or "no" with the key of a proposal, such as "no pa-3f9c0a12be"; "no thanks" is sent.
  Send does not change that. Approve or decline actions in Trusty Assistants or on the Mac.

## Meeting recordings

- Before the first recording the user confirms a notice (`MeetingNotice`).
- A bar above all tabs shows the state, the recorded time and Stop. "Recording" shows from the first
  sound in the files. Until then the bar shows "Starting the recording". After 3 s without sound it shows
  "Waiting for sound from the microphone". After 30 s in which nothing was saved the recording ends with a
  message. This also limits the sound that waits in memory. Only "Paused" says "Not recording".
- Files are WAV, 16 kHz mono with 16 bits: 115 MB an hour. WAV needs no encoder that holds sound back, and a crash
  can only make the lengths in its header wrong. A new file starts every 5 minutes (9.6 MB). A short gap can be
  heard there while playing; nothing is missing in the files.
- Sound is written about ten times a second. The header is made true and the file is put on the disk every 2 s.
- After a crash the app closes an unfinished recording when it is opened again, and says so. Recording can start
  after that.
- An interruption shows "Paused". The recording goes on when iOS says so. Otherwise a message and Resume show.
  The message goes as soon as the recording is resumed or ends.
- A meeting stops the other modes when it starts. While it runs, they refuse to start.
- Files are in `Application Support/Meetings`, one directory for each recording: excluded from backup, not in
  the Files app, never shared. Their protection class is `completeUnlessOpen`. It lets the app create and write
  files while the phone is locked. A closed file can be read only after unlocking. The app reads the class of each
  new file back; with another one the recording ends with a message. The simulator does not check this.
- Deleting the app deletes its recordings.

## Transcripts

- Only a tap on "Make a transcript" starts one. It has progress and Cancel. One is made at a time, and a recording
  that starts ends it. The code is in `Sources/Transcript`.
- Words come from Apple's `SpeechTranscriber` (`AppleWordSource`), on the device only. It needs iOS 26 and hardware
  that supports it. Elsewhere the screen says why there is no transcript; recording works as before.
- Apple's speech files for the language may be missing. The screen says so. Only "Download Apple's speech files"
  downloads them. It needs a network, Apple sets the size, and iOS may remove
  the files later and ask for them again. The screen says all of this.
- Each word goes to the voice that speaks for the longest part of it. The voices are "Speaker 1",
  "Speaker 2" and so on, in the order of their first words. A word without a voice shows "Speaker not known".
- Both engines read one temporary WAV file with the whole meeting, because voices cannot be matched between files.
  It takes as much space as the recording. It is in `Meetings/transcript-work`, with the protection class of the
  recordings and outside the backup. It is removed at the end, after a failure or cancel, and at the next start
  after a crash.
- A missing or damaged file becomes silence of the same length, so later times stay correct. The transcript names
  the gap. The number of files is stored when a recording ends, so files that are missing at its end are named too.
  It is not known for a recording from an older version or one that a crash ended: a lost end stays unnoticed there.
- The transcript is `transcript.json` in the directory of the recording. It goes when the recording is deleted.
  The recording is never changed.

### Speaker labels

Speaker labels need iOS 26, because the words do. Below it no speaker model is loaded.

- `FluidSpeakerSource` runs [FluidAudio](https://github.com/FluidInference/FluidAudio) 0.18.8 on the device. The
  project pins this exact version. With the package trait `Diarizer` alone, its text-to-speech parts and a prebuilt
  binary stay out. Xcode and XcodeGen must know package traits in a project; 27.3 and 2.49 do. A test finds the parts
  that older ones would add.
- The app uses only the models that are in it. It never calls FluidAudio's own loader and also switches its downloads
  off. Before each use it compares the files with their checksums.
- With a missing or damaged model, or another failure, the transcript is kept without labels and a message shows.
- The words are stored before this step starts, in `transcript-new.json` beside `transcript.json`. If iOS ends
  the app in it, the next start shows them and says that the labels are missing. "Add the speaker labels" then makes
  only the labels. The labelled transcript replaces the other one in one step. Cancel puts back what was there before:
  the earlier transcript, or none.
- Windows of 10 seconds go through the models in groups of 8. The work is not on the main actor. FluidAudio keeps its
  results until the end, so the memory grows with the length: by a reading of its code about 200 to 250 MB for each
  recorded hour in total, plus the models. This is an estimate, not a measurement. No limit is set for very long
  recordings.
- Cancel, or a recording that starts, ends it after the current group. The last step, which joins the voices, is not
  interrupted; its result is then thrown away.
- FluidAudio gets samples, not a file.
- The labels are estimates. Short remarks and people who speak at the same time can get the wrong one.

### Speaker models

`SpeakerModels/` is about 22 MB and not in git. Get it once in each checkout, before the first build:

```bash
scripts/speaker_models.sh fetch   # needs a network only when a file is missing or wrong
scripts/speaker_models.sh check   # no network; each build of the app runs this and fails with it
```

- The files come from `FluidInference/speaker-diarization-coreml` at the revision in the script. `SpeakerModels.sha256`
  has the checksum of every file, taken from `provenance.json` there. A wrong, missing or additional file is an error.
- `fetch` replaces only the files in that list. With any other file in `SpeakerModels/` it names the file and stops
  before it changes anything. An interrupted `fetch` is repaired by the next one.
- For new models change the revision and the checksums together, and read the notices again.
- The notices are in `Licenses/`, and the app shows them under "About and licenses". They are unchanged copies from the
  sources, apart from `SpeakerModels-CREDITS.txt`, which is ours.
- The models are under CC BY 4.0. Before the app is published in a store, compare the terms of the store with section
  2(a)(5)(B) of the licence.
- FluidAudio has no privacy manifest. Its source reads the free disk space in a speech recognizer that this app does not
  use. Look for a message about `NSPrivacyAccessedAPICategoryDiskSpace` after an upload.
