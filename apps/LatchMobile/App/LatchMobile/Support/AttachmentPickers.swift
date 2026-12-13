import ChatCore
import ChatUI
import LatchMobileKit
import PhotosUI
import SwiftUI
import UIKit
import UniformTypeIdentifiers

// Getting files into the next message. ChatKit asks for a source and draws
// what is staged; choosing, reading and encoding a file are the app's.

extension ChatAttachmentSource {
    /// What the composer's "+" menu can pick from on this device.
    static var available: [ChatAttachmentSource] {
        UIImagePickerController.isSourceTypeAvailable(.camera)
            ? [.photoLibrary, .camera, .files]
            : [.photoLibrary, .files]
    }
}

/// Presents the picker the "+" menu chose and turns what comes back into an
/// attachment. Photos become JPEG, which every agent can read; HEIC from the
/// library is not something an agent's image tool will open.
struct AttachmentPickers: ViewModifier {
    @Binding var source: ChatAttachmentSource?
    let add: ((ConversationAttachment) -> Void)?

    @State private var photoSelection: [PhotosPickerItem] = []

    func body(content: Content) -> some View {
        content
            .photosPicker(
                isPresented: isPresented(.photoLibrary),
                selection: $photoSelection,
                maxSelectionCount: 4,
                matching: .images
            )
            .onChange(of: photoSelection) { _, items in
                guard !items.isEmpty else { return }
                photoSelection = []
                Task { await loadPhotos(items) }
            }
            .fullScreenCover(isPresented: isPresented(.camera)) {
                CameraCapture { image in
                    source = nil
                    if let image { deliver(ConversationAttachment(image: image, name: "camera.jpg")) }
                }
                .ignoresSafeArea()
            }
            .fileImporter(
                isPresented: isPresented(.files),
                allowedContentTypes: [.item],
                allowsMultipleSelection: true
            ) { result in
                guard case .success(let urls) = result else { return }
                urls.forEach(deliver(file:))
            }
    }

    private func isPresented(_ kind: ChatAttachmentSource) -> Binding<Bool> {
        Binding(
            get: { source == kind },
            set: { if !$0, source == kind { source = nil } }
        )
    }

    @MainActor
    private func loadPhotos(_ items: [PhotosPickerItem]) async {
        for item in items {
            guard let data = try? await item.loadTransferable(type: Data.self),
                  let image = UIImage(data: data)
            else { continue }
            deliver(ConversationAttachment(image: image, name: "photo.jpg"))
        }
    }

    private func deliver(_ attachment: ConversationAttachment?) {
        if let attachment { add?(attachment) }
    }

    private func deliver(file url: URL) {
        guard let add else { return }
        let scoped = url.startAccessingSecurityScopedResource()
        defer { if scoped { url.stopAccessingSecurityScopedResource() } }
        guard let data = try? Data(contentsOf: url) else { return }
        let isImage = UTType(filenameExtension: url.pathExtension)?.conforms(to: .image) == true
        let thumbnail = isImage ? UIImage(data: data).flatMap(AttachmentImageEncoding.thumbnail) : nil
        add(ConversationAttachment(
            name: url.lastPathComponent,
            data: data,
            kind: isImage ? .image : .file,
            thumbnail: thumbnail
        ))
    }
}

extension View {
    func attachmentPickers(
        source: Binding<ChatAttachmentSource?>,
        add: ((ConversationAttachment) -> Void)?
    ) -> some View {
        modifier(AttachmentPickers(source: source, add: add))
    }
}

extension ConversationAttachment {
    /// A picture as JPEG. Nil when it cannot be encoded.
    init?(image: UIImage, name: String) {
        guard let jpeg = AttachmentImageEncoding.jpeg(image) else { return nil }
        self.init(name: name, data: jpeg, kind: .image, thumbnail: AttachmentImageEncoding.thumbnail(image))
    }

    /// Reads a file pasted or dropped into the composer. Nil when its source
    /// will not hand it over.
    @MainActor
    static func load(_ file: ChatPastedFile) async -> ConversationAttachment? {
        guard let data = await data(of: file) else { return nil }
        let isImage = file.type.conforms(to: .image)
        let suggested = file.provider.suggestedName ?? ""
        let name = suggested.isEmpty ? (isImage ? "pasted-image" : "pasted-file") : suggested
        if isImage, let image = UIImage(data: data) {
            return ConversationAttachment(image: image, name: (name as NSString).deletingPathExtension + ".jpg")
        }
        // A suggested name often comes without its extension.
        let named = UTType(filenameExtension: (name as NSString).pathExtension)?.isDeclared == true
        let suffix = named ? nil : file.type.preferredFilenameExtension
        return ConversationAttachment(
            name: suffix.map { "\(name).\($0)" } ?? name, data: data, kind: isImage ? .image : .file
        )
    }

    private static func data(of file: ChatPastedFile) async -> Data? {
        await withCheckedContinuation { continuation in
            _ = file.provider.loadDataRepresentation(forTypeIdentifier: file.type.identifier) { data, _ in
                continuation.resume(returning: data)
            }
        }
    }
}

private enum AttachmentImageEncoding {
    /// Long edge a photo is reduced to. Agents downscale larger images anyway,
    /// so sending more only costs upload time on a phone connection.
    static let maximumPixels: CGFloat = 2048

    static func jpeg(_ image: UIImage) -> Data? {
        let longest = max(image.size.width, image.size.height) * image.scale
        guard longest > maximumPixels else { return image.jpegData(compressionQuality: 0.85) }
        let factor = maximumPixels / longest
        let size = CGSize(
            width: image.size.width * image.scale * factor,
            height: image.size.height * image.scale * factor
        )
        let format = UIGraphicsImageRendererFormat()
        format.scale = 1
        let resized = UIGraphicsImageRenderer(size: size, format: format).image { _ in
            image.draw(in: CGRect(origin: .zero, size: size))
        }
        return resized.jpegData(compressionQuality: 0.85)
    }

    static func thumbnail(_ image: UIImage) -> Data? {
        image.preparingThumbnail(of: CGSize(width: 168, height: 168))?.jpegData(compressionQuality: 0.7)
    }
}

/// The system camera, for one still photo.
private struct CameraCapture: UIViewControllerRepresentable {
    let finish: (UIImage?) -> Void

    func makeCoordinator() -> Coordinator { Coordinator(finish: finish) }

    func makeUIViewController(context: Context) -> UIImagePickerController {
        let picker = UIImagePickerController()
        picker.sourceType = .camera
        picker.cameraCaptureMode = .photo
        picker.delegate = context.coordinator
        return picker
    }

    func updateUIViewController(_ controller: UIImagePickerController, context: Context) {}

    final class Coordinator: NSObject, UIImagePickerControllerDelegate, UINavigationControllerDelegate {
        let finish: (UIImage?) -> Void

        init(finish: @escaping (UIImage?) -> Void) { self.finish = finish }

        func imagePickerController(
            _ picker: UIImagePickerController,
            didFinishPickingMediaWithInfo info: [UIImagePickerController.InfoKey: Any]
        ) {
            finish(info[.originalImage] as? UIImage)
        }

        func imagePickerControllerDidCancel(_ picker: UIImagePickerController) {
            finish(nil)
        }
    }
}
