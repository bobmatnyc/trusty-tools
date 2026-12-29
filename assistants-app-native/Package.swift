// swift-tools-version: 6.0
import PackageDescription

let package = Package(name: "TrustyDesktop", platforms: [.macOS(.v14)],
    // The speech model for the dictation. For the Mac only: project.yml does not have it.
    dependencies: [.package(path: "TrustyVoiceParakeet")],
    targets: [
        .executableTarget(name: "TrustyDesktop",
                          dependencies: [.product(name: "TrustyVoiceParakeet", package: "TrustyVoiceParakeet")],
                          resources: [.copy("Resources/Fonts")]),
        .testTarget(name: "TrustyDesktopTests", dependencies: [
            "TrustyDesktop", .product(name: "LocalSpeech", package: "TrustyVoiceParakeet"),
            .product(name: "LocalSpeechFakes", package: "TrustyVoiceParakeet")
        ])
    ])
