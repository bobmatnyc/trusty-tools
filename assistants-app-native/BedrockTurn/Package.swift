// swift-tools-version: 6.0
import PackageDescription

let package = Package(
    name: "BedrockTurn",
    platforms: [.iOS(.v18), .macOS(.v14)],
    products: [.library(name: "BedrockTurn", targets: ["BedrockTurn"])],
    dependencies: [
        .package(url: "https://github.com/awslabs/aws-sdk-swift.git", exact: "1.8.45"),
        .package(url: "https://github.com/smithy-lang/smithy-swift.git", exact: "0.273.0")
    ],
    targets: [
        .target(name: "BedrockTurn", dependencies: [
            .product(name: "AWSBedrockRuntime", package: "aws-sdk-swift"),
            .product(name: "Smithy", package: "smithy-swift"),
            .product(name: "SmithyJSON", package: "smithy-swift")
        ]),
        .testTarget(name: "BedrockTurnTests", dependencies: [
            "BedrockTurn", .product(name: "AWSBedrockRuntime", package: "aws-sdk-swift")
        ])
    ]
)
