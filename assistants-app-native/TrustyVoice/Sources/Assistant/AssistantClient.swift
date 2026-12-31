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

    func newChat(with assistant: String) async throws -> VoiceChat {
        struct Reply: Decodable { let id: String; let assistant: String }
        let reply: Reply = try await send(["assistants", assistant, "threads"], body: [:])
        guard reply.assistant == assistant, reply.id.wholeMatch(of: /thr_[0-9a-f]{16}/) != nil else { throw Malformed() }
        return VoiceChat(assistant: assistant, thread: reply.id)
    }

    /// Hands the turn over and returns its id. The assistant starts only when `answer` opens the stream.
    func post(_ text: String, to chat: VoiceChat) async throws -> String {
        struct Reply: Decodable { struct Thread: Decodable { let id: String }; let turn_id: String; let thread: Thread }
        let reply: Reply = try await send(["assistants", chat.assistant, "chat", "turn"],
                                          body: ["text": text, "thread_id": chat.thread, "client_surface": surface])
        guard reply.thread.id == chat.thread, reply.turn_id.wholeMatch(of: /turn_[0-9a-f]{16}/) != nil else { throw Malformed() }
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

    private func url(_ parts: [String]) -> URL { parts.reduce(session.base) { $0.appending(path: $1) } }

    private func send<Reply: Decodable>(_ parts: [String], body: [String: String]? = nil) async throws -> Reply {
        var request = URLRequest(url: url(parts), cachePolicy: .reloadIgnoringLocalCacheData, timeoutInterval: 20)
        if let body {
            request.httpMethod = "POST"
            request.setValue("application/json", forHTTPHeaderField: "Content-Type")
            request.httpBody = try JSONEncoder().encode(body)
        }
        let (data, response) = try await session.transport.data(for: session.signed(request))
        guard let http = response as? HTTPURLResponse else { throw Malformed() }
        guard (200..<300).contains(http.statusCode) else { throw Refusal(status: http.statusCode) }
        return try JSONDecoder().decode(Reply.self, from: data)
    }
}
