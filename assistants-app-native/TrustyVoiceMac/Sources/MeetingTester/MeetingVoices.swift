import FileTranscript
import Foundation
import NamedVoices
import Observation

/// The numbers of a voice. The app uses the model that came with it; tests use made-up lists.
public protocol VoiceEmbedder: Sendable {
    /// What makes the numbers. Nil when it is not known; then nothing is compared and nothing is deleted.
    var mark: String? { get }
    func vectors(in file: URL, pieces: [ClosedRange<Double>]) async throws -> [[Float]]
}

extension FluidVoiceVectors: VoiceEmbedder {}

/// Why: the app only suggests a name. Nothing is stored before the user confirms that the person agreed. Numbers are
/// stored only after that click. With a stored voice, each ready text of a meeting is compared by itself.
/// What: for the text of the meeting part: remember a named speaker, compare a ready text with the stored voices, accept or refuse a
/// suggestion, and delete. Suggestions, refusals and vectors of a meeting are in memory only and belong to one text.
/// Test: `MeetingVoicesTests`
@MainActor @Observable public final class MeetingVoices {
    public static let unreadable = "The remembered voices cannot be opened."
    public static let notSaved = "The voice was not saved, because this Mac could not keep it safely."
    public static let notCompared = "The voices could not be compared."
    public static let notDeleted = "It could not be deleted."
    public static let notMade = "The voice was not saved, because its numbers could not be made."
    public static let noModel = "Voices cannot be compared, because the speaker model of this app cannot be checked."

    /// What stands above the text of a meeting.
    public struct TextLines: Equatable, Sendable {
        /// "Remembered Voices…": only with a stored voice.
        public let offersList: Bool
        /// Also without a stored voice: a failed first "Remember" must be said.
        public let message: String?
    }

    /// The question before a voice is stored.
    public struct Question: Equatable, Sendable {
        public let speaker: Int
        public let name: String
        /// A voice is stored under this name already.
        public let replaces: Bool
        let textNumber: Int
    }

    public private(set) var hasVoices: Bool
    public private(set) var isBusy = false
    /// A failure of "Remember". It stays, also when another text is open by then, until something newer is said, or the
    /// next "Remember" or delete.
    private var failure: String?
    /// The text that was compared. Each text is compared once, so that a "No" stays.
    private var comparedIn: Int?
    /// The stored voices could not be opened. No text is compared until an opening by the user works, or a restart.
    private var openFailed = false
    /// The last other message, with the text in which it was said.
    private var said: (line: String, textNumber: Int)?
    public var question: Question?
    /// The stored people, while the list is shown.
    public private(set) var list: [StoredVoice]?

    private var suggested: [Int: String] = [:]
    private var remembered: [Int: (name: String, date: Date)] = [:]
    /// The text that `suggested` and `remembered` belong to.
    private var suggestedIn = 0
    @ObservationIgnored private var deletions = 0
    @ObservationIgnored private let text: FileTranscriptModel
    @ObservationIgnored private let store: VoiceStore
    @ObservationIgnored private let embedder: any VoiceEmbedder
    @ObservationIgnored private let now: () -> Date

    init(text: FileTranscriptModel, store: VoiceStore, embedder: any VoiceEmbedder,
         now: @escaping () -> Date = Date.init) {
        self.text = text
        self.store = store
        self.embedder = embedder
        self.now = now
        // What a crash left goes now.
        store.tidy()
        hasVoices = store.hasVoices
    }

    /// Without a failure of "Remember", nil once another text is open.
    public var message: String? {
        if let failure { return failure }
        guard let said, said.textNumber == text.textNumber else { return nil }
        return said.line
    }

    public var textLines: TextLines { TextLines(offersList: hasVoices, message: message) }

    private func say(_ line: String?) {
        said = line.map { (line: $0, textNumber: text.textNumber) }
        // The newest message is the one shown.
        if line != nil { failure = nil }
    }

    public convenience init(text: FileTranscriptModel) {
        self.init(text: text, store: .live, embedder: FluidVoiceVectors())
    }

    private var transcript: FileTranscript? { if case .done(let transcript) = text.state { transcript } else { nil } }

    /// The name to ask about. A speaker with a name has no question.
    public func suggestion(for speaker: Int) -> String? {
        guard suggestedIn == text.textNumber, name(of: speaker) == nil else { return nil }
        return suggested[speaker]
    }

    /// When the voice of this speaker, under the name that it has now, was confirmed.
    public func rememberedDate(of speaker: Int) -> Date? {
        guard suggestedIn == text.textNumber, let found = remembered[speaker], found.name == name(of: speaker) else { return nil }
        return found.date
    }

    public func canRemember(_ speaker: Int) -> Bool {
        text.voiceTrack != nil && VoiceRules.hasEnoughSpeech(transcript?.speech[speaker] ?? [])
    }

    private func name(of speaker: Int) -> String? { transcript?.turns.first { $0.speaker == speaker }?.name }

    // MARK: Remember

    /// A tick in the box. It stores nothing; it asks.
    public func askToRemember(_ speaker: Int) {
        guard let name = name(of: speaker), canRemember(speaker), !isBusy else { return }
        failure = nil
        // This text is not compared any more: no comparing may start while the user answers, and after the first
        // stored voice nothing could be suggested here.
        comparedIn = text.textNumber
        guard let people = open() else { return }
        question = Question(speaker: speaker, name: name, replaces: people.contains { Self.same($0.name, name) },
                            textNumber: text.textNumber)
    }

    /// The user confirms that the person agreed. This is the only way to a stored voice.
    public func remember(_ asked: Question) async {
        question = nil
        guard !isBusy, asked.textNumber == text.textNumber, name(of: asked.speaker) == asked.name,
              canRemember(asked.speaker), let file = text.voiceTrack else { return }
        guard let mark = embedder.mark else { return failure = Self.noModel }
        let pieces = VoiceRules.pieces(of: transcript?.speech[asked.speaker] ?? [])
        let before = deletions
        isBusy = true
        defer { isBusy = false }
        // An error of the model says nothing about the store.
        let parts: [[Float]]
        do { parts = try await embedder.vectors(in: file, pieces: pieces) } catch { return failure = Self.notMade }
        guard parts.count == pieces.count, let numbers = VoiceRules.mean(parts, of: pieces) else { return failure = Self.notMade }
        do {
            // A delete while the numbers were made counts more.
            guard before == deletions else { return }
            var people = try store.read()
            let date = now()
            let earlier = people.first { Self.same($0.name, asked.name) }?.dates ?? []
            people.removeAll { Self.same($0.name, asked.name) }
            people.append(StoredVoice(name: asked.name, numbers: numbers, mark: mark, dates: earlier + [date]))
            try store.write(people)
            hasVoices = store.hasVoices
            belong(to: text.textNumber)
            if asked.textNumber == text.textNumber { remembered[asked.speaker] = (asked.name, date) }
        } catch {
            failure = Self.notSaved
        }
    }

    // MARK: Compare

    /// The text that waits to be compared: it is ready, a voice is stored and nothing else runs. The view starts
    /// `compareIfDue` when this gets a value.
    public var dueText: Int? {
        guard hasVoices, !openFailed, !isBusy, transcript != nil, text.voiceTrack != nil, comparedIn != text.textNumber else { return nil }
        return text.textNumber
    }

    /// Compares the voices of a ready text with the stored ones, and names nothing. Without a stored voice it makes
    /// no numbers and asks the Keychain nothing.
    public func compareIfDue() async {
        guard let due = dueText, let file = text.voiceTrack, let shown = transcript else { return }
        comparedIn = due
        guard let mark = embedder.mark else { return say(Self.noModel) }
        guard let people = open() else { return }
        let usable = people.filter { $0.mark == mark && $0.numbers != nil }
        belong(to: text.textNumber)
        suggested = [:]
        guard !usable.isEmpty else { return }
        let speakers = shown.speech.filter { VoiceRules.hasEnoughSpeech($0.value) }.keys.sorted()
        let pieces = speakers.map { VoiceRules.pieces(of: shown.speech[$0] ?? []) }
        let asked = text.textNumber, before = deletions
        isBusy = true
        defer { isBusy = false }
        do {
            let all = pieces.flatMap { $0 }
            var parts: [[Float]] = []
            if !all.isEmpty { parts = try await embedder.vectors(in: file, pieces: all) }
            guard asked == text.textNumber, before == deletions else { return }
            guard parts.count == all.count else {
                say(Self.notCompared)
                return
            }
            var rest = parts[...], scores: [Int: [String: Float]] = [:]
            for (speaker, own) in zip(speakers, pieces) {
                let mine = Array(rest.prefix(own.count))
                rest = rest.dropFirst(own.count)
                guard let numbers = VoiceRules.mean(mine, of: own) else { continue }
                for person in usable {
                    if let stored = person.numbers, let score = VoiceRules.similarity(stored, numbers) {
                        scores[speaker, default: [:]][person.name] = score
                    }
                }
            }
            let taken = Set((transcript?.turns ?? []).compactMap { $0.name?.lowercased() })
            suggested = VoiceRules.suggestions(for: scores, taken: taken)
        } catch {
            // An error of an earlier text is not said in this one.
            guard asked == text.textNumber, before == deletions else { return }
            say(Self.notCompared)
        }
    }

    /// "Yes": names this text only, and stores nothing.
    public func accept(_ speaker: Int) {
        guard let name = suggestion(for: speaker) else { return }
        suggested[speaker] = nil
        text.setName(speaker, name)
        if let date = open()?.first(where: { $0.name == name })?.dates.last { remembered[speaker] = (name, date) }
    }

    /// "No": the question goes, and nothing is saved about it.
    public func refuse(_ speaker: Int) { suggested[speaker] = nil }

    // MARK: List and delete

    public func showList() { list = open() ?? [] }
    public func hideList() { list = nil }

    public func delete(_ name: String) {
        do {
            try store.write(try store.read().filter { $0.name != name })
        } catch {
            say(Self.notDeleted)
            return
        }
        forget([name])
        list = list.map { $0.filter { $0.name != name } }
    }

    /// Works also when the voices cannot be opened.
    public func deleteAll() {
        var names: [String] = ((try? store.read()) ?? []).map(\.name)
        names += remembered.values.map { $0.name }
        names += suggested.values
        do { try store.deleteAll() } catch {
            say(Self.notDeleted)
            return
        }
        forget(names)
        list = list.map { _ in [] }
    }

    private func forget(_ names: [String]) {
        deletions += 1
        hasVoices = store.hasVoices
        question = nil
        failure = nil
        say(nil)
        for name in names {
            suggested = suggested.filter { !Self.same($0.value, name) }
            remembered = remembered.filter { !Self.same($0.value.name, name) }
            text.removeName(name)
        }
    }

    /// The stored people. Numbers of another model are deleted now; names and dates stay. Nil, with a message, when the
    /// file or its key cannot be read; then nothing is changed.
    private func open() -> [StoredVoice]? {
        do {
            var people = try store.read()
            if let mark = embedder.mark, people.contains(where: { $0.mark != mark && $0.numbers != nil }) {
                for index in people.indices where people[index].mark != mark { people[index].numbers = nil }
                try store.write(people)
            }
            say(nil)
            openFailed = false
            return people
        } catch {
            openFailed = true
            say(Self.unreadable)
            return nil
        }
    }

    private func belong(to number: Int) {
        guard suggestedIn != number else { return }
        suggestedIn = number
        suggested = [:]
        remembered = [:]
    }

    private static func same(_ one: String, _ two: String) -> Bool { one.lowercased() == two.lowercased() }
}
