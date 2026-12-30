import TrustyVoiceKit

/// One part of a reading, spoken as one breath.
struct SpokenPiece: Sendable, Equatable {
    let text: String
    /// The silence before it.
    let pause: Duration
    /// True for "Right." or "Hmm.", which the user did not say. It is heard only and never shown.
    let isSound: Bool
}

/// Why: words that are read back at one stretch sound like a machine. People take breaths, and say "right" at times.
/// What: cuts a text into natural pieces with varied small pauses. All words stay, in their order. At most one small sound
/// goes to a text, not to each, and never the same one twice in a row. The random numbers come from outside, so a test can fix them.
/// Without English words no small sound comes and only punctuation cuts, because the word lists are English.
/// Test: `ReadingPlanTests`; how it sounds: by hand on a Mac.
struct ReadingPlan {
    static let answers = ["Okay.", "Right.", "I see.", "Got it."]
    static let hesitations = ["Hmm.", "Uh.", "Well."]
    private static let joins: Set<String> = ["and", "but", "because", "or", "while"]

    let isEnglish: Bool
    private var random: any RandomNumberGenerator & Sendable
    private var lastSound: String?

    init(isEnglish: Bool, random: any RandomNumberGenerator & Sendable = SystemRandomNumberGenerator()) {
        self.isEnglish = isEnglish
        self.random = random
    }

    mutating func pieces(of text: String, withSounds: Bool) -> [SpokenPiece] {
        var sentences = SpokenText()
        var pieces: [SpokenPiece] = []
        for sentence in sentences.take(text, isFinal: true) {
            for (index, part) in cut(sentence).enumerated() {
                let pause = pieces.isEmpty ? Duration.zero : index == 0 ? between(350, 750) : between(120, 320)
                pieces.append(SpokenPiece(text: part, pause: pause, isSound: false))
            }
        }
        if withSounds, isEnglish, text.split(whereSeparator: \.isWhitespace).count >= 3 { addSound(to: &pieces) }
        return pieces
    }

    /// Whether a part of a reading is a small sound and not the user's.
    static func isSound(_ text: String) -> Bool { answers.contains(text) || hesitations.contains(text) }

    private mutating func addSound(to pieces: inout [SpokenPiece]) {
        guard !pieces.isEmpty else { return }
        if roll(4) == 0 {
            guard let sound = pick(from: Self.answers, before: pieces[0].text) else { return }
            pieces[0] = SpokenPiece(text: pieces[0].text, pause: between(200, 450), isSound: false)
            pieces.insert(sound, at: 0)
        } else if pieces.count > 1, roll(4) == 0 {
            let place = 1 + roll(pieces.count - 1)
            guard let sound = pick(from: Self.hesitations, before: pieces[place].text) else { return }
            pieces.insert(SpokenPiece(text: sound.text, pause: between(200, 450), isSound: true), at: place)
        }
    }

    /// Not the last one again, and not the word that the user began with.
    private mutating func pick(from list: [String], before text: String) -> SpokenPiece? {
        let next = SpokenWords.of(text)
        let choice = list.filter { $0 != lastSound && !next.starts(with: SpokenWords.of($0)) }
        guard !choice.isEmpty else { return nil }
        let sound = choice[roll(choice.count)]
        lastSound = sound
        return SpokenPiece(text: sound, pause: .zero, isSound: true)
    }

    /// A short sentence stays whole. A longer one is cut after a comma, a colon or a semicolon, and before a joining word:
    /// live recognition often gives no punctuation at all.
    private func cut(_ sentence: String) -> [String] {
        let words = sentence.split(whereSeparator: \.isWhitespace).map(String.init)
        guard words.count > 8 else { return [sentence] }
        var parts: [String] = [], current: [String] = []
        for (index, word) in words.enumerated() {
            let left = current.count, right = words.count - index
            let isAfterMark = current.last?.last.map { ",;:".contains($0) } ?? false
            let isBeforeJoin = isEnglish && Self.joins.contains(word.lowercased())
            if isAfterMark && left >= 3 && right >= 3 || isBeforeJoin && left >= 5 && right >= 4 {
                parts.append(current.joined(separator: " "))
                current = []
            }
            current.append(word)
        }
        return parts + [current.joined(separator: " ")]
    }

    private mutating func between(_ low: Int, _ high: Int) -> Duration { .milliseconds(low + roll(high - low + 1)) }

    /// A number from 0 to `count - 1`.
    private mutating func roll(_ count: Int) -> Int { Int(random.next() % UInt64(count)) }
}

enum SpokenWords {
    static func of(_ text: String) -> [String] {
        text.lowercased().split { !$0.isLetter && !$0.isNumber && $0 != "'" }.map(String.init)
    }
}

/// Why: this tester says the user's own words, so its echo is a likely next turn, and reading that back would never end.
/// What: true for a turn that the kit marks as a possible echo when it repeats the reading, or at least half of its words were in it.
/// A turn without the mark is always the user's, also with the same words.
/// Test: `aTurnThatRepeatsTheReadingIsNotReadAgain`
enum OwnVoice {
    static func isLikely(_ turn: VoiceTurn, reading: String) -> Bool {
        guard turn.mayBeEcho else { return false }
        if turn.repeatsReply { return true }
        let words = SpokenWords.of(turn.text), spoken = Set(SpokenWords.of(reading))
        return words.filter(spoken.contains).count * 2 >= words.count
    }
}
