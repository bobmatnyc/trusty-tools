import Foundation

/// One finished dictation.
public struct PastText: Identifiable, Equatable, Sendable {
    public let id: Int
    public let date: Date
    public let text: String
    public let engine: EngineID
    /// From Stop to the finished text, before the insertion.
    public let seconds: Double
    /// Why it was not inserted, or not for certain; nil when it arrived.
    public fileprivate(set) var kept: Reason?
    /// A new recording took the place of its notice, and the user has not copied it since.
    public fileprivate(set) var isWaiting = false
    /// A password field was near while the text was kept. Never taken back.
    public fileprivate(set) var isHidden = false

    /// What the screen shows. Copy still gives the text.
    public var shown: String { isHidden ? "Not shown, because a password field was near. You can copy it." : text }
    public var detail: String { "\(engine.name), \(seconds.formatted(.number.precision(.fractionLength(1)))) s" }
}

/// Why: the user copies an earlier text into the right field themselves.
/// What: finished dictations, newest first, in memory only. It is not `Codable`, so nothing can save it
/// by accident. The oldest go first; the newest stays even when it alone is over the limit, and so does a text that waits.
/// Test: `HistoryTests`
public struct History: Equatable, Sendable {
    static let maximumCount = 50
    static let maximumCharacters = 100_000

    public private(set) var entries: [PastText] = []
    private var nextID = 0

    @discardableResult mutating func add(_ text: String, at date: Date, engine: EngineID, seconds: Double) -> Int {
        nextID += 1
        entries.insert(PastText(id: nextID, date: date, text: text, engine: engine, seconds: seconds), at: 0)
        var characters = entries.reduce(0) { $0 + $1.text.count }
        while entries.count > 1, entries.count > Self.maximumCount || characters > Self.maximumCharacters {
            guard let oldest = entries.lastIndex(where: { !$0.isWaiting }), oldest > 0 else { break }
            characters -= entries.remove(at: oldest).text.count
        }
        return nextID
    }

    /// The proof that a text is here now, not that it was added once.
    func has(_ text: String, id: Int?) -> Bool { entries.contains { $0.id == id && $0.text == text } }

    mutating func mark(_ id: Int?, kept: Reason?) { change(id) { $0.kept = kept } }
    mutating func hide(_ id: Int?) { change(id) { $0.isHidden = true } }
    mutating func setWaiting(_ id: Int?, _ isWaiting: Bool) { change(id) { $0.isWaiting = isWaiting } }

    private mutating func change(_ id: Int?, _ change: (inout PastText) -> Void) {
        if let index = entries.firstIndex(where: { $0.id == id }) { change(&entries[index]) }
    }

    mutating func remove(_ id: Int) { entries.removeAll { $0.id == id } }
    mutating func clear() { entries = [] }
}
