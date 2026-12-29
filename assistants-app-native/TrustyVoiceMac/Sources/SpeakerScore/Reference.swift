import Foundation

public struct ReferenceWord: Equatable, Sendable {
    public let speaker: String
    public let start: Double
    public let end: Double
    public let text: String
    public init(speaker: String, start: Double, end: Double, text: String) {
        self.speaker = speaker
        self.start = start
        self.end = end
        self.text = text
    }
}

public struct ReferenceTurn: Equatable, Sendable {
    public let speaker: String
    public let start: Double
    public let end: Double
    public init(speaker: String, start: Double, end: Double) {
        self.speaker = speaker
        self.start = start
        self.end = end
    }
}

/// Why: the speaker labels are compared with what people wrote down about the same sound.
/// What: words and turns, each sorted by start.
/// Test: `ReferenceTests`
public struct Reference: Equatable, Sendable {
    public let words: [ReferenceWord]
    public let turns: [ReferenceTurn]

    public init(words: [ReferenceWord], turns: [ReferenceTurn]) {
        self.words = words.sorted { $0.start < $1.start }
        self.turns = turns.sorted { $0.start < $1.start }
    }

    /// The words and turns between two times, counted from the first one. A word at the edge is left out, a turn is cut.
    public func part(from: Double, to: Double) -> Reference {
        Reference(words: words.filter { $0.start >= from && $0.end <= to }
                    .map { ReferenceWord(speaker: $0.speaker, start: $0.start - from, end: $0.end - from, text: $0.text) },
                  turns: turns.filter { $0.end > from && $0.start < to }
                    .map { ReferenceTurn(speaker: $0.speaker, start: max($0.start, from) - from, end: min($0.end, to) - from) })
    }

    /// Where the words of two people are spoken at once. A break of up to 0.3 seconds between two words of one
    /// person counts as speech.
    public var overlaps: Spans {
        let voices = Dictionary(grouping: words, by: \.speaker).values.map { own in
            Spans(own.map { $0.start...max($0.start, $0.end) }, closing: 0.3)
        }
        var all: [ClosedRange<Double>] = []
        for (index, voice) in voices.enumerated() {
            for other in voices[(index + 1)...] { all += voice.common(with: other).ranges }
        }
        return Spans(all)
    }
}

/// Times in order that do not touch each other.
public struct Spans: Equatable, Sendable {
    public let ranges: [ClosedRange<Double>]

    public init(_ ranges: [ClosedRange<Double>], closing gap: Double = 0) {
        self.ranges = ranges.sorted { $0.lowerBound < $1.lowerBound }.reduce(into: []) { all, next in
            if let last = all.last, next.lowerBound <= last.upperBound + gap {
                all[all.count - 1] = last.lowerBound...max(last.upperBound, next.upperBound)
            } else {
                all.append(next)
            }
        }
    }

    public var seconds: Double { ranges.reduce(0) { $0 + $1.upperBound - $1.lowerBound } }

    public func common(with other: Spans) -> Spans {
        var found: [ClosedRange<Double>] = []
        var (mine, theirs) = (ranges[...], other.ranges[...])
        while let one = mine.first, let two = theirs.first {
            let start = max(one.lowerBound, two.lowerBound), end = min(one.upperBound, two.upperBound)
            if end > start { found.append(start...end) }
            if one.upperBound < two.upperBound { mine.removeFirst() } else { theirs.removeFirst() }
        }
        return Spans(found)
    }
}

/// Why: the AMI annotations have one XML file for each person, for words and for segments.
/// What: reads `w` elements with their times, without punctuation, and `segment` elements. Other elements, such as
/// a laugh, are no words.
/// Test: `theAMIFilesAreRead`
public enum AMIFiles {
    public struct Failure: Error { public let line: String }

    public static func words(in data: Data, speaker: String) throws -> [ReferenceWord] {
        try elements("w", in: data).compactMap { attributes, text in
            guard attributes["punc"] != "true", !text.isEmpty, let start = attributes["starttime"].flatMap(Double.init),
                  let end = attributes["endtime"].flatMap(Double.init), end >= start else { return nil }
            return ReferenceWord(speaker: speaker, start: start, end: end, text: text)
        }
    }

    public static func turns(in data: Data, speaker: String) throws -> [ReferenceTurn] {
        try elements("segment", in: data).compactMap { attributes, _ in
            guard let start = attributes["transcriber_start"].flatMap(Double.init),
                  let end = attributes["transcriber_end"].flatMap(Double.init), end > start else { return nil }
            return ReferenceTurn(speaker: speaker, start: start, end: end)
        }
    }

    private static func elements(_ name: String, in data: Data) throws -> [([String: String], String)] {
        let reader = Reader(name), parser = XMLParser(data: data)
        parser.delegate = reader
        guard parser.parse() else { throw Failure(line: "an annotation file is no valid XML, line \(parser.lineNumber)") }
        return reader.found
    }

    private final class Reader: NSObject, XMLParserDelegate {
        private let name: String
        private var open: ([String: String], String)?
        var found: [([String: String], String)] = []
        init(_ name: String) { self.name = name }

        func parser(_ parser: XMLParser, didStartElement element: String, namespaceURI: String?, qualifiedName: String?,
                    attributes: [String: String]) {
            if element == name { open = (attributes, "") }
        }
        func parser(_ parser: XMLParser, foundCharacters string: String) { open?.1 += string }
        func parser(_ parser: XMLParser, didEndElement element: String, namespaceURI: String?, qualifiedName: String?) {
            guard element == name, let (attributes, text) = open else { return }
            found.append((attributes, text.trimmingCharacters(in: .whitespacesAndNewlines)))
            open = nil
        }
    }
}
