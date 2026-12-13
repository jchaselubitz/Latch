// swift-tools-version: 5.9

import PackageDescription

let package = Package(
    name: "LatchMobile",
    platforms: [.iOS(.v17), .macOS(.v14)],
    products: [
        .library(name: "LatchMobileKit", targets: ["LatchMobileKit"]),
        .library(name: "LatchChatAdapter", targets: ["LatchChatAdapter"]),
        .library(name: "LatchNotificationKit", targets: ["LatchNotificationKit"]),
        .library(name: "LatchTransportNative", targets: ["LatchTransportNative"]),
    ],
    dependencies: [
        .package(url: "https://github.com/cooperativ-labs/ChatKit.git", from: "1.0.0"),
    ],
    targets: [
        .target(name: "LatchNotificationKit"),
        .target(name: "LatchMobileKit", dependencies: ["LatchNotificationKit"]),
        .target(
            name: "LatchChatAdapter",
            dependencies: ["LatchMobileKit", .product(name: "ChatCore", package: "ChatKit")]
        ),
        .target(name: "LatchTransportNative", dependencies: ["LatchMobileKit", "LatchTransportFFI"]),
        .binaryTarget(name: "LatchTransportFFI", path: "Native/LatchTransportFFI.xcframework"),
    ]
)
