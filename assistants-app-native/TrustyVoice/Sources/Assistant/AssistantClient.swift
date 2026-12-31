import Foundation

/// The chat on the Mac that this app talks in.
struct VoiceChat: Equatable, Sendable {
    let assistant: String
    let thread: String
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
    /// The Mac took a turn that was marked as spoken, but its receipt does not repeat the mark (#14811).
    struct Unmarked: Error { let turn: String }
    /// In the `features` of an assistant that knows the mark (#14811).
    static let spokenFeature = "spoken_turn_v1"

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

    /// Why: #14811: an assistant that does not know the mark would take a spoken "yes" for a typed one.
    /// What: true only when the entry of `assistant`, or of the default one without a name, has the mark in a list of
    /// strings. Throws when the answer as a whole cannot be read.
    /// Test: `onlyAClearYesAllowsAConversation` of Trusty Voice for the Mac
    func knowsSpokenTurns(_ assistant: String?) async throws -> Bool {
        struct Entry: Decodable {
            let id: String
            let features: [String]
            enum CodingKeys: CodingKey { case id, features }
            init(from decoder: any Decoder) throws {
                let fields = try decoder.container(keyedBy: CodingKeys.self)
                id = try fields.decode(String.self, forKey: .id)
                features = (try? fields.decode([String].self, forKey: .features)) ?? []
            }
        }
        struct Reply: Decodable { let `default`: String; let assistants: [Entry] }
        let reply: Reply = try await send(["assistants"])
        let entries = reply.assistants.filter { $0.id == assistant ?? reply.default }
        return entries.count == 1 && entries[0].features.contains(Self.spokenFeature)
    }

    func newChat(with assistant: String) async throws -> VoiceChat {
        struct Reply: Decodable { let id: String; let assistant: String }
        let reply: Reply = try await send(["assistants", assistant, "threads"], body: [:])
        guard reply.assistant == assistant, reply.id.wholeMatch(of: /thr_[0-9a-f]{16}/) != nil else { throw Malformed() }
        return VoiceChat(assistant: assistant, thread: reply.id)
    }

    /// Hands the turn over and returns its id. The assistant starts only when `answer` opens the stream.
    /// With `spoken` the turn is marked, and a receipt without the mark throws `Unmarked` (#14811).
    func post(_ text: String, to chat: VoiceChat, spoken: Bool = false) async throws -> String {
        struct Marked: Encodable { let text: String; let thread_id: String; let client_surface: String; let spoken: Bool }
        struct Reply: Decodable { struct Thread: Decodable { let id: String }; let turn_id: String; let thread: Thread; let spoken: Echo? }
        let parts = ["assistants", chat.assistant, "chat", "turn"]
        let reply: Reply = if spoken {
            try await send(parts, json: JSONEncoder().encode(Marked(text: text, thread_id: chat.thread, client_surface: surface, spoken: true)))
        } else {
            try await send(parts, body: ["text": text, "thread_id": chat.thread, "client_surface": surface])
        }
        guard reply.thread.id == chat.thread, reply.turn_id.wholeMatch(of: /turn_[0-9a-f]{16}/) != nil else { throw Malformed() }
        if spoken, reply.spoken?.isTrue != true { throw Unmarked(turn: reply.turn_id) }
        return reply.turn_id
    }

    /// Runs the turn and returns the whole answer. Leaving the stream does not stop the assistant; `stop` does.
    /// `growing` gets the answer so far each time it grows. It is not finished here.
    func answer(to turn: String, in chat: VoiceChat,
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
                    let event = try JSONDecoder().decode(Event.self, from: Data(line.dropFirst(5).utf8))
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

    /// Any JSON value. Only `true` counts, and another type does not make the receipt unreadable: its turn must be cancelled.
    private struct Echo: Decodable {
        let isTrue: Bool
        init(from decoder: any Decoder) throws { isTrue = (try? decoder.singleValueContainer().decode(Bool.self)) == true }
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
