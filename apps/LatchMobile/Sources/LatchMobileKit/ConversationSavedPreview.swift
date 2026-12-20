import Foundation

extension AppModel {
    public var canReadConversationSavedContent: Bool {
        guard let pairedDevice else { return false }
        return pairedDevice.isActive && pairedDevice.permission.permits(.observe)
            && gateway != nil && linkState.isUsable
    }
}

/// Bounded saved content from the host's conversation history.
public enum ConversationSavedPreview: Decodable, Equatable, Sendable {
    case commandOutput(text: String, truncated: Bool)
    case inlinePNG(Data)

    private enum CodingKeys: String, CodingKey { case kind, text, truncated, base64 }
    private enum Kind: String, Decodable { case commandOutput, inlinePng }

    public init(from decoder: Decoder) throws {
        let values = try decoder.container(keyedBy: CodingKeys.self)
        switch try values.decode(Kind.self, forKey: .kind) {
        case .commandOutput:
            self = .commandOutput(
                text: try values.decode(String.self, forKey: .text),
                truncated: try values.decode(Bool.self, forKey: .truncated)
            )
        case .inlinePng:
            guard let data = Data(base64Encoded: try values.decode(String.self, forKey: .base64)),
                  data.count <= 360 * 1024 else {
                throw DecodingError.dataCorruptedError(
                    forKey: .base64, in: values, debugDescription: "Invalid inline PNG preview"
                )
            }
            self = .inlinePNG(data)
        }
    }

    /// The notice itself advertises preview availability on a supported host.
    public static func label(for item: ConversationItem) -> String? {
        guard item.id.hasPrefix("derived-"), item.id.utf8.count == 72 else { return nil }
        switch item.kind {
        case .notice("historicalInlineImage", let text), .notice("historicalCommandOutput", let text):
            return text
        default:
            return nil
        }
    }
}
