// swift-tools-version: 6.0
import PackageDescription

let package = Package(
    name: "TrustyVoiceKit",
    platforms: [.iOS(.v18)],
    products: [.library(name: "TrustyVoiceKit", targets: ["TrustyVoiceKit"])],
    targets: [
        .target(name: "TrustyVoiceKit"),
        .testTarget(name: "TrustyVoiceKitTests", dependencies: ["TrustyVoiceKit"])
    ]
)
