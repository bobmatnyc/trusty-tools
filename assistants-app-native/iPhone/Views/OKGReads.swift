import Foundation

/// The six reads of an assistant's knowledge that the phone's gateway serves (#14391, #14392).
///
/// Why: a query, a type and an entry id are content, so each read is a signed POST with its own body.
/// What: the named fields of the gateway's contract; unknown ones are ignored. Nothing is written or kept.
/// Test: `PhoneOKGTests`.
enum OKGRead: String, Sendable { case types, list, suggest, search, neighbours, show }

/// A field that is `nil` is left out: the gateway refuses `null`.
struct OKGFields: Encodable, Sendable {
    var type: String?
    var query: String?
    var id: String?
    var cursor: String?
    var limit: Int?
}

struct OKGSource: Decodable, Hashable, Sendable {
    let source_id: String?
    let kind: String?
    let timestamp: String?
    let trust: String?
}

struct OKGEntry: Decodable, Hashable, Sendable, Identifiable {
    let id: String
    let title: String
    let type: String
    let sources: [OKGSource]
    let sources_total: Int
}

struct OKGTypeCount: Decodable, Hashable, Sendable {
    let type: String
    let count: Int
}

struct OKGPassage: Decodable, Hashable, Sendable {
    let before: String
    let hit: String
    let after: String
}

/// An entry of a list, with the passage that a search found.
struct OKGHit: Decodable, Hashable, Sendable {
    let entry: OKGEntry
    let passage: OKGPassage?
    private enum Key: CodingKey { case passage }

    init(from decoder: Decoder) throws {
        entry = try OKGEntry(from: decoder)
        passage = try decoder.container(keyedBy: Key.self).decodeIfPresent(OKGPassage.self, forKey: .passage)
    }
}

struct OKGLink: Decodable, Hashable, Sendable {
    let label: String
    let direction: String
    let state: String
    let link: String
    let entry: OKGEntry?
    let candidates: [OKGEntry]
    let candidates_total: Int
}

struct OKGSkipped: Decodable, Sendable { let total: Int }

protocol OKGAnswer: Decodable, Sendable {
    var version: Int { get }
    var command: String { get }
    var instance: String { get }
}

struct OKGPage<Item: Decodable & Sendable>: OKGAnswer {
    let version: Int
    let command: String
    let instance: String
    let skipped: OKGSkipped
    let total: Int
    let next_cursor: String?
    let items: [Item]
}

struct OKGShown: OKGAnswer {
    struct Property: Decodable, Sendable {
        let name: String
        let value: OKGValue
        let cut: Bool
    }
    struct Body: Decodable, Sendable {
        let text: String
        let from: Int
        let end: Int
    }
    struct Links: Decodable, Sendable {
        let total: Int
        let next_cursor: String?
        let items: [OKGLink]
    }
    let version: Int
    let command: String
    let instance: String
    let entry: OKGEntry
    let properties: [Property]
    let properties_total: Int
    let body: Body
    let links: Links
    let next_cursor: String?
}

/// The value of a property: any JSON.
indirect enum OKGValue: Decodable, Hashable, Sendable {
    case none, flag(Bool), whole(Int), number(Double), text(String), list([OKGValue]), fields([String: OKGValue])

    init(from decoder: Decoder) throws {
        let one = try decoder.singleValueContainer()
        if one.decodeNil() { self = .none }
        else if let value = try? one.decode(Bool.self) { self = .flag(value) }
        else if let value = try? one.decode(Int.self) { self = .whole(value) }
        else if let value = try? one.decode(Double.self) { self = .number(value) }
        else if let value = try? one.decode(String.self) { self = .text(value) }
        else if let value = try? one.decode([OKGValue].self) { self = .list(value) }
        else { self = .fields(try one.decode([String: OKGValue].self)) }
    }

    /// One line for each part of a list.
    var plain: String {
        switch self {
        case .none: "Empty"
        case .flag(let value): value ? "Yes" : "No"
        case .whole(let value): String(value)
        case .number(let value): String(value)
        case .text(let value): value.isEmpty ? "Empty" : OKGWords.withoutBrackets(value)
        case .list(let values): values.isEmpty ? "Empty" : values.map(\.plain).joined(separator: "\n")
        case .fields(let values):
            values.isEmpty ? "Empty" : values.sorted { $0.key < $1.key }.map { $0.key + ": " + $0.value.plain }.joined(separator: "\n")
        }
    }
}

enum OKGWords {
    /// `[[Oak Lane|the lane]]` is a link to an entry in the files; a reader needs only its words.
    static func withoutBrackets(_ text: String) -> String {
        text.replacing(/\[\[([^\[\]|\n]+)(?:\|([^\[\]\n]+))?\]\]/) { found in String(found.2 ?? found.1) }
    }

    /// `works_at` is a key of the files.
    static func name(_ key: String) -> String {
        let words = key.replacing("_", with: " ")
        return words.prefix(1).uppercased() + words.dropFirst()
    }

    static func isPeople(_ type: String) -> Bool { ["person", "people"].contains(type.lowercased()) }

    static func type(_ type: String) -> String { type == "untyped" ? "No type" : name(type) }
}

/// Why a read has no answer. Each has its own text.
enum OKGProblem: Error, Equatable {
    case off, session, noEntry, ambiguous, changed, superseded, busy, damaged, outdated, noQuery, unavailable, unreachable, unexpected

    static func kind(_ body: Data) -> String? {
        struct Refusal: Decodable { let kind: String? }
        return (try? JSONDecoder().decode(Refusal.self, from: body))?.kind
    }

    init(status: Int, body: Data, read: OKGRead) {
        self = switch Self.kind(body) {
        case "okg_off": .off
        case "not_found": .noEntry
        case "ambiguous": .ambiguous
        case "changed": .changed
        case "superseded": .superseded
        case "busy": .busy
        case "unreadable": .damaged
        case "outdated": .outdated
        // Only a search has words to correct; for another read it is a mistake of the app.
        case "invalid_input": read == .suggest || read == .search ? .noQuery : .unexpected
        // `session`, `unavailable`, or no kind: refused before the read. Such a 404 comes from a gateway without the route.
        default: status == 401 ? .session : status == 404 ? .outdated : .unavailable
        }
    }

    init(_ error: any Error) {
        self = switch error {
        case let problem as OKGProblem: problem
        case is DecodingError: .unexpected
        default: .unreachable
        }
    }

    func title(device: String) -> String {
        switch self {
        case .off: "Turn on OKG for this \(device) at your Mac"
        case .session: "This session has ended"
        case .noEntry: "This entry is not there any more"
        case .ambiguous: "Several entries have this name"
        case .changed: "The knowledge changed"
        case .superseded: "Another device is searching now"
        case .busy: "Your Mac is busy with other reads"
        case .damaged: "This can’t be read"
        case .outdated: "Update Trusty Assistants on your Mac"
        case .noQuery: "Nothing to search for"
        case .unavailable: "Your Mac can’t read the knowledge now"
        case .unreachable: "Your Mac can’t be reached"
        case .unexpected: "This answer can’t be shown"
        }
    }

    var detail: String {
        switch self {
        case .off: "On your Mac, open Paired Devices and turn on “Read knowledge (OKG)” for the assistant. Then try again."
        case .session: "Lock the session in the settings, then unlock it."
        case .noEntry: "It was moved or deleted on your Mac. Go back to the list."
        case .ambiguous: "Go back and open the entry from a list."
        case .changed: "Load it again from the start."
        case .superseded, .busy, .unavailable: "Try again shortly."
        case .damaged: "The files on your Mac are damaged or too large."
        case .outdated: "The version there can’t show knowledge to this device yet."
        case .noQuery: "Type at least one letter or digit."
        case .unreachable: "Check that it is on and connected, then try again."
        case .unexpected: "The app and your Mac may have different versions."
        }
    }
}

extension ChatAPI {
    /// Those of `assistants` whose switch for this device is on (#14438); throws when the Mac did not tell.
    /// What: a `show` without an id. The gateway asks the switch first and then refuses the request, so no knowledge is read.
    func allowedOKG(_ assistants: [String]) async throws -> [String] {
        var allowed: [String] = []
        for assistant in assistants where Self.offersOKG(assistant) {
            let (status, body) = try await okgReply(.show, assistant, .init())
            switch (status, OKGProblem.kind(body)) {
            case (400, "invalid_input"): allowed.append(assistant)
            case (403, "okg_off"): break
            case (200, _), (_, "okg_off"): throw OKGProblem.unexpected
            default: throw OKGProblem(status: status, body: body, read: .show)
            }
        }
        return allowed
    }

    /// What: one answer for exactly this read and assistant, or an `OKGProblem`; `CancellationError` when it was ended.
    func okg<Answer: OKGAnswer>(_ read: OKGRead, _ assistant: String, _ fields: OKGFields) async throws -> Answer {
        let (status, data) = try await okgReply(read, assistant, fields)
        guard status == 200 else { throw OKGProblem(status: status, body: data, read: read) }
        guard let answer = try? JSONDecoder().decode(Answer.self, from: data),
              answer.version == 1, answer.command == read.rawValue, answer.instance == assistant else { throw OKGProblem.unexpected }
        return answer
    }

    /// The status and body as they came.
    private func okgReply(_ read: OKGRead, _ assistant: String, _ fields: OKGFields) async throws -> (status: Int, body: Data) {
        guard Self.offersOKG(assistant) else { throw OKGProblem.unexpected }
        let url = ["console", "assistants", assistant, "okg", read.rawValue].reduce(session.base) { $0.appendingPathComponent($1) }
        var request = URLRequest(url: url, cachePolicy: .reloadIgnoringLocalCacheData, timeoutInterval: 35)
        request.httpMethod = "POST"
        request.httpBody = try JSONEncoder().encode(fields)
        request.setValue("application/json", forHTTPHeaderField: "Content-Type")
        do {
            let (data, response) = try await session.transport.data(for: session.signed(request))
            try Task.checkCancellation()
            guard let http = response as? HTTPURLResponse else { throw OKGProblem.unexpected }
            return (http.statusCode, data)
        } catch {
            try Task.checkCancellation()
            throw OKGProblem(error)
        }
    }

    /// Asks once more when the Mac was busy, and up to three times when another device's typing took over.
    func okgWithRetry<Answer: OKGAnswer>(_ read: OKGRead, _ assistant: String, _ fields: OKGFields) async throws -> Answer {
        var tries = 0
        while true {
            do { return try await okg(read, assistant, fields) } catch let problem as OKGProblem {
                tries += 1
                guard problem == .busy && tries == 1 || problem == .superseded && tries <= 3 else { throw problem }
                try await Task.sleep(for: .milliseconds(400))
            }
        }
    }
}
