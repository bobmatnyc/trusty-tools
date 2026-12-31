# TrustyVoiceKit

Swift package with the voice engine shared by the Trusty Voice and Trusty
Assistants iOS apps. It does three things: a two-way voice conversation, dictation, and the streaming capture
under them.
iOS 18 and macOS 15, Swift 6, no dependencies. On the Mac there is no audio session: `session:` has no effect there
(`MacAudioSession.swift`). The tests run on iOS.

## Conversation

```swift
let conversation = VoiceConversation(recognizer: AppleSpeechRecognizer(locale: locale),
                                     speech: AppleSpeechSource(locale: locale))
let events = try await conversation.start()    // asks for microphone and speech permission
for await event in events { /* .turn(turn): the app decides, then conversation.speak(reply) */ }

// from another task
await conversation.stopReply()                 // silences the reply and listens
await conversation.stop()                      // ends everything
```

- `.microphone(isOpen:)` says when the microphone opens, before the first `.listening`, and when it is
  known to be closed, before `.ended`. Show a recording sign from it. When closing fails or takes more than
  2 s, no closed report comes and the outcome in `.ended` has a `releaseError`. Keep showing then that the
  microphone may still be on. `waitUntilClosed()` returns when a late closing is over.
- 1.35 s of silence ends a turn. `turnSilence:` sets another value; keep it under 2.5 s. Turns follow each other until the conversation ends.
- `turn.mayBeEcho` marks words that may be the end of the reply. The package never sends or drops them.
- `speak` takes a whole text or a stream of parts. A failed part comes as `.replyPartFailed` and the
  next one is spoken. Three failures in a row, or two time-outs without a spoken part between them, end the reply.
- A reply that nobody could hear never ends as `.finished`. Its outcome has `unheard`: the output is muted, at volume zero or gone, the voice made
  no sound, or no end of the sound was reported within its length plus 5 s. `localizedDescription` is a sentence with the name of the output. Call
  `speak` with the same text for another try; the package sends nothing. It never changes a volume. A speaker lost during a reply is named as the one
  on which that reply began, also when macOS already uses another one.
- `output` is the output as it is now, read again at each tick (65 ms). Read it when `.microphone(isOpen: true)` comes. What a device does not tell stays nil
  and stops nothing. On the iPhone all of it is nil. A speaker that is turned down at its own knob is not known.
- The user can interrupt: 0.12 s of voice pauses the reply, and words that are not its own end it. The
  first word is kept. Without them the reply goes on after 0.7 s without a voice, at the latest after 2 s.
- A short word spoken over a reply stops it but has `mayBeEcho`, because it can be the reply itself.
  The mark goes when more words follow. An echo that the recognizer reports late can still miss the mark.
- A reply waits for a turn that the user has begun. When that turn is complete and has no mark, the reply ends with
  `.replaced` and is never heard. A noise, or a turn that is marked or not complete, only delays it. So does a turn
  whose words `keepsReply:` names: use it for words that your app does not answer.
- Speech is recognised on the device only. When the device does not support the locale, the conversation
  ends at once with `.listening(.onDeviceRecognitionUnavailable)`. `allowsServerRecognition: true` lets the
  recognizer send audio to Apple's servers.
- `isRunning` is false as soon as a run is over. `.ended` can come up to 2 s later, when the audio is closed. Ask it
  before you send a turn without the user.
- After cancelling the task that reads the stream, `stop()` waits until the audio is closed.
- An interruption or a lost audio device ends the conversation with its cause. The microphone and the
  player are off then; the app calls `start()` again to go on.
- `AppleSpeechSource` speaks with the best installed Apple voice of the user's region: Premium, then Enhanced, then the
  default. Without a voice for that region another region of the language counts, but never for Chinese. Without any it
  throws `.noVoice`. `AppleVoice.inUse(for:)` names the voice. Novelty and personal voices are never chosen.
- A voice of your own implements `SpeechSource`.
- With `session: .appOwned` the app activates `.playAndRecord` with `.voiceChat` before `start()`.
- On a Mac take `PausingConversation`: it closes the microphone while another app records, sends `.paused(OtherRecorder)`, and
  hands out no turn for those words. `.listening` ends the pause. When macOS does not say who records, the conversation ends.
- `sounds()` gives the sound of whoever is heard now, for a picture only.
- A conversation needs the system's echo cancellation and does not start without it. `echo: .headphones` and
  `echo: .noInterruption` start without it. With the second one the microphone's sound counts as silence while a reply plays.
- On a Mac both sides of the voice unit get one format after voice processing is on (`VoiceSetup`). A start that fails is tried once more with
  one channel at the microphone's rate. A failure is logged with the numbers of the formats.
- Do not run it at the same time as a `Dictation` or a `StreamingCapture`.

Known limit: when a reply ends without a pause, up to 0.3 s of the user's voice just before its end is not
recognised. A first word that begins there can be lost.

### Wake phrase

```swift
let events = try await conversation.start(waitingFor: .heyTrusty)   // .waiting, later .listening
```

- `.waiting` comes instead of the first `.listening`. The microphone is open then. Show that state apart from listening.
- The accepted forms are in `WakePhrase.heyTrusty.forms`. They count only at the start of what is said after a pause of
  0.7 s, not inside a sentence.
- After the phrase `.listening` comes and the same recognition goes on. The words after the phrase are the first turn,
  without the phrase. Later turns need no phrase, and a phrase in them stays in the text.
- Nothing said before the phrase leaves the package: no event, no turn, also after `stop()` or a failure.
- `.waiting` can come again before the first turn, when the recognizer corrects itself and the phrase was not said. Then
  forget the text so far. A reply that has not played ends before it, with `.stopped`. Words after a phrase that was corrected by mistake are lost.
- The first turn is complete only if a final result held the phrase. Without one, for example when it takes more than
  0.35 s, the turn has `isComplete == false`. Later turns are not affected.
- Such a run is recognised on the device only, also with `allowsServerRecognition: true`.
- `speak` throws `.notRunning` during the wait, so the app's own voice cannot say the phrase to itself.
- The wait has no time limit. It ends as a conversation does, and only a new `start(waitingFor:)` waits again.
- It keeps at most the words of one request, which lasts under a minute, and about 1 s of sound.

Known limits: a pause, or 50 s of silence, starts a new recognition request with the last 0.6 s of sound. A phrase that
the old request had not reported by then can be lost. After 58 s of speech without a pause the request changes inside
the sentence, and the phrase counts again only after the next pause. In steady noise the phrase counts again 1.5 s
after the last new word. The user has to say a missed phrase again.

## Dictation

```swift
let dictation = Dictation(recognizer: AppleSpeechRecognizer(locale: locale))
let events = try await dictation.start()   // asks for microphone and speech permission
for await event in events { /* .listening, .text(all words so far), .ended(outcome) */ }

// from another task
let outcome = await dictation.stop()       // waits up to 1.2 s for the last words
```

- `.microphone(isOpen:)` works as in a conversation.
- Show that dictation listens only after `.listening`, which comes once audio has arrived.
- `.ended(outcome)` is always the last event. The outcome holds the text so far and, after a
  failure, the error. `isComplete` is false when the end of the audio or the last result is missing.
- Silence never ends dictation. An interruption or a disconnected audio device does.
- The app decides what to do with the text, including when to send.
- Keep a reference to the `Dictation` while it runs.
- Cancelling the task that reads the stream discards the text, unless a `stop()` already waits for it.
- `releaseError` in the outcome says that the microphone or the audio session was not released.
- After a new `start()`, an end before the permission answer waits up to 2 s for the microphone of the
  dictation before it, if that is still closing. If that takes longer, the outcome has a `releaseError`.
- When closing the microphone failed after its reader was cancelled, the next outcome tells it once in its `releaseError`.
- Info.plist needs `NSMicrophoneUsageDescription` and `NSSpeechRecognitionUsageDescription`.
- Dictation may use Apple's servers when the device does not support the locale. To prevent that, pass
  `AppleSpeechRecognizer(locale: locale).onDeviceOnly()`.
- Another speech engine implements `DictationRecognizer`, in its own target if it has dependencies.
- An app that owns the audio session passes `capture: StreamingCapture(session: .appOwned)`. An
  app with its own audio engine passes `audio:` with a `DictationAudio`.

Known limit: after about 50 s a new recognition request takes over, in a pause if there is one.
A word that the old request had not yet reported then can be lost.

## Streaming capture

Microphone in, ordered 16 kHz mono Float32 chunks out.

```swift
let capture = StreamingCapture()
let events = try await capture.start()   // asks for microphone permission
for await event in events { /* .audio, .interruptionBegan, .failed, .stopped … */ }

// from another task
let summary = await capture.stop()       // the last audio is in the stream first
```

- After `.interruptionBegan` the capture is paused. The app calls `resume()` or `stop()`.
- `.inputRestarted` comes after a successful `resume()`, before any new audio. It also comes after a change of the
  input hardware, without a pause.
- The app decides what to do with the audio, including when to send. No send policy lives here.
- The app's Info.plist needs `NSMicrophoneUsageDescription`.

## Audio session ownership

An app has one shared `AVAudioSession`, so exactly one side owns it. The app chooses:

- `StreamingCapture()` or `StreamingCapture(session: .managed(configuration))`: the capture
  configures and activates the session on start and restart, and releases it at the end.
- `StreamingCapture(session: .appOwned)`: the package never configures, activates or releases
  it. The app activates a category that records before `start()` and before `resume()`, and
  releases it after the capture ends.

Decision: an app that also plays audio by its own means uses `.appOwned`. Trusty Assistants does, because its
`PhoneAudioRoute` already sets `.voiceChat` and tracks who may release the session. A
capture-only app uses the default, `.managed(.recording)`.

## Test

The tests use fakes. They never open the microphone or call a live recognizer.

```bash
xcodebuild test -scheme TrustyVoiceKit \
  -destination 'platform=iOS Simulator,name=iPhone 17' -derivedDataPath <dir>
```

`theRealVoiceEndsSoonAfterItsSound` makes the sound of three sentences with the real Apple voice and plays nothing. It fails on a system without
an English voice.

Everything that sounds in `VoiceEngine`, how the voices of `AppleSpeechSource` sound, opening the microphone in `MicrophoneSource`, the permission questions and live recognition in
`AppleSpeechRecognizer` have no automated test. They need a real device.

## Origin

The conversation derives nothing from Muesli.

The transcript rules in `HeardText` and `DictationTranscript` come from Trusty Assistants, in this
repository (`assistants-app-native/iPhone/Views/PhoneVoiceTurn.swift`), and so do the rules for turns, echo
and failed parts. Trusty Assistants is MIT, Copyright (c) 2026 Bob Matsuoka, in [LICENSE](../../LICENSE).

`StreamingCapture`, `SpeechResampler`, `MicrophoneSource` and `AudioSessionPolicy` derive from Muesli for iOS:

- Upstream: https://github.com/Muesli-HQ/muesli-ios
- Base commit: `38739a0b0f5b5e5948e3a42165dad27b900fb09a`
- Files: `Muesli/StreamingMeetingRecorder.swift`, `Muesli/AudioRecorder.swift`,
  `Muesli/AudioInputRouteManager.swift`
- License: MIT, Copyright (c) 2026 Pranav Hari, in [LICENSE-muesli-ios](LICENSE-muesli-ios)

The package itself is MIT, in [LICENSE](LICENSE).
