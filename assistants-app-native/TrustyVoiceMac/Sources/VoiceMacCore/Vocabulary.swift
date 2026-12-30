import Foundation

/// A word as the user wants it written, and what the recognition writes instead: "sounds like".
public struct VocabularyWord: Codable, Equatable, Identifiable, Sendable {
    public let id: UUID
    public var spelling: String
    public var spoken: [String]

    public init(id: UUID, spelling: String, spoken: [String]) {
        self.id = id
        self.spelling = spelling
        self.spoken = spoken
    }
}

/// Why an entry was refused.
public enum VocabularyProblem: Error, Equatable, Sendable {
    case emptyWord, emptyForm, tooLong
    case noLetter(String), isTheWord(String), twice(String), wordExists(String)
    case usedBy(String, form: String)

    public var line: String {
        switch self {
        case .emptyWord: "Write the word as you want to see it."
        case .emptyForm: "One \"sounds like\" line is empty. Write something there, or remove the line."
        case .tooLong: "That is too long. A word can have up to \(Vocabulary.maximumCharacters) characters."
        case .noLetter(let form): "\"\(form)\" has no letter and no number, so it cannot be spoken."
        case .isTheWord(let form): "\"\(form)\" is the word itself. Write what you see in the text instead of it."
        case .twice(let form): "\"\(form)\" is there twice. Capital letters make no difference."
        case .wordExists(let word): "\"\(word)\" is in your list already. Change it there."
        case .usedBy(let word, let form): "\"\(form)\" already stands for \"\(word)\". It can stand for one word only."
        }
    }
}

/// Why: the recognition does not know the user's names and special words.
/// What: puts their spelling in place of a spoken form that they entered themselves, and of nothing else: whole words, any case, in
/// one pass, the longest form first. A hyphen, an apostrophe or a dot inside a word belongs to the word, so "cat" leaves
/// "cat-like" and "cat.com" alone; only "cat's" counts as "cat". Apostrophes and hyphens of all shapes are equal.
/// Test: `VocabularyTests`
public struct Vocabulary: Equatable, Sendable {
    public static let maximumCharacters = 100

    private struct Form: Equatable, Sendable {
        let key: [String]
        let word: Int
        /// The right spelling: a place where nothing is to be done.
        let isSpelling: Bool
    }
    private struct Match {
        let range: Range<Int>
        let form: Form
    }

    public private(set) var words: [VocabularyWord] = []
    /// By the first character.
    private var forms: [String: [Form]] = [:]

    public init() {}

    /// Throws the first `VocabularyProblem`.
    init(checking words: [VocabularyWord]) throws {
        for word in words {
            guard !self.words.contains(where: { $0.id == word.id }) else { throw VocabularyProblem.wordExists(word.spelling) }
            if let problem = put(word) { throw problem }
        }
    }

    /// Adds the word, or changes the one with the same `id`. With a problem nothing changes.
    mutating func put(_ new: VocabularyWord) -> VocabularyProblem? {
        let word = VocabularyWord(id: new.id, spelling: singleLine(new.spelling), spoken: new.spoken.map(singleLine))
        if let problem = problem(of: word) { return problem }
        if let index = words.firstIndex(where: { $0.id == word.id }) { words[index] = word } else { words.append(word) }
        prepare()
        return nil
    }

    mutating func remove(_ id: UUID) {
        words.removeAll { $0.id == id }
        prepare()
    }

    private func problem(of word: VocabularyWord) -> VocabularyProblem? {
        if word.spelling.isEmpty { return .emptyWord }
        if ([word.spelling] + word.spoken).contains(where: { $0.count > Self.maximumCharacters }) { return .tooLong }
        let others = words.filter { $0.id != word.id }
        if others.contains(where: { $0.spelling == word.spelling }) { return .wordExists(word.spelling) }
        var keys: Set<[String]> = []
        for form in word.spoken {
            if form.isEmpty { return .emptyForm }
            if !form.contains(where: { $0.isLetter || $0.isNumber }) { return .noLetter(form) }
            // Another case of it is useful: "kubernetes" for "Kubernetes".
            if form == word.spelling { return .isTheWord(form) }
            let key = Self.folded(Array(form))
            if !keys.insert(key).inserted { return .twice(form) }
            if let other = others.first(where: { $0.spoken.contains { Self.folded(Array($0)) == key } }) {
                return .usedBy(other.spelling, form: form)
            }
        }
        return nil
    }

    private mutating func prepare() {
        var all: [Form] = []
        for (index, word) in words.enumerated() where !word.spoken.isEmpty {
            all += word.spoken.map { Form(key: Self.folded(Array($0)), word: index, isSpelling: false) }
            all.append(Form(key: Self.folded(Array(word.spelling)), word: index, isSpelling: true))
        }
        forms = Dictionary(grouping: all) { $0.key[0] }
    }

    // MARK: Replacement

    public func applied(to text: String) -> String {
        guard !forms.isEmpty else { return text }
        let characters = Array(text)
        let chosen = choose(from: matches(in: characters), length: characters.count)
        guard !chosen.isEmpty else { return text }
        let places = Array(text.indices) + [text.endIndex]
        var result = "", end = 0
        for match in chosen {
            result += text[places[end]..<places[match.range.lowerBound]]
            result += words[match.form.word].spelling
            end = match.range.upperBound
        }
        return result + text[places[end]...]
    }

    private func matches(in characters: [Character]) -> [Match] {
        let text = Self.folded(characters)
        var found: [Match] = []
        // For each word: where its right spelling starts, and where it ends.
        var right: [Int: [Int: Int]] = [:]
        for start in text.indices {
            guard let candidates = forms[text[start]], !Self.isInsideWord(start, characters) else { continue }
            for form in candidates {
                guard let end = Self.end(of: form.key, at: start, in: text), !Self.isInsideWord(end, characters) else { continue }
                if form.isSpelling {
                    for place in start..<end { right[form.word, default: [:]][place] = end }
                } else {
                    found.append(Match(range: start..<end, form: form))
                }
            }
        }
        // A form inside its own word that is there already; the whole of it can still have another case.
        return found.filter { match in
            guard let ends = right[match.form.word], let end = ends[match.range.lowerBound], end >= match.range.upperBound else { return true }
            let isWhole = end == match.range.upperBound && ends[match.range.lowerBound - 1] != end
            return isWhole
        }
    }

    /// The longest first, then the first in the text. None touches a place that is taken.
    private func choose(from matches: [Match], length: Int) -> [Match] {
        var isTaken = [Bool](repeating: false, count: length)
        var chosen: [Match] = []
        let sorted = matches.sorted {
            ($1.form.key.count, $0.range.lowerBound) < ($0.form.key.count, $1.range.lowerBound)
        }
        for match in sorted where !isTaken[match.range].contains(true) {
            for place in match.range { isTaken[place] = true }
            chosen.append(match)
        }
        return chosen.sorted { $0.range.lowerBound < $1.range.lowerBound }
    }

    /// A space in the form stands for any spaces and line breaks in the text.
    private static func end(of key: [String], at start: Int, in text: [String]) -> Int? {
        var place = start
        for character in key {
            guard place < text.count, text[place] == character else { return nil }
            place += 1
            if character == " " { while place < text.count, text[place] == " " { place += 1 } }
        }
        return place
    }

    /// Each character as it is compared. `Character` itself takes both ways to write "ü" as equal, and so does `String`.
    private static func folded(_ characters: [Character]) -> [String] {
        characters.map { character in
            if character.isWhitespace { return " " }
            switch character {
            case "'", "\u{2018}", "\u{2019}", "\u{02BC}": return "'"
            case "-", "\u{2010}", "\u{2011}": return "-"
            default: return character.lowercased()
            }
        }
    }

    private static func isPart(_ character: Character) -> Bool { character.isLetter || character.isNumber || character == "_" }

    /// True when the place before `index` is in the middle of a word, so that no form can start or end there.
    private static func isInsideWord(_ index: Int, _ text: [Character]) -> Bool {
        guard index > 0, index < text.count else { return false }
        if isPart(text[index - 1]), isPart(text[index]) { return true }
        if joins(index, text) {
            // "cat's"
            let isS = folded([text[index], text[index + 1]]) == ["'", "s"] && (index + 2 == text.count || !isPart(text[index + 2]))
            return !isS
        }
        return joins(index - 1, text)
    }

    /// A mark between two letters or numbers that makes them one word.
    private static func joins(_ index: Int, _ text: [Character]) -> Bool {
        guard index > 0, index + 1 < text.count, isPart(text[index - 1]), isPart(text[index + 1]) else { return false }
        switch folded([text[index]])[0] {
        case "'", "-", ".", "@": return true
        case ",", ":": return text[index - 1].isNumber && text[index + 1].isNumber
        default: return false
        }
    }
}
