import Combine
import AppKit
import SwiftUI
import UniformTypeIdentifiers

// NSTextView retains standard macOS editing, undo, dictation and marked-text input.
final class DraftTextView: NSTextView {
    var submit: () -> Void = {}
    var cancelListening: () -> Bool = { false }
    var focusChanged: (Bool) -> Void = { _ in }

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

    override func keyDown(with event: NSEvent) {
        let modifiers = event.modifierFlags.intersection([.shift, .option, .command, .control])
        if event.keyCode == 53, modifiers.isEmpty, !hasMarkedText(), cancelListening() { return }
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
    var cancelListening: () -> Bool = { false }

    final class Coordinator: NSObject, NSTextViewDelegate {
        var owner: DraftEditor
        // SwiftUI probes several sizes. Measure a separate text container so a
        // speculative width never moves the live text view or its insertion point.
        let measurementText = NSTextStorage()
        let measurementLayout = NSLayoutManager()
        let measurementContainer = NSTextContainer()
        var measuredFont: NSFont?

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
        editor.cancelListening = cancelListening
        editor.focusChanged = focusChanged
        let font = DesktopText.native(size: pointSize)
        if editor.font != font { editor.font = font }
        if editor.string != text && !editor.hasMarkedText() { editor.string = text }
    }

    func sizeThatFits(_ proposal: ProposedViewSize, nsView: NSScrollView, context: Context) -> CGSize? {
        let width = proposal.width.flatMap { $0.isFinite ? max(0, $0) : nil } ?? DesktopComposer.maxWidth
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

enum ComposerAction: Equatable {
    case send(Bool)
    case stop(Bool)

    init(phase: ReplyPhase?, stopping: Bool, canSend: Bool) {
        switch phase {
        case nil: self = .send(canSend)
        case .sending: self = .stop(false)
        case .waiting, .receiving: self = .stop(!stopping)
        }
    }

    var isEnabled: Bool {
        switch self { case .send(let enabled), .stop(let enabled): enabled }
    }

    var symbol: String { if case .stop = self { "stop.fill" } else { "arrow.up" } }
    var label: String { if case .stop = self { "Stop reply" } else { "Send" } }

    func perform(send: () -> Void, stop: () -> Void) {
        switch self {
        case .send(true): send()
        case .stop(true): stop()
        default: break
        }
    }
}

struct DesktopComposer: View {
    static let maxWidth: CGFloat = 720
    @Binding var draft: String
    let pointSize: CGFloat
    var placeholder = "Message assistant…"
    let action: ComposerAction
    let accent: Color
    let send: () -> Void
    let stop: () -> Void
    var replyStarted: ContinuousClock.Instant?
    var replyStatus = "Sending"
    var attachments: [DraftAttachment] = []
    var addAttachments: ([DraftAttachment]) -> Void = { _ in }
    var removeAttachment: (UUID) -> Void = { _ in }
    var report: (String) -> Void = { _ in }
    var handsFree: Binding<Bool> = .constant(false)
    var muted: Binding<Bool> = .constant(false)
    var wakeOnly: Binding<Bool> = .constant(false)
    var parkVoice: () -> Void = {}
    var voiceAvailable = false
    var speaking = false
    var speech: ReplySpeech?
    var sendVoice: (String) -> Void = { _ in }
    var dictationChanged: (Bool) -> Void = { _ in }
    @State private var importing = 0
    @State private var choosingFiles = false
    @State var dictation = DesktopDictation()
    @State var dialogueMicrophone = DesktopDictation()
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @State private var focused = false
    @State private var acceptingMessage = false
    @State private var cancelFromEditor = PassthroughSubject<Void, Never>()
    private var messageActive: Bool {
        dictation.capturing || (acceptingMessage && !speaking && speech?.activeID == nil && handsFree.wrappedValue && !muted.wrappedValue)
    }
    private var inputAccent: Color { messageActive ? Color(nsColor: .systemGreen) : accent }

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            if !attachments.isEmpty {
                ScrollView(.horizontal) {
                    HStack(spacing: 6) {
                        ForEach(attachments) { item in
                            DesktopAttachmentChip(item: item, remove: { removeAttachment(item.id) }, report: report)
                                .frame(maxWidth: 200)
                        }
                    }
                }.scrollIndicators(.never).padding(.horizontal, 12).padding(.top, 8)
                Text(draft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
                     ? "Add a message. Files stay in this conversation."
                     : "Files stay in this conversation. The assistant receives your text.")
                    .font(.caption).foregroundStyle(Foundry.secondary).padding(.horizontal, 18).padding(.top, 3)
            }
            inputRow
        }
        .frame(maxWidth: .infinity, minHeight: 48)
        .background {
            RoundedRectangle(cornerRadius: 24).fill(messageActive ? inputAccent.opacity(0.14) : .clear)
        }
        .background(Foundry.raised, in: RoundedRectangle(cornerRadius: 24))
        .overlay { RoundedRectangle(cornerRadius: 24).strokeBorder(messageActive || focused ? inputAccent : Foundry.border) }
        .background {
            if focused {
                RoundedRectangle(cornerRadius: 27).fill(inputAccent.opacity(0.16)).padding(-3)
            }
        }
        .animation(reduceMotion ? nil : .easeInOut(duration: 0.18), value: messageActive)
        .fileImporter(isPresented: $choosingFiles, allowedContentTypes: [.item], allowsMultipleSelection: true) { result in
            do { importItems(try result.get().map(DesktopAttachmentSource.file)) }
            catch { if (error as NSError).code != NSUserCancelledError { report(error.localizedDescription) } }
        }
        .onDrop(of: [.fileURL, .image, .pdf, .archive, .movie, .audio], isTargeted: nil) { providers in
            guard !providers.isEmpty else { return false }
            importBatch(providers.count) {
                var items = [DraftAttachment]()
                for provider in providers { items.append(try await DesktopAttachmentSource.loadDrop(provider)) }
                return items
            }
            return true
        }
        .onChange(of: handsFree.wrappedValue) { _, on in if on { dictation.finishNow() } }
        .onChange(of: dictation.active) { _, active in dictationChanged(active) }
        .onExitCommand(perform: canCancelListening ? { _ = cancelListening() } : nil)
        .onDisappear { dictation.finishNow(); dictationChanged(false) }
    }

    private var voicePlaceholder: String {
        if let hint = dictation.inputHint { return hint }
        guard handsFree.wrappedValue, voiceAvailable, !muted.wrappedValue,
              !speaking, speech?.activeID == nil else { return placeholder }
        if !dialogueMicrophone.capturing { return "Starting microphone…" }
        return acceptingMessage ? "Listening…" : "Say “Hey Trusty”…"
    }

    private var canCancelListening: Bool {
        dictation.active || (handsFree.wrappedValue && !muted.wrappedValue && !speaking && speech?.activeID == nil)
    }

    private func cancelListening() -> Bool {
        guard canCancelListening else { return false }
        if dictation.active { dictation.finishNow() }
        else { cancelFromEditor.send() }
        return true
    }

    @ViewBuilder private var draftPlaceholder: some View {
        if draft.isEmpty {
            Text(voicePlaceholder).font(Font(DesktopText.native(size: pointSize)))
                .foregroundStyle(Foundry.secondary).padding(.top, 3)
                .allowsHitTesting(false).accessibilityHidden(true)
        }
    }

    private var inputRow: some View {
        HStack(alignment: .bottom, spacing: 8) {
            Button { choosingFiles = true } label: {
                Image(systemName: "paperclip").foregroundStyle(Foundry.secondary).frame(width: 32, height: 36).contentShape(Rectangle())
            }.buttonStyle(.plain).accessibilityLabel("Attach files").help("Attach files")
            DraftEditor(text: $draft, pointSize: pointSize, submit: { if action == .send(true) { submit() } },
                        importItems: importItems, importPromises: importPromises, dictation: dictation,
                        focusChanged: { focused = $0 }, cancelListening: cancelListening)
                .overlay(alignment: .topLeading) {
                    if messageActive {
                        ComposerWaveform(mic: dictation.capturing ? dictation : dialogueMicrophone,
                                         tint: Foundry.text.opacity(draft.isEmpty ? 0.8 : 0.14),
                                         maxHeight: pointSize * 1.5) {
                            draftPlaceholder
                        }
                    } else {
                        draftPlaceholder
                    }
                }
                .padding(.vertical, 4)
                .help("Return to send · Shift-Return for a new line")
            if !handsFree.wrappedValue {
                Button {
                    if !dictation.active { dictationChanged(true) }
                    dictation.toggle(keep: keepWords)
                    dictationChanged(dictation.active)
                } label: {
                    Image(systemName: dictation.active ? "mic.fill" : "mic")
                        .foregroundStyle(dictation.active ? accent : Foundry.secondary)
                        .frame(width: 34, height: 36).contentShape(Rectangle())
                }.buttonStyle(.plain)
                    .help(dictation.active ? "Finish dictation" : "Dictate into the message box")
                    .accessibilityLabel(dictation.active ? "Finish dictation" : "Dictate into the message box")
            }
            WakeDialogue(enabled: handsFree, muted: muted, wakeOnly: wakeOnly, acceptingMessage: $acceptingMessage, parkVoice: parkVoice, draft: $draft, available: voiceAvailable && importing == 0,
                         speaking: speaking, speech: speech, submit: sendVoice, report: report, microphone: dialogueMicrophone, cancelFromEditor: cancelFromEditor)
            if case .stop(let enabled) = action, let replyStarted {
                ReplyClock(start: replyStarted, status: replyStatus, canStop: enabled,
                           stopLabel: speaking ? "Stop speaking" : "Stop reply", stop: stop)
            } else {
                Button { action.perform(send: submit, stop: stop) } label: {
                    if case .stop = action {
                        ZStack {
                            Circle().strokeBorder(accent.opacity(0.3), lineWidth: 2)
                            Image(systemName: "stop.fill").font(.system(size: 16)).foregroundStyle(accent)
                        }.frame(width: 36, height: 36).contentShape(Circle())
                    } else {
                        Image(systemName: action.symbol).font(.system(size: 20, weight: .semibold))
                            .foregroundStyle(Foundry.inverse).frame(width: 36, height: 36)
                            .background(accent, in: Circle())
                    }
                }.buttonStyle(.plain)
                    .accessibilityLabel(speaking ? "Stop speaking" : action.label).help(speaking ? "Stop speaking" : (action.label == "Send" ? "Send message (Return)" : "Stop reply"))
                    .disabled(!action.isEnabled || (importing > 0 && action == .send(true)))
            }
        }
        .font(.system(size: 20))
        .padding(.leading, 18).padding(.trailing, 6).padding(.vertical, 5)
        .overlay(alignment: .bottomLeading) {
            if let issue = dictation.issue {
                Text(issue).font(.caption).foregroundStyle(Foundry.text)
                    .padding(6).background(.regularMaterial, in: RoundedRectangle(cornerRadius: 6))
                    .alignmentGuide(.bottom) { $0[.top] - 4 }
            }
        }
    }

    private func importPromises(_ receivers: [NSFilePromiseReceiver]) -> Bool {
        let expected = receivers.reduce(0) { $0 + max(1, $1.fileTypes.count) }
        guard reserve(expected) else { return false }
        let directory = FileManager.default.temporaryDirectory.appending(path: "TrustyDrop-" + UUID().uuidString)
        do { try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true,
                                                    attributes: [.posixPermissions: 0o700]) }
        catch { importing -= expected; report(error.localizedDescription); return false }
        let queue = OperationQueue()
        queue.maxConcurrentOperationCount = 1
        var remaining = expected
        for receiver in receivers {
            receiver.receivePromisedFiles(atDestination: directory, options: [:], operationQueue: queue) { url, error in
                let result = Result {
                    if let error { throw error }
                    return try DesktopAttachmentSource.file(url).load()
                }
                Task { @MainActor in
                    if remaining > 0 { remaining -= 1; importing -= 1 }
                    switch result {
                    case .success(let file): addAttachments([file])
                    case .failure(let issue): report(issue.localizedDescription)
                    }
                    if remaining == 0 {
                        Task.detached { try? FileManager.default.removeItem(at: directory) }
                    }
                }
            }
        }
        // Older drag sources can promise several files with the same type. After acceptance AppKit
        // exposes their actual filenames. Callback deliveries above resume on the main actor after this.
        let actual = receivers.reduce(0) { $0 + max(1, $1.fileNames.count) }
        importing += actual - expected
        remaining = actual
        return true
    }

    private func importItems(_ sources: [DesktopAttachmentSource]) {
        importBatch(sources.count) {
            try await Task.detached { try sources.map { try $0.load() } }.value
        }
    }

    private func reserve(_ count: Int) -> Bool {
        guard attachments.count + importing + count <= DraftAttachment.maxCount else {
            report("A message can include up to five attachments.")
            return false
        }
        importing += count
        return true
    }

    private func importBatch(_ count: Int, read: @escaping () async throws -> [DraftAttachment]) {
        guard reserve(count) else { return }
        Task {
            defer { importing -= count }
            do { addAttachments(try await read()) }
            catch { report(error.localizedDescription) }
        }
    }

    private func submit() {
        guard importing == 0 else { return }
        dictation.finishNow()
        send()
    }

    private func keepWords(_ words: String) {
        draft = VoiceDelivery.appending(words, to: draft)
    }
}
