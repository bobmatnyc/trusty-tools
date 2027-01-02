/// A segment with the words at its borders, for the groups after Stop.
struct LiveSegment: Equatable, Sendable {
    let segment: Segment
    let first: RollingWord
    let last: RollingWord
}

/// Makes segments of fixed words. A segment ends at a pause, or when it gets too long.
/// Test: `RollingSegmentsTests`
struct RollingSegments: Sendable {
    private let rules: RollingRules
    /// Fixed words after the last segment.
    private(set) var unclosed: [RollingWord] = []
    private var nextID = 1

    init(_ rules: RollingRules) { self.rules = rules }

    /// `next` is where the sound goes on after `new`: the next word, or the end of the sound. Nil closes everything.
    mutating func add(_ new: [RollingWord], next: Double?) -> [LiveSegment] {
        var closed: [LiveSegment] = []
        for word in new {
            if let last = unclosed.last, let first = unclosed.first,
               word.start - last.end >= rules.pause || word.end - first.start > rules.segmentLimit { close(into: &closed) }
            unclosed.append(word)
        }
        if let last = unclosed.last, next.map({ $0 - last.end >= rules.pause }) ?? true { close(into: &closed) }
        return closed
    }

    private mutating func close(into closed: inout [LiveSegment]) {
        guard let first = unclosed.first, let last = unclosed.last else { return }
        closed.append(LiveSegment(segment: Segment(id: nextID, start: first.start, end: last.end, text: unclosed.text),
                                  first: first, last: last))
        nextID += 1
        unclosed = []
    }
}

extension Array where Element == RollingWord {
    var text: String { map(\.text).joined(separator: " ") }
}
