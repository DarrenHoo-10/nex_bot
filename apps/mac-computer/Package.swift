// swift-tools-version:6.0
// NexComputer: NexBot's own macOS computer-use driver. Builds with the Command Line Tools (no Xcode project).
import PackageDescription

let package = Package(
    name: "NexComputer",
    platforms: [.macOS(.v14)],
    products: [
        .executable(name: "nex-computer", targets: ["nex-computer"]),
        .executable(name: "NexComputerFixture", targets: ["NexComputerFixture"]),
        .library(name: "NexComputerCore", targets: ["NexComputerCore"]),
    ],
    targets: [
        .target(
            name: "NexComputerCore",
            path: "Sources/NexComputerCore",
            linkerSettings: [
                .linkedFramework("AppKit"),
                .linkedFramework("ApplicationServices"),
                .linkedFramework("ScreenCaptureKit"),
                .linkedFramework("CoreGraphics"),
            ]
        ),
        .executableTarget(name: "nex-computer", dependencies: ["NexComputerCore"], path: "Sources/nex-computer"),
        .executableTarget(name: "NexComputerFixture", path: "Sources/NexComputerFixture"),
        .testTarget(name: "NexComputerCoreTests", dependencies: ["NexComputerCore"], path: "Tests/NexComputerCoreTests"),
    ],
    swiftLanguageModes: [.v5]
)
