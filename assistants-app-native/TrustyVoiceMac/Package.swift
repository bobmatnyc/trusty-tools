// swift-tools-version: 6.2
import PackageDescription

let package = Package(
    name: "TrustyVoiceMac",
    platforms: [.macOS(.v26)],
    dependencies: [
        // 0.18.8 with the same trait as the iPhone app: speech recognition and speakers, no text-to-speech.
        .package(url: "https://github.com/FluidInference/FluidAudio",
                 revision: "7e73ea3099706a21cf06e478c4440d1e9cdd0830", traits: ["Diarizer"])
    ],
    targets: [
        // Rules without system access, so that tests need no keyboard, microphone, permission or model.
        .target(name: "VoiceMacCore"),
        // The pictures of the sound, round and wide.
        .target(name: "SoundScope", dependencies: ["VoiceMacCore"]),
        // The engines that come as a package, apart from the rules.
        .target(name: "SpeechEngines", dependencies: ["VoiceMacCore", .product(name: "FluidAudio", package: "FluidAudio")]),
        // Who said what in a sound file. Its links lead to the iPhone app and TrustyVoiceKit; see README.md.
        .target(name: "FileTranscript", dependencies: [.product(name: "FluidAudio", package: "FluidAudio")]),
        // SpeechResampler.swift and TailDrain.swift are links to TrustyVoiceKit, which is iOS only.
        .executableTarget(name: "TrustyVoiceMac", dependencies: ["VoiceMacCore", "SpeechEngines", "FileTranscript", "SoundScope"]),
        // Draws the sound pictures into files on another Mac; not part of the app.
        .executableTarget(name: "scope-preview", dependencies: ["VoiceMacCore", "SoundScope"], path: "Sources/ScopePreview"),
        // Tries the real model on another Mac; not part of the app.
        .executableTarget(name: "engine-check", dependencies: ["VoiceMacCore", "SpeechEngines"], path: "Sources/EngineCheck"),
        // Compares the speaker labels with known turns on another Mac; not part of the app.
        .target(name: "SpeakerScore"),
        .executableTarget(name: "speaker-check", dependencies: ["FileTranscript", "SpeakerScore"], path: "Sources/SpeakerCheck"),
        .testTarget(name: "VoiceMacCoreTests", dependencies: ["VoiceMacCore"]),
        .testTarget(name: "FileTranscriptTests", dependencies: ["FileTranscript"]),
        .testTarget(name: "SpeakerScoreTests", dependencies: ["SpeakerScore"])
    ]
)
