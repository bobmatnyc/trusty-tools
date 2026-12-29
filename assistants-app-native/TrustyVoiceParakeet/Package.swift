// swift-tools-version: 6.2
import PackageDescription

let package = Package(
    name: "TrustyVoiceParakeet",
    platforms: [.macOS(.v14), .iOS(.v18)],
    products: [
        // For an app.
        .library(name: "TrustyVoiceParakeet", targets: ["TrustyVoiceParakeet", "LocalSpeech"]),
        // The rules and the files of a model, without FluidAudio.
        .library(name: "LocalSpeech", targets: ["LocalSpeech"]),
        // For test targets only.
        .library(name: "LocalSpeechFakes", targets: ["LocalSpeechFakes"])
    ],
    dependencies: [
        // 0.18.8, recognition only: without a trait there are no speakers and no text-to-speech. An app that needs
        // the speakers names the trait Diarizer itself, with this same revision; SwiftPM then builds both together.
        .package(url: "https://github.com/FluidInference/FluidAudio",
                 revision: "7e73ea3099706a21cf06e478c4440d1e9cdd0830", traits: [])
    ],
    targets: [
        .target(name: "LocalSpeech"),
        .target(name: "TrustyVoiceParakeet", dependencies: [
            "LocalSpeech", .product(name: "FluidAudio", package: "FluidAudio")
        ]),
        .target(name: "LocalSpeechFakes", dependencies: ["LocalSpeech"]),
        .testTarget(name: "LocalSpeechTests", dependencies: ["LocalSpeech", "LocalSpeechFakes"]),
        .testTarget(name: "TrustyVoiceParakeetTests", dependencies: ["TrustyVoiceParakeet", "LocalSpeech"])
    ]
)
