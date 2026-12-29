import SwiftUI
import UniformTypeIdentifiers
import ImageIO

private let trustyAttachmentType = UTType(exportedAs: LocalIdentifiers.app("attachment"), conformingTo: .data)

private extension NSItemProvider {
    var attachmentType: String? { PhoneAttachmentImport.identifier(in: registeredTypeIdentifiers, named: suggestedName != nil) }
}

struct PhoneDraftEditor: UIViewRepresentable {
    @Binding var text: String
    @Binding var editing: Bool
    /// #13703: read-only while live dictation words show, so typed keys are never dropped.
    var readOnly = false
    var selection: Binding<NSRange?> = .constant(nil)
    /// The opened editor fills the height it is given and asks for its text, `openLines` at least; at rest it grows to six lines.
    var fills = false
    static let openLines: CGFloat = 3
    /// #14351: a new number asks the box to take the focus again, after a picker had it.
    var refocus = 0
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
        private var shownHeight: CGFloat = 0
        /// The opened editor changes its height while the text grows and when the keyboard comes; the caret stays in sight.
        override func layoutSubviews() {
            super.layoutSubviews()
            guard bounds.height != shownHeight else { return }
            shownHeight = bounds.height
            showCaret()
        }
        /// Now, and once more when the size of a long text is known.
        func showCaret() {
            scrollToCaret()
            Task { [weak self] in self?.scrollToCaret() }
        }
        private func scrollToCaret() {
            guard escape != nil else { return } // At rest the text view scrolls by itself, as before.
            var top = contentOffset.y, end = contentSize.height
            if isFirstResponder, let place = selectedTextRange?.end {
                let caret = caretRect(for: place)
                guard caret.maxY.isFinite else { return }
                // The size of the text may still be the one before the last lines.
                if caret.maxY > end + caret.height / 2 { end = caret.maxY }
                top = max(min(top, caret.minY), caret.maxY - bounds.height)
            }
            top = max(0, min(top, end - bounds.height))
            if top != contentOffset.y { setContentOffset(CGPoint(x: contentOffset.x, y: top), animated: false) }
        }
        @objc private func escapePressed() { escape?() }
        override func canPerformAction(_ action: Selector, withSender sender: Any?) -> Bool {
            if action == #selector(paste(_:)), UIPasteboard.general.hasImages || UIPasteboard.general.hasURLs ||
                UIPasteboard.general.contains(pasteboardTypes: [trustyAttachmentType.identifier, UTType.pdf.identifier]) ||
                PhoneAttachmentImport.identifier(in: UIPasteboard.general.types, named: false) != nil {
                return true
            }
            return super.canPerformAction(action, withSender: sender)
        }

        override func paste(_ sender: Any?) {
            let items = UIPasteboard.general.itemProviders
            let types = PhoneAttachmentImport.identifiers(in: items.map { ($0.registeredTypeIdentifiers, $0.suggestedName != nil) })
            let objects = zip(items, types).filter { $0.1 != nil }.map(\.0)
            if objects.isEmpty { super.paste(sender) } else { receive?(objects) }
        }
    }

    final class Coordinator: NSObject, UITextViewDelegate, UIGestureRecognizerDelegate {
        var owner: PhoneDraftEditor
        var restore: NSRange?
        var refocused: Int
        init(_ owner: PhoneDraftEditor) {
            self.owner = owner
            refocused = owner.refocus
        }
        @objc func tapped(_ tap: UITapGestureRecognizer) {
            // #14464: the focus first, so that the opening is not one of the updates that wait; see `leaveIfClosed`.
            if let view = tap.view as? UITextView, view.isEditable { view.becomeFirstResponder() }
            owner.tapped()
        }
        /// #14464: an update that waited while the focus was taken still shows `editing` as it was before, so it decides nothing.
        /// After the updates the binding has its present value, which is false only when the app closed the box.
        func leaveIfClosed(_ view: UITextView) {
            Task { [weak self, weak view] in
                if let self, let view, !owner.editing, view.isFirstResponder { view.resignFirstResponder() }
            }
        }
        func gestureRecognizer(_ one: UIGestureRecognizer, shouldRecognizeSimultaneouslyWith other: UIGestureRecognizer) -> Bool { true }
        func textViewDidChangeSelection(_ view: UITextView) {
            if restore == nil { owner.selection.wrappedValue = view.selectedRange }
        }
        func textViewDidChange(_ view: UITextView) {
            owner.text = view.text
            // At its full height the editor does not change its size for a pasted text.
            if owner.fills { (view as? Editor)?.showCaret() }
        }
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
        if view.isFirstResponder {
            if readOnly { view.resignFirstResponder() } else if !editing { context.coordinator.leaveIfClosed(view) }
        }
        if context.coordinator.refocused != refocus {
            context.coordinator.refocused = refocus
            // After the update, as in `leaveIfClosed`; taking the focus sets `editing`.
            Task { [weak view] in if let view, view.isEditable { view.becomeFirstResponder() } }
        }
    }
    func sizeThatFits(_ proposal: ProposedViewSize, uiView: Editor, context: Context) -> CGSize? {
        guard let width = proposal.width else { return nil }
        let line = uiView.font?.lineHeight ?? 20
        if fills, let height = proposal.height, height.isFinite { return CGSize(width: width, height: max(ceil(line), height)) }
        let height = uiView.sizeThatFits(CGSize(width: width, height: .greatestFiniteMagnitude)).height
        if fills { return CGSize(width: width, height: ceil(max(line * Self.openLines, height))) }
        return CGSize(width: width, height: ceil(min(line * 6, max(line, height))))
    }
}

enum PhoneAttachmentImport {
    /// The type to load from an item, or nil for words and links, which go into the text.
    /// #14329: a type without a known extension is used when the item offers nothing better.
    static func identifier(in types: [String], named: Bool) -> String? {
        for own in [trustyAttachmentType.identifier, UTType.fileURL.identifier] where types.contains(own) { return own }
        let known = types.compactMap { UTType($0) }
        if let type = known.first(where: { type in
            type.conforms(to: .data) && (!type.conforms(to: .text) || named) && !type.conforms(to: .url)
                && type.preferredFilenameExtension != nil
        }) { return type.identifier }
        guard !known.contains(where: { $0.conforms(to: .text) || $0.conforms(to: .url) }) else { return nil }
        return types.first { UTType($0)?.conforms(to: .data) ?? true }
    }

    /// One clipboard: when any item offers words, no item is taken for a type nobody knows, and the words are pasted.
    static func identifiers(in items: [(types: [String], named: Bool)]) -> [String?] {
        let words = items.contains { !$0.named && $0.types.contains { UTType($0)?.conforms(to: .text) == true } }
        return items.map { item in
            guard let id = identifier(in: item.types, named: item.named) else { return nil }
            let known = id == trustyAttachmentType.identifier || id == UTType.fileURL.identifier || UTType(id)?.preferredFilenameExtension != nil
            return words && !known ? nil : id
        }
    }

    static func supports(_ provider: NSItemProvider) -> Bool { provider.attachmentType != nil }

    /// The provider's file exists only inside its callback, so it is read there and converted afterwards.
    /// #14351: a chosen photo brings its `type` and `name`.
    @MainActor static func load(_ provider: NSItemProvider, as type: String? = nil, name: String? = nil) async throws -> DraftAttachment {
        guard let type = type ?? provider.attachmentType else { throw ChatError("Unsupported clipboard item.") }
        let suggested = name ?? provider.suggestedName ?? ""
        let raw: RawAttachment = try await withCheckedThrowingContinuation { continuation in
            if type == UTType.fileURL.identifier {
                provider.loadDataRepresentation(forTypeIdentifier: type) { data, error in
                    continuation.resume(with: Result {
                        if let error { throw error }
                        guard let data, let url = URL(dataRepresentation: data, relativeTo: nil), url.isFileURL else {
                            throw ChatError("Couldn’t open the dropped file.")
                        }
                        return try RawAttachment(file: url)
                    })
                }
            } else {
                provider.loadFileRepresentation(forTypeIdentifier: type) { url, error in
                    continuation.resume(with: Result {
                        if let error { throw error }
                        guard let url else { throw ChatError("Couldn’t read the attachment.") }
                        return try RawAttachment(file: url, name: suggested, type: UTType(type))
                    })
                }
            }
        }
        return try await AttachmentWork.shared.prepare { raw }
    }

    static func load(_ url: URL) async throws -> DraftAttachment {
        try await AttachmentWork.shared.prepare { try RawAttachment(file: url) }
    }
}

struct PhoneAttachmentPreview: View {
    let attachment: DraftAttachment
    let remove: () -> Void
    @State private var thumbnail: CGImage?
    var body: some View {
        HStack(spacing: 6) {
            Group {
            if let thumbnail {
                Image(decorative: thumbnail, scale: 1).resizable().scaledToFill()
                    .frame(width: 38, height: 38).clipped()
            } else { Label(attachment.kind.rawValue, systemImage: attachment.kind.symbol).font(.caption).frame(height: 38) }
            }.accessibilityElement(children: .ignore).accessibilityLabel(attachment.label)
            Button(action: remove) { AttachmentRemoveMark() }
                .accessibilityLabel("Remove " + attachment.label)
        }.padding(6).frame(maxWidth: 195)
        .background(Foundry.raised, in: RoundedRectangle(cornerRadius: 9))
        .contextMenu {
            Button("Copy attachment", systemImage: "doc.on.doc") {
                let provider = NSItemProvider(item: attachment.data as NSData, typeIdentifier: attachment.contentType.identifier)
                let bytes = attachment.data
                provider.registerDataRepresentation(forTypeIdentifier: trustyAttachmentType.identifier, visibility: .ownProcess) { finish in
                    finish(bytes, nil)
                    return nil
                }
                provider.suggestedName = attachment.uploadName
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
