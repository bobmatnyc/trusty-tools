import Foundation

/// Carries one Mac-signed Converse operation. Device authentication only goes to TA.
struct DeviceBedrockRequest: Decodable, Sendable {
    let url: URL
    let headers: [String: String]
    let body: Data

    func request() throws -> URLRequest {
        guard let components = URLComponents(url: url, resolvingAgainstBaseURL: false),
              components.scheme == "https",
              let host = components.host,
              ["bedrock-runtime.us-east-1.amazonaws.com", "bedrock-runtime.us-west-2.amazonaws.com"].contains(host),
              components.port == nil, components.user == nil, components.password == nil,
              components.query == nil, components.fragment == nil,
              components.percentEncodedPath == "/model/us.anthropic.claude-sonnet-4-6/converse",
              !body.isEmpty, body.count <= 8 * 1024 * 1024,
              headers.contains(where: { $0.key.lowercased() == "authorization" && $0.value.hasPrefix("AWS4-HMAC-SHA256 ") })
        else { throw ChatError("Invalid Bedrock request from the paired Mac.") }
        var request = URLRequest(url: url, cachePolicy: .reloadIgnoringLocalCacheData, timeoutInterval: 90)
        request.httpMethod = "POST"
        request.httpBody = body
        request.allHTTPHeaderFields = headers
        return request
    }
}

private final class BedrockRedirectPolicy: NSObject, URLSessionTaskDelegate {
    func urlSession(_ session: URLSession, task: URLSessionTask,
                    willPerformHTTPRedirection response: HTTPURLResponse, newRequest request: URLRequest,
                    completionHandler: @escaping @Sendable (URLRequest?) -> Void) {
        completionHandler(nil)
    }
}

extension ChatAPI {
    struct BedrockRound: Decodable {
        let reply: String?
        let committed: Bool?
        let turn_id: String?
    }

    func runDeviceTurn(_ receipt: Receipt, first: DeviceBedrockRequest,
                       update: @MainActor @Sendable (String, Event) -> Void) async throws {
        let config = URLSessionConfiguration.ephemeral
        config.httpCookieStorage = nil
        config.urlCredentialStorage = nil
        let provider = URLSession(configuration: config, delegate: BedrockRedirectPolicy(), delegateQueue: nil)
        defer { provider.invalidateAndCancel() }
        guard receipt.model_id == "us.anthropic.claude-sonnet-4-6",
              let expiry = receipt.expires_at, let deadline = try? Date(expiry, strategy: .iso8601),
              deadline > Date() else { throw ChatError("The Bedrock request has expired or names an unexpected model.") }
        try Task.checkCancellation()
        try session.authority.requireUnlocked() // #13125: this request does not go through the session's transport.
        let request = try first.request()
        let start = ContinuousClock.now
        await update("inference", Event(text: nil, error: nil, name: nil, state: "running"))
        let (data, response) = try await provider.data(for: request)
        let elapsed = start.duration(to: .now).components
        guard let http = response as? HTTPURLResponse, data.count <= 1024 * 1024 else {
            throw ChatError("Invalid Bedrock response.")
        }
        let ms = Int(elapsed.seconds) * 1000 + Int(elapsed.attoseconds / 1_000_000_000_000_000)
        await update("inference", Event(text: nil, error: nil, name: nil,
                                        state: (200..<300).contains(http.statusCode) ? "done" : "failed", ms: ms))
        let resultURL = session.base.appending(components: "assistants", receipt.thread.assistant, "chat", "turn", receipt.turn_id, "bedrock-result")
        var result = URLRequest(url: resultURL, timeoutInterval: 90)
        result.httpMethod = "POST"
        result.setValue("application/json", forHTTPHeaderField: "Content-Type")
        result.setValue("1", forHTTPHeaderField: "X-TA-Bedrock-Round")
        result.setValue(String(http.statusCode), forHTTPHeaderField: "X-TA-Bedrock-Status")
        result.httpBody = data
        let saved: Data
        let status: URLResponse
        do {
            (saved, status) = try await session.transport.data(for: session.signed(result))
        } catch let error as URLError where [.timedOut, .networkConnectionLost].contains(error.code) {
            try Task.checkCancellation()
            (saved, status) = try await session.transport.data(for: session.signed(result))
        }
        guard http.statusCode == 200 else {
            throw ChatError("Bedrock declined the chat request (HTTP " + String(http.statusCode) + ").")
        }
        guard let status = status as? HTTPURLResponse, status.statusCode == 200 else {
            throw ChatError("The Mac could not accept this Bedrock result. Reload the thread to check the turn.")
        }
        let step = try JSONDecoder().decode(BedrockRound.self, from: saved)
        guard step.turn_id == receipt.turn_id else { throw ChatError("Unexpected Bedrock turn receipt.") }
        guard step.committed == true else { throw ChatError("The Mac could not save this turn.") }
        let shown: String
        if let reply = step.reply {
            shown = reply
        } else {
            let history = try await history(receipt.thread.key)
            guard let saved = history.turns.first(where: { $0.turn_id == receipt.turn_id && $0.state == "done" }) else {
                throw ChatError("Couldn’t load the saved Bedrock reply.")
            }
            shown = saved.result ?? saved.reply
        }
        if !shown.isEmpty {
            await update("chunk", Event(text: shown, error: nil, name: nil, state: nil))
        }
    }
}
