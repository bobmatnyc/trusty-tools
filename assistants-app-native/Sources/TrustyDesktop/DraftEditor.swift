import AppKit
import SwiftUI

// NSTextView retains standard macOS editing, undo, dictation and marked-text input.
final class DraftTextView: NSTextView {
    var submit: () -> Void = {}
    /// Escape: true when it stopped listening or closed the editor.
    var escape: () -> Bool = { false }
    var focusChanged: (Bool) -> Void = { _ in }
    /// A click in the text. Focus set by the app does not call it.
    var clicked: () -> Void = {}

    var importItems: ([DesktopAttachmentSource]) -> Void = { _ in }
    var importPromises: ([NSFilePromiseReceiver]) -> Bool = { _ in false }

    private static let promiseTypes = NSFilePromiseReceiver.readableDraggedTypes.map { NSPasteboard.PasteboardType($0) }

    override func draggingEntered(_ sender: NSDraggingInfo) -> NSDragOperation {
        if sender.draggingPasteboard.availableType(from: Self.promiseTypes) != nil { return .copy }
        return super.draggingEntered(sender)
    }

    override func draggingUpdated(_ sender: NSDraggingInfo) -> NSDragOperation {
        if sender.draggingPasteboard.availableType(from: Self.promiseTypes) != nil { return .copy }
        return super.draggingUpdated(sender)
    }

    override func prepareForDragOperation(_ sender: NSDraggingInfo) -> Bool {
        if sender.draggingPasteboard.availableType(from: Self.promiseTypes) != nil { return true }
        return super.prepareForDragOperation(sender)
    }

    override func performDragOperation(_ sender: NSDraggingInfo) -> Bool {
        if let receivers = sender.draggingPasteboard.readObjects(forClasses: [NSFilePromiseReceiver.self]) as? [NSFilePromiseReceiver],
           !receivers.isEmpty { return importPromises(receivers) }
        return super.performDragOperation(sender)
    }

    override var readablePasteboardTypes: [NSPasteboard.PasteboardType] {
        DesktopAttachmentSource.supportedTypes + super.readablePasteboardTypes
    }

    override var acceptableDragTypes: [NSPasteboard.PasteboardType] {
        Self.promiseTypes + DesktopAttachmentSource.supportedTypes + super.acceptableDragTypes
    }

    override func readSelection(from board: NSPasteboard, type: NSPasteboard.PasteboardType) -> Bool {
        let objects = DesktopAttachmentSource.items(from: board)
        guard !objects.isEmpty else { return super.readSelection(from: board, type: type) }
        importItems(objects)
        return true
    }

    override func mouseDown(with event: NSEvent) {
        super.mouseDown(with: event) // returns after the click or drag has set the selection
        clicked()
    }

    override func becomeFirstResponder() -> Bool {
        let accepted = super.becomeFirstResponder()
        if accepted { focusChanged(true) }
        return accepted
    }

    override func resignFirstResponder() -> Bool {
        let accepted = super.resignFirstResponder()
        if accepted { focusChanged(false) }
        return accepted
    }

    /// Keeps an input method's unfinished text as typed text. While there is any, the box does not take
    /// dictated words over, and the next key would drop them (#14631).
    func commitMarkedText() {
        guard window != nil, hasMarkedText() else { return }
        inputContext?.discardMarkedText()
        unmarkText()
        didChangeText()
    }

    override func keyDown(with event: NSEvent) {
        let modifiers = event.modifierFlags.intersection([.shift, .option, .command, .control])
        if event.keyCode == 53, modifiers.isEmpty, !hasMarkedText(), escape() { return }
        if [36, 76].contains(event.keyCode), !hasMarkedText() {
            if modifiers.isEmpty || modifiers == .command {
                if !event.isARepeat { submit() }
                return
            }
            if modifiers == .shift {
                insertText("\n", replacementRange: selectedRange())
                return
            }
        }
        super.keyDown(with: event)
    }
}

struct DraftEditor: NSViewRepresentable {
    @Binding var text: String
    let pointSize: CGFloat
    let submit: () -> Void
    let importItems: ([DesktopAttachmentSource]) -> Void
    let importPromises: ([NSFilePromiseReceiver]) -> Bool
    let dictation: DesktopDictation
    let focusChanged: (Bool) -> Void
    var escape: () -> Bool = { false }
    var clicked: () -> Void = {}
    var selection: Binding<NSRange?> = .constant(nil)
    /// The opened editor fills the height it is given; at rest the field grows to six lines.
    var fills = false

    final class Coordinator: NSObject, NSTextViewDelegate {
        var owner: DraftEditor
        // SwiftUI probes several sizes. Measure a separate text container so a
        // speculative width never moves the live text view or its insertion point.
        let measurementText = NSTextStorage()
        let measurementLayout = NSLayoutManager()
        let measurementContainer = NSTextContainer()
        var measuredFont: NSFont?
        var restore: NSRange?

        init(_ owner: DraftEditor) {
            self.owner = owner
            super.init()
            measurementContainer.lineFragmentPadding = 0
            measurementLayout.addTextContainer(measurementContainer)
            measurementText.addLayoutManager(measurementLayout)
        }
        func textDidChange(_ note: Notification) {
            guard let editor = note.object as? NSTextView else { return }
            owner.text = editor.string
        }
        func textViewDidChangeSelection(_ note: Notification) {
            guard let editor = note.object as? NSTextView, restore == nil else { return }
            owner.selection.wrappedValue = editor.selectedRange()
        }
    }

    func makeCoordinator() -> Coordinator { Coordinator(self) }

    func makeNSView(context: Context) -> NSScrollView {
        let editor = DraftTextView()
        editor.isRichText = false
        editor.allowsUndo = true
        editor.drawsBackground = false
        editor.textColor = NSColor(Foundry.text)
        editor.insertionPointColor = NSColor(Foundry.accent)
        editor.isVerticallyResizable = true
        editor.isHorizontallyResizable = false
        editor.autoresizingMask = [.width]
        editor.textContainer?.widthTracksTextView = true
        editor.textContainerInset = NSSize(width: 0, height: 3)
        editor.textContainer?.lineFragmentPadding = 0
        editor.setAccessibilityLabel("Message assistant")
        context.coordinator.restore = selection.wrappedValue
        editor.delegate = context.coordinator
        let scroll = NSScrollView()
        scroll.drawsBackground = false
        scroll.hasVerticalScroller = true
        scroll.autohidesScrollers = true
        scroll.scrollerStyle = .overlay
        scroll.documentView = editor
        return scroll
    }

    func updateNSView(_ view: NSScrollView, context: Context) {
        context.coordinator.owner = self
        guard let editor = view.documentView as? DraftTextView else { return }
        dictation.editor = editor
        editor.importPromises = importPromises
        editor.importItems = importItems
        editor.submit = submit
        editor.escape = escape
        editor.clicked = clicked
        editor.focusChanged = focusChanged
        let font = DesktopText.native(size: pointSize)
        if editor.font != font { editor.font = font }
        if editor.string != text && !editor.hasMarkedText() { editor.string = text }
        if let range = context.coordinator.restore {
            context.coordinator.restore = nil
            if NSMaxRange(range) <= (text as NSString).length { editor.setSelectedRange(range) }
        }
    }

    func sizeThatFits(_ proposal: ProposedViewSize, nsView: NSScrollView, context: Context) -> CGSize? {
        let width = proposal.width.flatMap { $0.isFinite ? max(0, $0) : nil } ?? DesktopComposer.maxWidth
        if fills, let height = proposal.height, height.isFinite { return CGSize(width: width, height: height) }
        let measure = context.coordinator
        let font = DesktopText.native(size: pointSize)
        if measure.measurementText.string != text || measure.measuredFont != font {
            measure.measurementText.setAttributedString(NSAttributedString(string: text, attributes: [.font: font]))
            measure.measuredFont = font
        }
        let container = measure.measurementContainer
        container.containerSize = CGSize(width: max(1, width), height: .greatestFiniteMagnitude)
        let layout = measure.measurementLayout
        layout.ensureLayout(for: container)
        let line = layout.defaultLineHeight(for: font)
        let bottom = max(layout.usedRect(for: container).maxY, layout.extraLineFragmentRect.maxY)
        return CGSize(width: width, height: ceil(min(line * 6, max(line, bottom))) + 6)
    }
}
