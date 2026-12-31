import Foundation

/// A word with its place in the recording, in seconds.
struct RollingWord: Equatable, Sendable {
    var text: String
    var start: Double
    var end: Double
    /// False when the engine gave no real times; then it stands after the word before it.
    var isTimed = true

    var middle: Double { (start + end) / 2 }

    /// The same word in two passes: upper case and punctuation do not count, and the times differ a little.
    func isSame(as other: RollingWord) -> Bool { key == other.key && abs(middle - other.middle) <= 0.5 }

    var key: String {
        let letters = text.lowercased().filter { $0.isLetter || $0.isNumber }
        return letters.isEmpty ? text : letters
    }
}

struct RollingRules: Sendable {
    static let rate = 16_000
    /// The longest sound of one pass, in seconds.
    var windowLimit: Double
    /// New sound before the next pass, so that a fast engine does not run without a break.
    var step = 1.0
    /// A word this close to the end of the sound can still change.
    var delay = 2.0
    /// Silence that ends a segment.
    var pause = 0.7
    /// A segment without a pause ends here.
    var segmentLimit = 20.0
}

/// Why: windows overlap and an engine changes its mind, but a confirmed word must stay and come only once.
/// What: takes the words of one pass after the other and gives the ones that are now fixed. A word is fixed when two
/// passes agree and it is not at the live edge. A full window cannot wait: it is cut at its widest pause. The next window
/// starts just before the last fixed word, which shows where the new words begin.
/// Test: `RollingWordsTests`
struct RollingWords: Sendable {
    private let rules: RollingRules
    /// The start of the next window, in seconds.
    private(set) var start = 0.0
    /// Not fixed yet, from the last pass.
    private(set) var tail: [RollingWord] = []
    /// The last fixed word, with the times as heard.
    private var last: RollingWord?
    /// The end of the last fixed word, as given.
    private var floor = 0.0

    init(_ rules: RollingRules) { self.rules = rules }

    /// `heard` are the words of the sound from `start` to `end`. `isLast` when no more sound comes. `isShortened` when a
    /// longer window failed: like a full one, this one cannot wait.
    mutating func take(_ heard: [RollingWord], upTo end: Double, isLast: Bool, isShortened: Bool = false) -> [RollingWord] {
        let new = newWords(in: heard)
        let old = tail
        tail = new
        if isLast { return finish() }
        if isShortened || end - start > rules.windowLimit - 0.001 { return cut(at: end) }
        var count = 0
        while count < min(old.count, new.count), new[count].isSame(as: old[count]), new[count].end <= end - rules.delay { count += 1 }
        return fix(count)
    }

    /// All words of the last pass, when no more sound comes.
    mutating func finish() -> [RollingWord] { fix(tail.count) }

    /// The words after the mark, which is the last fixed word. Its time can move by a step of the engine, and the user can
    /// say the same word again, so the words that the last pass heard after it decide too.
    private func newWords(in heard: [RollingWord]) -> [RollingWord] {
        guard let last else { return heard }
        if let first = firstNew(after: last, in: heard) { return Array(heard[first...]) }
        // The mark is not there, so the time decides. A word without one stays: a lost word cannot be seen.
        return heard.filter { !$0.isTimed || $0.middle >= last.end }
    }

    private func firstNew(after last: RollingWord, in heard: [RollingWord]) -> Int? {
        let next = tail.first
        if next?.key != last.key {
            // The last pass heard no copy between the mark and the next word: what is nearer to the mark is the mark.
            let mark = heard.lastIndex { word in
                word.isSame(as: last) && next.map { word.middle - last.middle < $0.middle - word.middle } ?? true
            }
            if let mark { return mark + 1 }
        }
        // The place where the most words are as before, and of these the one with the times most like before.
        var best: (first: Int, count: Int, distance: Double)?
        for first in 0...heard.count {
            let isAfterMark = first > 0 && heard[first - 1].isSame(as: last)
            let isAtNext = first < heard.count && next.map { heard[first].isSame(as: $0) } ?? false
            // The mark may be another word now, but a word after it is never taken for it.
            guard isAfterMark || (isAtNext && heard[..<first].allSatisfy { $0.isTimed && $0.middle <= last.end }) else { continue }
            var pairs = Array(zip(heard[first...], tail.prefix(5)))
            if first > 0 { pairs.append((heard[first - 1], last)) }
            pairs = pairs.filter { $0.0.isSame(as: $0.1) }
            let distance = pairs.reduce(0) { $0 + abs($1.0.middle - $1.1.middle) } / Double(pairs.count)
            if let best, (best.count, -best.distance) >= (pairs.count, -distance) { continue }
            best = (first, pairs.count, distance)
        }
        return best?.first
    }

    /// The window is full. The word at its end may be cut, so it waits for the next window.
    private mutating func cut(at end: Double) -> [RollingWord] {
        guard let first = tail.first else {
            // Nothing new: the part at the end stays, a word may begin there.
            start = max(start, end - rules.delay)
            return []
        }
        if tail.count == 1 {
            // A word at the end gets a new window, unless it fills this one and will not get better.
            guard first.end > end - rules.delay, first.start - start >= 1 else { return fix(1) }
            start = first.start - 0.1
            return []
        }
        let cuts = 1..<tail.count
        let middle = (start + end) / 2
        let late = cuts.filter { tail[$0].start >= middle }
        let best = (late.isEmpty ? Array(cuts) : late).max { pause(before: $0) < pause(before: $1) }
        return fix(best ?? 1)
    }

    private func pause(before index: Int) -> Double { tail[index].start - tail[index - 1].end }

    private mutating func fix(_ count: Int) -> [RollingWord] {
        guard count > 0 else { return [] }
        var fixed = Array(tail.prefix(count))
        tail.removeFirst(count)
        let mark = fixed[count - 1]
        // They must not overlap, also when the engine says so.
        for index in fixed.indices {
            fixed[index].start = max(fixed[index].start, floor)
            fixed[index].end = max(fixed[index].end, fixed[index].start)
            floor = fixed[index].end
        }
        last = mark.isTimed ? mark : fixed[count - 1]
        start = max(start, max(mark.start, mark.end - 1) - 0.1)
        return fixed
    }
}
