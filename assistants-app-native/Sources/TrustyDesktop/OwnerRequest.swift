import Foundation

/// An assistant's question to the owner (#14331).
///
/// Why: the server stores the question that a reply ends with, and its state, on the turn. The apps
/// must draw it as a question, never as the JSON it was written in.
/// What: the server's `request` on a saved turn. The rules and limits are those of
/// `prototype/chat/owner_requests.py`; anything else fails to decode. All text in it comes from the
/// assistant, so it is only ever shown as plain text.
/// Test: `OwnerRequestTests`.
struct OwnerRequest: Codable, Equatable, Sendable {
    enum Status: String, Codable, Sendable { case open, answered, dismissed }
    enum Kind: String, Codable, Sendable { case text, choice, bool }

    struct Field: Codable, Equatable, Sendable {
        let name: String
        let label: String
        let kind: Kind
        let required: Bool
        var choices: [String]? = nil
    }

    /// The value of one field, as JSON carries it.
    enum Value: Codable, Equatable, Sendable {
        case text(String), flag(Bool), blank

        init(from decoder: Decoder) throws {
            let box = try decoder.singleValueContainer()
            if box.decodeNil() { self = .blank }
            else if let flag = try? box.decode(Bool.self) { self = .flag(flag) }
            else { self = .text(try box.decode(String.self)) }
        }

        func encode(to encoder: Encoder) throws {
            var box = encoder.singleValueContainer()
            switch self {
            case .text(let text): try box.encode(text)
            case .flag(let flag): try box.encode(flag)
            case .blank: try box.encodeNil()
            }
        }
    }

    enum CodingKeys: String, CodingKey { case id, question, fields, shortcut, claimed, unread, status, values, answerTurn = "answer_turn" }

    static let maxBlock = 8 * 1024
    let id: String
    let question: String
    let fields: [Field]
    var status: Status
    var values: [String: Value]? = nil
    /// The owner turn that carried the answer.
    var answerTurn: String? = nil
    /// #14459: the shortcut to run in place of fields to fill in; `fields` is then empty.
    var shortcut: OwnerShortcut? = nil
    /// True while a device holds an open shortcut request; only that device may send the result.
    var claimed: Bool? = nil
    /// True when the server holds the result and the assistant did not read it.
    var unread: Bool? = nil
}

extension OwnerRequest {
    init(from decoder: Decoder) throws {
        let box = try decoder.container(keyedBy: CodingKeys.self)
        id = try box.decode(String.self, forKey: .id)
        question = try box.decode(String.self, forKey: .question)
        fields = try box.decode([Field].self, forKey: .fields)
        shortcut = try box.decodeIfPresent(OwnerShortcut.self, forKey: .shortcut)
        claimed = try? box.decodeIfPresent(Bool.self, forKey: .claimed)
        unread = try? box.decodeIfPresent(Bool.self, forKey: .unread)
        status = try box.decode(Status.self, forKey: .status)
        values = try? box.decodeIfPresent([String: Value].self, forKey: .values)
        answerTurn = try? box.decodeIfPresent(String.self, forKey: .answerTurn)
        guard isValid else {
            throw DecodingError.dataCorrupted(.init(codingPath: decoder.codingPath, debugDescription: "Not an owner request"))
        }
    }

    private var isValid: Bool {
        if let shortcut {
            return Self.isName(id) && Self.isText(question, 1000) && fields.isEmpty
                && Self.isLine(shortcut.name) && OwnerShortcut.count(shortcut.text) <= OwnerShortcut.maxText
        }
        return Self.isName(id) && Self.isText(question, 1000)
            && (1...12).contains(fields.count) && Set(fields.map(\.name)).count == fields.count
            && fields.allSatisfy { field in
                guard Self.isName(field.name), Self.isLine(field.label) else { return false }
                guard field.kind == .choice else { return field.choices == nil }
                // Bytes, because Swift calls two spellings of one accented letter equal.
                guard let choices = field.choices, (1...20).contains(choices.count),
                      Set(choices.map { Array($0.utf8) }).count == choices.count else { return false }
                return choices.allSatisfy(Self.isLine)
            }
    }

    private static func isName(_ text: String) -> Bool {
        (1...64).contains(text.utf8.count) && text.utf8.allSatisfy { byte in
            switch byte {
            case 0x30...0x39, 0x41...0x5A, 0x61...0x7A, 0x2D, 0x5F: true
            default: false
            }
        }
    }

    private static func isText(_ text: String, _ limit: Int) -> Bool {
        text.unicodeScalars.count <= limit && !text.allSatisfy(\.isWhitespace)
    }

    private static func isLine(_ text: String) -> Bool {
        isText(text, 200) && text.unicodeScalars.allSatisfy { $0.value >= 0x20 }
    }

    /// The question that `reply` ends with, by the server's own rule for recording one; nil when it records none.
    static func parse(_ reply: String) -> OwnerRequest? {
        let lines = ReplyPart.lines(of: reply)
        guard let open = lines.firstIndex(where: {
            $0.hasPrefix("```ta-request") && $0.dropFirst(13).allSatisfy { " \t".contains($0) }
        }), let close = lines.lastIndex(where: { !$0.allSatisfy(\.isWhitespace) }), close > open,
              lines[close].hasPrefix("```"), lines[close].dropFirst(3).allSatisfy(\.isWhitespace) else { return nil }
        let body = Data(reply[lines[open + 1].startIndex..<lines[close].startIndex].utf8)
        guard body.count <= maxBlock,
              var raw = (try? JSONSerialization.jsonObject(with: body)) as? [String: Any],
              hasExactKeys(raw) else { return nil }
        if raw["shortcut"] != nil { raw["fields"] = [Any]() }
        raw["status"] = "open"
        guard let data = try? JSONSerialization.data(withJSONObject: raw) else { return nil }
        return try? JSONDecoder().decode(OwnerRequest.self, from: data)
    }

    private static func hasExactKeys(_ raw: [String: Any]) -> Bool {
        if let shortcut = raw["shortcut"] as? [String: Any] {
            return Set(raw.keys) == ["id", "question", "shortcut"] && Set(shortcut.keys) == ["name", "text"]
        }
        guard Set(raw.keys) == ["id", "question", "fields"], let fields = raw["fields"] as? [[String: Any]] else { return false }
        return fields.allSatisfy {
            let keys = Set($0.keys), usual: Set = ["name", "label", "kind", "required"]
            return keys == usual || keys == usual.union(["choices"])
        }
    }

    /// Every field's value to send: a checkbox left alone is false, and any other field left alone is null.
    func complete(_ answers: [String: Value]) -> [String: Value] {
        var all: [String: Value] = [:]
        for field in fields {
            let value = answers[field.name] ?? (field.kind == .bool ? .flag(false) : .blank)
            all[field.name] = value == .text("") ? .blank : value
        }
        return all
    }

    /// The first required field with no answer. The server checks everything else.
    func gap(in values: [String: Value]) -> Field? {
        fields.first { field in
            guard field.required, field.kind != .bool else { return false }
            guard case .text(let text)? = values[field.name] else { return true }
            return field.kind == .text && text.allSatisfy(\.isWhitespace)
        }
    }

    /// The owner turn that the server writes for an answer; shown until the conversation is next read.
    func answerText(_ values: [String: Value]) -> String {
        if shortcut != nil { // #14459: the server's own text names the device as the source; these are its two values.
            return "Shortcut result\n" + ShortcutRows.result(values).map { $0.label + ": " + $0.text }.joined(separator: "\n")
        }
        let encoder = JSONEncoder()
        encoder.outputFormatting = .withoutEscapingSlashes
        let rows = fields.map { field in
            let json = (try? encoder.encode(values[field.name] ?? .blank)).map { String(decoding: $0, as: UTF8.self) }
            return field.name + ": " + (json ?? "null")
        }
        return (["Answer to request \(id):"] + rows).joined(separator: "\n")
    }

    func settled(_ status: Status, values: [String: Value]? = nil) -> OwnerRequest {
        OwnerRequest(id: id, question: question, fields: fields, status: status, values: values, shortcut: shortcut)
    }
}

/// `request` as a server answer carries it: one that is not valid is no request, and never fails the whole answer.
struct SavedRequest: Decodable, Sendable {
    let value: OwnerRequest?
    init(_ value: OwnerRequest?) { self.value = value }
    init(from decoder: Decoder) throws { value = try? OwnerRequest(from: decoder) }
}

/// One piece of a reply as the transcript draws it (#14331).
///
/// Why: a `ta-request` block is JSON for the server. It shows as a question when the server stored one,
/// and as one plain line in every other case, while the text around it stays readable.
/// What: `parts` cuts the blocks out of the reply. The question comes from the stored request only, in the
/// place of the block that ends the reply, as on the web page. From a line that starts with "Pending action "
/// on, the text stays as received: the owner must see that text as the gate wrote it before a yes.
/// Test: `OwnerRequestTests`.
enum ReplyPart: Equatable {
    case prose(String)
    case question(OwnerRequest)
    /// A good question with no stored request known here: a copied conversation, or a history read that failed.
    case unanswerable(String)
    /// The same for a shortcut (#14459): a Mac from before shortcuts stores none, so the way out can be an update.
    case unrunnable(String)
    case arriving
    case unreadable

    static let arrivingText = "The assistant is writing a question."
    static let unreadableText = "This request could not be read. Ask the assistant to send it again."
    static let unanswerableText = "The state of this question is not loaded. Reload the conversation, or reply in a message."

    static let unrunnableText = "This shortcut cannot run from here. Reload the conversation. If this stays, update Trusty Assistants on the Mac."

    static func lines(of text: String) -> [Substring] {
        text.split(omittingEmptySubsequences: false) { $0 == "\n" || $0 == "\r\n" }
    }

    static func parts(of text: String, request: OwnerRequest? = nil, streaming: Bool = false) -> [ReplyPart] {
        let ending = text.suffix(16).split(whereSeparator: \.isNewline).last?.contains("`") == true
        guard request != nil || ending || text.range(of: "ta-request", options: .caseInsensitive) != nil else {
            return [.prose(text)]
        }
        let lines = Self.lines(of: text)
        let head = lines.firstIndex { $0.hasPrefix("Pending action ") } ?? lines.count
        func start(_ line: Int) -> String.Index { line < lines.count ? lines[line].startIndex : text.endIndex }

        var parts: [ReplyPart] = []
        var from = text.startIndex
        func prose(to end: String.Index) {
            if from < end { parts.append(.prose(String(text[from..<end]))) }
        }
        var i = 0
        var block: Int? // The last block, while only blank lines follow it.
        while i < head {
            let last = i == lines.count - 1
            if let fence = opening(lines[i], last: last) {
                prose(to: fence)
                block = parts.count
                parts.append(streaming ? .arriving : .unreadable)
                i = end(of: lines, from: i + 1, to: head)
                from = start(i)
            } else if last, streaming, ["`", "``", "```"].contains(lines[i]) {
                prose(to: start(i)) // The next words tell what this opens or closes.
                from = text.endIndex
                i += 1
            } else {
                if !lines[i].allSatisfy(\.isWhitespace) { block = nil }
                i += 1
            }
        }
        prose(to: start(head))
        if let request {
            if let block { parts[block] = .question(request) } else { parts.append(.question(request)) }
        } else if let block, !streaming, let question = OwnerRequest.parse(String(text[..<start(head)])) {
            parts[block] = question.shortcut == nil ? .unanswerable(question.question) : .unrunnable(question.question)
        }
        if head < lines.count { parts.append(.prose(String(text[start(head)...]))) }
        return parts
    }

    /// The reply as speech: a question is read, its JSON never. The text of a reply that still arrives
    /// is always the start of the text of the finished one, because speech counts what it has read.
    static func spoken(_ text: String, final: Bool) -> String {
        parts(of: text, streaming: !final).prefix { $0 != .arriving }.map { part in
            switch part {
            case .prose(let text): text
            case .question(let request): "\n" + request.question
            case .unanswerable(let question), .unrunnable(let question): "\n" + question
            case .arriving: ""
            case .unreadable: "\n" + unreadableText + "\n"
            }
        }.joined()
    }

    /// Where a request block starts in `line`. Models indent, quote or number a fence, so more than the
    /// server's exact opening counts: such a block records nothing, and its JSON must not show either.
    private static func opening(_ line: Substring, last: Bool) -> String.Index? {
        if let mark = line.range(of: #"(`{3,}|~{3,})[ \t]*ta-request\b"#, options: [.regularExpression, .caseInsensitive]) {
            let marks = line[..<mark.lowerBound].allSatisfy { " \t>*-+.0123456789".contains($0) }
            if marks { return line.startIndex }
            return line[mark.upperBound...].allSatisfy(\.isWhitespace) ? mark.lowerBound : nil
        }
        // The reply was cut off, or still arrives, inside the opening line itself.
        return last && line.count > 3 && "```ta-request".hasPrefix(line) ? line.startIndex : nil
    }

    private enum Fence { case bare, named }
    private static func fence(_ line: Substring) -> Fence? {
        let rest = line.drop { " \t>".contains($0) }
        guard let mark = rest.first, mark == "`" || mark == "~", rest.prefix(3).allSatisfy({ $0 == mark }), rest.count >= 3 else { return nil }
        return rest.drop { $0 == mark }.allSatisfy(\.isWhitespace) ? .bare : .named
    }

    /// The line where the text goes on after a block whose body starts at `first`.
    private static func end(of lines: [Substring], from first: Int, to limit: Int) -> Int {
        guard first < limit else { return limit }
        let stop = (first..<limit).first { fence(lines[$0]) != nil } ?? limit
        let closed = stop < limit && fence(lines[stop]) == .bare
        func resumes(_ from: Int, past junk: String) -> Int? {
            (from..<stop).first { line in
                lines[line].first { !$0.isWhitespace }.map { !junk.contains($0) } ?? false
            }
        }
        // Text after a whole object: the closing fence was left out, and a later one belongs to other text.
        if let end = objectEnd(lines, first, stop), end < stop, let next = resumes(end, past: "}],") { return next }
        if closed { return stop + 1 }
        // A cut-off object: the text goes on after a blank line, with a line that is not JSON.
        if let gap = (first..<stop).first(where: { lines[$0].allSatisfy(\.isWhitespace) }),
           let next = resumes(gap, past: "{}[]\",") { return next }
        return stop
    }

    /// The line after a complete JSON object that starts in `lines[first]`.
    private static func objectEnd(_ lines: [Substring], _ first: Int, _ limit: Int) -> Int? {
        var depth = 0, quoted = false, escaped = false
        for line in first..<limit {
            for mark in lines[line].unicodeScalars {
                if escaped { escaped = false; continue }
                switch mark {
                case "\\" where quoted: escaped = true
                case "\"": quoted.toggle()
                case "{" where !quoted: depth += 1
                case "}" where !quoted:
                    depth -= 1
                    if depth == 0 { return line + 1 }
                default: if depth == 0, mark != " ", mark != "\t" { return nil }
                }
            }
        }
        return nil
    }
}
