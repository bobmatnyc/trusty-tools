import SwiftUI
import UniformTypeIdentifiers

struct PhoneRoot: View {
    @Environment(\.dynamicTypeSize) private var systemSize
    @AppStorage("textSizeOffset") private var offset = 0
    @State private var gate = PhoneGate()
    /// #14459: outlives the lock that the jump into Shortcuts causes.
    @State private var shortcuts = ShortcutRunner()
    @State private var answer: Task<Void, Never>?
    @State private var confirmingForget = false
    @Environment(\.scenePhase) private var phase
    var body: some View {
        Group {
            if let store = gate.store {
                PhoneWorkspace(store: store, gate: gate, systemSize: systemSize, offset: $offset)
            } else if let cache = gate.localCache {
                OfflineConversations(cache: cache, gate: gate)
            } else {
                VStack(spacing: 20) {
                    TrustyMark(size: 58)
                    Text("Trusty").font(.system(.largeTitle, design: .serif, weight: .medium))
                    if let invite = gate.invitation {
                        Text("Pair with " + (invite.origin.host() ?? "your Mac") + "?")
                            .font(.headline).multilineTextAlignment(.center)
                        Button("Pair this device") { Task { await gate.connect(invite: invite) } }
                            .buttonStyle(.borderedProminent).disabled(gate.opening)
                        Button("Cancel") { gate.lock(); gate.invitation = nil }
                    } else if let pair = gate.paired {
                        Text(gate.status ?? (pair.origin.host() ?? "Paired Mac"))
                            .font(.callout).multilineTextAlignment(.center)
                        if pair.pendingToken != nil {
                            Text(pair.fingerprint).font(.system(.headline, design: .monospaced))
                                .accessibilityLabel("Pairing fingerprint " + pair.fingerprint)
                        }
                        if gate.opening {
                            ProgressView()
                            Button("Cancel") { gate.lock() }
                        } else {
                            Button("Unlock Trusty") { Task { await gate.connect() } }.buttonStyle(.borderedProminent)
                            Button("Forget Mac", role: .destructive) { confirmingForget = true }
                        }
                    } else {
                        Text("Scan the pairing code on your Mac with Camera, or paste its pairing link here.")
                            .font(.callout).multilineTextAlignment(.center)
                        PasteButton(payloadType: String.self) { values in
                            guard let text = values.first,
                                  let link = URL(string: text.trimmingCharacters(in: .whitespacesAndNewlines)) else { return }
                            gate.offer(link)
                        }
                        #if targetEnvironment(simulator)
                        if gate.useSimulator { Text("Simulator also supports Touch ID approval on the Mac.").font(.footnote) }
                        #endif
                    }
                    if let issue = gate.issue { Text(issue).font(.callout).multilineTextAlignment(.center) }
                }.padding(32).frame(maxWidth: .infinity, maxHeight: .infinity)
            }
        }
        .safeAreaInset(edge: .top, spacing: 0) {
            if gate.store == nil, shortcuts.run?.result != nil {
                Text("The result of a shortcut waits. Unlock and connect to send it.")
                    .font(.callout).multilineTextAlignment(.center).padding(12).accessibilityIdentifier("shortcut.waits")
            }
        }
        .dynamicTypeSize(TextSizing.adjusted(systemSize, by: offset))
        .symbolRenderingMode(.monochrome)
        .foregroundStyle(Foundry.text).background(Foundry.canvas).tint(Foundry.accent)
        .environment(shortcuts)
        .onOpenURL { if !shortcuts.receive($0) { gate.offer($0) } }
        .confirmationDialog("Forget this Mac?", isPresented: $confirmingForget) {
            Button("Forget Mac", role: .destructive) { gate.forget(); shortcuts.forget() }
        } message: { Text("You’ll need a new pairing code. You can also revoke this device from your Mac.") }
        .modifier(SessionGuard(gate: gate)) // #13125: away time, device lock and the cover
        .onChange(of: phase, initial: true) { _, next in
            if next == .background { answer?.cancel(); shortcuts.enteredBackground() }
            if next == .active {
                shortcuts.read()
                Task { await shortcuts.putBack(in: gate.store) }
                // #13125: a short trip keeps the workspace, whose own wait ran before it.
                if gate.store != nil { answer = Task { await shortcuts.awaitAnswer() } }
                Task { await gate.unlock() }
            }
        }
    }
}

/// One unlocked session. It holds the voice, because the sheets over the chat show that the microphone is on.
private struct PhoneWorkspace: View {
    let store: ChatStore
    let gate: PhoneGate
    let systemSize: DynamicTypeSize
    @Binding var offset: Int
    @State private var voiceChat = PhoneVoiceChat()
    @Environment(ShortcutRunner.self) private var shortcuts

    var body: some View {
        WorkspaceShell(store: store, picture: gate.picture, voiceChat: voiceChat, systemSize: systemSize, offset: $offset,
                       lock: { gate.lock() }) { assets, settings in
            PhoneChat(store: store, assets: assets, settings: settings, picture: gate.picture, voiceChat: voiceChat)
        }
        .modifier(ShortcutDelivery(runner: shortcuts, store: store))
        // #13125: the workspace now outlives a short trip to the background, the microphone does not.
        .onReceive(NotificationCenter.default.publisher(for: UIApplication.didEnterBackgroundNotification)) { _ in
            voiceChat.stopListening()
        }
    }
}

private struct OfflineConversations: View {
    let cache: ConversationCache
    let gate: PhoneGate
    @State private var threads: [ThreadItem] = []
    @State private var selected: ThreadKey?
    @State private var messages: [Message] = []
    @State private var loaded = false

    var body: some View {
        NavigationStack {
            VStack(spacing: 12) {
                HStack {
                    Text(gate.opening ? "Connecting to your Mac…" : "Mac disconnected")
                    Spacer()
                    if !gate.opening {
                        Button("Reconnect") { Task { await gate.connect() } }
                    }
                }.font(.callout)
                if let issue = gate.issue { Text(issue).font(.footnote) }
                if !threads.isEmpty {
                    Picker("Conversation", selection: $selected) {
                        ForEach(threads) { thread in Text(thread.name).tag(Optional(thread.key)) }
                    }
                    ScrollView {
                        LazyVStack(spacing: 20) {
                            ForEach(messages) { message in
                                PhoneMessage(message: message, streaming: false, canBranch: false, branch: {})
                            }
                        }
                    }
                } else if loaded {
                    ContentUnavailableView("No saved conversations", systemImage: "bubble.left.and.bubble.right",
                                           description: Text("Connect to your Mac to load your conversations."))
                }
                Spacer(minLength: 0)
            }
            .padding().frame(maxWidth: 960)
            .navigationTitle("Conversations")
            .toolbar { Button("Lock") { gate.lock() } }
        }
        .task {
            let index = await cache.read(ConversationCache.Index.self)
            guard !Task.isCancelled else { return }
            threads = index?.threads ?? []
            selected = index?.selection ?? threads.first?.key
            loaded = true
        }
        .task(id: selected) {
            messages = []
            guard let selected else { return }
            let rows = await cache.read([Message].self, thread: selected)
            if !Task.isCancelled { messages = rows ?? [] }
        }
    }
}
