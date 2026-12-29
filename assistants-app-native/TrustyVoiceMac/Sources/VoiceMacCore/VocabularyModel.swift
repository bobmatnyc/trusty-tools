import Foundation
import Observation

/// A line in the editor.
public struct SpokenLine: Equatable, Identifiable, Sendable {
    public let id = UUID()
    public var text: String
}

/// The word that the user writes now.
public struct WordDraft: Equatable, Sendable {
    public let id: UUID
    public let isNew: Bool
    public var spelling: String
    public var spoken: [SpokenLine]
}

/// Why: the user adds, changes and removes their words themselves; the app never adds one.
/// What: the list and one draft. The list changes only when the file is saved, so both are always the same. A list that
/// cannot be read is empty and locked, and its file stays as it is until the user asks for a new list.
/// Test: `VocabularyModelTests`
@MainActor @Observable public final class VocabularyModel {
    public private(set) var vocabulary = Vocabulary()
    /// The file is there and cannot be used.
    public private(set) var isDamaged = false
    /// What went wrong last, or where the damaged list is.
    public private(set) var message: String?
    public var draft: WordDraft? { didSet { if draft != oldValue { message = nil } } }
    @ObservationIgnored private let store: any VocabularyStore

    public init(_ store: any VocabularyStore) {
        self.store = store
        do { vocabulary = try store.load() } catch { isDamaged = true }
    }

    /// By name, as in a dictionary.
    public var words: [VocabularyWord] {
        vocabulary.words.sorted { $0.spelling.localizedStandardCompare($1.spelling) == .orderedAscending }
    }

    /// The user seldom opens the list, so the menu says it too when no word is replaced.
    public var menuTitle: String { isDamaged ? "Words… (list cannot be read)" : "Words…" }

    public static let damagedLine = "Your list of words cannot be read, so no word is replaced. The file is still there and was not changed."
    public static let notSavedLine = "This was not saved. Check the free space and try again."

    public func add() {
        guard !isDamaged else { return }
        draft = WordDraft(id: UUID(), isNew: true, spelling: "", spoken: [SpokenLine(text: "")])
    }

    public func change(_ id: UUID) {
        guard let word = vocabulary.words.first(where: { $0.id == id }) else { return }
        draft = WordDraft(id: id, isNew: false, spelling: word.spelling, spoken: word.spoken.map { SpokenLine(text: $0) })
    }

    public func addLine() { draft?.spoken.append(SpokenLine(text: "")) }
    public func removeLine(_ id: UUID) { draft?.spoken.removeAll { $0.id == id } }
    public func cancel() { draft = nil }

    /// The editor stays open when the word is refused or cannot be saved.
    public func save() {
        guard let draft, !isDamaged else { return }
        var new = vocabulary
        if let problem = new.put(VocabularyWord(id: draft.id, spelling: draft.spelling, spoken: draft.spoken.map(\.text))) {
            message = problem.line
        } else if keep(new) {
            self.draft = nil
        }
    }

    public func remove(_ id: UUID) {
        guard !isDamaged else { return }
        var new = vocabulary
        new.remove(id)
        if keep(new), draft?.id == id { draft = nil }
    }

    /// After the user's click only.
    public func startNewList() {
        guard isDamaged else { return }
        do {
            let name = try store.setAside()
            isDamaged = false
            message = "This is a new list. The old file is kept as \"\(name)\"."
        } catch {
            message = "The old file could not be kept under another name, so there is no new list yet."
        }
    }

    private func keep(_ new: Vocabulary) -> Bool {
        do {
            try store.save(new)
        } catch {
            message = Self.notSavedLine
            return false
        }
        vocabulary = new
        message = nil
        return true
    }
}
