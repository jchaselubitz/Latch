// swift-tools-version: 5.9

import PackageDescription

let package = Package(
    name: "LatchDesktop",
    platforms: [.macOS("27.0")],
    products: [
        .executable(name: "LatchDesktop", targets: ["LatchDesktop"]),
        .executable(name: "LatchUninstall", targets: ["LatchUninstall"])
    ],
    dependencies: [
        .package(path: "../../packages/swift/LatchRemoteLinkCore")
    ],
    targets: [
        .target(name: "LatchUninstallCore"),
        .executableTarget(
            name: "LatchDesktop",
            dependencies: ["LatchUninstallCore", "LatchRemoteLinkCore"],
            path: "Sources/LatchDesktop"
        ),
        .executableTarget(name: "LatchUninstall", dependencies: ["LatchUninstallCore"]),
        .testTarget(
            name: "LatchDesktopTests",
            dependencies: ["LatchDesktop", "LatchUninstallCore", "LatchRemoteLinkCore"],
            path: "Tests/LatchDesktopTests",
            exclude: ["Fixtures"]
        )
    ]
)
