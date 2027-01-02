import Combine
import AppKit
import SwiftUI
import UniformTypeIdentifiers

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
    /// The thread's own queue; it outlives this view.
    var imports = AttachmentImports { _ in nil }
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
    /// #14631: this view shows the dictation, or has closed; its last words may still be on their way.
    var dictationShown: (DesktopDictation, Bool) -> Void = { _, _ in }
    /// #14811: dictated words joined the box, so its next send goes marked spoken.
    var noteDictated: () -> Void = {}
    var selection: Binding<NSRange?> = .constant(nil)
    /// True while the larger centred editor is open; `ComposerStage` places it.
    var expanded: Binding<Bool> = .constant(false)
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
            if expanded.wrappedValue {
                ComposerHeader(title: placeholder.replacingOccurrences(of: "…", with: ""), close: closeEditor)
                    .padding(.leading, 18).padding(.trailing, 6).padding(.top, 4)
            }
            AttachmentNotice(imports: imports).padding(.horizontal, 18).padding(.top, 8)
            if !attachments.isEmpty || imports.busy {
                ScrollView(.horizontal) {
                    HStack(spacing: 6) {
                        ForEach(attachments) { item in
                            DesktopAttachmentChip(item: item, remove: { removeAttachment(item.id) }, report: report)
                                .frame(maxWidth: 200)
                        }
                        ForEach(imports.items) { item in AttachmentPendingChip { imports.remove(item.id) } }
                    }
                }.scrollIndicators(.never).padding(.horizontal, 12).padding(.top, 8)
                AttachmentAnimationNote(items: attachments).padding(.horizontal, 18).padding(.top, 3)
                Text(imports.busy ? "Preparing attachments. You can send when they are ready." : draft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
                     ? "Add a message. Files stay in this conversation."
                     : "Files stay in this conversation. The assistant receives your text and files.")
                    .font(.caption).foregroundStyle(Foundry.secondary).padding(.horizontal, 18).padding(.top, 3)
            }
            inputRow
        }
        .frame(maxWidth: .infinity, minHeight: 48, maxHeight: expanded.wrappedValue ? .infinity : nil)
        .background {
            RoundedRectangle(cornerRadius: 24).fill(messageActive ? inputAccent.opacity(0.14) : .clear)
        }
        .background {
            RoundedRectangle(cornerRadius: 24).fill(Foundry.raised)
                .shadow(color: .black.opacity(expanded.wrappedValue ? 0.25 : 0), radius: 24, y: 8)
        }
        .overlay { RoundedRectangle(cornerRadius: 24).strokeBorder(messageActive || focused ? inputAccent : Foundry.border) }
        .background {
            if focused {
                RoundedRectangle(cornerRadius: 27).fill(inputAccent.opacity(0.16)).padding(-3)
            }
        }
        .accessibilityElement(children: .contain)
        .accessibilityAddTraits(expanded.wrappedValue ? .isModal : [])
        .animation(reduceMotion ? nil : .easeInOut(duration: 0.18), value: messageActive)
        .fileImporter(isPresented: $choosingFiles, allowedContentTypes: [.item], allowsMultipleSelection: true) { result in
            do { importItems(try result.get().map(DesktopAttachmentSource.file)) }
            catch { if (error as NSError).code != NSUserCancelledError { report(AttachmentProblem.text(for: error)) } }
        }
        .onDrop(of: [.fileURL, .image, .pdf, .archive, .movie, .audio], isTargeted: nil) { providers in
            guard !providers.isEmpty else { return false }
            importBatch(providers.map { provider in { try await DesktopAttachmentSource.loadDrop(provider) } })
            return true
        }
        .onChange(of: handsFree.wrappedValue) { _, on in if on { dictation.finishNow() } }
        .onChange(of: dictation.active) { _, active in dictationChanged(active) }
        .onExitCommand(perform: canCancelListening || expanded.wrappedValue ? { _ = escape() } : nil)
        .onAppear { dictationShown(dictation, true); dictation.prepareModel() }
        .onDisappear { dictation.finishNow(); dictationShown(dictation, false); dictationChanged(false) }
    }

    private var voicePlaceholder: String {
        if let hint = dictation.inputHint { return hint }
        if dictation.starting { return "Starting microphone…" }
        guard handsFree.wrappedValue, voiceAvailable, !muted.wrappedValue,
              !speaking, speech?.activeID == nil else { return placeholder }
        if !dialogueMicrophone.capturing { return "Starting microphone…" }
        return acceptingMessage ? "Listening…" : "Say “Hey Trusty”…"
    }

    private var canCancelListening: Bool {
        dictation.listening || (handsFree.wrappedValue && !muted.wrappedValue && !speaking && speech?.activeID == nil)
    }

    private func cancelListening() -> Bool {
        guard canCancelListening else { return false }
        if dictation.listening { dictation.finishNow() }
        else { cancelFromEditor.send() }
        return true
    }

    private func setExpanded(_ open: Bool) {
        guard expanded.wrappedValue != open else { return }
        withAnimation(reduceMotion ? nil : .easeOut(duration: 0.18)) { expanded.wrappedValue = open }
    }

    private func closeEditor() {
        setExpanded(false)
        if let editor = dictation.editor { editor.window?.makeFirstResponder(editor) }
    }

    /// The first Escape stops listening; the next one closes the editor.
    private func escape() -> Bool {
        if cancelListening() { return true }
        guard expanded.wrappedValue else { return false }
        closeEditor()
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
        ComposerRow(expanded: expanded.wrappedValue, spacing: 8) {
            Button { choosingFiles = true } label: {
                Image(systemName: "paperclip").foregroundStyle(Foundry.secondary).frame(width: 32, height: 36).contentShape(Rectangle())
            }.buttonStyle(.plain).accessibilityLabel("Attach files").help("Attach files")
            DraftEditor(text: $draft, pointSize: pointSize, submit: { if action == .send(true) { submit() } },
                        importItems: importItems, importPromises: importPromises, dictation: dictation,
                        focusChanged: { focused = $0 }, escape: escape,
                        clicked: { setExpanded(true) }, selection: selection, fills: expanded.wrappedValue)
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
            HStack(alignment: .bottom, spacing: 8) { controls }
        }
        .font(.system(size: 20))
        .padding(.leading, 18).padding(.trailing, expanded.wrappedValue ? 18 : 6)
        .padding(.top, 5).padding(.bottom, expanded.wrappedValue ? 14 : 5)
        .overlay(alignment: .bottomLeading) {
            if let caption = dictation.caption {
                Text(caption).font(.caption).foregroundStyle(Foundry.text)
                    .padding(6).background(.regularMaterial, in: RoundedRectangle(cornerRadius: 6))
                    .alignmentGuide(.bottom) { $0[.top] - 4 }
            }
        }
    }

    @ViewBuilder private var controls: some View {
        if !handsFree.wrappedValue {
            Button {
                if !dictation.active { dictationChanged(true) }
                dictation.toggle(keep: keepWords)
                dictationChanged(dictation.active)
            } label: {
                Image(systemName: dictation.capturing ? "mic.fill" : "mic") // #14218: filled when sound arrives.
                    .foregroundStyle(dictation.capturing ? accent : Foundry.secondary)
                    .frame(width: 34, height: 36).contentShape(Rectangle())
            }.buttonStyle(.plain)
                .help(dictation.buttonHelp)
                .accessibilityLabel(dictation.buttonLabel)
        }
        WakeDialogue(enabled: handsFree, muted: muted, wakeOnly: wakeOnly, acceptingMessage: $acceptingMessage, parkVoice: parkVoice, draft: $draft, available: voiceAvailable && !imports.busy,
                     speaking: speaking, speech: speech, submit: sendVoice, report: report, microphone: dialogueMicrophone, cancelFromEditor: cancelFromEditor,
                     noteDictated: noteDictated)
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
                .disabled(!action.isEnabled || (imports.busy && action == .send(true)))
        }
    }

    private func importPromises(_ receivers: [NSFilePromiseReceiver]) -> Bool {
        let expected = receivers.reduce(0) { $0 + max(1, $1.fileTypes.count) }
        guard hasRoom(expected) else { return false }
        let directory = FileManager.default.temporaryDirectory.appending(path: "TrustyDrop-" + UUID().uuidString)
        do { try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true,
                                                    attributes: [.posixPermissions: 0o700]) }
        catch { report(AttachmentProblem.text(for: error)); return false }
        var places = imports.reserve(expected)
        let queue = OperationQueue()
        queue.maxConcurrentOperationCount = 1
        var remaining = expected
        for receiver in receivers {
            receiver.receivePromisedFiles(atDestination: directory, options: [:], operationQueue: queue) { url, error in
                let result = Result {
                    if let error { throw error }
                    return try RawAttachment(file: url)
                }
                Task { @MainActor in
                    if !places.isEmpty {
                        imports.fulfil(places.removeFirst()) { try await AttachmentWork.shared.prepare { try result.get() } }
                    }
                    if remaining > 0 { remaining -= 1 }
                    if remaining == 0 {
                        Task.detached { try? FileManager.default.removeItem(at: directory) }
                    }
                }
            }
        }
        // Older drag sources can promise several files with the same type. After acceptance AppKit
        // exposes their actual filenames. Callback deliveries above resume on the main actor after this.
        let actual = receivers.reduce(0) { $0 + max(1, $1.fileNames.count) }
        if actual > expected { places += imports.reserve(actual - expected) }
        while places.count > actual { imports.remove(places.removeLast()) }
        remaining = actual
        return true
    }

    private func importItems(_ sources: [DesktopAttachmentSource]) {
        importBatch(sources.map { source in { try await AttachmentWork.shared.prepare { try source.raw() } } })
    }

    private func hasRoom(_ count: Int) -> Bool {
        guard attachments.count + imports.items.count + count <= DraftAttachment.maxCount else {
            report("A message can include up to five attachments.")
            return false
        }
        return true
    }

    private func importBatch(_ loads: [AttachmentImports.Load]) {
        guard hasRoom(loads.count) else { return }
        imports.start(loads)
    }

    private func submit() {
        guard !imports.busy else { return }
        // #13703: the last dictated words go with the message.
        dictation.finish {
            guard !draft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { return }
            send()
        }
        setExpanded(false)
    }

    private func keepWords(_ words: String) {
        draft = VoiceDelivery.appending(words, to: draft)
        if !words.allSatisfy(\.isWhitespace) { noteDictated() } // #14811
    }
}
