// swift-tools-version: 5.9

import PackageDescription

let package = Package(
    name: "LatchMobile",
    platforms: [.iOS("26.0"), .macOS("27.0")],
    products: [
        .library(name: "LatchMobileKit", targets: ["LatchMobileKit"]),
        .library(name: "LatchChatAdapter", targets: ["LatchChatAdapter"]),
        .library(name: "LatchNotificationKit", targets: ["LatchNotificationKit"]),
        .library(name: "LatchTransportNative", targets: ["LatchTransportNative"]),
    ],
    dependencies: [
        .package(url: "https://github.com/cooperativ-labs/ChatKit.git", from: "1.4.0"),
    ],
    targets: [
        .target(name: "LatchNotificationKit"),
        // Copied from packages/swift/LatchRemoteLinkCore, which the repository's
        // own manifests take as a path dependency.
        .target(name: "LatchRemoteLinkCore"),
        .target(name: "LatchMobileKit", dependencies: ["LatchNotificationKit", "LatchRemoteLinkCore"]),
        .target(
            name: "LatchChatAdapter",
            dependencies: ["LatchMobileKit", .product(name: "ChatCore", package: "ChatKit")]
        ),
        .target(name: "LatchTransportNative", dependencies: ["LatchMobileKit", "LatchTransportFFI"]),
        .binaryTarget(name: "LatchTransportFFI", path: "Native/LatchTransportFFI.xcframework"),
    ]
)
