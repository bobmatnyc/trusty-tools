import Foundation

/// What a list says after its items. A problem is never an empty list, and neither is a page without items before the last one.
enum OKGListState: Equatable { case waiting, problem(OKGProblem), loading, empty, more, complete }

/// The pages of one read. Only the newest question counts: an answer to an older one is dropped.
/// Test: `PhoneOKGTests`.
@MainActor @Observable final class OKGList<Item: Decodable & Sendable> {
    typealias Read = @MainActor (_ cursor: String?) async throws -> OKGPage<Item>

    private(set) var items: [Item] = []
    private(set) var total = 0
    private(set) var skipped = 0
    private(set) var loading = false
    private(set) var problem: OKGProblem?
    /// The entries changed between two pages, so the list begins anew.
    private(set) var restarted = false
    private var next: String?
    private var read: Read?
    @ObservationIgnored private var task: Task<Void, Never>?
    @ObservationIgnored private var turn = 0

    var asked: Bool { read != nil }
    var hasMore: Bool { next != nil }

    var state: OKGListState {
        if let problem { .problem(problem) }
        else if loading { .loading }
        else if !asked { .waiting }
        else if hasMore { .more }
        else { items.isEmpty ? .empty : .complete }
    }

    /// A new question. The older items stay until its answer, so that typing does not flicker.
    func ask(after pause: Duration = .zero, _ read: @escaping Read) {
        self.read = read
        restarted = false
        load(nil, after: pause)
    }

    /// Goes on after a page that came with another answer.
    func goOn(from items: [Item], total: Int, next: String?, _ read: @escaping Read) {
        clear()
        (self.items, self.total, self.next, self.read) = (items, total, next, read)
    }

    func more() { if let next, !loading { load(next) } }

    /// From the page that failed.
    func again() { load(items.isEmpty ? nil : next) }

    func clear() {
        turn += 1
        task?.cancel()
        (task, read, next, problem) = (nil, nil, nil, nil)
        (items, total, skipped, loading, restarted) = ([], 0, 0, false, false)
    }

    private func load(_ cursor: String?, after pause: Duration = .zero) {
        guard let read else { return }
        turn += 1
        let mine = turn
        task?.cancel()
        loading = true
        problem = nil
        task = Task {
            do {
                if pause > .zero { try await Task.sleep(for: pause) }
                let page = try await read(cursor)
                guard mine == turn else { return }
                items = cursor == nil ? page.items : items + page.items
                (total, next, skipped, loading) = (page.total, page.next_cursor, page.skipped.total, false)
            } catch {
                guard mine == turn, !(error is CancellationError) else { return }
                let problem = OKGProblem(error)
                if problem == .changed, cursor != nil {
                    (items, next, restarted) = ([], nil, true)
                    return load(nil)
                }
                if cursor == nil { (items, total, next) = ([], 0, nil) }
                (self.problem, loading) = (problem, false)
            }
        }
    }
}

/// One entity page: the entry, its text in pieces and its relations.
@MainActor @Observable final class OKGEntryState {
    typealias Show = @MainActor (_ cursor: String?) async throws -> OKGShown
    let id: String
    let title: String
    private(set) var shown: OKGShown?
    private(set) var text = ""
    private(set) var loading = false
    private(set) var problem: OKGProblem?
    let links = OKGList<OKGLink>()
    private var next: String?
    private var end = 0
    @ObservationIgnored private let show: Show
    @ObservationIgnored private let relations: OKGList<OKGLink>.Read
    @ObservationIgnored private var task: Task<Void, Never>?
    @ObservationIgnored private var turn = 0

    var hasMoreText: Bool { next != nil }

    init(_ entry: OKGEntry, show: @escaping Show, relations: @escaping OKGList<OKGLink>.Read) {
        (id, title, self.show, self.relations) = (entry.id, entry.title, show, relations)
    }

    func load() { read(nil) }
    func moreText() { if let next, !loading { read(next) } }
    func again() { read(shown == nil ? nil : next) }

    func clear() {
        turn += 1
        task?.cancel()
        links.clear()
        (task, shown, next, problem) = (nil, nil, nil, nil)
        (text, end, loading) = ("", 0, false)
    }

    private func read(_ cursor: String?) {
        turn += 1
        let mine = turn
        task?.cancel()
        loading = true
        problem = nil
        task = Task {
            do {
                let answer = try await show(cursor)
                guard mine == turn else { return }
                if cursor == nil {
                    (shown, text) = (answer, answer.body.text)
                    links.goOn(from: answer.links.items, total: answer.links.total, next: answer.links.next_cursor, relations)
                } else if answer.body.from == end {
                    text += answer.body.text
                } else { throw OKGProblem.changed }
                (end, next, loading) = (answer.body.end, answer.next_cursor, false)
            } catch {
                guard mine == turn, !(error is CancellationError) else { return }
                let problem = OKGProblem(error)
                if problem == .changed, cursor != nil { return read(nil) }
                (self.problem, loading) = (problem, false)
            }
        }
    }
}

/// One list of entries: a type, or all of them.
@MainActor final class OKGTypeState {
    let type: String?
    let list = OKGList<OKGEntry>()
    init(_ type: String?) { self.type = type }
}

/// One step of the way through the knowledge. Its page lives as long as the step, so the way back finds it as it was.
enum OKGStep: Hashable {
    case type(OKGTypeState), entry(OKGEntryState)

    private var object: ObjectIdentifier {
        switch self {
        case .type(let state): ObjectIdentifier(state)
        case .entry(let state): ObjectIdentifier(state)
        }
    }
    static func == (a: Self, b: Self) -> Bool { a.object == b.object }
    func hash(into hasher: inout Hasher) { hasher.combine(object) }

    var isEntry: Bool { if case .entry = self { true } else { false } }

    @MainActor func clear() {
        switch self {
        case .type(let state): state.list.clear()
        case .entry(let state): state.clear()
        }
    }
}

/// Which assistants the Mac allows this device, or why that is not known (#14438).
/// Test: `PhoneOKGTests`.
@MainActor @Observable final class OKGAllowed {
    enum Notice: Equatable { case checking, chooseAnother, problem(OKGProblem) }

    /// `nil` until the Mac told.
    private(set) var state: Result<[String], OKGProblem>?
    var names: [String] { (try? state?.get()) ?? [] }

    func check(_ api: ChatAPI, _ assistants: [String]) async {
        state = nil
        do { state = .success(try await api.allowedOKG(assistants)) }
        catch { if !Task.isCancelled { state = .failure(OKGProblem(error)) } }
    }

    /// What the page says beside the reads of `assistant`; one that is off says so by its own reads.
    func notice(_ assistant: String, of assistants: [String]) -> Notice? {
        let offered = ChatAPI.offersOKG(assistant)
        switch state {
        case nil: return offered ? nil : .checking
        case .failure(let problem): return .problem(problem)
        case .success(let names):
            guard !offered else { return nil }
            return names.isEmpty && assistants.contains(where: ChatAPI.offersOKG) ? .problem(.off) : .chooseAnother
        }
    }
}

/// Whether the Mac closed the knowledge or the session, as the newest answer says (#14439).
///
/// Why: entries and lists that were read before stay in memory for the way back; no page must show them after such a refusal.
/// What: a later answer takes the refusal back; an answer to a read that began before the last one heard counts for nothing.
/// Test: `PhoneOKGGraphTests.testALateAnswerDoesNotTakeARefusalBack`.
@MainActor @Observable final class OKGRefusal {
    private(set) var problem: OKGProblem?
    @ObservationIgnored private var begun = 0
    @ObservationIgnored private var heard = 0

    func noting<Answer: Sendable>(_ read: @MainActor () async throws -> Answer) async throws -> Answer {
        begun += 1
        let mine = begun
        do {
            let answer = try await read()
            hear(nil, mine)
            return answer
        } catch {
            if let problem = error as? OKGProblem, problem == .off || problem == .session { hear(problem, mine) }
            throw error
        }
    }

    /// Nothing that is still on its way counts.
    func clear() { (problem, heard) = (nil, begun) }

    private func hear(_ problem: OKGProblem?, _ number: Int) {
        guard number > heard else { return }
        (self.problem, heard) = (problem, number)
    }
}

/// The knowledge of one assistant as far as it was opened (#14391).
///
/// Why: it can hold text from the owner's messages, so it is only in memory and ends with the page, the session and the assistant.
/// What: a list side (types, one type, a search) and the entries opened after it. `clear` ends every read and forgets all.
/// The lock itself ends the browser through `ChatStore.close`; after that it reads nothing and the Explorer draws nothing.
/// Test: `PhoneOKGTests`, `PhoneOKGLockTests`.
@MainActor @Observable final class OKGBrowser {
    let assistant: String
    let types = OKGList<OKGTypeCount>()
    let suggestions = OKGList<OKGEntry>()
    let results = OKGList<OKGHit>()
    private(set) var ended = false
    /// #14439: the entry pages show the graph instead of the list.
    var graph = false
    let refusal = OKGRefusal()
    @ObservationIgnored let api: ChatAPI
    @ObservationIgnored private let session: ChatStore?

    var query = "" { didSet { if query != oldValue { typed() } } }

    /// The whole way: at most one type, then entries.
    var steps: [OKGStep] = [] {
        didSet { for step in oldValue where !steps.contains(step) { step.clear() } }
    }
    /// The way as two columns show it: the type at the left, the entries at the right with the first as their root.
    var listSteps: [OKGStep] {
        get { steps.filter { !$0.isEntry } }
        set { steps = newValue + steps.filter(\.isEntry) }
    }
    var firstEntry: OKGStep? { steps.first(where: \.isEntry) }
    var laterEntries: [OKGStep] {
        get { Array(steps.filter(\.isEntry).dropFirst()) }
        set { steps = listSteps + (firstEntry.map { [$0] } ?? []) + newValue }
    }

    /// `session` ends this browser when it closes.
    init(api: ChatAPI, assistant: String, session: ChatStore?) {
        (self.api, self.assistant, self.session) = (api, assistant, session)
        session?.atClose = { [weak self] in self?.end() }
        ended = session?.closed ?? false
    }

    private func end() {
        ended = true
        clear()
    }

    enum Instead: Equatable { case loading, refused(OKGProblem) }

    /// #14439: what stands in the place of a list after a refusal; `nil` means its own rows. The rows may hold names that were
    /// read before, and the refusal can come from any other read.
    /// Test: `PhoneOKGGraphTests.testARefusedReadLeavesNoNameInTheLists`.
    func instead<Item>(of list: OKGList<Item>) -> Instead? {
        guard let problem = refusal.problem else { return nil }
        return list.loading ? .loading : .refused(problem)
    }

    func start() {
        guard !types.asked, ChatAPI.offersOKG(assistant) else { return }
        ask(types, .types, .init(limit: 200)) // The most: People must be on the first page.
    }

    func open(type: String?) {
        let state = OKGTypeState(type)
        ask(state.list, .list, .init(type: type))
        steps = [.type(state)]
    }

    /// From a list: the way begins anew there.
    func open(_ entry: OKGEntry) { steps = listSteps + [step(entry)] }

    /// From an entity page: one step deeper.
    func follow(_ entry: OKGEntry) { steps.append(step(entry)) }

    /// What the gateway takes: at most 256 characters with a letter or digit.
    var words: String? {
        let text = query.trimmingCharacters(in: .whitespacesAndNewlines).unicodeScalars.prefix(256)
        return text.contains { CharacterSet.alphanumerics.contains($0) } ? String(String.UnicodeScalarView(text)) : nil
    }

    func search() {
        guard let words else { return }
        suggestions.clear()
        ask(results, .search, .init(query: words))
    }

    /// Nothing of the assistant before stays.
    func change(to assistant: String) -> OKGBrowser {
        clear()
        let other = OKGBrowser(api: api, assistant: assistant, session: session)
        other.start()
        return other
    }

    func clear() {
        steps = []
        refusal.clear()
        query = ""
        types.clear()
        suggestions.clear()
        results.clear()
    }

    private func typed() {
        results.clear()
        if let words { ask(suggestions, .suggest, .init(query: words), after: .milliseconds(250)) } else { suggestions.clear() }
    }

    private func step(_ entry: OKGEntry) -> OKGStep {
        let (api, assistant, refusal, id) = (api, assistant, refusal, entry.id)
        let state = OKGEntryState(entry) { cursor in
            try await refusal.noting { try await api.okgWithRetry(.show, assistant, .init(id: id, cursor: cursor)) }
        } relations: { cursor in
            try await refusal.noting { try await api.okgWithRetry(.neighbours, assistant, .init(id: id, cursor: cursor)) }
        }
        if !ended { state.load() }
        return .entry(state)
    }

    private func ask<Item>(_ list: OKGList<Item>, _ read: OKGRead, _ fields: OKGFields = .init(), after pause: Duration = .zero) {
        guard !ended else { return }
        let (api, assistant, refusal) = (api, assistant, refusal)
        list.ask(after: pause) { cursor in
            var fields = fields
            fields.cursor = cursor
            let asked = fields
            return try await refusal.noting { try await api.okgWithRetry(read, assistant, asked) }
        }
    }

    /// People first, then the types as the Mac sorts them.
    static func ordered(_ types: [OKGTypeCount]) -> [OKGTypeCount] {
        types.filter { OKGWords.isPeople($0.type) } + types.filter { !OKGWords.isPeople($0.type) }
    }
}
