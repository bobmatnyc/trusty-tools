# TrustyVoiceParakeet

Speech recognition with NVIDIA's Parakeet on a Mac, for more than one app. It has the download of the model, its check, its state
and the recognition, through FluidAudio. macOS 14, Apple silicon, Swift 6.2 or newer. It has no microphone, no texts for the user and
no fallback to another engine.

```swift
import LocalSpeech
import TrustyVoiceParakeet

let engine: any SpeechEngine = ModelEngine.parakeet(in: models)   // the folder for all models of the app
await engine.refresh()                            // looks; loads and downloads nothing
try await engine.download()                       // only after a click of the user; engine.state has the progress
try await engine.prepare()                        // checks all files and loads; the first time can take minutes
let text = try await engine.transcribe(samples)   // 16 kHz, mono, -1...1; the final text, no partial words
```

The name and the size for a settings page need no engine, start nothing and look at no file:
`ParakeetModel.current.name` is "Parakeet TDT 0.6B v2", `ParakeetModel.current.bytes` is the size of the download, 464 MB, and
`ParakeetModel.current.languages` is "English only".

| Part | Contents |
| --- | --- |
| `Sources/LocalSpeech` | The protocol `SpeechEngine`, its states, the files of a model and `ModelEngine`. Without FluidAudio |
| `Sources/TrustyVoiceParakeet` | Parakeet behind it |
| `Sources/LocalSpeechFakes` | `FakeSpeechEngine` for the tests of an app, and fakes for the tests here |
| `Licenses` | For the bundle of each app. Some are links: copy with `cp -L` |

## Rules

- Only `download` uses the network: huggingface.co and *.hf.co, without cookies or an account. Every file has a fixed SHA-256
  sum, checked after the download and before each load.
- An app gives the folder for all its models, for example `Application Support/<bundle id>/Models`, and keeps one engine for it.
  Parakeet uses only `Parakeet/parakeet-tdt-0.6b-v2-coreml-ee09c569` inside, and `remove` deletes only `Parakeet`.
- Two processes must not share a folder. There is no lock yet: a look, a check, a download or a removal in one would delete
  files of the other.
- Sums, loading and recognition never run on the main thread.
- `ModelFile.source` and the flags and doubts of `Recognition` are for Whisper, which Trusty Voice for the Mac runs with the same `ModelEngine`.
- Trusty Voice for the Mac needs the trait Diarizer of FluidAudio and names it itself. Both packages must name the same revision.

## Tests

`swift test`: with fakes, no model, no microphone. On another Mac: `../TrustyVoiceMac/scripts/remote-test.sh <tar> <sha256>
TrustyVoiceParakeet`. The real model: `../TrustyVoiceMac/scripts/remote-model-test.sh`.
