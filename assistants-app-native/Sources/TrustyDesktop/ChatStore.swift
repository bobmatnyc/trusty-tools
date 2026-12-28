import SwiftUI
#if os(iOS)
import UserNotifications
import os

/// Why: #13694 needs a per-turn latency table without changing playback.
/// What: debug-level `voice-timing` log lines, `voice.<event> turn=<id> t_ms=<ms since launch>`.
/// Read with `log stream --level debug --predicate 'category == "voice-timing"'`.
/// Test: none; log-only, verified by build.
enum VoiceTiming {
    private static let log = Logger(subsystem: LocalIdentifiers.service("voice"), category: "voice-timing")
    private static let origin = ContinuousClock.now

    static func mark(_ event: String, turn: String?, at instant: ContinuousClock.Instant = .now) {
        let elapsed = origin.duration(to: instant).components
        let ms = elapsed.seconds * 1000 + elapsed.attoseconds / 1_000_000_000_000_000
        log.debug("voice.\(event, privacy: .public) turn=\(turn ?? "-", privacy: .public) t_ms=\(ms, privacy: .public)")
    }
}
#endif

enum ReplyPhase { case sending, waiting, receiving }

@MainActor @Observable
final class ChatStore {
    let api: ChatAPI
    let cache: ConversationCache?
    private var restored = false
    private var historyGeneration: [ThreadKey: Int] = [:]
    init(api: ChatAPI, cache: ConversationCache? = nil, draftBox: DraftBox? = nil) {
        self.draftBox = draftBox ?? DraftBox()
        self.api = api
        self.cache = cache
    }

    @ObservationIgnored private var unlockWarmup: Task<ChatAPI.Agents, Error>?

    func warmAfterUnlock() {
        guard unlockWarmup == nil else { return }
        unlockWarmup = Task { [api] in try await api.agents() }
        #if os(iOS)
        Task { [weak self] in
            guard let self else { return }
            let cached = await cache?.read(ConversationCache.Index.self)
            let agent = cached?.selection?.assistant ?? cached?.defaultAgent ?? "assistant"
            try? await api.warmRunner(agent)
        }
        #endif
    }

    private func startupAgents() async throws -> ChatAPI.Agents {
        guard let task = unlockWarmup else { return try await api.agents() }
        defer { unlockWarmup = nil }
        return try await task.value
    }

    private func saveDirectory() {
        guard let cache else { return }
        let index = ConversationCache.Index(threads: threads, assistants: assistants, defaultAgent: defaultAgent, selection: selection, projects: projects)
        let version = DispatchTime.now().uptimeNanoseconds
        Task { await cache.save(index, version: version) }
    }

    private func saveMessages(_ key: ThreadKey) {
        guard let cache, let rows = messages[key] else { return }
        let version = DispatchTime.now().uptimeNanoseconds
        Task { await cache.save(rows, thread: key, version: version) }
    }
    func rate(_ key: ThreadKey, turn: String, rating: ReplyRating?) async throws {
        try await api.rate(key, turn: turn, rating: rating)
        guard let i = messages[key]?.firstIndex(where: { $0.replyTurnID == turn }) else { return }
        historyGeneration[key, default: 0] += 1
        messages[key]?[i].feedback = rating
        saveMessages(key)
    }

    /// #14331: the replies whose question is being answered or dismissed.
    var settling: Set<String> = []
    /// The last turn whose stream the server opened.
    @ObservationIgnored private(set) var openedStream: [ThreadKey: String] = [:]

    func setRequest(_ request: OwnerRequest?, of turn: String, in key: ThreadKey) {
        guard let i = messages[key]?.firstIndex(where: { $0.replyTurnID == turn }) else { return }
        historyGeneration[key, default: 0] += 1 // A history read before this one is older.
        messages[key]?[i].request = request
        saveMessages(key)
    }

    /// The stored state of every question: a new one appears, and one answered elsewhere or opened again shows so.
    /// A `stale` read, one that began before a newer change here, only adds questions.
    private func applyRequests(_ turns: [SavedTurn], to key: ThreadKey, stale: Bool) {
        for turn in turns {
            guard let i = messages[key]?.firstIndex(where: { $0.replyTurnID == turn.turn_id }) else { continue }
            if !stale || messages[key]?[i].request == nil { messages[key]?[i].request = turn.request?.value }
        }
    }

    /// Whether the server answered.
    @discardableResult
    func syncRequests(_ key: ThreadKey) async -> Bool {
        let generation = historyGeneration[key]
        guard let history = try? await api.history(key) else { return false }
        applyRequests(history.turns, to: key, stale: historyGeneration[key] != generation)
        saveMessages(key)
        return true
    }

    var defaultAgent: String?
    var threads: [ThreadItem] = []
    var assistants: [String] = []
    private(set) var projects: [WorkspaceProject]?
    var ownedProjects: [ProjectConfiguration] = []
    func projectTitle(_ id: String) -> String {
        if id == "Unsorted" { return "Unfiled" }
        return ownedProjects.first { $0.id == id }?.title ?? id
    }

    private var chosenAssistant: String?
    private var lastSelection: [String: ThreadKey] = [:]
    var selection: ThreadKey? {
        didSet {
            if let selection {
                chosenAssistant = selection.assistant
                lastSelection[selection.assistant] = selection
            }
        }
    }
    var activeAssistant: String? {
        if let chosenAssistant, assistants.contains(chosenAssistant) { return chosenAssistant }
        if let defaultAgent, assistants.contains(defaultAgent) { return defaultAgent }
        return assistants.first
    }
    func chooseAssistant(_ id: String) {
        guard assistants.contains(id), !creating else { return }
        chosenAssistant = id
        let local = threads.filter { $0.assistant == id }
        selection = local.first { $0.key == lastSelection[id] }?.key ?? local.first?.key
        saveDirectory()
    }
    var messages: [ThreadKey: [Message]] = [:]
    private(set) var streamingReplyText: [ThreadKey: String] = [:]
    private(set) var completedSpeechTurn: [ThreadKey: String] = [:]
    private(set) var latestCompletedTurn: [ThreadKey: String] = [:]
    let draftBox: DraftBox
    /// #13703: a lock ends the session, and a request on it can only fail.
    @ObservationIgnored private(set) var closed = false
    /// #14391: what must be empty at the lock itself, before any view is told.
    @ObservationIgnored var atClose: (() -> Void)?
    func close() {
        closed = true
        atClose?()
    }
    var drafts: [ThreadKey: String] {
        get { draftBox.drafts }
        set { draftBox.drafts = newValue }
    }
    var attachments: [ThreadKey: [DraftAttachment]] {
        get { draftBox.attachments }
        set { draftBox.attachments = newValue }
    }

    func addAttachments(_ files: [DraftAttachment], to key: ThreadKey) {
        guard !files.isEmpty else { return }
        errors[key] = draftBox.add(files, to: key)
    }

    /// #13125: the turn that still runs at the Mac, by the last read or a lost stream; see `follow`.
    @ObservationIgnored var openTurns: [ThreadKey: String] = [:]
    var rereads = 0
    private var activeTurns: [ThreadKey: String] = [:]
    private(set) var stopping: Set<ThreadKey> = []
    var phase: [ThreadKey: ReplyPhase] = [:]
    private(set) var started: [ThreadKey: ContinuousClock.Instant] = [:]
    private(set) var turnActivity: [ThreadKey: TurnActivity] = [:]
    private(set) var activity: [ThreadKey: String] = [:]
    func currentTurn(in key: ThreadKey) -> String? { activeTurns[key] }

    func isStreaming(_ message: Message, in key: ThreadKey) -> Bool {
        activeTurns[key] == message.id
    }
    var busy: Set<ThreadKey> = []
    var errors: [ThreadKey: String] = [:]
    var directoryError: String?
    /// From the last profile the service returned; the Mac toolbar shows its initials (#14212).
    var userName: String?
    var creating = false
    var loaded = false

    private(set) var needsInput: Set<ThreadKey> = []

    func monitorRequests() async {
        while !Task.isCancelled {
            do { try await Task.sleep(for: .seconds(15)) } catch { return }
            do {
                let index = try await api.directory()
                try Task.checkCancellation()
                try await applyRequestBadges(index.threads)
            } catch { /* Keep the last confirmed count until the service is reachable. */ }
        }
    }

    func applyRequestBadges(_ summaries: [ThreadItem]) async throws {
        let pending = Set(summaries.filter { $0.needs_user_input == true }.map(\.key))
        let known = Set(threads.map(\.key))
        let incoming = summaries.filter { pending.contains($0.key) && !known.contains($0.key) }
        if !incoming.isEmpty { threads.insert(contentsOf: incoming, at: 0) }
        if needsInput != pending { needsInput = pending }
        #if os(macOS)
        NSApplication.shared.dockTile.badgeLabel = pending.isEmpty ? nil : String(pending.count)
        #else
        let center = UNUserNotificationCenter.current()
        var settings = await center.notificationSettings()
        if !pending.isEmpty && settings.authorizationStatus == .notDetermined {
            guard try await center.requestAuthorization(options: [.badge]) else { return }
            settings = await center.notificationSettings()
        }
        try Task.checkCancellation()
        if settings.badgeSetting == .enabled { try await center.setBadgeCount(pending.count) }
        #endif
    }

    func loadDirectory() async {
        if !restored {
            restored = true
            if let cache, let index = await cache.read(ConversationCache.Index.self), !Task.isCancelled, threads.isEmpty {
                threads = index.threads
                assistants = index.assistants
                projects = index.projects
                defaultAgent = index.defaultAgent
                selection = index.selection ?? threads.first?.key
                loaded = true
            }
        }
        do {
            async let agentList = startupAgents()
            async let directory = api.directory()
            let (agents, index) = try await (agentList, directory)
            try Task.checkCancellation()
            projects = index.projects
            defaultAgent = agents.default
            threads = index.threads
            assistants = index.assistants
            if !threads.contains(where: { $0.key == selection }) {
                selection = threads.first { $0.assistant == activeAssistant }?.key
            }
            saveDirectory()
            directoryError = nil
            loaded = true
            try? await applyRequestBadges(index.threads)
        } catch { if !Task.isCancelled { directoryError = error.localizedDescription } }
        loaded = true
    }

    func create(_ assistant: String, branch: (parent: String, turn: String)? = nil) async {
        guard !creating else { return }
        creating = true
        defer { creating = false }
        do {
            let item = try await api.create(assistant, branch: branch)
            // A newly created root has no earlier turns. The first send can race the history refresh.
            if branch == nil, item.parent == nil { messages[item.key] = [] }
            threads.insert(item, at: 0)
            selection = item.key
            saveDirectory()
            directoryError = nil
        } catch { directoryError = error.localizedDescription }
    }

    private(set) var editingThreads: Set<ThreadKey> = []

    func move(_ key: ThreadKey, to project: String) async throws {
        guard !busy.contains(key), editingThreads.insert(key).inserted else { throw ChatError("The thread is busy.") }
        defer { editingThreads.remove(key) }
        let saved = try await api.move(key, to: project)
        if let index = threads.firstIndex(where: { $0.key == key }) { threads[index] = saved }
        saveDirectory()
    }

    func delete(_ key: ThreadKey) async throws {
        guard !busy.contains(key), editingThreads.insert(key).inserted else { throw ChatError("The thread is busy.") }
        defer { editingThreads.remove(key) }
        try await api.delete(key)
        historyGeneration[key, default: 0] += 1
        threads.removeAll { $0.key == key }
        if selection == key { selection = threads.first { $0.assistant == key.assistant }?.key }
        draftBox.discard(key)
        errors[key] = nil
        messages[key] = []
        saveMessages(key)
        messages[key] = nil
        latestCompletedTurn[key] = nil
        completedSpeechTurn[key] = nil
        streamingReplyText[key] = nil
        needsInput.remove(key)
        saveDirectory()
    }

    func rename(_ key: ThreadKey, to name: String) async throws {
        let saved = try await api.rename(key, to: name)
        if let index = threads.firstIndex(where: { $0.key == key }) {
            threads[index].name = saved.name
            threads[index].name_source = saved.name_source
            saveDirectory()
        }
    }

    func load(_ key: ThreadKey) async {
        guard !busy.contains(key) else { return }
        let generation = historyGeneration[key, default: 0] + 1
        historyGeneration[key] = generation
        if selection == key { saveDirectory() }
        if messages[key] == nil, let cache, let rows = await cache.read([Message].self, thread: key),
           selection == key, historyGeneration[key] == generation, !Task.isCancelled {
            messages[key] = rows
        }
        do {
            let history = try await api.history(key)
            try Task.checkCancellation()
            guard historyGeneration[key] == generation, !busy.contains(key), selection == key else { return }
            let unopened = show(history, in: key)
            saveMessages(key)
            await takeBack(unopened, in: key)
        } catch {
            if historyGeneration[key] == generation && !Task.isCancelled { errors[key] = unopenedError(in: key) ?? error.localizedDescription }
        }
    }

    func stop(_ key: ThreadKey) async {
        guard let turn = activeTurns[key], stopping.insert(key).inserted else { return }
        #if os(iOS)
        replyStopAsked?(turn)
        #endif
        do {
            let receipt = try await api.stop(turn, in: key)
            guard receipt.turn_id == turn else { throw ChatError("Unexpected cancellation receipt.") }
            // The stream may already have ended. Its send task reconciles the saved transcript.
        } catch {
            guard activeTurns[key] == turn else { return }
            stopping.remove(key)
            errors[key] = "Couldn’t stop the reply. " + error.localizedDescription
        }
    }

    #if os(iOS)
    @ObservationIgnored private(set) var lastDeviceInferenceTurn: [ThreadKey: String] = [:]
    /// The turn and the text received, when a reply stream ends without a completed reply (#14217).
    @ObservationIgnored var replyCutShort: (@MainActor (String, String) -> Void)?
    /// The turn, at the moment the user presses Stop and before the server answers (#13703).
    @ObservationIgnored var replyStopAsked: (@MainActor (String) -> Void)?
    /// Ends live listening before a jump out of the app (#14218); see `PhoneVoiceChat.endListening`.
    @ObservationIgnored var endListening: (@MainActor () async -> Bool)?
    #endif

    /// Sends a turn by another route than `chat/turn`; the turn then streams as any other.
    typealias Posting = @MainActor () async throws -> ChatAPI.Receipt

    /// `posting` stays last: an unlabelled trailing closure of a caller is `onAccepted`.
    func send(_ key: ThreadKey, voiceText: String? = nil, onAccepted: ((String) -> Void)? = nil, posting: Posting? = nil) async {
        guard let turn = await submitAndStream(key, voiceText: voiceText, onAccepted: onAccepted, posting: posting), !Task.isCancelled else { return }
        let generation = historyGeneration[key]
        // The composer is already available while the server's final metadata loads.
        guard let history = try? await api.history(key),
              let saved = history.turns.last(where: { $0.turn_id == turn }),
              let i = messages[key]?.lastIndex(where: { $0.id == turn }) else { return }
        if let timestamp = saved.at, let user = messages[key]?.firstIndex(where: { $0.id == turn + ".user" }) {
            messages[key]?[user].submittedAt = Date(timeIntervalSince1970: timestamp)
        }
        if let ms = saved.worked_ms { messages[key]?[i].workedMS = ms }
        if let work = saved.work, !work.isEmpty { messages[key]?[i].steps = work }
        if let result = saved.result { messages[key]?[i].text = result }
        applyRequests(history.turns, to: key, stale: historyGeneration[key] != generation)
        if latestCompletedTurn[key] == turn, !busy.contains(key), messages[key]?.last?.id == turn {
            completedSpeechTurn[key] = turn
        }
        saveMessages(key)
    }

    private func submitAndStream(_ key: ThreadKey, voiceText: String?, onAccepted: ((String) -> Void)?,
                                 posting: Posting?) async -> String? {
        var completed: String?
        let original = voiceText ?? drafts[key, default: ""]
        let files = voiceText == nil ? attachments[key] ?? [] : []
        let text = original.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !closed, !text.isEmpty, !editingThreads.contains(key), messages[key] != nil, busy.insert(key).inserted else { return nil }
        if voiceText == nil { draftBox.sends(original, of: key) } // Before the request: its receipt can be lost.
        historyGeneration[key, default: 0] += 1
        streamingReplyText[key] = nil
        started[key] = .now
        activity[key] = "Sending"
        phase[key] = .sending
        defer { draftBox.sending[key] = nil; turnActivity[key] = nil; started[key] = nil; activity[key] = nil; busy.remove(key); phase[key] = nil; activeTurns[key] = nil; stopping.remove(key) }
        errors[key] = nil
        do {
            var uploaded: [UploadedAttachment] = []
            for file in files {
                if let previous = file.uploaded {
                    uploaded.append(previous)
                    continue
                }
                activity[key] = StepTable.row("upload").label // #14098: never the file name
                let item = try await api.upload(file, to: key)
                uploaded.append(item)
                if let i = attachments[key]?.firstIndex(where: { $0.id == file.id }) {
                    attachments[key]?[i].uploaded = item
                }
            }
            activity[key] = "Sending"
            let submittedAt = Date()
            let receipt: ChatAPI.Receipt
            do {
                if let posting { receipt = try await posting() }
                else { receipt = try await api.submit(text, to: key, attachments: uploaded.map(\.id)) }
            } catch {
                // A restarted TA may have lost its in-memory upload receipts.
                if error.localizedDescription.contains("unknown attachment") {
                    for i in attachments[key]?.indices ?? 0..<0 where files.contains(where: { $0.id == attachments[key]?[i].id }) {
                        attachments[key]?[i].uploaded = nil
                    }
                }
                throw error
            }
            guard receipt.thread.key == key else { throw ChatError("TA returned a different thread for this turn.") }
            var summary = receipt.thread
            if let current = threads.first(where: { $0.key == key }), current.name_source == "manual" {
                summary.name = current.name
                summary.name_source = current.name_source
            }
            threads.removeAll { $0.key == key }
            threads.insert(summary, at: 0)
            if voiceText == nil, drafts[key] == original { drafts[key] = "" }
            let sentIDs = Set(files.map(\.id))
            attachments[key]?.removeAll { sentIDs.contains($0.id) }
            if posting == nil { draftBox.imports(key).notice = nil }
            activity[key] = "Accepted"
            phase[key] = .waiting
            let turn = receipt.turn_id
            activeTurns[key] = turn
            #if os(iOS)
            lastDeviceInferenceTurn[key] = receipt.bedrock_request == nil ? nil : turn
            // #13694: submit is the send start; accepted is the receipt.
            if let start = started[key] { VoiceTiming.mark("submit", turn: turn, at: start) }
            VoiceTiming.mark("accepted", turn: turn)
            #endif
            onAccepted?(turn)
            messages[key, default: []].append(Message(id: turn + ".user", fromUser: true, text: text,
                                                      attachmentNames: uploaded.map(\.name), submittedAt: submittedAt))
            var timedFirstWord = false
            #if os(iOS)
            var timedSpeakable = false
            var replySoFar = ""
            #endif
            var observed = TurnActivity(status: "Waiting for a reply")
            turnActivity[key] = observed
            var pending = ""
            var flushTask: Task<Void, Never>?
            func flush() {
                guard !pending.isEmpty else { return }
                if let i = messages[key]?.indices.last, messages[key]?[i].id == turn {
                    messages[key]?[i].text += pending
                } else {
                    messages[key, default: []].append(Message(id: turn, fromUser: false, text: pending, replyTurnID: turn, steps: observed.steps))
                }
                pending = ""
            }
            defer {
                flushTask?.cancel(); flush()
                observed.end() // #14098: a lost stream leaves no step out of the summary
                if let i = messages[key]?.lastIndex(where: { $0.id == turn }) { messages[key]?[i].steps = observed.steps }
            }
            try await api.stream(receipt) { kind, event in
                let (count, shown) = (observed.steps.count, (observed.live, observed.answering))
                observed.receive(kind, event)
                if kind == "connected" { self.openedStream[key] = turn }
                if self.activity[key] != observed.status { self.activity[key] = observed.status }
                if shown != (observed.live, observed.answering) { self.turnActivity[key] = observed }
                if count != observed.steps.count, let i = messages[key]?.lastIndex(where: { $0.id == turn }) {
                    messages[key]?[i].steps = observed.steps
                }
                if kind == "progress", event.state == "reply_received" {
                    self.streamingReplyText[key] = turn
                    #if os(iOS)
                    VoiceTiming.mark("reply_received", turn: turn)
                    #endif
                }
                if kind == "chunk", let chunk = event.text, !chunk.isEmpty {
                    #if os(iOS)
                    if !timedFirstWord, chunk.contains(where: { $0.isLetter || $0.isNumber }), let start = self.started[key] {
                        timedFirstWord = true
                        let elapsed = start.duration(to: .now).components
                        let ms = elapsed.seconds * 1000 + elapsed.attoseconds / 1_000_000_000_000_000
                        let data = Data("\(ms)".utf8)
                        try? data.write(to: URL.cachesDirectory.appending(path: "first-reply-word-ms"), options: .atomic)
                        VoiceTiming.mark("first_word", turn: turn) // #13694: any alphanumeric chunk
                    }
                    // #13694: first stable speakable text, by the Mac ReplySpeech sentence rule.
                    if !timedSpeakable {
                        replySoFar += chunk
                        if replySoFar.range(of: #"[.!?。！？](?=\s)|\n"#, options: .regularExpression) != nil {
                            timedSpeakable = true
                            VoiceTiming.mark("first_speakable", turn: turn)
                        }
                    }
                    #endif
                    let first = self.phase[key] != .receiving
                    if first { self.phase[key] = .receiving }
                    pending += chunk
                    if first {
                        flush()
                    } else if flushTask == nil {
                        flushTask = Task { @MainActor in
                            try? await Task.sleep(for: .milliseconds(80))
                            guard !Task.isCancelled else { return }
                            flush()
                            flushTask = nil
                        }
                    }
                }
                if kind == "thread", let name = event.name, let i = threads.firstIndex(where: { $0.key == key }), threads[i].name_source != "manual" {
                    threads[i].name = name
                }
            }
            #if os(iOS)
            VoiceTiming.mark("stream_closed", turn: turn)
            #endif
            flush()
            if !stopping.contains(key), messages[key]?.last?.replyTurnID == turn {
                latestCompletedTurn[key] = turn
                completedSpeechTurn[key] = turn
                // Keep first audio independent of the metadata read. The saved turn
                // contains the server clock and the ordered activity for this reply.
                if let i = messages[key]?.lastIndex(where: { $0.id == turn }), let start = started[key] {
                    let elapsed = start.duration(to: .now).components
                    messages[key]?[i].workedMS = Int(elapsed.seconds) * 1000 + Int(elapsed.attoseconds / 1_000_000_000_000_000)
                }
                completed = turn
            }
        } catch {
            errors[key] = error.localizedDescription
            lost(error, in: key)
            if posting == nil { await notStarted(error, in: key) }
        }

        #if os(iOS)
        // #14217: a failed, cancelled or stopped turn never becomes `completedSpeechTurn`.
        if completed == nil, let turn = activeTurns[key] {
            replyCutShort?(turn, messages[key]?.last(where: { $0.id == turn })?.text ?? "")
        }
        #endif
        // #13703: a lock can end a stopped reply; its session takes no more requests.
        if !closed, stopping.contains(key), let turn = activeTurns[key] {
            do {
                let history = try await api.history(key)
                messages[key] = history.messages
                if history.turns.contains(where: { $0.turn_id == turn && $0.state == "interrupted" }) {
                    errors[key] = nil
                }
            } catch { errors[key] = "Couldn’t verify the final reply. " + error.localizedDescription }
        }
        saveDirectory()
        saveMessages(key)
        return completed
    }
}
