import CryptoKit
import Foundation
import LocalAuthentication
import os
#if os(macOS)
@testable import GatewayLink
#else
@testable import TrustyVoice
#endif

/// Why: no test may reach a real Mac, so a whole gateway is played inside the app process.
/// What: `URLProtocol` that answers from `handle` and notes each request with its body. Each test has its own
/// host, so tests that run at the same time do not mix.
final class FakeMac: Sendable {
    enum Reply: Sendable {
        case json(Int, String), stream(String), fail(URLError.Code)
        /// As `json`, after 1 s.
        case late(Int, String)
        /// Status 200 with this type, in these pieces. Without `ends` the answer stays open.
        case pieces(String, [Data], ends: Bool)
        /// Never answers.
        case silence
    }
    /// `route` is the path with `*` for the id of the turn.
    struct Request: Sendable { let method: String; let path: String; let route: String; let turn: String?; let body: Data; let headers: [String: String] }
    private struct State { var requests: [Request] = []; var turns = 0; var replies: [String: Reply] = [:]; var closed: [String] = [] }

    static let handle = String(repeating: "a", count: 64)
    static let thread = "thr_0123456789abcdef"
    /// Each post gets the next number. `TURN` in a reply stands for the id of the turn.
    static func turn(_ number: Int) -> String { "turn_" + String(format: "%016x", number) }
    static let turnPath = "/api/assistants/izzie/chat/turn"
    static let streamPath = "/api/assistants/izzie/chat/stream/*"
    static let cancelPath = "/api/assistants/izzie/chat/cancel/*"

    let host = UUID().uuidString.lowercased() + ".invalid"
    private let state = OSAllocatedUnfairLock(initialState: State())
    private static let all = OSAllocatedUnfairLock(initialState: [String: FakeMac]())

    init() {
        self["/mobile/enroll"] = .json(200, #"{"identity":"mac"}"#)
        self["/mobile/challenge"] = .json(200, #"{"challenge":"\#(Self.handle)"}"#)
        self["/mobile/session"] = .json(200, #"{"session":"\#(Self.handle)","identity":"mac"}"#)
        self["/api/assistants"] = .json(200, #"{"default":"izzie","assistants":[]}"#)
        self["/api/assistants/izzie/threads"] = .json(200, #"{"id":"\#(Self.thread)","assistant":"izzie","name":"New thread"}"#)
        self[Self.turnPath] = .json(200, #"{"turn_id":"TURN","attachments":[],"thread":{"id":"\#(Self.thread)"}}"#)
        self[Self.streamPath] = .stream("event: keepalive\ndata: {}\n\nevent: chunk\ndata: {\"text\": \"It is noon.\"}\n\nevent: done\ndata: {}\n\n")
        self[Self.cancelPath] = .json(200, #"{"turn_id":"TURN","state":"interrupted"}"#)
        Self.all.withLock { $0[host] = self }
    }

    subscript(path: String) -> Reply? {
        get { state.withLock { $0.replies[path] } }
        set { state.withLock { $0.replies[path] = newValue } }
    }
    var requests: [Request] { state.withLock { $0.requests } }
    func count(_ path: String) -> Int { requests.filter { $0.route == path }.count }
    /// How often the loading of this path has ended, also by a cancel.
    func closed(_ path: String) -> Int { state.withLock { $0.closed.filter { $0 == path }.count } }
    /// The turns that a request of this route names, in their order.
    func turns(_ route: String) -> [String] { requests.filter { $0.route == route }.compactMap(\.turn) }
    func code(token: String = String(repeating: "b", count: 64)) -> String { "trustypair://pair?origin=https://\(host)&token=\(token)" }

    static func configuration() -> URLSessionConfiguration {
        let configuration = URLSessionConfiguration.ephemeral
        configuration.protocolClasses = [Wire.self]
        return configuration
    }

    private final class Wire: URLProtocol, @unchecked Sendable {
        override class func canInit(with request: URLRequest) -> Bool { true }
        override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }
        override func stopLoading() {
            guard let url = request.url, let mac = FakeMac.all.withLock({ $0[url.host() ?? ""] }) else { return }
            mac.state.withLock { $0.closed.append(url.path()) }
        }
        override func startLoading() {
            guard let url = request.url, let mac = FakeMac.all.withLock({ $0[url.host() ?? ""] }) else {
                client?.urlProtocol(self, didFailWithError: URLError(.cannotFindHost))
                return
            }
            var body = request.httpBody ?? Data()
            if let input = request.httpBodyStream {
                input.open()
                var buffer = [UInt8](repeating: 0, count: 4096)
                while case let count = input.read(&buffer, maxLength: buffer.count), count > 0 { body.append(contentsOf: buffer[..<count]) }
                input.close()
            }
            let path = url.path(), method = request.httpMethod ?? "GET", headers = request.allHTTPHeaderFields ?? [:]
            let sent = body
            let (reply, turn) = mac.state.withLock { state in
                var turn = path.split(separator: "/").last.map(String.init).flatMap { $0.hasPrefix("turn_") ? $0 : nil }
                let route = turn.map { path.dropLast($0.count) + "*" } ?? path
                if route == FakeMac.turnPath {
                    state.turns += 1
                    turn = FakeMac.turn(state.turns)
                }
                state.requests.append(Request(method: method, path: path, route: route, turn: turn, body: sent, headers: headers))
                return (state.replies[route] ?? .json(404, "{}"), turn)
            }
            func answer(_ status: Int, _ type: String, _ text: String) {
                self.answer(url, status, type, text.replacingOccurrences(of: "TURN", with: turn ?? ""))
            }
            switch reply {
            case .silence: break
            case .fail(let code): client?.urlProtocol(self, didFailWithError: URLError(code))
            case .json(let status, let text): answer(status, "application/json", text)
            case .late(let status, let text):
                DispatchQueue.global().asyncAfter(deadline: .now() + 1) { [self] in
                    self.answer(url, status, "application/json", text.replacingOccurrences(of: "TURN", with: turn ?? ""))
                }
            case .stream(let text): answer(200, "text/event-stream", text)
            case .pieces(let type, let pieces, let ends):
                let response = HTTPURLResponse(url: url, statusCode: 200, httpVersion: nil, headerFields: ["Content-Type": type])!
                client?.urlProtocol(self, didReceive: response, cacheStoragePolicy: .notAllowed)
                for piece in pieces { client?.urlProtocol(self, didLoad: piece) }
                if ends { client?.urlProtocolDidFinishLoading(self) }
            }
        }
        private func answer(_ url: URL, _ status: Int, _ type: String, _ text: String) {
            let response = HTTPURLResponse(url: url, statusCode: status, httpVersion: nil, headerFields: ["Content-Type": type])!
            client?.urlProtocol(self, didReceive: response, cacheStoragePolicy: .notAllowed)
            client?.urlProtocol(self, didLoad: Data(text.utf8))
            client?.urlProtocolDidFinishLoading(self)
        }
    }
}

/// A Keychain in memory.
final class FakeKeychain: Sendable {
    private let item = OSAllocatedUnfairLock<PairedMac?>(initialState: nil)
    private let broken = OSAllocatedUnfairLock(initialState: false)
    var mac: PairedMac? { item.withLock { $0 } }
    func fail(_ value: Bool) { broken.withLock { $0 = value } }
    private func check() throws { if broken.withLock({ $0 }) { throw ChatError("Keychain") } }

    var store: PairingStore {
        PairingStore(load: { try self.check(); return self.mac },
                     save: { mac in try self.check(); self.item.withLock { $0 = mac } },
                     forget: { try self.check(); self.item.withLock { $0 = nil } })
    }
}

/// Notes the use of the background time. `expire` plays the end that iOS sets.
@MainActor final class FakeBackgroundTime: BackgroundTime {
    private(set) var begins = 0, ends = 0
    private(set) var expire: @MainActor () -> Void = {}
    func begin(expired: @escaping @MainActor () -> Void) {
        begins += 1
        expire = expired
    }
    func end() { ends += 1 }
}
