/// What a paired phone is allowed to do, as the Mac stores and enforces it.
/// Each app adds its own labels.
public enum DevicePermission: String, Codable, CaseIterable, Equatable, Sendable {
    /// List sessions and read events or terminal output.
    case observe
    /// Also send messages and answer prompts.
    case interact
    /// Also send terminal bytes and resize.
    case control

    /// Whether this grant covers an operation needing `required`.
    public func permits(_ required: DevicePermission) -> Bool { rank >= required.rank }

    private var rank: Int {
        switch self {
        case .observe: return 0
        case .interact: return 1
        case .control: return 2
        }
    }
}
