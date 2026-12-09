#if LATCH_DICTATIONKIT
import DictationKit
import Foundation
import Observation

/// `ComposerDictationService` over DictationKit's `DictationService`.
///
/// Everything audible happens in the package: on-device capture, the shared
/// Parakeet model when it is installed (Apple's on-device recognizer when it
/// is not), and appending the result to the draft. This adapter only maps the
/// phase for the composer and holds a push-to-talk release that lands before
/// the microphone has opened.
@MainActor
@Observable
final class DictationKitComposerService: ComposerDictationService {
    let isOffered = true

    @ObservationIgnored private let service: DictationService
    @ObservationIgnored private var startTask: Task<Void, Never>?
    @ObservationIgnored private var stopRequested = false

    init(service: DictationService? = nil) {
        self.service = service ?? DictationService(
            recordingFilePrefix: "latch-dictation",
            audioSessionQueueLabel: "com.overlord.latch.ios.dictation.audio-session",
            loggerSubsystem: "com.overlord.latch.ios"
        )
    }

    // Computed from the package's observable state, so a view reading these
    // follows the package's changes directly.
    var phase: ComposerDictationPhase {
        switch service.phase {
        case .idle: .idle
        case .preparing: .preparing
        case .listening: .listening
        case .transcribing: .transcribing
        case let .unavailable(reason): .unavailable(reason)
        }
    }

    var level: Double { service.inputLevel }

    var notice: String? { service.notice }

    func start(appendingTo draft: String, updateDraft: @escaping @MainActor (String) -> Void) {
        switch service.phase {
        case .idle, .unavailable: break
        case .preparing, .listening, .transcribing: return
        }
        stopRequested = false
        startTask?.cancel()
        startTask = Task { [weak self, service] in
            // The package captures `draft` now and applies the transcript to
            // it exactly once, however often the composer redraws meanwhile.
            await service.start(appendingTo: draft) { text in
                MainActor.assumeIsolated { updateDraft(text) }
            }
            guard let self, !Task.isCancelled else { return }
            startTask = nil
            if stopRequested {
                stopRequested = false
                service.stop()
            }
        }
    }

    func stop() {
        switch service.phase {
        case .listening:
            service.stop()
        case .preparing:
            stopRequested = true
        case .idle, .transcribing, .unavailable:
            break
        }
    }

    func reset() {
        startTask?.cancel()
        startTask = nil
        stopRequested = false
        service.reset()
    }
}
#endif
