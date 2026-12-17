// swift-tools-version: 5.9

import PackageDescription

// The control-plane client code that Latch Desktop and Latch Mobile share.
// It has no dependencies and no binary targets on purpose: the desktop app
// cannot take the mobile package, which needs the generated transport
// framework, and the mobile kit's release archive copies these sources in.
let package = Package(
    name: "LatchRemoteLinkCore",
    platforms: [.macOS("27.0"), .iOS("26.0")],
    products: [
        .library(name: "LatchRemoteLinkCore", targets: ["LatchRemoteLinkCore"])
    ],
    targets: [
        .target(name: "LatchRemoteLinkCore"),
        .testTarget(name: "LatchRemoteLinkCoreTests", dependencies: ["LatchRemoteLinkCore"])
    ]
)
