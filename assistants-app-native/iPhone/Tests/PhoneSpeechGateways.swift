import Foundation
import os

/// Answers nothing; the speech source in these tests is made up.
final class NoGateway: URLProtocol, @unchecked Sendable {
    override class func canInit(with request: URLRequest) -> Bool { true }
    override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }
    override func startLoading() { client?.urlProtocol(self, didFailWithError: URLError(.notConnectedToInternet)) }
    override func stopLoading() {}
}

/// Accepts one made-up turn and streams the start of its reply; the test decides how the stream ends.
final class BrokenReplyGateway: URLProtocol, @unchecked Sendable {
    static let firstText = "1 is first. 2 is sec"
    /// The text received before the break.
    static let text = OSAllocatedUnfairLock(initialState: firstText)
    /// Whether the Stop request fails, as it does without a connection.
    static let stopFails = OSAllocatedUnfairLock(initialState: false)
    private static let stream = OSAllocatedUnfairLock<BrokenReplyGateway?>(initialState: nil)
    override class func canInit(with request: URLRequest) -> Bool { true }
    override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }
    override func stopLoading() {}
    override func startLoading() {
        let path = request.url!.path
        if path.hasSuffix("/chat/turn") {
            answer("application/json", #"{"turn_id":"t1","thread":{"id":"thread","assistant":"sample","name":"Sample","project":""}}"#)
            client?.urlProtocolDidFinishLoading(self)
        } else if path.contains("/chat/cancel/"), !Self.stopFails.withLock({ $0 }) {
            answer("application/json", #"{"turn_id":"t1","state":"cancelling"}"#)
            client?.urlProtocolDidFinishLoading(self)
        } else if path.contains("/chat/stream/") {
            Self.stream.withLock { $0 = self }
            let text = Self.text.withLock { $0 }
            answer("text/event-stream", """
            event: progress
            data: {"state":"reply_received"}

            event: chunk
            data: {"text":"\(text)"}


            """)
        } else { client?.urlProtocol(self, didFailWithError: URLError(.notConnectedToInternet)) }
    }
    private func answer(_ type: String, _ body: String) {
        let response = HTTPURLResponse(url: request.url!, statusCode: 200, httpVersion: nil, headerFields: ["Content-Type": type])!
        client?.urlProtocol(self, didReceive: response, cacheStoragePolicy: .notAllowed)
        client?.urlProtocol(self, didLoad: Data(body.utf8))
    }
    /// Streams more of the reply.
    static func more(_ text: String) {
        guard let open = stream.withLock({ $0 }) else { return }
        open.client?.urlProtocol(open, didLoad: Data("event: chunk\ndata: {\"text\":\"\(text)\"}\n\n".utf8))
    }
    static func breakOff() {
        let open = stream.withLock { value in defer { value = nil }; return value }
        guard let open else { return }
        open.client?.urlProtocol(open, didFailWithError: URLError(.networkConnectionLost))
    }
}

/// Answers each speech request with the next made-up stream; any other request fails.
final class SpeechStreamGateway: URLProtocol, @unchecked Sendable {
    static let answers = OSAllocatedUnfairLock<[[String]]>(initialState: [])
    /// One stream line with 100 samples of `value`.
    static func audio(_ value: Int16) -> String {
        let data = [Int16](repeating: value.littleEndian, count: 100).withUnsafeBytes { Data($0) }
        return "{\"audio\":\"\(data.base64EncodedString())\"}"
    }
    override class func canInit(with request: URLRequest) -> Bool { true }
    override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }
    override func stopLoading() {}
    override func startLoading() {
        guard request.url!.path.hasSuffix("/speech"),
              let lines = Self.answers.withLock({ $0.isEmpty ? nil : $0.removeFirst() }) else {
            client?.urlProtocol(self, didFailWithError: URLError(.notConnectedToInternet))
            return
        }
        let response = HTTPURLResponse(url: request.url!, statusCode: 200, httpVersion: nil,
                                       headerFields: ["Content-Type": "application/x-ndjson"])!
        client?.urlProtocol(self, didReceive: response, cacheStoragePolicy: .notAllowed)
        client?.urlProtocol(self, didLoad: Data(lines.map { $0 + "\n" }.joined().utf8))
        client?.urlProtocolDidFinishLoading(self)
    }
}
