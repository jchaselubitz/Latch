// swift-tools-version: 5.9

import PackageDescription

let package = Package(
    name: "LatchDesktop",
    platforms: [.macOS(.v13)],
    products: [
        .executable(name: "LatchDesktop", targets: ["LatchDesktop"]),
        .executable(name: "LatchUninstall", targets: ["LatchUninstall"])
    ],
    targets: [
        .target(name: "LatchUninstallCore"),
        .executableTarget(
            name: "LatchDesktop",
            dependencies: ["LatchUninstallCore"],
            path: "Sources/LatchDesktop"
        ),
        .executableTarget(name: "LatchUninstall", dependencies: ["LatchUninstallCore"]),
        .testTarget(
            name: "LatchDesktopTests",
            dependencies: ["LatchDesktop", "LatchUninstallCore"],
            path: "Tests/LatchDesktopTests",
            exclude: ["Fixtures"]
        )
    ]
)
