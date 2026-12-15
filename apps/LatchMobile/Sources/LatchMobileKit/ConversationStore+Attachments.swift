import Foundation

// MARK: - Attachments

extension ConversationStore {
    public var isUploadingAttachments: Bool { attachmentPhase == .uploading }

    /// Adds a file to the next message. A file larger than the Mac accepts is
    /// refused here, with the reason in `attachmentPhase`, rather than
    /// uploaded only to be turned away.
    @discardableResult
    public func addAttachment(_ attachment: ConversationAttachment, maximumBytes: Int?) -> Bool {
        guard isWritable, !isUploadingAttachments else { return false }
        if let maximumBytes, attachment.byteCount > maximumBytes {
            let limit = ByteCountFormatter.string(fromByteCount: Int64(maximumBytes), countStyle: .file)
            attachmentPhase = .failed("\(attachment.name) is larger than the \(limit) your Mac accepts.")
            return false
        }
        attachments.append(attachment)
        attachmentPhase = .idle
        return true
    }

    /// Takes a file back out of the next message. Not while it is uploading.
    public func removeAttachment(_ id: UUID) {
        guard !isUploadingAttachments else { return }
        attachments.removeAll { $0.id == id }
        if case .failed = attachmentPhase { attachmentPhase = .idle }
    }

    /// Uploads every file the Mac does not already have, then sends the text
    /// with their paths appended as one ordinary message.
    ///
    /// The order matters: the agent must never read a path before the file is
    /// there. So nothing is sent until every upload has succeeded. Any failure
    /// sends nothing, returns the text to the draft, and keeps the files —
    /// with the receipts of those that did arrive, so a retry uploads only
    /// what is missing.
    ///
    /// With `requiringIdleAgent`, as for Send, the message must still start a
    /// new turn once the files are up; if the agent got busy meanwhile,
    /// nothing is sent and the text and files stay for a fresh tap.
    func sendWithAttachments(text: String, requiringIdleAgent: Bool = false) {
        guard !isUploadingAttachments, canSend, socketCanCarry, connectionError == nil,
              state?.phase != "working", state?.pendingRequest == nil,
              let uploadEpoch = operationEpoch else {
            restoreDraft(text)
            return
        }
        attachmentPhase = .uploading
        let uploader: any ConversationAttachmentUploading = attachmentUploader ?? gateway
        let sessionID = sessionID
        attachmentSendTask = Task { [weak self] in
            guard let self else { return }
            // Adding and removing are refused while uploading, so these
            // indices stay valid across each await.
            for index in attachments.indices where attachments[index].receipt == nil {
                guard isWritable, !Task.isCancelled else {
                    failAttachmentSend(text: text, reason: "This device can no longer send files here.")
                    return
                }
                let attachment = attachments[index]
                do {
                    attachments[index].receipt = try await uploader.uploadAttachment(
                        sessionID: sessionID,
                        name: attachment.name,
                        data: attachment.data
                    )
                } catch {
                    failAttachmentSend(text: text, reason: Self.uploadFailureReason(error))
                    return
                }
            }
            // The agent may have become busy while the files uploaded. They
            // stay on the Mac and in the composer; the next send reuses them.
            attachmentPhase = .idle
            guard !Task.isCancelled,
                  canSend, socketCanCarry, connectionError == nil, operationEpoch == uploadEpoch,
                  state?.phase != "working", state?.pendingRequest == nil else {
                failAttachmentSend(
                    text: text,
                    reason: sendReason ?? sendNowBlockedReason ?? "The agent cannot take a message right now."
                )
                return
            }
            if requiringIdleAgent, let reason = sendNowBlockedReason {
                failAttachmentSend(text: text, reason: reason)
                return
            }
            let message = ConversationAttachmentMessage.compose(
                text: text,
                paths: attachments.compactMap { $0.receipt?.path }
            )
            attachments = []
            attachmentPhase = .idle
            enqueue(text: message, operationEpoch: uploadEpoch)
        }
    }

    private func failAttachmentSend(text: String, reason: String) {
        attachmentPhase = .failed(reason)
        guard isWritable, !Task.isCancelled else {
            attachments = []
            return
        }
        restoreDraft(text)
    }

    /// Puts unsent text back in front of anything typed since.
    private func restoreDraft(_ text: String) {
        let text = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !text.isEmpty else { return }
        draft = draft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
            ? text
            : text + "\n\n" + draft
    }

    private static func uploadFailureReason(_ error: Error) -> String {
        if let error = error as? LatchError {
            if case .refused(let reason) = error { return reason }
            return "The attachment did not reach your Mac. \(error.message)"
        }
        return "The attachment did not reach your Mac. \(error.localizedDescription)"
    }
}
