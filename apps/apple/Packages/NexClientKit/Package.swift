// swift-tools-version:6.0
import PackageDescription

let package = Package(
    name: "NexClientKit",
    platforms: [.macOS(.v14), .iOS(.v17)],
    products: [.library(name: "NexClientKit", targets: ["NexClientKit"])],
    targets: [
        .target(name: "NexClientKit", resources: [.copy("Resources/file-formats.json")]),
        .testTarget(name: "NexClientKitTests", dependencies: ["NexClientKit"], resources: [.copy("Resources/approval-cases.json")]),
    ],
    swiftLanguageModes: [.v6]
)
