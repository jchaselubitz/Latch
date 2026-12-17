// swift-tools-version: 5.9
//
// LatchDictation: the one seam between the Latch Mobile app target and the
// private DictationKit package.
//
// DictationKit is linked by default, so the composer shows the mic and
// Settings shows the Dictation section. That needs git read access to the
// private repository, pinned below to one exact revision.
//
// Builds without that access (the public CI job, outside contributors) opt
// out, and then this manifest names nothing private and
// `LatchDictation.makeComposerService()` returns a service that is never
// offered (no mic, no Dictation section). Opt out with either:
//   - the environment variable LATCH_DICTATIONKIT=0 (scripts, xcodebuild), or
//   - an empty file `DictationKit.disabled` beside this manifest (Xcode GUI;
//     the file is git-ignored).
// See README.md in this directory for the build instructions.
//
// Only the LatchMobile app target links this product. LatchMobileKit,
// LatchNotificationService and ../Package.swift never see DictationKit.

import Foundation
import PackageDescription

let dictationKitURL = "https://github.com/cooperativ-labs/DictationKit.git"
/// DictationKit v0.1.0. Change only together with Overlord Mobile's pin: both
/// apps share one installed speech model per DictationKit model revision.
let dictationKitRevision = "47295f036f6755bb29543ca8ada18b510228eaad"

let usesDictationKit: Bool = {
    if let flag = Context.environment["LATCH_DICTATIONKIT"] {
        return flag != "0"
    }
    return !FileManager.default.fileExists(atPath: Context.packageDirectory + "/DictationKit.disabled")
}()

let package = Package(
    name: "LatchDictation",
    platforms: [.iOS("26.0"), .macOS("27.0")],
    products: [
        .library(name: "LatchDictation", targets: ["LatchDictation"]),
    ],
    dependencies: usesDictationKit
        ? [.package(url: dictationKitURL, revision: dictationKitRevision)]
        : [],
    targets: [
        .target(
            name: "LatchDictation",
            dependencies: usesDictationKit
                ? [.product(name: "DictationKit", package: "DictationKit")]
                : [],
            // A compile condition, not `canImport`: a DictationKit module
            // left in shared build products by an earlier enabled build must
            // not switch a public build on.
            swiftSettings: usesDictationKit ? [.define("LATCH_DICTATIONKIT")] : []
        ),
    ]
)
