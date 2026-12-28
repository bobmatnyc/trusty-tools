import SwiftUI
import UniformTypeIdentifiers

struct TrustyMark: View {
    var size: CGFloat = 30
    var body: some View {
        Image(systemName: "waveform").font(.system(size: size * 0.48, weight: .semibold))
            .foregroundStyle(Foundry.inverse).frame(width: size, height: size)
            .background(Foundry.accent.gradient, in: .rect(cornerRadius: size * 0.34))
            .accessibilityHidden(true)
    }
}

@main struct TrustyPhoneApp: App {
    var body: some Scene { WindowGroup { PhoneRoot() } }
}

struct PhoneChat: View {
    @Bindable var store: ChatStore
    let assets: () -> Void
    let settings: () -> Void
    let picture: AvatarPicture
    let voiceChat: PhoneVoiceChat
    @Environment(\.horizontalSizeClass) private var widthClass
    @State private var showThreads = false
    @State private var editing = false
    @State private var editorOpen = false
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @State private var composerActivity = 0
    @State private var pickerKey: ThreadKey?
    @State private var pickingFiles = false
    @State private var photos = PhotoPicking()
    @State private var width: CGFloat = 0
    private var thread: ThreadItem? { store.threads.first { $0.key == store.selection } }

    var body: some View {
        ComposerStage(expanded: editorOpen, fits: true, restingWidth: composerWidth) {
        VStack(spacing: 0) {
            HStack(spacing: 0) {
                WorkspaceMenu(conversations: {
                    editing = false
                    showThreads = true
                }, files: {
                    editing = false
                    assets()
                })
                Spacer(minLength: 4)
                Menu {
                    ForEach(store.assistants, id: \.self) { agent in
                        Button {
                            editing = false
                            guard agent != thread?.assistant else { return }
                            Task { try? await store.api.warmRunner(agent) }
                            if let existing = store.threads.first(where: { $0.assistant == agent }) {
                                store.selection = existing.key
                            } else { Task { await store.create(agent) } }
                        } label: {
                            if agent == (thread?.assistant ?? store.defaultAgent) { Label(agent, systemImage: "checkmark") }
                            else { Text(agent) }
                        }
                    }
                } label: {
                    HStack(spacing: 8) {
                        TrustyMark(size: 24)
                        Text(thread?.assistant ?? store.defaultAgent ?? "Trusty Assistants")
                            .font(.system(.headline, design: .serif, weight: .semibold)).lineLimit(1).minimumScaleFactor(0.7)
                        Image(systemName: "chevron.down").font(.caption2)
                    }.frame(minHeight: 44)
                }.accessibilityLabel("Choose assistant").disabled(store.creating || store.assistants.isEmpty)
                Spacer(minLength: 4)
                Button {
                    editing = false
                    if let agent = thread?.assistant ?? store.defaultAgent { Task { await store.create(agent) } }
                } label: {
                    Image(systemName: "square.and.pencil").frame(width: 44, height: 44)
                }.accessibilityLabel("New thread").disabled((thread?.assistant ?? store.defaultAgent) == nil || store.creating)
                PhoneGear(avatar: store.userAvatar, picture: picture.image) {
                    editing = false
                    settings()
                }
            }
            // Larger symbols would leave their 44 points and push the avatar out of a narrow window.
            .dynamicTypeSize(...DynamicTypeSize.accessibility1)
            .foregroundStyle(Foundry.text).padding(.horizontal, 12)
            Divider()
            if let problem = store.directoryError {
                warning(problem) { await store.loadDirectory() }
            }
            if let thread {
                conversation(thread)
            } else if !store.loaded && store.directoryError == nil {
                chatColumn(phoneInset: 22) { ConversationLoadingView(directory: true).padding(.vertical, 22) }
            } else {
                Spacer()
                if let agent = store.defaultAgent {
                    Button("Start a conversation") { Task { await store.create(agent) } }.buttonStyle(.borderedProminent)
                }
                Spacer()
            }
        }.accessibilityHidden(editorOpen)
        ComposerScrim(shown: editorOpen) { setEditor(false) }.ignoresSafeArea()
        VStack(spacing: 0) { if let thread { chatColumn(phoneInset: 14, fills: editorOpen) { composer(thread) } } }
        }
        .onGeometryChange(for: CGFloat.self) { $0.size.width } action: { width = $0 }
        .onAppear { voiceChat.voice.prepare() }
        .onDisappear { voiceChat.disconnect() }
        .onChange(of: store.selection) { voiceChat.disconnect(); editorOpen = false }
        .onChange(of: editing) { if editing { composerActivity += 1 } }
        .task(id: store.directoryError == nil) { picture.load(); await store.loadUserName() }
        .task { await store.loadDirectory() }
        .task(id: store.busy) { await store.monitorRequests() }
        .task(id: store.reading) { // #13125: also after a lost stream or a return to the app
            if let key = store.selection { await store.follow(key) }
        }
        .sheet(isPresented: $showThreads) {
            ConversationBrowser(threads: store.threads, needsInput: store.needsInput, selection: store.selection) { item in
                store.selection = item.key
                showThreads = false
            }
        }

    }

    /// #12453: the larger centred editor. Closing it also puts the keyboard away.
    private func setEditor(_ open: Bool) {
        if !open { editing = false }
        guard editorOpen != open else { return }
        withAnimation(reduceMotion ? nil : .easeOut(duration: 0.2)) { editorOpen = open }
    }

    @ViewBuilder
    private func chatColumn<Content: View>(phoneInset: CGFloat, fills: Bool = false, @ViewBuilder content: () -> Content) -> some View {
        if UIDevice.current.userInterfaceIdiom == .pad {
            content()
                .frame(maxWidth: fills ? .infinity : 960)
                .padding(.horizontal, fills ? 0 : padInset)
                .frame(maxWidth: .infinity)
        } else {
            (fills ? ChatColumn.full : ChatColumn(referenceWidth: 820)) { content().padding(.horizontal, fills ? 0 : phoneInset) }
        }
    }

    private var padInset: CGFloat { widthClass == .compact ? 32 : 64 }

    private func composerWidth(in width: CGFloat) -> CGFloat {
        Self.composerWidth(in: width, padInset: UIDevice.current.userInterfaceIdiom == .pad ? padInset : nil)
    }

    /// The message box's width at rest, as `chatColumn` lays it out; `padInset` is nil on an iPhone.
    static func composerWidth(in width: CGFloat, padInset: CGFloat?) -> CGFloat {
        if let padInset { return min(960, width - 2 * padInset) }
        return ChatColumn(referenceWidth: 820).contentWidth(in: width) - 28
    }

    private func conversation(_ thread: ThreadItem) -> some View {
        let key = thread.key
        let messages = (store.messages[key] ?? []).filter { $0.fromUser || voiceChat.heldTurn == nil || $0.replyTurnID != voiceChat.heldTurn }
        return PhoneTranscriptScroll(composerActivity: composerActivity) {
            // #13125: the transcript gutter grows with the width, as the web chat's does.
            chatColumn(phoneInset: TranscriptGutter.width(for: width)) {
                LazyVStack(alignment: .leading, spacing: 24) {
                    VStack(alignment: .leading, spacing: 10) {
                        Text(thread.name).font(.system(.largeTitle, design: .serif, weight: .medium))
                            .tracking(-0.9).accessibilityAddTraits(.isHeader)
                        if let id = thread.parent,
                           let parent = store.threads.first(where: { $0.id == id && $0.assistant == thread.assistant }) {
                            Button {
                                store.selection = parent.key
                            } label: {
                                Label(parent.name, systemImage: "arrow.turn.up.left").lineLimit(1)
                            }.font(.footnote).accessibilityLabel("Open original conversation: " + parent.name)
                        }
                    }.padding(.top, 24)
                    Divider()
                    if store.messages[key] == nil, store.errors[key] == nil {
                        ConversationLoadingView(directory: false)
                    }
                    ForEach(messages) { message in
                        if store.isStreaming(message, in: key) { LiveActivityRow(store: store, key: key) } // #14098: above the reply text
                        PhoneMessage(store: store, threadKey: key, message: message, streaming: store.isStreaming(message, in: key), canBranch: !store.busy.contains(key) && !store.creating) {
                            guard let turn = message.replyTurnID else { return }
                            editing = false
                            Task { await store.create(key.assistant, branch: (key.thread, turn)) }
                        }
                    }
                    if LiveActivityRow.atEnd(messages, store: store, key: key) { LiveActivityRow(store: store, key: key) }
                    if let problem = store.errors[key] { warning(problem) { await store.load(key) } }
                }.frame(maxWidth: .infinity, alignment: .leading)
            }
        }
        .id(key)
        .scrollDismissesKeyboard(.interactively)
    }

    private func composer(_ thread: ThreadItem) -> some View {
        let key = thread.key
        let draft = Binding(get: { store.drafts[key, default: ""] }, set: { store.drafts[key] = $0; composerActivity += 1 })
        let objects = store.attachments[key] ?? []
        let imports = store.draftBox.imports(key)
        let voice = voiceChat.voice
        let capturing = voice.listening && (voice.mode == .awake || voice.mode == .dictation)
        // #13703: live dictated words display after the draft; they join the draft when dictation ends.
        let shown = Binding(get: { PhoneDictationLive.composerText(draft: draft.wrappedValue, partial: voice.partial) },
                            set: { if voice.partial.isEmpty { draft.wrappedValue = $0 } })
        let ready = !shown.wrappedValue.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty &&
            !store.busy.contains(key) && !imports.busy && store.messages[key] != nil
        let said = voice.issue ?? voice.note
        // #14218: also with text in the box, where the placeholder does not show.
        let starting = voice.sign == .starting && !shown.wrappedValue.isEmpty
        return ComposerColumn(expanded: editorOpen) {
            if editorOpen {
                ComposerHeader(title: "Message \(thread.assistant)") { setEditor(false) }.padding(.leading, 8)
                    .layoutValue(key: ComposerColumn.Part.self, value: .header)
            }
            if said != nil || starting || imports.notice != nil || !objects.isEmpty || imports.busy {
            ScrollView { VStack(alignment: .leading, spacing: 4) {
            if let issue = said {
                Text(issue).font(.caption).foregroundStyle(Foundry.secondary).accessibilityLabel(issue)
            }
            AttachmentNotice(imports: imports).padding(.leading, 8)
            if starting {
                Text("Starting microphone…").font(.caption).foregroundStyle(Foundry.secondary).accessibilityHidden(true)
            }
            if !objects.isEmpty || imports.busy {
                ScrollView(.horizontal) {
                    HStack {
                        ForEach(objects) { object in
                            PhoneAttachmentPreview(attachment: object) {
                                store.attachments[key]?.removeAll { $0.id == object.id }
                            }
                        }
                        ForEach(imports.items) { item in AttachmentPendingChip { imports.remove(item.id) } }
                    }
                }.scrollIndicators(.hidden)
                .sharpAtTheEdges()
                AttachmentAnimationNote(items: objects)
                Text(imports.busy ? "Preparing attachments. You can send when they are ready." : draft.wrappedValue.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
                     ? "Add a message. Files are saved with this conversation."
                     : "Files stay in this conversation. The assistant receives your text and files.")
                    .font(.caption).foregroundStyle(Foundry.secondary)
            }
            }.frame(maxWidth: .infinity, alignment: .leading) }
            .scrollBounceBehavior(.basedOnSize).scrollDisabled(!editorOpen).sharpAtTheEdges()
            .layoutValue(key: ComposerColumn.Part.self, value: .notes)
            }
            ComposerRow(expanded: editorOpen, spacing: 4, fits: true) {
                attachMenu(key)
                PhoneDraftEditor(text: shown, editing: $editing, readOnly: !PhoneDictationLive.composerEditable(partial: voice.partial),
                                 selection: store.draftBox.selection(key), fills: editorOpen, refocus: photos.refocus,
                                 tapped: { setEditor(true) }, escape: { setEditor(false) }) { receive($0, key: key) }
                    .id(key)
                    .overlay(alignment: .topLeading) {
                        if shown.wrappedValue.isEmpty && !(capturing && (voice.mode == .dictation || voice.detectsVoice)) {
                            Text(voice.sign == .starting ? "Starting microphone…" : voice.mode == .standby ? "Say “Hey Trusty”…" : "Message \(thread.assistant)…")
                                .foregroundStyle(.tertiary).lineLimit(1).allowsHitTesting(false)
                        }
                    }
                    .padding(.vertical, 12).padding(.horizontal, editorOpen ? 8 : 0)
            HStack(alignment: .bottom, spacing: 4) {
            voiceButtons(key)
                .font(.system(size: 19, weight: .medium))
                .foregroundStyle(Foundry.text)
            if voiceChat.speaking {
                Button { voiceChat.stopReading() } label: {
                    Image(systemName: "stop.fill").frame(width: 36, height: 36)
                        .background(Foundry.accent, in: .circle).foregroundStyle(Foundry.inverse)
                        .frame(width: 44, height: 44)
                }.accessibilityLabel("Stop spoken reply")
            } else if let phase = store.phase[key], let start = store.started[key] {
                let stopping = store.stopping.contains(key)
                ReplyClock(start: start, status: stopping ? "Stopping" : store.activity[key] ?? "Sending",
                           canStop: phase != .sending && !stopping) {
                    Task { await store.stop(key) }
                }
            } else {
                Button {
                    composerActivity += 1
                    setEditor(false)
                    Task { await voiceChat.send(store: store, key: key) }
                } label: {
                    Image(systemName: "arrow.up").font(.headline.weight(.bold))
                        .foregroundStyle(ready ? Foundry.inverse : Foundry.secondary)
                        .frame(width: 36, height: 36)
                        .background(ready ? Foundry.accent : Foundry.raised, in: .circle)
                        .frame(width: 44, height: 44)
                }.disabled(!ready).accessibilityLabel("Send message")
            }
            }
        }
        .padding(5)
        .background {
            if capturing && PhoneDictationLive.showsWave(mode: voice.mode) {
                PhoneInputWave(level: voice.level, active: voice.detectsVoice,
                               scrolling: voice.mode == .dictation)
                    .padding(.horizontal, 12).padding(.vertical, 8).frame(maxHeight: 60)
            }
        }
        .background(Foundry.raised, in: .rect(cornerRadius: 25))
        .overlay { RoundedRectangle(cornerRadius: 25).stroke(capturing ? Color.green : (editing ? Foundry.accent.opacity(0.65) : Foundry.border), lineWidth: capturing ? 2 : 1) }
        .shadow(color: .black.opacity(0.06), radius: 8, y: 3)
        }
        .onChange(of: draft.wrappedValue.isEmpty) { _, empty in if empty { voice.clearNote() } }
        .onChange(of: store.completedSpeechTurn[key]) { _, turn in
            voiceChat.read(turn, store: store, key: key)
        }
        .onChange(of: store.messages[key]?.last?.text) { // #13694: speak while the reply streams
            voiceChat.progress(store: store, key: key)
        }
        .onChange(of: store.busy.contains(key)) { _, busy in
            if voiceChat.dialogue {
                if !voiceChat.speaking { voice.setWaiting(busy || voiceChat.heldTurn != nil) }
                if busy && voice.mode == .awake {
                    Task { await store.api.prepareSpeech() }
                }
            }
        }
        .onDrop(of: [.fileURL, .image, .pdf, .audio, .movie, .archive, .spreadsheet, .presentation], isTargeted: nil) { providers in
            let objects = providers.filter(PhoneAttachmentImport.supports)
            guard !objects.isEmpty else { return false }
            receive(objects, key: key)
            return true
        }
        .fileImporter(isPresented: $pickingFiles, allowedContentTypes: [.item], allowsMultipleSelection: true) { result in
            guard let key = pickerKey else { return }
            pickerKey = nil
            do {
                let urls = try result.get()
                importObjects(urls.map { url in { try await PhoneAttachmentImport.load(url) } }, key: key)
            } catch { store.errors[key] = AttachmentProblem.text(for: error) }
        }
        .padding(editorOpen ? EdgeInsets(top: 4, leading: 6, bottom: 6, trailing: 6) : EdgeInsets(top: 8, leading: 0, bottom: 5, trailing: 0))
        .frame(maxHeight: editorOpen ? .infinity : nil)
        .background(editorOpen ? Foundry.card : Foundry.canvas, in: .rect(cornerRadius: editorOpen ? 30 : 0))
        .accessibilityElement(children: .contain)
        .accessibilityAddTraits(editorOpen ? .isModal : [])
        .accessibilityAction(.escape) { setEditor(false) }
    }

    /// One button: a second one would take its width from the text field.
    private func attachMenu(_ key: ThreadKey) -> some View {
        Menu {
            Button("Choose photos", systemImage: "photo.on.rectangle") {
                if let room = store.draftBox.roomToPick(key) { photos.open(key, room: room, focused: editing) }
            }
            Button("Choose files", systemImage: "folder") {
                guard store.draftBox.roomToPick(key) != nil else { return }
                pickerKey = key
                pickingFiles = true
            }
        } label: {
            Image(systemName: "paperclip").font(.system(size: 19, weight: .medium)).foregroundStyle(Foundry.text).frame(width: 36, height: 44)
        }
        .accessibilityLabel("Attach photos or files")
        .sheet(item: $photos.pick, onDismiss: { photos.closed(showing: store.selection) }) { pick in
            PhotoLibraryPicker(room: pick.room) { chosen in
                if photos.answered(pick) { importObjects(PhonePhotoImport.loads(chosen), key: pick.key) }
            }.ignoresSafeArea()
        }
        .onChange(of: AttachmentNews(store.draftBox, key)) { old, new in
            if let words = new.words(after: old) { AttachmentNews.say(words) }
        }
    }

    @ViewBuilder
    private func voiceButtons(_ key: ThreadKey) -> some View {
        let voice = voiceChat.voice
        let ready = !store.busy.contains(key) && !store.draftBox.imports(key).busy
        if voiceChat.dialogue {
            Button {
                voiceChat.stopReading()
                voice.toggleMute()
            } label: {
                Image(systemName: voice.mode == .muted ? "mic.slash" : "pause")
                    .frame(width: 44, height: 44)
            }
            .accessibilityLabel(voice.mode == .muted ? "Resume listening" : "Mute microphone")
            .accessibilityIdentifier("voiceMute")
            Button {
                voiceChat.stopReading()
                if voice.mode == .awake { voice.standby() } else { voice.wake() }
            } label: {
                Image(systemName: voice.mode == .awake && !voice.requesting ? "mic.fill" : "mic").frame(width: 44, height: 44)
            }
            .disabled(voice.mode == .muted)
            .accessibilityLabel(voice.mode == .awake ? "Wait for Hey Trusty" : "Listen now")
            .accessibilityIdentifier("voiceStandby")
        } else {
            Button {
                editing = false
                voiceChat.attach(store: store, key: key)
                if voice.mode == .dictation { voice.finishDictation() } else { voice.dictate() }
                composerActivity += 1
            } label: {
                Group {
                    if voice.sign == .starting || voice.sign == .finishing { ProgressView() }
                    else { Image(systemName: voice.sign == .listening ? "mic.fill" : "mic") }
                }.frame(width: 44, height: 44)
            }.disabled(!ready && voice.mode != .dictation)
            .accessibilityLabel(PhoneDictationLive.label(voice.sign))
            .accessibilityIdentifier("voiceDictate")
        }
        Button {
            editing = false
            voiceChat.attach(store: store, key: key)
            voiceChat.stopReading()
            voice.toggleDialogue()
            if voiceChat.dialogue { Task { await store.api.prepareSpeech() } }
            composerActivity += 1
        } label: {
            InteractiveVoiceIcon(mode: voice.requesting ? .off : voice.mode, level: voice.listening ? voice.level : 0)
        }.disabled(!ready && !voiceChat.dialogue)
        .accessibilityLabel(voiceChat.dialogue ? "Turn off voice conversation" : "Turn on voice conversation")
        .accessibilityValue(voice.requesting ? "Starting microphone" : voice.mode == .standby ? "Waiting for Hey Trusty" : voice.mode == .awake ? "Interactive" : voice.mode == .muted ? "Muted" : "Off")
        .accessibilityIdentifier("voiceDialogue")
    }

    private func receive(_ providers: [NSItemProvider], key: ThreadKey) {
        importObjects(providers.map { provider in { try await PhoneAttachmentImport.load(provider) } }, key: key)
    }

    private func importObjects(_ loads: [AttachmentImports.Load], key: ThreadKey) {
        store.draftBox.take(loads, for: key)
    }

    private func warning(_ problem: String, retry: @escaping () async -> Void) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            Label(problem, systemImage: "exclamationmark.circle").font(.callout)
            Button("Reload") { Task { await retry() } }
        }.padding(12).frame(maxWidth: .infinity, alignment: .leading)
    }
}

/// Why: a fixed 22 pt left the phone transcript cramped (#13125); this is the native match of the web
/// chat's `clamp(24px, 7vw, 32px)` from #13126.
/// What: 7 % of the window width, held between 24 and 32 pt: 24 on a 320 pt phone, 27.3 at 390, 32 from
/// about 457 up. Lists and code are in the same column, so they move with it. iPad keeps its own inset.
/// Test: `TranscriptGutterTests`.
enum TranscriptGutter {
    static let minimum: CGFloat = 24
    static let maximum: CGFloat = 32

    static func width(for windowWidth: CGFloat) -> CGFloat {
        min(maximum, max(minimum, windowWidth * 0.07))
    }
}

struct PhoneMessage: View {
    var store: ChatStore? = nil
    var threadKey: ThreadKey? = nil
    let message: Message
    let streaming: Bool
    let canBranch: Bool
    let branch: () -> Void
    var body: some View {
        if message.fromUser {
            VStack(alignment: .trailing, spacing: 4) {
                AttachmentMarks(names: message.attachmentNames)
                Text(message.text).textSelection(.enabled).font(.body).lineSpacing(2)
            }
                .padding(.horizontal, 16).padding(.vertical, 12)
                .background(Foundry.raised, in: UnevenRoundedRectangle(topLeadingRadius: 20, bottomLeadingRadius: 20,
                                                                   bottomTrailingRadius: 5, topTrailingRadius: 20))
                .contextMenu { if let time = message.submissionLabel { Text(time) } }
                .accessibilityHint(message.submissionLabel ?? "")
                .padding(.leading, 30).frame(maxWidth: .infinity, alignment: .trailing)
                .accessibilityLabel((["You: " + message.text] + message.attachmentNames.map { AttachmentKind.label(name: $0) }).joined(separator: ", "))
        } else if let label = message.posted {
            PostedMessage(label: label, message: message) { ReplyTextView(text: $0, streaming: false) }
                .font(.body).lineSpacing(4).textSelection(.enabled)
        } else {
            VStack(alignment: .leading, spacing: 10) {
                if message.replyTurnID != nil, !streaming { ReplyWork(message: message) }
                ReplyBody(message: message, streaming: streaming, store: store, key: threadKey) {
                    ReplyTextView(text: $0, streaming: streaming)
                }
                .font(.body).lineSpacing(4).textSelection(.enabled)
                if let store, let key = threadKey, let turn = message.replyTurnID, !streaming {
                    HStack(spacing: 0) {
                        Button("Copy reply", systemImage: "doc.on.doc") { UIPasteboard.general.string = message.text }
                            .frame(width: 44, height: 44)
                        if message.unfinished != true {
                            ReplyFeedback(store: store, key: key, turn: turn, current: message.feedback)
                                .id(key)
                        }
                        Button("Fork", systemImage: "arrow.triangle.branch", action: branch)
                            .frame(width: 44, height: 44).disabled(!canBranch)
                    }
                    .buttonStyle(.plain).labelStyle(.iconOnly).foregroundStyle(Foundry.secondary)
                }
            }.frame(maxWidth: .infinity, alignment: .leading)
            .contextMenu {
                if message.replyTurnID != nil {
                    Button("Fork", systemImage: "arrow.triangle.branch", action: branch).disabled(!canBranch)
                    Button("Copy reply", systemImage: "doc.on.doc") { UIPasteboard.general.string = message.text }
                }
            }
        }
    }
}

private struct InteractiveVoiceIcon: View {
    let mode: PhoneVoice.Mode
    let level: Double
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    var body: some View {
        let intensity = mode == .standby ? min(1, max(0, (level - 0.08) / 0.80)) : 0
        ZStack {
            if mode == .standby {
                Circle()
                    .fill(Foundry.accent.opacity(0.08 + 0.30 * intensity))
                    .frame(width: 26, height: 26)
                    .scaleEffect(reduceMotion ? 1 : 1 + 0.52 * intensity)
            }
            Image(systemName: mode == .awake ? "waveform" : "bubble.left.and.bubble.right")
                .foregroundStyle(mode == .standby || mode == .awake ? Foundry.accent : Foundry.text)
        }
        .animation(reduceMotion ? nil : .easeOut(duration: 0.10), value: intensity)
        .frame(width: 44, height: 44)
    }
}
