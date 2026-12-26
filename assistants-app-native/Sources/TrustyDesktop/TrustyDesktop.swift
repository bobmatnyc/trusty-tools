import SwiftUI

struct DesktopView: View {
    @Bindable var store: ChatStore
    let openSettings: () -> Void
    /// Each thread's composer owns one; tests supply a silent one.
    var makeDialogueMicrophone: @MainActor () -> DesktopDictation = { DesktopDictation() }
    @AppStorage("conversationTextStep") private var textStep = 0
    @State private var voiceMuted = false
    @State private var queuedVoice: (key: ThreadKey, text: String)?
    @State private var wakeOnly = false
    @State var handsFree = false
    @State private var speech = ReplySpeech()
    @State private var dictatingThread: ThreadKey?
    @State private var editorOpen = false
    @AppStorage("desktop.sidebarVisible") private var sidebarVisible = true
    @AppStorage("desktop.threadOrder") private var order = ThreadOrder.modified
    @State private var showUsage = false
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    private let sidebarWidth: CGFloat = 265
    private let accent = Foundry.accent

    var body: some View {
        HStack(spacing: 0) {
            sidebar
            .frame(width: sidebarWidth)
            .overlay(alignment: .trailing) { Divider() }
            .frame(width: sidebarVisible ? sidebarWidth : 0, alignment: .trailing)
            .clipped()
            .disabled(!sidebarVisible)
            .accessibilityHidden(!sidebarVisible || editorOpen)

            conversation
                .foregroundStyle(Foundry.text)
                .frame(maxWidth: .infinity, maxHeight: .infinity)
                .zIndex(1) // the opened editor's scrim covers the sidebar
        }
        .task { await store.loadDirectory() }
        .task(id: store.busy) { await store.monitorRequests() }
        .task(id: store.selection) {
            if let key = store.selection { await store.load(key) }
        }
        .overlay(alignment: .top) {
            if let problem = store.directoryError {
                HStack { Text(problem); Button("Retry") { Task { await store.loadDirectory() } } }
                    .padding(8).background(.regularMaterial)
            }
        }
        .toolbar {
            ToolbarItem(placement: .principal) {
                Menu {
                    ForEach(store.assistants, id: \.self) { id in
                        Button { store.chooseAssistant(id) } label: {
                            if store.activeAssistant == id { Label(id, systemImage: "checkmark") }
                            else { Text(id) }
                        }
                    }
                } label: {
                    HStack(spacing: 7) {
                        Image(systemName: "waveform").foregroundStyle(.white).padding(5)
                            .background(Foundry.accent, in: RoundedRectangle(cornerRadius: 7))
                        Text(store.activeAssistant ?? "Choose assistant").font(.system(.title3, design: .serif).bold())
                        if store.busy.contains(where: { $0.assistant == store.activeAssistant }) {
                            ProgressView().controlSize(.small)
                        }
                    }
                }.menuStyle(.borderlessButton).fixedSize()
                .disabled(store.creating || store.assistants.isEmpty || dictatingThread != nil)
                .help("Switch assistant")
            }
            ToolbarItem {
                Button { showUsage = true } label: { Image(systemName: "dollarsign.circle") }
                    .help("Usage costs").accessibilityLabel("Usage costs")
            }
            ToolbarItem {
                Button {
                    if let id = store.activeAssistant { Task { await store.create(id) } }
                } label: { Label("New thread", systemImage: "square.and.pencil") }
                .help("New thread").disabled(store.creating || store.activeAssistant == nil)
            }
            ToolbarItem(placement: .primaryAction) {
                Button(action: openSettings) {
                    Image(systemName: "gearshape").font(.system(size: 16, weight: .medium))
                        .frame(width: 28, height: 28).contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .accessibilityLabel("Settings").accessibilityIdentifier("desktop.settings")
                .help("Settings (⌘,)")
            }
            ToolbarItem(placement: .navigation) {
                Button {
                    withAnimation(reduceMotion ? nil : .easeOut(duration: 0.18)) {
                        sidebarVisible.toggle()
                    }
                } label: {
                    Image(systemName: "sidebar.left")
                }
                .accessibilityLabel(sidebarVisible ? "Hide sidebar" : "Show sidebar")
                .help(sidebarVisible ? "Hide sidebar" : "Show sidebar")
                .keyboardShortcut("s", modifiers: [.control, .command])
            }
        }
        .focusedSceneValue(\.openTrustySettings, showUsage ? nil : openSettings)
        .sheet(isPresented: $showUsage) { DesktopUsage(api: store.api) }
        .onChange(of: handsFree) { _, enabled in
            wakeOnly = enabled
            if !enabled { keepQueuedVoice(); speech.stop() }
        }
        .onChange(of: store.selection) { _, _ in keepQueuedVoice(); editorOpen = false }
        .onChange(of: store.busy) { _, busy in
            guard let queuedVoice, !busy.contains(queuedVoice.key) else { return }
            self.queuedVoice = nil
            submitVoice(queuedVoice.text, in: queuedVoice.key)
        }
        .onChange(of: voiceMuted) { _, muted in if muted { keepQueuedVoice() } }
        .onDisappear { keepQueuedVoice() } // #13703: Settings, Assets and a lock close this view.
        .tint(accent)
        .frame(minWidth: 770, minHeight: 570)
    }

    private func closeEditor() {
        withAnimation(reduceMotion ? nil : .easeOut(duration: 0.18)) { editorOpen = false }
    }

    private var sidebar: some View {
        let items = store.threads.filter { $0.assistant == store.activeAssistant }.sorted(by: order.precedes)
        return VStack(spacing: 0) {
            HStack {
                Text(store.activeAssistant ?? "Threads").font(.headline).lineLimit(1)
                Spacer()
                Menu {
                    Picker("Sort threads", selection: $order) {
                        ForEach(ThreadOrder.allCases, id: \.self) { Text($0.rawValue).tag($0) }
                    }
                } label: { Label(order.rawValue, systemImage: "arrow.up.arrow.down") }
                    .fixedSize().menuStyle(.borderlessButton).help("Sort threads")
            }.padding(14).foregroundStyle(Foundry.sidebarAccent)
            List(selection: $store.selection) {
                ForEach(items, id: \.key) { thread in
                    ThreadSidebarRow(store: store, thread: thread)
                        .foregroundStyle(Foundry.sidebarText)
                        .badge(store.needsInput.contains(thread.key) ? 1 : 0)
                        .tag(thread.key)
                        .listRowBackground(thread.key == store.selection ? Foundry.sidebarSelection : Foundry.sidebar)
                }
            }
            .listStyle(.sidebar).scrollContentBackground(.hidden)
            .overlay { if items.isEmpty && store.loaded { Text("No threads yet").foregroundStyle(Foundry.sidebarText) } }
        }.background(Foundry.sidebar).environment(\.colorScheme, .dark)
    }

    private func voiceInputAvailable(_ key: ThreadKey) -> Bool {
        store.selection == key && store.messages[key] != nil
            && store.attachments[key, default: []].isEmpty
            && dictatingThread == nil
    }

    private func keepQueuedVoice() {
        if let queuedVoice { store.draftBox.append(queuedVoice.text, to: queuedVoice.key) }
        queuedVoice = nil
    }

    /// Only the hands-free conversation reaches this; dictation fills the message box (#13703).
    private func submitVoice(_ text: String, in key: ThreadKey) {
        func interactive() -> Bool { handsFree && !voiceMuted && !wakeOnly && voiceInputAvailable(key) }
        if interactive(), let id = store.currentTurn(in: key) ?? speech.activeID { speech.abandonProgress(id) }
        if interactive(), store.busy.contains(key) {
            keepQueuedVoice()
            queuedVoice = (key, text)
            Task { await store.stop(key) }
        } else {
            Task {
                async let preparation: Void = interactive() ? store.api.prepareVoice() : ()
                await VoiceDelivery.deliver(text, to: key, in: store, interactive: interactive)
                await preparation
            }
        }
    }

    @ViewBuilder private var conversation: some View {
        if let thread = store.threads.first(where: { $0.key == store.selection }) {
            ComposerStage(expanded: editorOpen, leading: sidebarVisible ? sidebarWidth : 0,
                          restingWidth: DesktopChatColumn.layout().contentWidth) {
                VStack(alignment: .leading, spacing: 0) {
                VStack(alignment: .leading, spacing: 4) {
                    ThreadTitle(name: thread.name) { title in
                        try await store.rename(thread.key, to: title)
                    }
                    .font(DesktopText.font(step: textStep).bold())
                    .id(thread.key)
                    Text(thread.assistant + " · " + store.projectTitle(thread.project)).font(DesktopText.font(step: 0, base: 13)).foregroundStyle(Foundry.secondary)
                }.padding(.horizontal, 16).padding(.vertical, 12)
                Divider().overlay(Foundry.border)
                if let messages = store.messages[thread.key] {
                    Transcript(messages: messages, store: store, key: thread.key, pointSize: DesktopText.pointSize(step: textStep),
                               speech: speech, autoRead: handsFree && !wakeOnly).id(thread.key)
                } else {
                    if store.errors[thread.key] == nil {
                        ConversationLoadingView(directory: false).padding(.vertical, 32).padding(.horizontal, 16)
                    } else { Spacer() }
                }
                if let problem = store.errors[thread.key] {
                    HStack { Text(problem); Button("Reload") { Task { await store.load(thread.key) } } }
                        .padding(.horizontal, 16)
                }
                }.accessibilityHidden(editorOpen)
                ComposerScrim(shown: editorOpen, close: closeEditor)
                let draft = Binding(get: { store.drafts[thread.key, default: ""] }, set: { store.drafts[thread.key] = $0 })
                DesktopComposer(draft: draft, pointSize: DesktopText.pointSize(step: textStep, base: 16),
                                placeholder: "Message \(thread.assistant)…",
                                action: speech.activeID != nil ? .stop(true) : ComposerAction(phase: store.phase[thread.key], stopping: store.stopping.contains(thread.key),
                                                      canSend: store.messages[thread.key] != nil && !draft.wrappedValue.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty),
                                accent: accent,
                                send: { Task { await store.send(thread.key) } },
                                stop: {
                                    if speech.activeID != nil { speech.stop() }
                                    else {
                                        if let id = store.currentTurn(in: thread.key) { speech.abandonProgress(id) }
                                        Task { await store.stop(thread.key) }
                                    }
                                },
                                replyStarted: store.started[thread.key],
                                replyStatus: store.stopping.contains(thread.key) ? "Stopping" : store.activity[thread.key] ?? "Sending",
                                attachments: store.attachments[thread.key, default: []],
                                addAttachments: { store.addAttachments($0, to: thread.key) },
                                removeAttachment: { id in store.attachments[thread.key]?.removeAll { $0.id == id } },
                                report: { store.errors[thread.key] = $0 },
                                handsFree: $handsFree, muted: $voiceMuted, wakeOnly: $wakeOnly,
                                parkVoice: {
                                    keepQueuedVoice()
                                    speech.stop()
                                    if let id = store.currentTurn(in: thread.key) { speech.abandonProgress(id) }
                                },
                                voiceAvailable: voiceInputAvailable(thread.key), speaking: speech.activeID != nil,
                                speech: speech,
                                sendVoice: { submitVoice($0, in: thread.key) },
                                dictationChanged: { active in
                                    if active {
                                        speech.stop()
                                        dictatingThread = thread.key
                                    } else if dictatingThread == thread.key {
                                        dictatingThread = nil
                                    }
                                },
                                selection: store.draftBox.selection(thread.key), expanded: $editorOpen,
                                dialogueMicrophone: makeDialogueMicrophone())
                .id(thread.key)
                .modifier(DesktopChatColumn(fills: editorOpen)).padding(.bottom, editorOpen ? 0 : 24)
            }.background(Foundry.canvas)
        } else if let agent = store.activeAssistant, store.assistants.contains(agent) {
            VStack {
                Text(agent).font(.title)
                Button("Start conversation") { Task { await store.create(agent) } }.disabled(store.creating)
            }
        } else if store.loaded {
            ContentUnavailableView("Select or create a thread", systemImage: "bubble.left")
        } else {
            ConversationLoadingView(directory: true).padding(.vertical, 32).padding(.horizontal, 16)
        }
    }
}

private struct ThreadTitle: View {
    let name: String
    let save: (String) async throws -> Void
    @State private var editing = false
    @State private var saving = false
    @State private var title = ""
    @State private var problem: String?
    @FocusState private var focused: Bool

    var body: some View {
        if editing {
            VStack(alignment: .leading, spacing: 4) {
                TextField("Thread title", text: $title)
                    .focused($focused)
                    .disabled(saving)
                    .onAppear { focused = true }
                    .onSubmit(commit)
                    .onExitCommand { if !saving { editing = false } }
                if let problem { Text(problem).font(.caption).foregroundStyle(.red) }
            }
        } else {
            Button {
                title = name
                problem = nil
                editing = true
            } label: { Text(name) }
            .buttonStyle(.plain)
            .help("Rename thread")
            .accessibilityHint("Rename thread")
            .accessibilityAddTraits(.isHeader)
        }
    }

    private func commit() {
        guard !saving else { return }
        let value = title.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !value.isEmpty else { problem = "Enter a thread title."; return }
        guard value != name else { editing = false; return }
        saving = true
        Task {
            do {
                try await save(value)
                editing = false
            } catch {
                problem = error.localizedDescription
                focused = true
            }
            saving = false
        }
    }
}

private struct Transcript: View {
    let messages: [Message]
    let store: ChatStore
    let key: ThreadKey
    let pointSize: CGFloat
    let speech: ReplySpeech
    let autoRead: Bool


    private func speakProgress(_ message: Message, final: Bool) {
        speech.progress(message.id, text: message.text, final: final) { text, receive in
            try await store.api.speak(text, receive: receive)
        }
    }

    var body: some View {
        // #14098: a send resumes following, so the live row shows even after a scroll up.
        TranscriptScroll(resumeOn: store.started[key]) {
            LazyVStack(alignment: .leading, spacing: 24) {
                ForEach(messages) { message in
                    VStack(alignment: message.fromUser ? .trailing : .leading, spacing: 6) {
                        if store.isStreaming(message, in: key) { LiveActivityRow(store: store, key: key) } // #14098: above the reply text
                        else if message.replyTurnID != nil { ReplyWork(message: message) }
                        Group {
                            if message.fromUser {
                                Text(verbatim: message.text)
                            } else {
                                DesktopReplyText(text: message.text, streaming: store.isStreaming(message, in: key))
                            }
                        }
                        .textSelection(.enabled).font(Font(DesktopText.native(size: pointSize)))
                        .lineSpacing(DesktopText.extraLeading(size: pointSize, multiple: message.fromUser ? 1.45 : 1.6))
                        .padding(.horizontal, message.fromUser ? 22 : 0)
                        .padding(.vertical, message.fromUser ? 14 : 0)
                        .background(message.fromUser ? Foundry.raised : .clear,
                                    in: RoundedRectangle(cornerRadius: 22))
                        .help(message.submissionLabel ?? "")
                        if let turn = message.replyTurnID, !store.isStreaming(message, in: key) {
                            HStack(spacing: 7) {
                                Button {
                                    NSPasteboard.general.clearContents()
                                    NSPasteboard.general.setString(message.text, forType: .string)
                                } label: { Label("Copy reply", systemImage: "doc.on.doc") }
                                .help("Copy reply")
                                Button {
                                    speech.toggle(message.id, text: message.text) { text, receive in
                                        try await store.api.speak(text, receive: receive)
                                    }
                                } label: {
                                    Label(speech.activeID == message.id ? "Stop" : "Speak reply",
                                          systemImage: speech.activeID == message.id ? "stop.circle" : "speaker.wave.2")
                                }
                                .help(speech.activeID == message.id ? "Stop" : "Speak reply")
                                if message.unfinished != true {
                                    ReplyFeedback(store: store, key: key, turn: turn, current: message.feedback)
                                        .id(key)
                                }
                                Button {
                                    Task { await store.create(key.assistant, branch: (key.thread, turn)) }
                                } label: { Label("Fork", systemImage: "arrow.triangle.branch") }
                                .help("Fork this conversation from this reply")
                                .disabled(store.busy.contains(key) || store.creating)
                            }
                            .buttonStyle(.plain).labelStyle(.iconOnly).font(.callout)
                            .foregroundStyle(Foundry.secondary)
                        }
                        if speech.errorID == message.id, let problem = speech.error {
                            Text(problem).font(.caption).foregroundStyle(Foundry.secondary)
                        }
                        if message.fromUser {
                            ForEach(Array(message.attachmentNames.enumerated()), id: \.offset) { _, name in
                                Label(name, systemImage: "paperclip")
                                    .font(.caption).foregroundStyle(Foundry.secondary).textSelection(.enabled)
                            }
                        }
                    }
                    .frame(maxWidth: .infinity, alignment: message.fromUser ? .trailing : .leading)
                    .contentShape(Rectangle())
                    .id(message.id)
                }
                if LiveActivityRow.atEnd(messages, store: store, key: key) { LiveActivityRow(store: store, key: key) }
            }.modifier(DesktopChatColumn()).padding(.vertical, 32)
        }
        .onChange(of: messages.last?.text) { _, _ in
            guard autoRead, store.selection == key, let reply = messages.last,
                  reply.id == store.streamingReplyText[key], store.isStreaming(reply, in: key),
                  !store.stopping.contains(key) else { return }
            speakProgress(reply, final: false)
        }
        .onChange(of: store.completedSpeechTurn[key]) { _, turn in
            guard autoRead, store.selection == key, let turn,
                  let reply = messages.last(where: { $0.replyTurnID == turn }) else { return }
            speakProgress(reply, final: true)
        }
        .onChange(of: store.busy.contains(key)) { _, busy in
            if !busy, let id = speech.activeID, store.latestCompletedTurn[key] != id,
               store.errors[key] != nil { speech.abandonProgress(id) }
        }
        .onDisappear { speech.stop() }
    }
}

private struct DesktopReplyText: View {
    let text: String
    let streaming: Bool
    @State private var formatted: AttributedString?

    var body: some View {
        Group {
            if let formatted, !streaming { Text(formatted) }
            else { Text(verbatim: text) }
        }
        .task(id: streaming ? nil : text) {
            formatted = nil
            guard !streaming else { return }
            let source = text
            let rendered = await Task.detached { DesktopReply.formatted(source) }.value
            if !Task.isCancelled { formatted = rendered }
        }
    }
}

enum DesktopReply {
    static func formatted(_ text: String) -> AttributedString {
        (try? AttributedString(markdown: text, options: .init(interpretedSyntax: .inlineOnlyPreservingWhitespace)))
            ?? AttributedString(text)
    }
}

private struct ConversationTextCommands: Commands {
    @AppStorage("conversationTextStep") private var step = 0
    var body: some Commands {
        CommandGroup(after: .toolbar) {
            Divider()
            Button("Larger Conversation Text") { step += 1 }
                .keyboardShortcut("+").disabled(step >= DesktopText.steps.upperBound)
            Button("Smaller Conversation Text") { step -= 1 }
                .keyboardShortcut("-").disabled(step <= DesktopText.steps.lowerBound)
            Button("Use Default Text Size") { step = 0 }
                .keyboardShortcut("0").disabled(step == 0)
        }
    }
}

private struct OpenSettingsKey: FocusedValueKey {
    typealias Value = () -> Void
}

private extension FocusedValues {
    var openTrustySettings: (() -> Void)? {
        get { self[OpenSettingsKey.self] }
        set { self[OpenSettingsKey.self] = newValue }
    }
}

private struct DesktopSettingsCommands: Commands {
    @FocusedValue(\.openTrustySettings) private var openSettings
    var body: some Commands {
        CommandGroup(replacing: .appSettings) {
            Button("Settings…") { openSettings?() }
                .keyboardShortcut(",", modifiers: .command)
                .disabled(openSettings == nil)
        }
    }
}

@main
struct TrustyDesktopApp: App {
    var body: some Scene {
        Window("Trusty Native", id: "main") { SessionView() }.defaultSize(width: 960, height: 650)
            .commands {
                DesktopSettingsCommands()
                ConversationTextCommands()
            }
    }
}

private struct DesktopChatColumn: ViewModifier {
    /// The opened editor takes the width `ComposerStage` gives it.
    var fills = false
    static func layout(fills: Bool = false) -> ChatColumn {
        fills ? .full : ChatColumn(referenceWidth: DesktopComposer.maxWidth, minimumInset: 16)
    }
    func body(content: Content) -> some View {
        let column = Self.layout(fills: fills)
        column { content }
    }
}
