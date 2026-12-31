# Third-Party Notices

Third-party material vendored into this repository, outside Cargo and npm
dependencies (those carry their own licence metadata). One entry per source.

## ColorBrewer

- Used in: `content/skills/data-design/references/palettes-colorbrewer.md`
- Source: https://github.com/axismaps/colorbrewer, `colorbrewer_schemes.js`,
  commit `7d135fc4e19eda73f2eb1bf55fcdf4a04fe4881f`
- Licence: Apache-2.0, full text in
  `content/skills/data-design/references/LICENSE-colorbrewer.txt`
- Changes: subset of schemes and class counts; rgb() values converted to hex.
- Retained notice:

  > This product includes color specifications and designs developed by
  > Cynthia Brewer (http://colorbrewer.org/).

## Lucide

- Used in: `crates/trusty-assistants/prototype/chat/static/index.html`
  (`LUCIDE`, the live step icons)
- Source: https://github.com/lucide-icons/lucide, `lucide-static` 0.525.0
- Licence: ISC
- Changes: subset of icons; SVG elements stored as JSON.
- Retained notice:

  > ISC License
  >
  > Copyright (c) for portions of Lucide are held by Cole Bemis 2013-2022 as
  > part of Feather (MIT). All other copyright (c) for Lucide are held by
  > Lucide Contributors 2022.
  >
  > Permission to use, copy, modify, and/or distribute this software for any
  > purpose with or without fee is hereby granted, provided that the above
  > copyright notice and this permission notice appear in all copies.
  >
  > THE SOFTWARE IS PROVIDED "AS IS" AND THE AUTHOR DISCLAIMS ALL WARRANTIES
  > WITH REGARD TO THIS SOFTWARE INCLUDING ALL IMPLIED WARRANTIES OF
  > MERCHANTABILITY AND FITNESS. IN NO EVENT SHALL THE AUTHOR BE LIABLE FOR
  > ANY SPECIAL, DIRECT, INDIRECT, OR CONSEQUENTIAL DAMAGES OR ANY DAMAGES
  > WHATSOEVER RESULTING FROM LOSS OF USE, DATA OR PROFITS, WHETHER IN AN
  > ACTION OF CONTRACT, NEGLIGENCE OR OTHER TORTIOUS ACTION, ARISING OUT OF
  > OR IN CONNECTION WITH THE USE OR PERFORMANCE OF THIS SOFTWARE.

## Muesli for iOS

- Used in: `assistants-app-native/TrustyVoiceKit/Sources/TrustyVoiceKit/`
  (`StreamingCapture.swift`, `SpeechResampler.swift`, `MicrophoneSource.swift`,
  `AudioSessionPolicy.swift`)
- Source: https://github.com/Muesli-HQ/muesli-ios,
  commit `38739a0b0f5b5e5948e3a42165dad27b900fb09a`
- Licence: MIT, Copyright (c) 2026 Pranav Hari, full text in
  `assistants-app-native/TrustyVoiceKit/LICENSE-muesli-ios`
- Changes: capture extracted from the app's recorder and rewritten as an
  event stream; file writing, diagnostics and app types removed.

## FluidAudio, fastcluster and VBx

- Used in: `assistants-app-native/TrustyVoice`,
  `assistants-app-native/TrustyVoiceMac`, the Mac app Trusty Assistants
  (`assistants-app-native/Sources/TrustyDesktop`) and the package
  `assistants-app-native/TrustyVoiceParakeet`, as a Swift package that is
  linked into each app. Only its licence texts are in this repository. An app
  with TrustyVoiceParakeet alone has no code derived from VBx.
- Source: https://github.com/FluidInference/FluidAudio, version 0.18.8,
  commit `7e73ea3099706a21cf06e478c4440d1e9cdd0830`
- Licence: Apache-2.0, full text in
  `assistants-app-native/TrustyVoice/Licenses/FluidAudio-LICENSE.txt`
- It contains fastcluster (https://github.com/fastcluster/fastcluster),
  BSD-2-Clause, Copyright 2011 Daniel Müllner and Google Inc., full text in
  `Licenses/fastcluster-LICENSE.txt` there, and code derived from VBx
  (https://github.com/BUTSpeechFIT/VBx), Apache-2.0, Copyright 2021-2024
  BUT Speech@FIT, full text in `Licenses/VBx-LICENSE.txt` there.
- Changes: none.

## Parakeet TDT 0.6B V2 Core ML

- Used in: `assistants-app-native/TrustyVoiceMac` and the Mac app Trusty
  Assistants (`assistants-app-native/Sources/TrustyDesktop`), through the
  package `assistants-app-native/TrustyVoiceParakeet`. The model is neither in
  this repository nor in an app; each app downloads it after a click.
- Source: https://huggingface.co/FluidInference/parakeet-tdt-0.6b-v2-coreml,
  revision `ee09c569f73759e6d44c9bd16766f477b2b36d39`
- Credits: NVIDIA (https://huggingface.co/nvidia/parakeet-tdt-0.6b-v2) and
  Fluid Inference
- Licence: CC-BY-4.0 (https://creativecommons.org/licenses/by/4.0/), credits in
  `assistants-app-native/TrustyVoiceParakeet/Licenses/Parakeet-CREDITS.txt`, full
  text in `assistants-app-native/TrustyVoice/Licenses/SpeakerModels-LICENSE.txt`.
  The model comes without warranties; see section 5 of the licence.
- Changes: Fluid Inference converted the original model to Core ML; no further
  changes here.

## WhisperKit

- Used in: `assistants-app-native/TrustyVoiceMac`, as a Swift package that is
  linked into the app, only its product WhisperKit. Its licence texts are in
  this repository.
- Source: https://github.com/argmaxinc/argmax-oss-swift, version 1.2.0,
  commit `a2e6e622cb6d26dda8df9f3182bd72575432e655`
- Licence: MIT, Copyright (c) 2024 argmax, inc., full text in
  `assistants-app-native/TrustyVoiceMac/Licenses/WhisperKit-LICENSE.txt`
- It contains code derived from swift-transformers
  (https://github.com/huggingface/swift-transformers), Apache-2.0, Copyright
  2022 Hugging Face SAS, modified by Argmax, full text in
  `Licenses/WhisperKit-NOTICES.txt` there.
- Changes: none.

## Whisper large-v3-turbo Core ML and its tokenizer

- Used in: `assistants-app-native/TrustyVoiceMac`. The files are neither in
  this repository nor in the app; the app downloads them after a click.
- Source of the model: https://huggingface.co/argmaxinc/whisperkit-coreml,
  revision `0f63a7800b00dd0226abd051b906c246e1907482`, folder
  `openai_whisper-large-v3-v20240930_626MB`
- Source of the tokenizer: https://huggingface.co/openai/whisper-large-v3,
  revision `06f233fe06e710322aca913c1bc4249a0d71fce1`
- Credits: OpenAI and Argmax
- Licence: the model MIT, Copyright (c) 2022 OpenAI; the tokenizer Apache-2.0.
  Credits and texts in `Whisper-CREDITS.txt` and `WhisperKit-NOTICES.txt` in
  `assistants-app-native/TrustyVoiceMac/Licenses/`.
- Changes: Argmax converted the original model to Core ML and compressed it; no
  further changes here.

## Speaker Diarization Core ML (Community-1)

- Used in: the Trusty Voice apps for iPhone and Mac, which contain the models.
  They are not in this repository; `assistants-app-native/TrustyVoice/scripts/speaker_models.sh`
  fetches them.
- Source: https://huggingface.co/FluidInference/speaker-diarization-coreml,
  revision `df2625ac79a7ac6b65ad868fee6d80f320da4232`
- Credits: pyannote, WeSpeaker, BUT Speech@FIT and Fluid Inference
- Licence: CC-BY-4.0 (https://creativecommons.org/licenses/by/4.0/), full text,
  notice and citations in `assistants-app-native/TrustyVoice/Licenses/`
  (`SpeakerModels-LICENSE.txt`, `-NOTICE.txt`, `-CREDITS.txt`). The models come
  without warranties; see section 5 of the licence.
- Changes: Fluid Inference converted the original PyTorch models to Core ML;
  no further changes here.
