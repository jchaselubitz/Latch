import LatchDictation
import LatchMobileKit
import SwiftUI

// Speech-to-text for the composer comes from `LatchDictation`, which wraps
// the private DictationKit package in builds that opt in and offers nothing
// otherwise. See apps/LatchMobile/Dictation/README.md.

/// What the composer's mic slot needs, as plain values and closures so the
/// composer can be previewed in any dictation state without a service.
struct ConversationDictationControls {
    var phase: ComposerDictationPhase
    var level: Double
    /// A quiet line about the last dictation (the Apple fallback, say).
    var notice: String?
    var start: () -> Void
    var stop: () -> Void

    /// The phase as the kit's layout rules read it.
    var layoutState: ConversationComposerLayout.Dictation {
        switch phase {
        case .idle: .idle
        case .preparing: .preparing
        case .listening: .listening
        case .transcribing: .transcribing
        case .unavailable: .unavailable
        }
    }

    /// Why the last attempt failed, if it did.
    var failure: String? {
        if case let .unavailable(reason) = phase { return reason }
        return nil
    }

    /// Nil when the service is not offered in this build, so no mic shows.
    /// Read inside a view's body, so the view follows the service's changes.
    /// The transcript is appended to the draft by the service, once.
    @MainActor
    init?(service: any ComposerDictationService, draft: Binding<String>) {
        guard service.isOffered else { return nil }
        phase = service.phase
        level = service.level
        notice = service.notice
        start = { [weak service] in
            service?.start(appendingTo: draft.wrappedValue) { draft.wrappedValue = $0 }
        }
        stop = { [weak service] in service?.stop() }
    }

    init(
        phase: ComposerDictationPhase,
        level: Double = 0,
        notice: String? = nil,
        start: @escaping () -> Void = {},
        stop: @escaping () -> Void = {}
    ) {
        self.phase = phase
        self.level = level
        self.notice = notice
        self.start = start
        self.stop = stop
    }
}
