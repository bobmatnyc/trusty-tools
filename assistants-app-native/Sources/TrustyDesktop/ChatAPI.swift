import Foundation
import UniformTypeIdentifiers
#if os(iOS)
import UIKit
#endif

struct ThreadKey: Hashable, Codable {
    let assistant: String
    let thread: String
}

struct ThreadItem: Codable, Identifiable {
    let id: String
    let assistant: String
    var name: String
    var name_source: String? = nil
    let project: String
    let needs_user_input: Bool?
    let parent: String?
    var created: Double? = nil
    var updated: Double? = nil
    var key: ThreadKey { ThreadKey(assistant: assistant, thread: id) }
}

struct UploadedAttachment: Decodable, Sendable {
    let id: String
    let name: String
    let size: Int
}

struct DraftAttachment: Identifiable, Sendable {
    static let maxBytes = 5 * 1024 * 1024
    static let maxCount = 5
    let id = UUID()
    /// Empty for an item that came without one (#14329).
    let name: String
    let data: Data
    let type: UTType?
    /// #14350: the file was an animation; the composer says that one picture of it is sent.
    let firstFrameOnly: Bool
    var uploaded: UploadedAttachment?

    init(name: String, data: Data, type: UTType? = nil, firstFrameOnly: Bool = false) {
        self.name = name
        self.data = data
        self.type = type
        self.firstFrameOnly = firstFrameOnly
    }

    var filenameSegment: String {
        Data(uploadName.utf8).base64EncodedString().replacingOccurrences(of: "+", with: "-")
            .replacingOccurrences(of: "/", with: "_").replacingOccurrences(of: "=", with: "")
    }
}

struct TurnStep: Codable {
    let kind: String
    var name: String? = nil
    var agent: String? = nil
    var text: String? = nil
    var ms: Int? = nil
    var failed: Bool? = nil
    var state: String? = nil

    var label: String? {
        switch kind {
        case "tool": name.map { "Tool · " + $0 } ?? "Tool call"
        case "delegation", "handoff": (agent ?? name ?? text).map { "Delegation · " + $0 } ?? "Delegation"
        case "text": text
        default: nil
        }
    }
}

enum ReplyRating: String, Codable, Sendable, CaseIterable {
    case up, down
    func toggled(from current: ReplyRating?) -> ReplyRating? { self == current ? nil : self }
}

struct FeedbackReceipt: Decodable {
    let assistant: String
    let thread_id: String
    let turn_id: String
    let feedback: String

    func matches(_ key: ThreadKey, turn: String, rating: ReplyRating?) -> Bool {
        assistant == key.assistant && thread_id == key.thread && turn_id == turn
            && feedback == (rating?.rawValue ?? "none")
    }
}

struct Message: Codable, Identifiable {
    let id: String
    let fromUser: Bool
    var text: String
    var replyTurnID: String? = nil
    var attachmentNames: [String] = []
    var workedMS: Int? = nil
    var steps: [TurnStep] = []
    var submittedAt: Date? = nil
    var feedback: ReplyRating? = nil
    var unfinished: Bool? = nil
    /// #14331: the question the server stored on this reply.
    var request: OwnerRequest? = nil
    /// #14492: whose text this is, when it belongs to no turn; see `SavedPost`.
    var posted: String? = nil
    var submissionLabel: String? {
        posted != nil ? nil : submittedAt.map { "Submitted " + $0.formatted(date: .abbreviated, time: .standard) }
    }
}

struct SavedTurn: Decodable {
    let turn_id: String
    let text: String
    let reply: String
    let state: String?
    var files: [ProducedFile]? = nil
    let attachments: [UploadedAttachment]?
    var at: Double? = nil
    var worked_ms: Int? = nil
    var work: [TurnStep]? = nil
    var result: String? = nil
    var feedback: ReplyRating? = nil
    var request: SavedRequest? = nil
    var messages: [Message] {
        var result = [Message(id: turn_id + ".user", fromUser: true, text: text,
                              attachmentNames: attachments?.map(\.name) ?? [], submittedAt: at.map(Date.init(timeIntervalSince1970:)))]
        if !reply.isEmpty {
            result.append(Message(id: turn_id, fromUser: false, text: self.result ?? reply, replyTurnID: turn_id, workedMS: worked_ms, steps: work ?? [],
                                  feedback: feedback, unfinished: state != nil && state != "done", request: request?.value))
        }
        if state == "failed" || (state == "open" && reply.isEmpty) {
            result.append(Message(id: turn_id + ".status", fromUser: false,
                                  text: state == "open" ? "Awaiting a saved reply." : "Reply failed."))
        }
        return result
    }
}

struct ChatError: LocalizedError {
    let errorDescription: String?
    init(_ message: String) { errorDescription = message }
}

struct ChatAPI {
    let session: NativeSession
    /// The waits between the tries to open one reply stream.
    var streamPauses: [Duration] = [.milliseconds(500), .seconds(1), .seconds(2)]
    struct Agents: Decodable {
        let `default`: String
        let label: String?
        let backend: String?
    }
    struct Directory: Decodable {
        let threads: [ThreadItem]
        let assistants: [String]
        let projects: [WorkspaceProject]?
    }
    struct Receipt: Decodable {
        let turn_id: String
        let thread: ThreadItem
        var request: SavedRequest?
        #if os(iOS)
        var bedrock_request: DeviceBedrockRequest?
        var model_id: String?
        var expires_at: String?
        #endif
    }
    struct StopReceipt: Decodable { let turn_id: String; let state: String }
    struct Event: Decodable { let text: String?; let error: String?; let name: String?; let state: String?; var agent: String? = nil; var ms: Int? = nil }

    private func url(_ parts: [String]) -> URL {
        parts.reduce(session.base) { $0.appendingPathComponent($1) }
    }

    private func json<T: Decodable>(_ parts: [String], body: [String: String]? = nil) async throws -> T {
        try await request(parts, data: body.map { try JSONEncoder().encode($0) }, type: "application/json")
    }

    private func request<T: Decodable>(_ parts: [String], data: Data?, type: String) async throws -> T {
        var request = URLRequest(url: url(parts), cachePolicy: .reloadIgnoringLocalCacheData)
        if let data {
            request.httpMethod = "POST"
            request.setValue(type, forHTTPHeaderField: "Content-Type")
            request.httpBody = data
        }
        let (data, response) = try await session.transport.data(for: session.signed(request))
        guard let http = response as? HTTPURLResponse, (200..<300).contains(http.statusCode) else {
            let reason = try? JSONDecoder().decode(Event.self, from: data).error
            if reason == "owner_required" { throw ChatError("Couldn’t verify this Mac. Lock and unlock Trusty Assistants, then try again.") }
            throw ChatError(reason ?? "TA refused the request.")
        }
        return try JSONDecoder().decode(T.self, from: data)
    }

    func warmRunner(_ assistant: String) async throws {
        struct Readiness: Decodable { let ready: Bool }
        let result: Readiness = try await request(["assistants", assistant, "runner", "warm"], data: Data(), type: "application/json")
        guard result.ready else { throw ChatError("Assistant runner unavailable.") }
    }

    #if os(macOS)
    func usage() async throws -> UsageReport {
        try await json(["usage"], body: ["zone": TimeZone.current.identifier])
    }
    #endif

    /// Only these assistants have the knowledge routes; the gateway refuses any other name (#14391).
    static func offersOKG(_ assistant: String) -> Bool {
        assistant != "settings" && assistant.wholeMatch(of: /[A-Za-z0-9_-]{1,64}/) != nil
    }

    func agents() async throws -> Agents { try await json(["assistants"]) }
    func directory() async throws -> Directory { try await json(["threads"]) }
    func history(_ key: ThreadKey) async throws -> History {
        try await json(["assistants", key.assistant, "threads", key.thread])
    }
    func create(_ assistant: String, branch: (parent: String, turn: String)? = nil) async throws -> ThreadItem {
        let body = branch.map { ["parent": $0.parent, "from_turn": $0.turn, "from_part": "reply", "origin": "branch"] } ?? [:]
        return try await json(["assistants", assistant, "threads"], body: body)
    }
    func projects(_ assistant: String) async throws -> [String] {
        struct Projects: Decodable { let projects: [String] }
        let list: Projects = try await json(["assistants", assistant, "projects"])
        return list.projects
    }

    func rate(_ key: ThreadKey, turn: String, rating: ReplyRating?) async throws {
        let receipt: FeedbackReceipt = try await json(
            ["assistants", key.assistant, "threads", key.thread, "feedback"],
            body: ["turn_id": turn, "feedback": rating?.rawValue ?? "none"])
        guard receipt.matches(key, turn: turn, rating: rating) else {
            throw ChatError("Couldn’t confirm the feedback.")
        }
    }

    func move(_ key: ThreadKey, to project: String) async throws -> ThreadItem {
        let item: ThreadItem = try await json(["assistants", key.assistant, "threads", key.thread, "project"], body: ["project": project])
        guard item.key == key, item.project == project else { throw ChatError("Trusty couldn’t confirm the thread move. Refresh to check.") }
        return item
    }

    func delete(_ key: ThreadKey) async throws {
        struct Receipt: Decodable { let deleted: String }
        let result: Receipt = try await json(["assistants", key.assistant, "threads", key.thread, "delete"], body: [:])
        guard result.deleted == key.thread else { throw ChatError("Unexpected thread in deletion response.") }
    }

    func rename(_ key: ThreadKey, to name: String) async throws -> ThreadItem {
        let item: ThreadItem = try await json(["assistants", key.assistant, "threads", key.thread, "name"], body: ["name": name])
        guard item.key == key else { throw ChatError("Unexpected thread in rename response.") }
        return item
    }

    func upload(_ file: DraftAttachment, to key: ThreadKey) async throws -> UploadedAttachment {
        let result: UploadedAttachment = try await request(["assistants", key.assistant, "chat", "attach", file.filenameSegment],
                                                            data: file.data, type: "application/octet-stream")
        guard !result.id.isEmpty, result.size == file.data.count else {
            throw ChatError("TA returned an incomplete attachment receipt.")
        }
        return result
    }

    /// How the owner gave a turn. Only a `typed` yes grants with no Touch ID; a `spoken` one grants nothing (#14811).
    enum TurnInput: String, Encodable { case typed, spoken }

    struct TurnSubmission: Encodable {
        let text: String
        let thread_id: String
        let attachments: [String]
        let client_surface: String
        let input: TurnInput // #14811: every turn carries its mark; the server refuses a spoken approval
        var device_inference: String? = nil
    }

    @MainActor
    static var clientSurface: String {
        #if os(iOS)
        switch UIDevice.current.userInterfaceIdiom {
        case .phone: "iphone"
        case .pad: "ipad"
        default: "ios"
        }
        #else
        "macos"
        #endif
    }

    @MainActor
    func submit(_ text: String, to key: ThreadKey, attachments: [String] = [], input: TurnInput) async throws -> Receipt {
        var body = TurnSubmission(text: text, thread_id: key.thread, attachments: attachments,
                                  client_surface: Self.clientSurface, input: input)
        #if os(iOS)
        // The first device protocol is text-only. Normal Izzie chats retain tools
        // on the Bedrock runner unless the user chooses direct text-only turns.
        if key.assistant == "izzie", attachments.isEmpty,
           UserDefaults.standard.bool(forKey: "deviceBedrockTextOnly") {
            body.device_inference = "bedrock-converse-v1"
        }
        #endif
        return try await request(["assistants", key.assistant, "chat", "turn"],
                                 data: JSONEncoder().encode(body), type: "application/json")
    }

    /// #14331: the web page's own routes. The server checks the values, writes the owner turn and marks the request.
    func answer(_ key: ThreadKey, turn: String, request id: String, values: [String: OwnerRequest.Value], token: String? = nil) async throws -> Receipt {
        struct Answer: Encodable { let id: String; let values: [String: OwnerRequest.Value]; let token: String? }
        return try await request(requestPath(key, turn) + ["answer"], data: JSONEncoder().encode(Answer(id: id, values: values, token: token)),
                                 type: "application/json")
    }

    struct Claim: Decodable { let token: String; let request: SavedRequest }

    /// #14459: makes this device the only one that may run the shortcut. The same device gets the same token again.
    func claim(_ key: ThreadKey, turn: String, request id: String, device: String) async throws -> Claim {
        try await json(requestPath(key, turn) + ["claim"], body: ["id": id, "device": device])
    }

    /// Gives a claim back; only for a shortcut that was never opened.
    func release(_ key: ThreadKey, turn: String, request id: String, token: String) async throws -> OwnerRequest? {
        struct Body: Encodable { let id: String; let token: String; let started = false }
        struct Released: Decodable { let request: SavedRequest }
        let result: Released = try await request(requestPath(key, turn) + ["release"], data: JSONEncoder().encode(Body(id: id, token: token)),
                                                 type: "application/json")
        return result.request.value
    }

    /// Sends the stored result of a shortcut to the assistant again.
    func resend(_ key: ThreadKey, turn: String, request id: String) async throws -> Receipt {
        try await json(requestPath(key, turn) + ["resend"], body: ["id": id])
    }

    func dismiss(_ key: ThreadKey, turn: String, request id: String) async throws -> OwnerRequest? {
        struct Dismissal: Decodable { let request: SavedRequest }
        let result: Dismissal = try await json(requestPath(key, turn) + ["dismiss"], body: ["id": id])
        return result.request.value
    }

    private func requestPath(_ key: ThreadKey, _ turn: String) -> [String] {
        ["assistants", key.assistant, "threads", key.thread, "turns", turn, "request"]
    }

    func stop(_ turn: String, in key: ThreadKey) async throws -> StopReceipt {
        try await json(["assistants", key.assistant, "chat", "cancel", turn], body: [:])
    }

    func stream(_ receipt: Receipt, update: @MainActor @Sendable (String, Event) -> Void) async throws {
        #if os(iOS)
        if let first = receipt.bedrock_request {
            try await runDeviceTurn(receipt, first: first, update: update)
            return
        }
        #endif
        let endpoint = url(["assistants", receipt.thread.assistant, "chat", "stream", receipt.turn_id])
        var request = URLRequest(url: endpoint, cachePolicy: .reloadIgnoringLocalCacheData, timeoutInterval: 300)
        request.setValue("text/event-stream", forHTTPHeaderField: "Accept")
        request.setValue("1", forHTTPHeaderField: "X-TA-Progress")
        let opened = try await openStream(request)
        // Also for a stream that the Mac gave out before: the turn started.
        await update("connected", Event(text: nil, error: nil, name: nil, state: nil))
        guard let bytes = opened else { throw LostStream() }
        // TA emits one JSON data line per named event.
        var kind = ""
        for try await line in bytes.lines {
            if line.hasPrefix("event:") {
                kind = line.dropFirst(6).trimmingCharacters(in: .whitespaces)
            } else if line.hasPrefix("data:") {
                let event = try JSONDecoder().decode(Event.self, from: Data(line.dropFirst(5).utf8))
                if kind == "failure" { throw ChatError(event.error ?? "TA reported a failed turn.") }
                if kind == "done" { return }
                await update(kind, event)
                kind = ""
            }
        }
        throw LostStream()
    }
}

extension ChatAPI {
    func prepareSpeech() async {
        var request = URLRequest(url: session.base.appending(path: "speech/prepare"), timeoutInterval: 3)
        request.httpMethod = "POST"
        guard let signed = try? session.signed(request) else { return }
        _ = try? await session.transport.data(for: signed)
    }

    /// Throws after the last audio when the server left a part out, as when it breaks off (#14217).
    /// Decode audio on the transport executor. Only playback and its controls need the main actor.
    func speak(_ text: String, receive: @MainActor @Sendable (Data) async throws -> Void) async throws {
        var request = URLRequest(url: session.base.appending(path: "speech"),
                                 cachePolicy: .reloadIgnoringLocalCacheData, timeoutInterval: 65)
        request.httpMethod = "POST"
        request.setValue("application/json", forHTTPHeaderField: "Content-Type")
        request.httpBody = try JSONEncoder().encode(["text": text])
        let (bytes, response) = try await session.transport.bytes(for: session.signed(request))
        guard let http = response as? HTTPURLResponse else { throw ChatError("Couldn’t connect to voice playback.") }
        struct Frame: Decodable { let audio: Data?; let done: Bool?; let error: String?; let skipped: Int? }
        try await withTaskCancellationHandler {
            var leftOut = false
            for try await line in bytes.lines where !line.isEmpty {
                try Task.checkCancellation()
                let frame = try JSONDecoder().decode(Frame.self, from: Data(line.utf8))
                if let error = frame.error { throw ChatError(error) }
                guard http.statusCode == 200, http.mimeType == "application/x-ndjson" else { throw ChatError("Voice playback is unavailable.") }
                if let audio = frame.audio { try await receive(audio) }
                if frame.skipped != nil { leftOut = true } // The passages after it still come.
                if frame.done == true {
                    if leftOut { throw ChatError(UnspokenReply.part) }
                    return
                }
            }
            throw ChatError("The voice stream ended early. Try reading the reply again.")
        } onCancel: {
            bytes.task.cancel()
        }
    }
}

/// Why: #14217: one part that fails must not end a spoken reply, and a server that is away must not get one try per part.
/// What: the rule and the messages that the iPhone and the Mac share. A part that gave some audio is no failure here.
/// Test: `PhoneSpeechOutputTests`, `ReplySpeechTests`.
enum UnspokenReply {
    /// This many parts in a row without any audio end the reply.
    static let failureLimit = 3
    static let part = "Part of this reply was not spoken. The full text is in the chat."
    /// Speech gave up: `begun` tells whether any of the reply was spoken. Of a speech error only the first sentence
    /// shows; the second one is advice for a single request, such as "Try again shortly."
    static func rest(begun: Bool, _ problem: any Error) -> String {
        var reason = problem.localizedDescription
        if problem is ChatError, let end = reason.range(of: ". ") { reason = String(reason[..<end.lowerBound]) + "." }
        return (begun ? "The rest of this reply was not spoken. " : "This reply was not spoken. ") + reason
    }
}
