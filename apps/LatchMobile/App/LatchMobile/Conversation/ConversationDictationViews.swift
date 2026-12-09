import LatchDictation
import LatchMobileKit
import SwiftUI

// The composer's dictation controls: the footer mic, and the record bar that
// takes the footer's place while the microphone is open. Modelled on Overlord
// Mobile's DictationMicButton and ComposerRecordBar, in Latch's system styles.

/// Decides whether a press on the mic is a tap (latched start and stop) or a
/// hold (push-to-talk), without the view reasoning about gesture timing.
///
/// Capture begins on press-down in both cases, so push-to-talk has no
/// threshold to wait through and a tap has no start latency. The release
/// decides: a quick one latches the recording open until the next tap, a
/// slow one ends it as the finger lifts.
struct MicPressInteraction: Equatable {
    enum State: Equatable {
        /// No recording and no finger down.
        case idle
        /// A finger is down on a recording it just started; still undecided.
        case deciding
        /// A tap latched the recording open; no finger down.
        case latched
        /// A finger is down again on a latched recording; lifting ends it.
        case latchedPressing
    }

    enum Action: Equatable {
        case none
        case start
        case stop
    }

    /// Releases at or past this read as push-to-talk. A tap is well under it;
    /// a deliberate hold is well over it.
    static let holdThreshold: TimeInterval = 0.35

    private(set) var state: State = .idle

    /// True while the finger alone holds the recording open.
    var isPushToTalk: Bool { state == .deciding }

    mutating func pressDown() -> Action {
        switch state {
        case .idle:
            state = .deciding
            return .start
        case .latched:
            state = .latchedPressing
            return .none
        case .deciding, .latchedPressing:
            return .none
        }
    }

    mutating func pressUp(duration: TimeInterval) -> Action {
        switch state {
        case .deciding:
            if duration >= Self.holdThreshold {
                state = .idle
                return .stop
            }
            state = .latched
            return .none
        case .latchedPressing:
            state = .idle
            return .stop
        case .idle, .latched:
            return .none
        }
    }

    /// A recording is running that this mic did not start (the mic was
    /// rebuilt under it). The next tap stops it.
    mutating func adoptExistingSession() {
        guard state == .idle else { return }
        state = .latched
    }

    /// The recording ended for a reason the mic did not start: the record
    /// bar was tapped, capture failed, or the screen reset it.
    mutating func sessionEnded() {
        state = .idle
    }
}

/// The footer's mic: a 36pt circle like its neighbours. Tap to start and tap
/// again (or tap the record bar) to stop; touch and hold to talk and release
/// to stop. Neither raises the keyboard.
///
/// It stays mounted, invisible, beneath the record bar while listening, so a
/// held press keeps tracking the finger across the swap and its release
/// still ends the recording.
struct ComposerMicButton: View {
    let controls: ConversationDictationControls
    let isBusy: Bool
    let isUnavailable: Bool

    @State private var interaction = MicPressInteraction()
    @State private var pressStartedAt: Date?
    @State private var feedback = 0

    private var isListening: Bool { controls.phase == .listening }

    var body: some View {
        ComposerFooterCircle(isPressed: pressStartedAt != nil && !isListening) {
            glyph
        }
        // Press tracking, not a Button: push-to-talk needs both the finger
        // landing and lifting, and `onPressingChanged` reports the lift even
        // when the press is interrupted. Never `.disabled`: disabling it
        // while the microphone opens would cancel a hold in progress.
        .onLongPressGesture(
            minimumDuration: .infinity,
            maximumDistance: 60,
            perform: {},
            onPressingChanged: { pressing in
                pressing ? beginPress() : endPress()
            }
        )
        .sensoryFeedback(.impact(weight: .light), trigger: feedback)
        .onAppear {
            if isListening { interaction.adoptExistingSession() }
        }
        .onChange(of: isListening) { _, listening in
            if listening {
                interaction.adoptExistingSession()
            } else {
                interaction.sessionEnded()
            }
        }
        .accessibilityElement(children: .ignore)
        .accessibilityAddTraits(.isButton)
        .accessibilityLabel("Dictate message")
        .accessibilityValue(accessibilityValue)
        .accessibilityHint(isUnavailable
            ? "Double tap to try dictation again."
            : "Double tap to record, or touch and hold to talk and release when finished.")
        // VoiceOver cannot express a hold, so activation always latches.
        .accessibilityAction {
            guard !isBusy else { return }
            if isListening {
                interaction.sessionEnded()
                controls.stop()
            } else {
                _ = interaction.pressDown()
                _ = interaction.pressUp(duration: 0)
                controls.start()
            }
        }
        .accessibilityIdentifier("conversation.composer.dictate")
    }

    @ViewBuilder
    private var glyph: some View {
        if isBusy {
            ProgressView()
                .controlSize(.small)
        } else if isUnavailable {
            Image(systemName: "mic.slash")
                .foregroundStyle(.secondary)
        } else {
            Image(systemName: isListening ? "mic.fill" : "mic")
        }
    }

    private var accessibilityValue: String {
        switch controls.phase {
        case .idle: ""
        case .preparing: "Preparing"
        case .listening: "Recording"
        case .transcribing: "Transcribing"
        case .unavailable: "Unavailable"
        }
    }

    private func beginPress() {
        guard pressStartedAt == nil, !isBusy else { return }
        pressStartedAt = Date()
        if interaction.pressDown() == .start {
            feedback += 1
            controls.start()
        }
    }

    private func endPress() {
        guard let startedAt = pressStartedAt else { return }
        pressStartedAt = nil
        if interaction.pressUp(duration: Date().timeIntervalSince(startedAt)) == .stop {
            feedback += 1
            controls.stop()
        }
    }
}

/// What the footer shows while the microphone is open: one capsule, all of
/// it the stop target, with a live level meter and an elapsed clock.
struct ComposerRecordBar: View {
    /// 0...1 input level.
    var level: Double
    /// Restarts the clock when a recording begins; the bar stays mounted while
    /// hidden so it can grow from and shrink back to the mic.
    var isRecording: Bool
    let stop: () -> Void

    @State private var startedAt = Date()

    var body: some View {
        Button(action: stop) {
            HStack(spacing: 12) {
                RoundedRectangle(cornerRadius: 3, style: .continuous)
                    .fill(Color(.systemRed))
                    .frame(width: 14, height: 14)
                AudioLevelMeter(level: level, tint: Color(.systemRed), barCount: 14, maxHeight: 22)
                    .frame(maxWidth: .infinity, alignment: .leading)
                TimelineView(.periodic(from: startedAt, by: 1)) { context in
                    Text(Self.timecode(context.date.timeIntervalSince(startedAt)))
                        .font(.subheadline.weight(.medium))
                        .monospacedDigit()
                        .foregroundStyle(.primary)
                }
            }
            .padding(.horizontal, 16)
            .frame(maxWidth: .infinity, maxHeight: .infinity)
            .background(Color(.systemRed).opacity(0.14), in: Capsule())
            .overlay(Capsule().strokeBorder(Color(.systemRed).opacity(0.3), lineWidth: 1))
            .contentShape(Capsule())
        }
        .buttonStyle(.plain)
        .onChange(of: isRecording) { _, recording in
            if recording { startedAt = Date() }
        }
        .accessibilityElement(children: .ignore)
        .accessibilityAddTraits(.isButton)
        .accessibilityLabel("Stop dictation")
        .accessibilityValue("Recording")
        .accessibilityHint("Stops recording and adds what you said to your message.")
        .accessibilityIdentifier("conversation.composer.recordBar")
    }

    static func timecode(_ seconds: TimeInterval) -> String {
        let total = max(0, Int(seconds))
        return "\(total / 60):\(String(format: "%02d", total % 60))"
    }
}

/// The footer row and the record bar in one slot. The two never show
/// together: while listening the bar covers the row and is the one thing to
/// tap. It grows out of the mic's position and shrinks back into it; with
/// Reduce Motion the two simply cross-fade.
struct ComposerFooterSlot<Row: View>: View {
    var isRecording: Bool
    var level: Double
    let stopRecording: () -> Void
    @ViewBuilder var row: Row

    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @State private var micCenterX: CGFloat?
    @State private var width: CGFloat = 0

    var body: some View {
        // The row stays hit-testable while hidden: a hold that began on the
        // mic must survive the swap. The bar covers it, so nothing new lands.
        row
            .coordinateSpace(name: ComposerFooterSlotSpace.name)
            .onPreferenceChange(ComposerMicCenterKey.self) { micCenterX = $0 }
            .onGeometryChange(for: CGFloat.self) { $0.size.width } action: { width = $0 }
            .opacity(isRecording ? 0 : 1)
            .scaleEffect(reduceMotion || !isRecording ? 1 : 0.96)
            .accessibilityHidden(isRecording)
            .overlay {
                ComposerRecordBar(level: level, isRecording: isRecording, stop: stopRecording)
                    .padding(.horizontal, ComposerMetrics.hitSlop)
                    .padding(.vertical, ComposerMetrics.hitSlop / 2)
                    .opacity(isRecording ? 1 : 0)
                    .scaleEffect(
                        x: reduceMotion || isRecording ? 1 : 0.12,
                        y: reduceMotion || isRecording ? 1 : 0.7,
                        anchor: micAnchor
                    )
                    .allowsHitTesting(isRecording)
                    .accessibilityHidden(!isRecording)
            }
            .animation(reduceMotion ? .easeOut(duration: 0.15) : .spring(response: 0.34, dampingFraction: 0.82), value: isRecording)
    }

    /// Where the mic sits in the row, so the bar reads as coming from it.
    private var micAnchor: UnitPoint {
        guard let micCenterX, width > 0 else { return UnitPoint(x: 0.8, y: 0.5) }
        return UnitPoint(x: min(1, max(0, micCenterX / width)), y: 0.5)
    }
}

enum ComposerFooterSlotSpace {
    static let name = "conversation.composer.footer"
}

/// The mic's centre in the footer row, for the record bar's anchor.
struct ComposerMicCenterKey: PreferenceKey {
    static let defaultValue: CGFloat? = nil
    static func reduce(value: inout CGFloat?, nextValue: () -> CGFloat?) {
        value = nextValue() ?? value
    }
}

extension View {
    /// Reports this view's centre to the enclosing `ComposerFooterSlot`.
    func composerMicAnchor() -> some View {
        background {
            GeometryReader { proxy in
                Color.clear.preference(
                    key: ComposerMicCenterKey.self,
                    value: proxy.frame(in: .named(ComposerFooterSlotSpace.name)).midX
                )
            }
        }
    }
}

/// A small equalizer driven by the real input level, so it reads as "the
/// microphone hears you" rather than "something is animating". At silence it
/// settles to a quiet line. Under Reduce Motion the bars move only with the
/// level itself.
struct AudioLevelMeter: View {
    var level: Double
    var tint: Color
    var barCount = 4
    var barWidth: CGFloat = 3
    var maxHeight: CGFloat = 18

    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    private var clamped: Double { min(1, max(0, level)) }

    var body: some View {
        Group {
            if reduceMotion {
                bars { _ in 0.12 + 0.88 * clamped }
                    .animation(.easeOut(duration: 0.18), value: clamped)
            } else {
                TimelineView(.animation) { context in
                    let phase = context.date.timeIntervalSinceReferenceDate
                    bars { scale(for: $0, phase: phase) }
                }
            }
        }
        .accessibilityHidden(true)
    }

    private func bars(scale: @escaping (Int) -> Double) -> some View {
        HStack(alignment: .center, spacing: barWidth) {
            ForEach(0..<barCount, id: \.self) { index in
                Capsule(style: .continuous)
                    .fill(tint)
                    .frame(width: barWidth, height: barWidth + (maxHeight - barWidth) * CGFloat(scale(index)))
            }
        }
        .frame(height: maxHeight)
    }

    private func scale(for index: Int, phase: TimeInterval) -> Double {
        let offset = Double(index) * 0.7
        let rate = 5.4 + Double(index % 3) * 0.9
        let wave = (sin(phase * rate + offset) + 1) / 2
        let center = Double(barCount - 1) / 2
        let distance = center == 0 ? 0 : abs(Double(index) - center) / center
        let taper = 1 - 0.3 * distance
        let amplitude = 0.1 + 0.9 * clamped
        return min(1, amplitude * (0.45 + 0.55 * wave) * taper)
    }
}
