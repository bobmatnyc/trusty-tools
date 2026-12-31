# TrustyVoiceParakeet

Speech recognition with NVIDIA's Parakeet on a Mac, an iPhone or an iPad, for more than one app. It has the download of the model,
its check, its state and the recognition, through FluidAudio. macOS 14 on Apple silicon or iOS 18, Swift 6.2 or newer. It has no
microphone, no texts for the user and no fallback to another engine. Which iPhones and iPads are fast enough is for the app to say.

```swift
import LocalSpeech
import TrustyVoiceParakeet

let engine = ModelEngine.parakeet(in: models)     // a SpeechEngine; the folder for all models of the app
await engine.refresh()                            // looks; loads and downloads nothing
try await engine.download()                       // only after a click of the user; engine.state has the progress
try await engine.prepare()                        // checks all files and loads; the first time can take minutes
let text = try await engine.transcribe(samples)   // 16 kHz, mono, -1...1; the final text, no partial words
```

The name and the size for a settings page need no engine, start nothing and look at no file:
`ParakeetModel.current.name` is "Parakeet TDT 0.6B v2", `ParakeetModel.current.bytes` is the size of the download, 464 MB, and
`ParakeetModel.current.languages` is "English only".

Text while the user speaks comes from `RollingLoop`, for an engine that gives word times (`TimedRecognizer`):

```swift
let loop = RollingLoop.parakeet(sharing: engine)  // the one ModelEngine of the app; the first pass loads the model
loop.isHeld = isInBackground || isHot             // no pass while it is true; the sound is kept
for await event in loop.start(microphone) { }     // 16 kHz, mono; loop.stop() leads to .final, loop.cancel() to .cancelled
```

`TranscriptEvent` says what each event means. One group of `.final` can replace several segments with one text; every id is in
exactly one group, in order. Changes are not marked, and no word is lost or doubled: each word of the last pass is in exactly one
group.

A cancelled task that reads the events is a `cancel` for certain. A reader that only breaks off ends nothing while somebody has the
stream, and what happens when nobody has it any more is not promised. So call `cancel()`. After `stop()` and after each end
`microphone` is terminated and takes no more sound.

The model stays loaded until the recording ends, also when the app calls `release`. A dictation at the same time waits for its
turn. Only `remove` takes the model away, and the transcription fails.
A hold of ten seconds gives the model back too, about 800 MB, and it is loaded again after the hold. When iOS says that memory is
short, set `isHeld` and call `freeMemory()`: then it goes at once.

| Part | Contents |
| --- | --- |
| `Sources/LocalSpeech` | The protocol `SpeechEngine`, its states, the files of a model and `ModelEngine`. Without FluidAudio |
| `Sources/TrustyVoiceParakeet` | Parakeet behind it |
| `Sources/LocalSpeechFakes` | `FakeSpeechEngine` and `FakeRollingTranscriber` for the tests of an app, `FakeTimedRecognizer` to run the real `RollingLoop` without a model, and fakes for the tests here |
| `Licenses` | For the bundle of each app. Some are links: copy with `cp -L` |

## Rules

- Only `download` uses the network: huggingface.co and *.hf.co, without cookies or an account. Every file has a fixed SHA-256
  sum, checked after the download and before each load.
- An app gives the folder for all its models, for example `Application Support/<bundle id>/Models`, and keeps one engine for it.
  Parakeet uses only `Parakeet/parakeet-tdt-0.6b-v2-coreml-ee09c569` inside, and `remove` deletes only `Parakeet`.
- Two processes must not share a folder. There is no lock yet: a look, a check, a download or a removal in one would delete
  files of the other.
- Sums, loading and recognition never run on the main thread.
- During a rolling transcription the sound lies in a temporary file without a name, 230 MB an hour. The system frees it at the end,
  also after a crash. Without space for it the transcription fails; the confirmed segments stay.
- `ModelFile.source` and the flags, doubts and numbers of `Recognition` are for Whisper, which Trusty Voice for the Mac runs with the same `ModelEngine`.
- Trusty Voice for the Mac needs the trait Diarizer of FluidAudio and names it itself. Both packages must name the same revision.
  The same is true for Trusty Voice on the iPhone, in its `project.yml`.
- On iOS a download runs only while the app does: a lock or another app can stop it, and the next one starts from the beginning.

## Tests

`swift test`: with fakes, no model, no microphone. It runs on a Mac; the tests of the iPhone app use the same fakes.
On another Mac: `../TrustyVoiceMac/scripts/remote-test.sh <tar> <sha256> TrustyVoiceParakeet`. The real model: `../TrustyVoiceMac/scripts/remote-model-test.sh`.
