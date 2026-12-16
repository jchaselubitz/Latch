import Foundation

/// How the composer behaves on arrival, apart from whether sending is
/// allowed. What the empty field says depends on the session's connector and
/// so lives with the session (`SessionConnector.composerPlaceholder`); the
/// presentation layer names no provider.
public enum ConversationComposerChrome {
    /// Slash commands use the terminal path even when ordinary messages can
    /// be queued through the bridge. Only a confirmed idle host can take one.
    public static func canUseSlashCommands(
        viewState: ConversationViewState, state: ConversationState?, canSend: Bool
    ) -> Bool {
        canSend && state?.phase == "idle" && state?.pendingRequest == nil
            && (viewState == .ready || viewState == .empty)
    }
}
