// swift-tools-version: 6.2
import PackageDescription

let package = Package(
    name: "TrustyVoiceMac",
    platforms: [.macOS(.v26)],
    dependencies: [
        // The conversation of the iPhone app, for the tester in the Beta section.
        .package(path: "../TrustyVoiceKit"),
        // Parakeet, its download and the files of a model, as a package that another app can use too.
        .package(path: "../TrustyVoiceParakeet"),
        // 0.18.8 with the same trait as the iPhone app: speech recognition and speakers, no text-to-speech.
        // TrustyVoiceParakeet names the same revision without the trait; SwiftPM builds it once, with the trait.
        .package(url: "https://github.com/FluidInference/FluidAudio",
                 revision: "7e73ea3099706a21cf06e478c4440d1e9cdd0830", traits: ["Diarizer"]),
        // argmax-oss-swift 1.2.0, only its WhisperKit. By revision, because SwiftPM refuses its compiler flags by version.
        .package(url: "https://github.com/argmaxinc/argmax-oss-swift",
                 revision: "a2e6e622cb6d26dda8df9f3182bd72575432e655")
    ],
    targets: [
        // Rules without system access, so that tests need no keyboard, microphone, permission or model.
        .target(name: "VoiceMacCore", dependencies: [.product(name: "LocalSpeech", package: "TrustyVoiceParakeet")]),
        // The pictures of the sound, round and wide.
        .target(name: "SoundScope", dependencies: ["VoiceMacCore"]),
        // The engines that come as a package, apart from the rules.
        .target(name: "SpeechEngines", dependencies: [
            "VoiceMacCore", .product(name: "TrustyVoiceParakeet", package: "TrustyVoiceParakeet"),
            .product(name: "WhisperKit", package: "argmax-oss-swift")
        ]),
        // Who said what in a sound file. Its links lead to the iPhone app and TrustyVoiceKit; see README.md.
        .target(name: "FileTranscript", dependencies: [.product(name: "FluidAudio", package: "FluidAudio")]),
        // SpeechResampler.swift and TailDrain.swift are links to TrustyVoiceKit, where they are not public.
        .executableTarget(name: "TrustyVoiceMac", dependencies: ["VoiceMacCore", "SpeechEngines", "FileTranscript", "SoundScope", "ScriptGate",
                                                           "ConversationTester", "GatewayLink", "MeetingTester"]),
        // The Beta section of Full: one target for each tester, with its view and its model.
        .target(name: "ConversationTester", dependencies: ["VoiceMacCore", .product(name: "TrustyVoiceKit", package: "TrustyVoiceKit")]),
        // The assistant behind ConversationLink: this app as a paired device. Its links lead to the iPhone apps and Trusty
        // Assistants; see README.md. TEST_KEYS replaces the Secure Enclave for the tests, so a debug build never pairs.
        .target(name: "GatewayLink", dependencies: ["ConversationTester", .product(name: "TrustyVoiceKit", package: "TrustyVoiceKit")],
                swiftSettings: [.define("PAIRED_DEVICE"), .define("TEST_KEYS", .when(configuration: .debug))]),
        // The remembered voices: the rules, and the sealed file with its key.
        .target(name: "NamedVoices"),
        .target(name: "MeetingTester", dependencies: [
            "VoiceMacCore", "FileTranscript", "NamedVoices", .product(name: "LocalSpeech", package: "TrustyVoiceParakeet")
        ]),
        // Draws the sound pictures into files on another Mac; not part of the app.
        .executableTarget(name: "scope-preview", dependencies: ["VoiceMacCore", "SoundScope"], path: "Sources/ScopePreview"),
        // Tries the real models on another Mac; not part of the app.
        .executableTarget(name: "engine-check", dependencies: [
            "VoiceMacCore", "SpeechEngines", .product(name: "LocalSpeech", package: "TrustyVoiceParakeet")
        ], path: "Sources/EngineCheck"),
        // Compares the speaker labels with known turns on another Mac; not part of the app.
        .target(name: "SpeakerScore"),
        .executableTarget(name: "speaker-check", dependencies: ["FileTranscript", "SpeakerScore"], path: "Sources/SpeakerCheck"),
        // Who sends an Apple event, and the one answer that this build gives. It opens no file.
        .target(name: "ScriptGate"),
        // Tries the gate with real programs on another Mac; not part of the app.
        .executableTarget(name: "gate-probe", dependencies: ["ScriptGate"], path: "Sources/GateProbe"),
        .testTarget(name: "ConversationTesterTests", dependencies: [
            "ConversationTester", "VoiceMacCore", .product(name: "TrustyVoiceKit", package: "TrustyVoiceKit")
        ]),
        // FakeMac.swift is a link to the tests of the iPhone app.
        .testTarget(name: "GatewayLinkTests", dependencies: [
            "GatewayLink", "ConversationTester", .product(name: "TrustyVoiceKit", package: "TrustyVoiceKit")
        ]),
        .testTarget(name: "MeetingTesterTests", dependencies: [
            "MeetingTester", "VoiceMacCore", "FileTranscript", "NamedVoices",
            .product(name: "LocalSpeech", package: "TrustyVoiceParakeet"), .product(name: "LocalSpeechFakes", package: "TrustyVoiceParakeet")
        ]),
        .testTarget(name: "NamedVoicesTests", dependencies: ["NamedVoices"]),
        .testTarget(name: "ScriptGateTests", dependencies: ["ScriptGate"]),
        .testTarget(name: "VoiceMacCoreTests", dependencies: [
            "VoiceMacCore", "SoundScope", "FileTranscript", .product(name: "LocalSpeech", package: "TrustyVoiceParakeet"),
            .product(name: "LocalSpeechFakes", package: "TrustyVoiceParakeet")
        ]),
        .testTarget(name: "FileTranscriptTests", dependencies: ["FileTranscript"]),
        .testTarget(name: "SpeakerScoreTests", dependencies: ["SpeakerScore"])
    ]
)
