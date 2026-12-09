import Foundation
import Observation

/// Where a dictation is, as the composer shows it.
public enum ComposerDictationPhase: Equatable, Sendable {
    case idle
    /// Asking for permission or opening the microphone, before audio is taken.
    case preparing
    case listening
    /// Audio has stopped; the text is on its way.
    case transcribing
    /// The last attempt failed; the message says why. Tapping the mic tries
    /// again.
    case unavailable(String)
}

/// Speech-to-text for one conversation screen's composer.
///
/// The screen owns one for as long as it is shown and resets it when it
/// leaves or the session changes. The composer never sees a service, only the
/// plain controls derived from one, so previews and the screenshot harness
/// can stand in for the real recorder.
///
/// **Transcript delivery.** `start(appendingTo:updateDraft:)` captures the
/// draft as it is when recording starts. When the transcript is ready the
/// service calls `updateDraft` once, with that draft and the new text joined
/// (DictationKit's appending rule). A dictation is never sent or queued by
/// itself, and an empty or cancelled one changes nothing.
///
/// Implementations are `@Observable`, so a view reading `phase` or `level`
/// redraws as they change.
@MainActor
public protocol ComposerDictationService: AnyObject, Observable {
    /// Whether this build offers dictation at all. When false the composer
    /// shows no mic, and nothing else here is ever called.
    var isOffered: Bool { get }
    var phase: ComposerDictationPhase { get }
    /// The smoothed input level while listening, 0...1; 0 otherwise.
    var level: Double { get }
    /// A quiet line about the last dictation, such as the fallback to Apple's
    /// recognizer when the shared model is not installed. Nil when there is
    /// nothing to say.
    var notice: String? { get }

    /// Begins listening. Does nothing while a dictation is already running.
    func start(appendingTo draft: String, updateDraft: @escaping @MainActor (String) -> Void)
    /// Stops listening and transcribes what was heard. A stop that arrives
    /// while the microphone is still opening (a push-to-talk release) is
    /// honoured as soon as it opens.
    func stop()
    /// Abandons any dictation in progress without touching the draft.
    func reset()
}

/// The service in builds without DictationKit: never offered, so no mic.
@MainActor
@Observable
public final class UnofferedComposerDictation: ComposerDictationService {
    public let isOffered = false
    public let phase = ComposerDictationPhase.idle
    public let level: Double = 0
    public let notice: String? = nil

    public init() {}

    public func start(appendingTo draft: String, updateDraft: @escaping @MainActor (String) -> Void) {}
    public func stop() {}
    public func reset() {}
}

/// What this build of Latch can do with dictation.
public enum LatchDictation {
    /// True when the app was built with the private DictationKit package.
    public static var isIncluded: Bool {
#if LATCH_DICTATIONKIT
        true
#else
        false
#endif
    }

    /// A new service for one conversation screen.
    @MainActor
    public static func makeComposerService() -> any ComposerDictationService {
#if LATCH_DICTATIONKIT
        DictationKitComposerService()
#else
        UnofferedComposerDictation()
#endif
    }
}
