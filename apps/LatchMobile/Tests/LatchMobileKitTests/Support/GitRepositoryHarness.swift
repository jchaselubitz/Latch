import Foundation

@testable import LatchMobileKit

/// A repository model whose Mac is scripted: each mutation and receipt read
/// takes the next scripted reply, and every read route records what it was
/// asked for.
///
/// The branch list, Sync preview, push preview and "Check the remote" routes
/// are wired only when the harness is given them, because the model offers
/// each feature only when its route exists. `mutation`, `sync` and `push`
/// build the three shapes the Git suites use.
@MainActor
final class GitRepositoryHarness {
    enum Reply {
        case receipt(String)
        case failure(Error)
    }

    // Mutations and receipts.
    var replies: [Reply] = []
    var lookups: [Reply] = []
    var sent: [GitMutationAction] = []
    var lookedUp: [String] = []
    var ids = 0
    var online = true
    var access = true
    /// Every wait the runner asked for, in seconds.
    var sleeps: [Double] = []
    /// Called after each wait with the number of waits so far.
    var onSleep: ((Int) -> Void)?

    // Status.
    var reads = 0
    var failReads = false
    var statusJSON: String

    // Branches.
    var branchReads = 0
    var branchesJSON: String

    // Sync preview.
    var previewReads = 0
    var syncCursors: [String?] = []
    var previewJSON: String
    var pages: [String: Result<String, Error>] = [:]

    // Push preview and "Check the remote".
    var pushReads: [(selection: GitPushSuggestion?, cursor: String?)] = []
    var pushJSON: String
    var pushPages: [String: Result<String, Error>] = [:]
    var checks: [Result<String, Error>] = []
    var onCheck: (() -> Void)?
    var checked: [String] = []

    let support: GitMutationSupport
    lazy var model: GitRepositoryModel = makeModel()

    private let wiresBranches: Bool
    private let wiresSync: Bool
    private let wiresPush: Bool
    private let wiresCheckRemote: Bool

    /// A nil route input leaves that route unwired.
    init(
        support: GitMutationSupport = .everything,
        statusJSON: String,
        branchesJSON: String? = nil,
        previewJSON: String? = nil,
        pushJSON: String? = nil,
        checksRemote: Bool = false
    ) {
        self.support = support
        self.statusJSON = statusJSON
        self.branchesJSON = branchesJSON ?? ""
        self.previewJSON = previewJSON ?? ""
        self.pushJSON = pushJSON ?? ""
        wiresBranches = branchesJSON != nil
        wiresSync = previewJSON != nil
        wiresPush = pushJSON != nil
        wiresCheckRemote = checksRemote
    }

    /// Slice 2: staging, commit and branches.
    static func mutation(statusJSON: String = GitMutationTests.status()) -> GitRepositoryHarness {
        GitRepositoryHarness(support: .all, statusJSON: statusJSON, branchesJSON: GitMutationTests.branches)
    }

    /// Slice 3: the Sync preview, without push.
    static func sync(
        support: GitMutationSupport = .everything,
        statusJSON: String = GitSyncTests.status()
    ) -> GitRepositoryHarness {
        GitRepositoryHarness(support: support, statusJSON: statusJSON, previewJSON: GitSyncTests.preview())
    }

    /// Push and "Check the remote" on top of Sync.
    static func push(support: GitMutationSupport = .withPush) -> GitRepositoryHarness {
        GitRepositoryHarness(
            support: support,
            statusJSON: GitSyncTests.status(),
            previewJSON: GitSyncTests.preview(),
            pushJSON: GitPushTests.preview(),
            checksRemote: true
        )
    }

    private func next(_ queue: inout [Reply]) throws -> GitMutationReceipt {
        guard !queue.isEmpty else { throw LatchError.transport("no scripted reply") }
        switch queue.removeFirst() {
        case .receipt(let text): return try GitMutationTests.decodeReceipt(text)
        case .failure(let error): throw error
        }
    }

    private func makeModel() -> GitRepositoryModel {
        var readBranches: GitBranchesModel.Listing?
        if wiresBranches {
            readBranches = { [unowned self] _ in
                branchReads += 1
                return try JSONDecoder().decode(GitBranchList.self, from: Data(branchesJSON.utf8))
            }
        }
        var readSync: GitSyncModel.Reading?
        if wiresSync {
            readSync = { [unowned self] _, cursor in
                previewReads += 1
                syncCursors.append(cursor)
                let text: String
                if let cursor, let page = pages[cursor] {
                    text = try page.get()
                } else {
                    text = previewJSON
                }
                return try JSONDecoder().decode(GitSyncPreview.self, from: Data(text.utf8))
            }
        }
        var readPush: GitPushModel.Reading?
        if wiresPush {
            readPush = { [unowned self] _, selection, cursor in
                pushReads.append((selection, cursor))
                let text: String
                if let cursor, let page = pushPages[cursor] {
                    text = try page.get()
                } else {
                    text = pushJSON
                }
                return try JSONDecoder().decode(GitPushPreview.self, from: Data(text.utf8))
            }
        }
        var checkRemote: GitMutationRunner.RemoteCheck?
        if wiresCheckRemote {
            checkRemote = { [unowned self] id in
                checked.append(id)
                onCheck?()
                onCheck = nil
                guard !checks.isEmpty else { throw LatchError.transport("no scripted check") }
                let text = try checks.removeFirst().get()
                return try JSONDecoder().decode(GitPushReconciliation.self, from: Data(text.utf8))
            }
        }
        return GitRepositoryModel(
            folder: "/r",
            read: { [unowned self] _ in
                reads += 1
                if failReads { throw LatchError.transport("offline") }
                return try JSONDecoder().decode(GitStatus.self, from: Data(statusJSON.utf8))
            },
            readDiff: { _, _, _, _ in throw LatchError.transport("unused") },
            hasAccess: { [unowned self] in access },
            isOnline: { [unowned self] in online },
            support: support,
            mutate: { [unowned self] action in
                sent.append(action)
                return try next(&replies)
            },
            lookupReceipt: { [unowned self] id in
                lookedUp.append(id)
                return try next(&lookups)
            },
            readBranches: readBranches,
            readSync: readSync,
            readPush: readPush,
            checkRemote: checkRemote,
            makeRequestID: { [unowned self] in
                ids += 1
                return "00000000-0000-0000-0000-\(String(format: "%012d", ids))"
            },
            sleep: { [unowned self] seconds in
                sleeps.append(seconds)
                onSleep?(sleeps.count)
            }
        )
    }
}
