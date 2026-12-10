// swift-tools-version: 6.0
import PackageDescription

let package = Package(name: "TrustyDesktop", platforms: [.macOS(.v14)],
    targets: [
        .executableTarget(name: "TrustyDesktop", resources: [.copy("Resources/Fonts")]),
        .testTarget(name: "TrustyDesktopTests", dependencies: ["TrustyDesktop"])
    ])
