import SwiftUI

// The two-row composer's look: a Liquid Glass shell holding the text field
// above a footer row of subtle circular buttons.
//
// These types are deliberately self-contained (SwiftUI only, no Latch
// models) so they can move into a package shared with Overlord Mobile later.

/// The composer's measurements.
///
/// Twin: Overlord Mobile keeps its own copy of this design in
/// OverlordCore/Compose (objective coo:1475.cafx, `LiveChatComposerBar`).
/// The two apps copy rather than share the code; change a value here only
/// together with that copy, so the composers keep reading as one control.
enum ComposerMetrics {
    /// The shell's continuous rounded-rectangle corner radius.
    static let cornerRadius: CGFloat = 28
    /// The shell's edge stroke.
    static let hairline: CGFloat = 0.5
    /// From the glass edge to the content inside it.
    static let contentInset: CGFloat = 14
    /// From the screen (or column) edge to the shell.
    static let horizontalMargin: CGFloat = 12
    /// Between the field row and the footer row.
    static let rowSpacing: CGFloat = 8
    /// A footer button's visible circle.
    static let footerButtonSize: CGFloat = 36
    /// A footer button's hit target, never smaller than this.
    static let hitTarget: CGFloat = 44
    /// How far a footer button's hit target reaches past its circle on each
    /// side. The footer row pulls itself out by this much so the circles,
    /// not the targets, line up with the content inset.
    static let hitSlop: CGFloat = (hitTarget - footerButtonSize) / 2
    /// The footer buttons' fill: `Color.primary` at this opacity.
    static let subtleFillOpacity: Double = 0.06
    static let subtleFillOpacityDark: Double = 0.10
    /// The field shows one line at rest and grows upward to this many.
    static let fieldLineLimit = 1...8
}

/// The composer's shell: Liquid Glass on iOS 26, interactive so it answers a
/// press, with a hairline edge. Before iOS 26 it is regular material with the
/// same hairline, as `FloatingControl` falls back.
struct ComposerGlassShell: ViewModifier {
    var cornerRadius: CGFloat = ComposerMetrics.cornerRadius

    func body(content: Content) -> some View {
        let shape = RoundedRectangle(cornerRadius: cornerRadius, style: .continuous)
        Group {
            if #available(iOS 26, *) {
                content.glassEffect(.regular.interactive(), in: shape)
            } else {
                content.background(.regularMaterial, in: shape)
            }
        }
        .overlay {
            shape.strokeBorder(Color(.separator), lineWidth: ComposerMetrics.hairline)
        }
        .contentShape(shape)
    }
}

extension View {
    /// Draws this view on the composer's glass shell.
    func composerGlassShell(cornerRadius: CGFloat = ComposerMetrics.cornerRadius) -> some View {
        modifier(ComposerGlassShell(cornerRadius: cornerRadius))
    }
}

/// Groups the composer's glass (the shell and a glass suggestion list above
/// it) so the shapes render and sample together on iOS 26. `spacing` is how
/// close two shapes come before they melt into one; zero keeps them apart.
/// Before iOS 26 it lays its content out unchanged.
struct ComposerGlassGroup<Content: View>: View {
    var spacing: CGFloat = 0
    @ViewBuilder var content: Content

    var body: some View {
        if #available(iOS 26, *) {
            GlassEffectContainer(spacing: spacing) { content }
        } else {
            content
        }
    }
}

/// A footer button: a 36pt circle with a subtle fill inside a 44pt hit
/// target. `prominent` fills it with the accent instead, for the one primary
/// action when it would go through.
///
/// It grows with Dynamic Type up to `FloatingControlMetrics.largestTypeSize`.
/// Works for menus too, with `.menuStyle(.button)`.
struct ComposerFooterButtonStyle: ButtonStyle {
    var prominent = false

    func makeBody(configuration: Configuration) -> some View {
        ComposerFooterCircle(prominent: prominent, isPressed: configuration.isPressed) {
            configuration.label
        }
    }
}

/// The circle a footer button draws; see `ComposerFooterButtonStyle`.
struct ComposerFooterCircle<Label: View>: View {
    var prominent = false
    var isPressed = false
    @ViewBuilder var label: Label

    var body: some View {
        ComposerFooterCircleSurface(prominent: prominent, isPressed: isPressed, label: label)
            .dynamicTypeSize(...FloatingControlMetrics.largestTypeSize)
    }
}

private struct ComposerFooterCircleSurface<Label: View>: View {
    let prominent: Bool
    let isPressed: Bool
    let label: Label

    @Environment(\.colorScheme) private var colorScheme
    @Environment(\.isEnabled) private var isEnabled
    @ScaledMetric(relativeTo: .body) private var scale: CGFloat = 1

    private var side: CGFloat { (ComposerMetrics.footerButtonSize * scale).rounded() }
    private var target: CGFloat { side + 2 * ComposerMetrics.hitSlop }

    var body: some View {
        label
            .font(.body.weight(.semibold))
            .foregroundStyle(prominent ? AnyShapeStyle(Color.white) : AnyShapeStyle(isEnabled ? Color.primary : Color.secondary))
            .frame(width: side, height: side)
            .background(fill, in: Circle())
            .opacity(isPressed ? 0.6 : 1)
            .frame(width: target, height: target)
            .contentShape(Rectangle())
    }

    private var fill: Color {
        if prominent { return .accentColor }
        return Color.primary.opacity(colorScheme == .dark
            ? ComposerMetrics.subtleFillOpacityDark
            : ComposerMetrics.subtleFillOpacity)
    }
}
