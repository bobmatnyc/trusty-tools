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
        let bedrock_request: DeviceBedrockRequest?
        let committed: Bool?
        let turn_id: String?
    }

    func runDeviceTurn(_ receipt: Receipt, first: DeviceBedrockRequest,
                       update: @MainActor @Sendable (String, Event) -> Void) async throws {
        struct Reply: Decodable {
            struct Output: Decodable {
                struct Message: Decodable {
                    struct Block: Decodable { let text: String? }
                    let content: [Block]
                }
                let message: Message
            }
            let output: Output
            let stopReason: String
        }
        let config = URLSessionConfiguration.ephemeral
        config.httpCookieStorage = nil
        config.urlCredentialStorage = nil
        let provider = URLSession(configuration: config, delegate: BedrockRedirectPolicy(), delegateQueue: nil)
        defer { provider.invalidateAndCancel() }
        guard receipt.model_id == "us.anthropic.claude-sonnet-4-6",
              let expiry = receipt.expires_at, let deadline = try? Date(expiry, strategy: .iso8601),
              deadline > Date() else { throw ChatError("The Bedrock request has expired or names an unexpected model.") }
        var envelope = first
        for round in 1...8 {
            try Task.checkCancellation()
            let (data, response) = try await provider.data(for: envelope.request())
            guard let http = response as? HTTPURLResponse, data.count <= 1024 * 1024 else {
                throw ChatError("Invalid Bedrock response.")
            }
            let resultURL = session.base.appending(components: "assistants", receipt.thread.assistant, "chat", "turn", receipt.turn_id, "bedrock-result")
            var result = URLRequest(url: resultURL, timeoutInterval: 90)
            result.httpMethod = "POST"
            result.setValue("application/json", forHTTPHeaderField: "Content-Type")
            result.setValue(String(round), forHTTPHeaderField: "X-TA-Bedrock-Round")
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
            let reply = try JSONDecoder().decode(Reply.self, from: data)
            guard step.turn_id == receipt.turn_id else { throw ChatError("Unexpected Bedrock turn receipt.") }
            if step.committed == true, step.bedrock_request == nil, reply.stopReason != "tool_use" {
                let text = reply.output.message.content.compactMap(\.text).joined(separator: "\n")
                guard !text.isEmpty else { throw ChatError("Bedrock returned an empty reply.") }
                await update("chunk", Event(text: text, error: nil, name: nil, state: nil))
                return
            }
            guard step.committed != true, reply.stopReason == "tool_use", let next = step.bedrock_request else {
                throw ChatError("The Mac returned an incomplete Bedrock turn.")
            }
            envelope = next
        }
        throw ChatError("Bedrock reached the tool-call limit.")
    }
}
