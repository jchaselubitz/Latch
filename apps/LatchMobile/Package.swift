// swift-tools-version: 5.9

import PackageDescription

// LatchMobileKit holds everything the phone app does that is not a view: the
// generated wire contract, gateway client, transport, and compatibility rules.
// Keeping it a plain library means `swift test` exercises
// the client without a simulator, and the Xcode app target consumes it as a
// local package rather than compiling a second copy of the sources.
// The shared Rust transport is a hard dependency, not an optional extra: it
// is the only thing that reaches a Mac that is not on this network, and a
// build that quietly dropped it would ship an app whose remote access works
// on the couch and nowhere else. `scripts/build-latch-transport-xcframework.sh`
// generates it; without it, resolution fails here rather than later and
// silently.
let nativeFrameworkPath = "Native/LatchTransportFFI.xcframework"

let targets: [Target] = [
    .binaryTarget(name: "LatchTransportFFI", path: nativeFrameworkPath),
    .target(
        name: "LatchTransportNative",
        dependencies: ["LatchMobileKit", "LatchTransportFFI"],
        path: "Sources/LatchTransportNative"
    ),
    .testTarget(
        name: "LatchTransportNativeTests",
        dependencies: ["LatchTransportNative"],
        path: "Tests/LatchTransportNativeTests"
    ),
    .target(
        name: "LatchMobileKit",
        dependencies: [
            "LatchNotificationKit",
            .product(name: "LatchRemoteLinkCore", package: "LatchRemoteLinkCore")
        ],
        path: "Sources/LatchMobileKit"
    ),
    // The kit's conversation as ChatKit's display values, and ChatKit's
    // intents as store calls. A target of its own so that LatchMobileKit, the
    // notification extension and the transport never depend on ChatKit.
    .target(
        name: "LatchChatAdapter",
        dependencies: ["LatchMobileKit", .product(name: "ChatCore", package: "ChatKit")],
        path: "Sources/LatchChatAdapter"
    ),
    .testTarget(
        name: "LatchChatAdapterTests",
        dependencies: ["LatchChatAdapter"],
        path: "Tests/LatchChatAdapterTests"
    ),
    // What the notification service extension needs and nothing more: the
    // notification key, opening a sealed alert, and its words. The extension
    // runs under a tight memory limit, so it links this, not the whole kit.
    .target(
        name: "LatchNotificationKit",
        path: "Sources/LatchNotificationKit"
    ),
    .testTarget(
        name: "LatchNotificationKitTests",
        dependencies: ["LatchNotificationKit"],
        path: "Tests/LatchNotificationKitTests"
    ),
    .testTarget(
        name: "LatchMobileKitTests",
        dependencies: [
            "LatchMobileKit",
            .product(name: "LatchRemoteLinkCore", package: "LatchRemoteLinkCore")
        ],
        path: "Tests/LatchMobileKitTests"
    ),
    // The emulator's own test target, deliberately separate from the kit's.
    // LatchMobileKit must never see SwiftTerm — only this target and the app's
    // `SwiftTermSurface` may name it — and a shared test target would put the
    // emulator on the kit's compile path.
    .testTarget(
        name: "TerminalEmulatorTests",
        // The kit is here for one reason: phase 5 has to check that the flags
        // the emulator reports and the encoding table the kit owns agree about
        // a real Claude Code stream. The architecture rule is that
        // `LatchMobileKit` must never *see* the emulator, and it still does not
        // — the dependency runs one way, in a test target that exists to hold
        // the two against each other.
        dependencies: [
            "LatchMobileKit",
            .product(name: "SwiftTerm", package: "SwiftTerm")
        ],
        path: "Tests/TerminalEmulatorTests"
    )
]

let products: [Product] = [
    .library(name: "LatchMobileKit", targets: ["LatchMobileKit"]),
    .library(name: "LatchChatAdapter", targets: ["LatchChatAdapter"]),
    .library(name: "LatchNotificationKit", targets: ["LatchNotificationKit"]),
    .library(name: "LatchTransportNative", targets: ["LatchTransportNative"])
]

let package = Package(
    name: "LatchMobile",
    platforms: [.iOS("26.0"), .macOS("27.0")],
    products: products,
    dependencies: [
        // The control-plane client code shared with Latch Desktop. The release
        // archive has no path to it, so Tools/Distribution/Package.swift builds
        // the same sources as a target of its own.
        .package(path: "../../packages/swift/LatchRemoteLinkCore"),
        // The terminal emulator, admitted by the `fixtures/vt` measurement in
        // `Tests/TerminalEmulatorTests`. The app links it through its own
        // package reference in LatchMobile.xcodeproj so that `SwiftTermSurface`
        // can compile; SPM resolves both references to one version.
        //
        // Two things this dependency needs from the machine, both discovered
        // by building it rather than by reading about it:
        //
        // 1. SwiftTerm ships a Metal renderer and processes `Shaders.metal` as
        //    a resource, so it does not build at all without the Metal
        //    toolchain: `xcodebuild -downloadComponent MetalToolchain`.
        // 2. The version is held below 1.19 deliberately. 1.19 added a
        //    build-tool plugin (`SwiftTermBuildInfoPlugin`) whose generator
        //    Xcode 27 builds for the run destination instead of for the host,
        //    so `xcodebuild` fails looking for an iOS binary in the host
        //    products directory. Nothing in Latch uses what 1.19 and 1.20 add,
        //    and 1.18 passes the same `fixtures/vt` gate, so the pin costs
        //    nothing today. Lift it once Xcode resolves the plugin's host
        //    build — and re-run TerminalEmulatorTests when you do.
        .package(url: "https://github.com/migueldeicaza/SwiftTerm.git", .upToNextMinor(from: "1.18.0")),
        // ChatCore only, for LatchChatAdapter. Within a major version ChatCore
        // only adds, so a new ChatKit release needs no new kit archive unless
        // the adapter uses what it adds. 1.2.0 is the first with where a queued
        // message waits and what is being done to it. The
        // same range is in Tools/Distribution/Package.swift; the app pins one
        // exact tag in LatchMobile.xcodeproj.
        .package(url: "https://github.com/cooperativ-labs/ChatKit.git", from: "1.2.0")
    ],
    targets: targets
)
