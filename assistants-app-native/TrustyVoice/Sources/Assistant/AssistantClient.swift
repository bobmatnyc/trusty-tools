import Foundation

/// The chat on the Mac that this app talks in.
struct VoiceChat: Equatable, Sendable {
    let assistant: String
    let thread: String
}

/// What the Mac says about the mark of a spoken turn (#14811).
enum SpokenMark: Sendable {
    /// The assistant takes no approval from a marked turn.
    case known
    /// No `features`, or a list without the mark. An older console answers a marked turn with 400.
    case unknown
    /// Any other content.
    case unclear
}

/// Why: a turn may be sent once only, so a refusal and an unclear end must never look alike.
/// What: the few gateway requests that one turn needs. It repeats the request shapes of `ChatAPI.swift` (list,
/// create, submit, stream, stop); that file does not compile without the chat of Trusty Assistants.
/// It repeats no request. Only text is in a body.
/// Test: `AssistantTurnTests`
struct AssistantClient: Sendable {
    /// The gateway refused the request.
    struct Refusal: Error { let status: Int }
    /// An answer that this app does not understand.
    struct Malformed: Error {}
    /// The Mac took a turn that was marked as spoken, but its receipt does not repeat the mark or names another chat (#14811).
    struct Unmarked: Error { let turn: String }
    /// In the `features` of an assistant that knows the mark (#14811).
    static let spokenFeature = "spoken_turn_v1"
    /// The `code` of a failure in the stream: the assistant is older than the mark and refused the turn (#14811).
    static let markUnsupported = "spoken_marker_unsupported"

    let session: NativeSession
    /// The app that sends the turns, one of the names in `ClientSurface` of the assistant.
    var surface = "ios"

    /// The assistant that the Mac names as `default`.
    func defaultAssistant() async throws -> String {
        struct Reply: Decodable { let `default`: String }
        let reply: Reply = try await send(["assistants"])
        guard reply.default.wholeMatch(of: /[A-Za-z0-9_-]{1,64}/) != nil else { throw Malformed() }
        return reply.default
    }

    /// Why: #14811: only an assistant that knows the mark may get one.
    /// What: reads the one entry of `assistant`, or of the default one without a name. Throws when the answer as a whole
    /// cannot be read.
    /// Test: `aClearYesGivesTheGuardOfTheServer`, `withoutTheMarkOnlyTheAppChecks`, `anUnclearListStartsNothing` of Trusty Voice for the Mac
    func spokenMark(of assistant: String?) async throws -> SpokenMark {
        struct Entry: Decodable {
            let id: String
            let mark: SpokenMark
            enum CodingKeys: CodingKey { case id, features }
            init(from decoder: any Decoder) throws {
                let fields = try decoder.container(keyedBy: CodingKeys.self)
                id = try fields.decode(String.self, forKey: .id)
                if !fields.contains(.features) {
                    mark = .unknown
                } else if let names = try? fields.decode([String].self, forKey: .features) {
                    mark = names.contains(AssistantClient.spokenFeature) ? .known : .unknown
                } else {
                    mark = .unclear
                }
            }
        }
        struct Reply: Decodable { let `default`: String; let assistants: [Entry] }
        let reply: Reply = try await send(["assistants"])
        let entries = reply.assistants.filter { $0.id == assistant ?? reply.default }
        return entries.count == 1 ? entries[0].mark : .unclear
    }

    func newChat(with assistant: String) async throws -> VoiceChat {
        struct Reply: Decodable { let id: String; let assistant: String }
        let reply: Reply = try await send(["assistants", assistant, "threads"], body: [:])
        guard reply.assistant == assistant, reply.id.wholeMatch(of: /thr_[0-9a-f]{16}/) != nil else { throw Malformed() }
        return VoiceChat(assistant: assistant, thread: reply.id)
    }

    /// Hands the turn over and returns its id. The assistant starts only when `answer` opens the stream.
    /// With `spoken` the turn is marked, and a receipt without the mark or with another chat throws `Unmarked` (#14811).
    /// Without it, a turn of the iPhone app still goes as `"input": "spoken"`: every turn of that app is heard words.
    /// The Mac app's unmarked turn stays as an older console takes it.
    func post(_ text: String, to chat: VoiceChat, spoken: Bool) async throws -> String {
        struct Marked: Encodable { let text: String; let thread_id: String; let client_surface: String; let spoken: Bool }
        struct Reply: Decodable {
            struct Thread: Decodable { let id: String }
            let turn_id: String
            let thread: Lenient<Thread>?
            let spoken: Lenient<Bool>?
        }
        let parts = ["assistants", chat.assistant, "chat", "turn"]
        var unmarked = ["text": text, "thread_id": chat.thread, "client_surface": surface]
        if surface == "ios" { unmarked["input"] = "spoken" } // #14811
        let reply: Reply = if spoken {
            try await send(parts, json: JSONEncoder().encode(Marked(text: text, thread_id: chat.thread, client_surface: surface, spoken: true)))
        } else {
            try await send(parts, body: unmarked)
        }
        guard reply.turn_id.wholeMatch(of: /turn_[0-9a-f]{16}/) != nil else { throw Malformed() }
        let isOfThisChat = reply.thread?.value?.id == chat.thread
        if spoken, !isOfThisChat || reply.spoken?.value != true { throw Unmarked(turn: reply.turn_id) }
        guard isOfThisChat else { throw Malformed() }
        return reply.turn_id
    }

    /// Runs the turn and returns the whole answer. Leaving the stream does not stop the assistant; `stop` does.
    /// `growing` gets the answer so far each time it grows. It is not finished here.
    /// With `spoken`, the refusal of an assistant that is older than the mark throws `LinkError.spokenRefused` (#14811).
    func answer(to turn: String, in chat: VoiceChat, spoken: Bool,
                growing: AsyncThrowingStream<String, any Error>.Continuation? = nil) async throws -> String {
        struct Event: Decodable { var text: String?; var error: String? }
        // The Mac sends a sign of life every 5 s, so a minute of silence means that the connection is gone.
        var request = URLRequest(url: url(["assistants", chat.assistant, "chat", "stream", turn]),
                                 cachePolicy: .reloadIgnoringLocalCacheData, timeoutInterval: 60)
        request.setValue("text/event-stream", forHTTPHeaderField: "Accept")
        let (bytes, response) = try await session.transport.bytes(for: session.signed(request))
        guard let http = response as? HTTPURLResponse else { throw Malformed() }
        guard http.statusCode == 200 else { throw Refusal(status: http.statusCode) }
        guard http.mimeType == "text/event-stream" else { throw Malformed() }
        var kind = "", text = ""
        for try await line in bytes.lines {
            if line.hasPrefix("event:") {
                kind = line.dropFirst(6).trimmingCharacters(in: .whitespaces)
            } else if line.hasPrefix("data:") {
                switch kind {
                case "chunk":
                    let new = try JSONDecoder().decode(Event.self, from: Data(line.dropFirst(5).utf8)).text ?? ""
                    text += new
                    if !new.isEmpty { growing?.yield(text) }
                case "failure":
                    // After the answer it only says that the Mac could not save it.
                    guard text.isEmpty else { return text }
                    let data = Data(line.dropFirst(5).utf8)
                    let event = try JSONDecoder().decode(Event.self, from: data)
                    if spoken, Self.isMarkRefused(data, reason: event.error ?? "") { throw LinkError.spokenRefused }
                    throw LinkError.failed(event.error ?? "no reason was given.")
                case "done":
                    // A turn that was stopped from another device ends without text.
                    guard !text.isEmpty else { throw LinkError.failed("the turn ended without an answer.") }
                    return text
                default: break
                }
                kind = ""
            }
        }
        throw Malformed()
    }

    /// Stops the assistant's work on the turn and returns the state that the Mac saved.
    func stop(_ turn: String, in chat: VoiceChat) async throws -> String {
        struct Reply: Decodable { let turn_id: String; let state: String }
        let reply: Reply = try await send(["assistants", chat.assistant, "chat", "cancel", turn], body: [:])
        guard reply.turn_id == turn else { throw Malformed() }
        return reply.state
    }

    /// The code counts. The text is for a chat server that sends no code: it hands on the console's 502 with its kind.
    /// Any other 502 there is an ordinary failure of one turn.
    private static func isMarkRefused(_ failure: Data, reason: String) -> Bool {
        struct Coded: Decodable { let code: String }
        if (try? JSONDecoder().decode(Coded.self, from: failure))?.code == markUnsupported { return true }
        return reason.contains("HTTP 502") && reason.contains("protocol_mismatch")
    }

    /// Nil for a value of another type. It does not make the receipt unreadable, because its turn must be cancelled.
    private struct Lenient<Value: Decodable>: Decodable {
        let value: Value?
        init(from decoder: any Decoder) throws { value = try? Value(from: decoder) }
    }

    private func url(_ parts: [String]) -> URL { parts.reduce(session.base) { $0.appending(path: $1) } }

    private func send<Reply: Decodable>(_ parts: [String], body: [String: String]? = nil) async throws -> Reply {
        try await send(parts, json: body.map { try JSONEncoder().encode($0) })
    }

    private func send<Reply: Decodable>(_ parts: [String], json: Data?) async throws -> Reply {
        var request = URLRequest(url: url(parts), cachePolicy: .reloadIgnoringLocalCacheData, timeoutInterval: 20)
        if let json {
            request.httpMethod = "POST"
            request.setValue("application/json", forHTTPHeaderField: "Content-Type")
            request.httpBody = json
        }
        let (data, response) = try await session.transport.data(for: session.signed(request))
        guard let http = response as? HTTPURLResponse else { throw Malformed() }
        guard (200..<300).contains(http.statusCode) else { throw Refusal(status: http.statusCode) }
        return try JSONDecoder().decode(Reply.self, from: data)
    }
}
