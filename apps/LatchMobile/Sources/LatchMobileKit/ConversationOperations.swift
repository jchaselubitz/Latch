import CryptoKit
import Foundation

public enum ConversationHostQueueTiming: String, Equatable, Sendable {
    case afterTurn
    case nextEligibleBatch
}

extension ConversationState {
    /// Old Claude bridges proved queue ownership through the withdrawal offer.
    /// An unfamiliar explicit timing must never fall back to that inference.
    public var offeredHostQueueTiming: ConversationHostQueueTiming? {
        if let hostQueueTiming { return ConversationHostQueueTiming(rawValue: hostQueueTiming) }
        return connector?.id == "claude" && withdrawMessage != nil ? .afterTurn : nil
    }
}

public enum ConversationOperationStatus: String, Codable, Equatable, Sendable {
    case sending
    case queued
    case refused
    case ambiguous
    case manualReview = "manual_review"
}

/// A locally initiated operation remains separate from Hub-owned items.  This
/// lets a refusal retain the person's text for retry without inventing a
/// conversation mutation, and makes ambiguous delivery unmistakable.
public struct ConversationOperation: Codable, Equatable, Identifiable, Sendable {
    public let id: String
    public let text: String
    public let operationEpoch: String
    public let steerTurnId: String?
    public let createdAt: Date
    public var status: ConversationOperationStatus
    public var reason: String?
    public var itemId: String?
    // Optional so caches from older clients still decode.
    var requiresQueueIdentity: Bool? = nil

    public init(
        id: String,
        text: String,
        operationEpoch: String,
        steerTurnId: String? = nil,
        createdAt: Date = .now,
        status: ConversationOperationStatus = .sending,
        reason: String? = nil,
        itemId: String? = nil
    ) {
        self.id = id
        self.text = text
        self.operationEpoch = operationEpoch
        self.steerTurnId = steerTurnId
        self.createdAt = createdAt
        self.status = status
        self.reason = reason
        self.itemId = itemId
    }

    /// The transcript row shown for this operation until the host's own item
    /// replaces it.
    public var optimisticItemID: String { "operation:\(id)" }

    /// The Hub's canonical ID for owner-aware queued sends. An ambiguous
    /// receipt has no item ID, and the canonical row can arrive first.
    var canonicalQueueItemID: String {
        let digest = SHA256.hash(data: Data("hub\u{0}\(operationEpoch)\u{0}\(id)".utf8))
        return "derived-" + digest.map { String(format: "%02x", $0) }.joined()
    }
}

/// A message the person sent while the agent could not take one. It can still
/// be edited, removed or steered, and goes out by itself, oldest first, once
/// the agent is ready.
///
/// It waits on the host where the host can hold it, so it goes out with the
/// phone asleep. Otherwise it waits on this phone, in memory only like the
/// draft.
public struct ConversationQueuedMessage: Equatable, Identifiable, Sendable {
    /// What is being done to a waiting message right now.
    public enum Activity: Equatable, Sendable {
        /// Nothing beyond waiting its turn.
        case waiting
        /// Being taken back into the draft.
        case withdrawing
        case removing
        /// Being sent into the running turn.
        case steering
        /// The host has claimed the row and is handing it to the agent.
        case handingOff
        /// The connection came back and the host is being asked what became
        /// of a change to it.
        case checking
    }

    /// The host's item id when the host holds it; this phone's own id
    /// otherwise. Unique among waiting messages, whatever their text.
    public let id: String
    public let text: String
    /// The host has confirmed it holds this message.
    public let isOnHost: Bool
    /// A change to it can be asked for now.
    public let canChange: Bool
    /// Why the last change did not happen.
    public let failure: String?
    /// Why it cannot be changed right now, when changing it is otherwise
    /// supported. Nil with `canChange` false means the host does not let
    /// waiting messages change at all, so no control is offered.
    public let holdReason: String?
    public let activity: Activity
    public let hostQueueTiming: ConversationHostQueueTiming?

    public init(
        id: String = UUID().uuidString,
        text: String,
        isOnHost: Bool = false,
        canChange: Bool = true,
        failure: String? = nil,
        holdReason: String? = nil,
        activity: Activity = .waiting,
        hostQueueTiming: ConversationHostQueueTiming? = nil
    ) {
        self.id = id
        self.text = text
        self.isOnHost = isOnHost
        self.canChange = canChange
        self.failure = failure
        self.holdReason = canChange ? nil : holdReason
        self.activity = activity
        self.hostQueueTiming = hostQueueTiming
    }
}

/// Text a withdrawn message gave back while the draft could not take it:
/// files were staged, a request was waiting or a message was on its way. It
/// waits here, in memory only, until the person adds it to the draft or
/// discards it. It is never sent by itself.
public struct ConversationReturnedText: Equatable, Identifiable, Sendable {
    /// The id of the change that withdrew it.
    public let id: String
    public let text: String

    public init(id: String, text: String) {
        self.id = id
        self.text = text
    }
}

/// A draft sent into the running turn that the turn has not yet shown. It is
/// not waiting and not yet history: only its status is shown.
public struct ConversationPendingSteer: Equatable, Identifiable, Sendable {
    /// The operation id it was sent with.
    public let id: String
    /// The connection is not open, or has just come back and the host is
    /// being asked what became of it.
    public let isChecking: Bool

    /// The transcript row its operation stands for until the turn shows it.
    public var optimisticItemID: String { "operation:\(id)" }

    public init(id: String, isChecking: Bool = false) {
        self.id = id
        self.isChecking = isChecking
    }
}

/// One change asked of a message the host holds. The message leaves the queue
/// only when the host says so: it may be delivered before the request lands.
struct ConversationQueueChange: Equatable, Sendable {
    enum Kind: Equatable, Sendable {
        case edit
        case remove
        case steer(turnID: String)

        var activity: ConversationQueuedMessage.Activity {
            switch self {
            case .edit: .withdrawing
            case .remove: .removing
            case .steer: .steering
            }
        }
    }

    let id: String
    let itemID: String
    let text: String
    let kind: Kind
    var isInFlight = true
    /// Asked about again after a reconnect; the answer has not come yet.
    var isChecking = false
    var failure: String?
}

public enum ConversationResolveStatus: Equatable, Sendable {
    /// Sent; the host has not answered yet.
    case sending
    /// The host applied the answer. The request settles when the transcript
    /// says so.
    case accepted
    /// The host declined to apply the answer, for the reason it gave.
    case refused
    /// It is unknown whether the host applied the answer.
    case ambiguous
    /// The answer never left the phone.
    case notSent
}

/// One explicit answer to one request. Like a send, each answer is its own
/// operation: answering again after a refusal is a new attempt, never a
/// replay of the old one.
public struct ConversationResolveAttempt: Equatable, Identifiable, Sendable {
    /// The operation id sent with the answer.
    public let id: String
    public let requestId: String
    public let choice: String
    public var status: ConversationResolveStatus
    public var reason: String?

    public init(
        id: String,
        requestId: String,
        choice: String,
        status: ConversationResolveStatus = .sending,
        reason: String? = nil
    ) {
        self.id = id
        self.requestId = requestId
        self.choice = choice
        self.status = status
        self.reason = reason
    }

    /// An answer on its way or already applied is not offered again.
    public var isInFlight: Bool { status == .sending || status == .accepted }
}

