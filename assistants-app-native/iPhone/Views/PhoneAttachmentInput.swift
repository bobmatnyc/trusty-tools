import SwiftUI
import UniformTypeIdentifiers
import ImageIO

private let trustyAttachmentType = UTType(exportedAs: LocalIdentifiers.app("attachment"), conformingTo: .data)

private extension NSItemProvider {
    var attachmentType: UTType? {
        let types = registeredTypeIdentifiers.compactMap { UTType($0) }
        if registeredTypeIdentifiers.contains(trustyAttachmentType.identifier) { return trustyAttachmentType }
        if types.contains(.fileURL) { return .fileURL }
        return types.first { type in
            type.conforms(to: .data) && (!type.conforms(to: .text) || suggestedName != nil) && !type.conforms(to: .url)
                && type.preferredFilenameExtension != nil
        }
    }
}

struct PhoneDraftEditor: UIViewRepresentable {
    @Binding var text: String
    @Binding var editing: Bool
    /// #13703: read-only while live dictation words show, so typed keys are never dropped.
    var readOnly = false
    var selection: Binding<NSRange?> = .constant(nil)
    /// The opened editor fills the height it is given; at rest the field grows to six lines.
    var fills = false
    /// A tap in the text. Focus set by the app does not call it.
    var tapped: () -> Void = {}
    /// Escape on a hardware keyboard.
    var escape: () -> Void = {}
    let receive: ([NSItemProvider]) -> Void
    @ScaledMetric(relativeTo: .body) private var pointSize: CGFloat = 17

    final class Editor: UITextView {
        var receive: (([NSItemProvider]) -> Void)?
        var escape: (() -> Void)?
        override var keyCommands: [UIKeyCommand]? {
            guard escape != nil else { return super.keyCommands }
            return [UIKeyCommand(input: UIKeyCommand.inputEscape, modifierFlags: [], action: #selector(escapePressed))]
        }
        @objc private func escapePressed() { escape?() }
        override func canPerformAction(_ action: Selector, withSender sender: Any?) -> Bool {
            if action == #selector(paste(_:)), UIPasteboard.general.hasImages || UIPasteboard.general.hasURLs ||
                UIPasteboard.general.contains(pasteboardTypes: [trustyAttachmentType.identifier, UTType.pdf.identifier]) {
                return true
            }
            return super.canPerformAction(action, withSender: sender)
        }

        override func paste(_ sender: Any?) {
            let objects = UIPasteboard.general.itemProviders.filter { $0.attachmentType != nil }
            if objects.isEmpty { super.paste(sender) } else { receive?(objects) }
        }
    }

    final class Coordinator: NSObject, UITextViewDelegate, UIGestureRecognizerDelegate {
        var owner: PhoneDraftEditor
        var restore: NSRange?
        init(_ owner: PhoneDraftEditor) { self.owner = owner }
        @objc func tapped(_ tap: UITapGestureRecognizer) {
            owner.tapped()
            if let view = tap.view as? UITextView, view.isEditable { view.becomeFirstResponder() }
        }
        func gestureRecognizer(_ one: UIGestureRecognizer, shouldRecognizeSimultaneouslyWith other: UIGestureRecognizer) -> Bool { true }
        func textViewDidChangeSelection(_ view: UITextView) {
            if restore == nil { owner.selection.wrappedValue = view.selectedRange }
        }
        func textViewDidChange(_ view: UITextView) { owner.text = view.text }
        func textViewDidBeginEditing(_ view: UITextView) { owner.editing = true }
        func textViewDidEndEditing(_ view: UITextView) { owner.editing = false }
    }

    func makeCoordinator() -> Coordinator { Coordinator(self) }
    func makeUIView(context: Context) -> Editor {
        let view = Editor()
        context.coordinator.restore = selection.wrappedValue
        view.delegate = context.coordinator
        let tap = UITapGestureRecognizer(target: context.coordinator, action: #selector(Coordinator.tapped))
        tap.cancelsTouchesInView = false
        tap.delegate = context.coordinator
        view.addGestureRecognizer(tap)
        view.backgroundColor = .clear
        view.pasteConfiguration = UIPasteConfiguration(acceptableTypeIdentifiers: [UTType.data.identifier, UTType.fileURL.identifier])
        view.font = .systemFont(ofSize: pointSize)
        view.adjustsFontForContentSizeCategory = true
        view.textContainerInset = .zero
        view.textContainer.lineFragmentPadding = 0
        view.accessibilityIdentifier = "composer"
        view.accessibilityLabel = "Message assistant"
        return view
    }
    func updateUIView(_ view: Editor, context: Context) {
        context.coordinator.owner = self
        view.receive = receive
        view.escape = fills ? escape : nil
        if view.font?.pointSize != pointSize { view.font = .systemFont(ofSize: pointSize) }
        if view.text != text && view.markedTextRange == nil { view.text = text }
        if let range = context.coordinator.restore {
            context.coordinator.restore = nil
            if NSMaxRange(range) <= (text as NSString).length { view.selectedRange = range }
        }
        if view.isEditable == readOnly { view.isEditable = !readOnly }
        if (!editing || readOnly) && view.isFirstResponder { view.resignFirstResponder() }
    }
    func sizeThatFits(_ proposal: ProposedViewSize, uiView: Editor, context: Context) -> CGSize? {
        guard let width = proposal.width else { return nil }
        if fills, let height = proposal.height, height.isFinite { return CGSize(width: width, height: height) }
        let line = uiView.font?.lineHeight ?? 20
        let height = uiView.sizeThatFits(CGSize(width: width, height: .greatestFiniteMagnitude)).height
        return CGSize(width: width, height: ceil(min(line * 6, max(line, height))))
    }
}

enum PhoneAttachmentImport {
    static func supports(_ provider: NSItemProvider) -> Bool { provider.attachmentType != nil }

    @MainActor static func load(_ provider: NSItemProvider) async throws -> DraftAttachment {
        guard let type = provider.attachmentType else { throw ChatError("Unsupported clipboard item.") }
        let suggested = provider.suggestedName
        return try await withCheckedThrowingContinuation { continuation in
            if type == .fileURL {
                provider.loadDataRepresentation(forTypeIdentifier: type.identifier) { data, error in
                    do {
                        if let error { throw error }
                        guard let data, let url = URL(dataRepresentation: data, relativeTo: nil), url.isFileURL else {
                            throw ChatError("Couldn’t open the dropped file.")
                        }
                        continuation.resume(returning: try read(url))
                    } catch { continuation.resume(throwing: error) }
                }
            } else {
                provider.loadFileRepresentation(forTypeIdentifier: type.identifier) { url, error in
                    do {
                        if let error { throw error }
                        guard let url else { throw ChatError("Couldn’t read the attachment.") }
                        var name = suggested ?? (type.conforms(to: .image) ? "Image" : "Attachment")
                        if URL(fileURLWithPath: name).pathExtension.isEmpty, let ext = type.preferredFilenameExtension {
                            name += "." + ext
                        }
                        continuation.resume(returning: try read(url, name: name))
                    } catch { continuation.resume(throwing: error) }
                }
            }
        }
    }

    static func read(_ url: URL, name: String? = nil) throws -> DraftAttachment {
        let scoped = url.startAccessingSecurityScopedResource()
        defer { if scoped { url.stopAccessingSecurityScopedResource() } }
        let info = try url.resourceValues(forKeys: [.isRegularFileKey, .fileSizeKey])
        guard info.isRegularFile == true else { throw ChatError("Choose a file to attach.") }
        let limit = DraftAttachment.maxBytes
        guard let size = info.fileSize, size <= limit else { throw ChatError("Each attachment must be 5 MB or smaller.") }
        let file = try FileHandle(forReadingFrom: url)
        defer { try? file.close() }
        let data = try file.read(upToCount: limit + 1) ?? Data()
        guard !data.isEmpty && data.count <= limit else { throw ChatError("Choose a nonempty file up to 5 MB.") }
        return DraftAttachment(name: name ?? url.lastPathComponent, data: data)
    }
}

struct PhoneAttachmentPreview: View {
    let attachment: DraftAttachment
    let remove: () -> Void
    @State private var thumbnail: CGImage?
    var body: some View {
        HStack(spacing: 6) {
            if let thumbnail {
                Image(decorative: thumbnail, scale: 1).resizable().scaledToFill()
                    .frame(width: 38, height: 38).clipped()
            } else { Image(systemName: "doc").frame(width: 30) }
            Text(attachment.name).font(.caption).lineLimit(1).truncationMode(.middle)
            Button(action: remove) { Image(systemName: "xmark.circle.fill") }
                .accessibilityLabel("Remove " + attachment.name)
        }.padding(6).frame(maxWidth: 195)
        .background(Foundry.raised, in: RoundedRectangle(cornerRadius: 9))
        .contextMenu {
            Button("Copy attachment", systemImage: "doc.on.doc") {
                let ext = URL(fileURLWithPath: attachment.name).pathExtension
                let type = UTType(filenameExtension: ext) ?? .data
                let provider = NSItemProvider(item: attachment.data as NSData, typeIdentifier: type.identifier)
                let bytes = attachment.data
                provider.registerDataRepresentation(forTypeIdentifier: trustyAttachmentType.identifier, visibility: .ownProcess) { finish in
                    finish(bytes, nil)
                    return nil
                }
                provider.suggestedName = attachment.name
                UIPasteboard.general.itemProviders = [provider]
            }
        }
        .task(id: attachment.id) {
            thumbnail = await Self.image(attachment.data)
        }
    }

    private nonisolated static func image(_ data: Data) async -> CGImage? {
        guard let source = CGImageSourceCreateWithData(data as CFData, nil) else { return nil }
        return CGImageSourceCreateThumbnailAtIndex(source, 0, [kCGImageSourceCreateThumbnailFromImageAlways: true,
            kCGImageSourceCreateThumbnailWithTransform: true, kCGImageSourceThumbnailMaxPixelSize: 96] as CFDictionary)
    }
}
