import Foundation

/// One finished dictation.
public struct PastText: Identifiable, Equatable, Sendable {
    public let id: Int
    public let date: Date
    public let text: String
    public let engine: EngineID
    /// From Stop to the finished text, before the insertion.
    public let seconds: Double

    public var detail: String { "\(engine.name), \(seconds.formatted(.number.precision(.fractionLength(1)))) s" }
}

/// Why: the user copies an earlier text into the right field themselves.
/// What: finished dictations, newest first, in memory only. It is not `Codable`, so nothing can save it
/// by accident. The oldest go first; the newest stays even when it alone is over the limit.
/// Test: `HistoryTests`
public struct History: Equatable, Sendable {
    static let maximumCount = 50
    static let maximumCharacters = 100_000

    public private(set) var entries: [PastText] = []
    private var nextID = 0

    mutating func add(_ text: String, at date: Date, engine: EngineID, seconds: Double) {
        nextID += 1
        entries.insert(PastText(id: nextID, date: date, text: text, engine: engine, seconds: seconds), at: 0)
        var characters = entries.reduce(0) { $0 + $1.text.count }
        while entries.count > 1, entries.count > Self.maximumCount || characters > Self.maximumCharacters {
            characters -= entries.removeLast().text.count
        }
    }

    mutating func remove(_ id: Int) { entries.removeAll { $0.id == id } }
    mutating func clear() { entries = [] }
}
