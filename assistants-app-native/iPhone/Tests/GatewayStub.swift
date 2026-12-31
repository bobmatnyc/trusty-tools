import CryptoKit
import Foundation
import os
@testable import Trusty

/// A clock the test moves by hand.
final class PhoneTestClock: Sendable {
    private let state = OSAllocatedUnfairLock(initialState: (continuous: 500.0, wall: Date(timeIntervalSince1970: 2_000_000_000)))
    var clock: SignInClock {
        SignInClock(continuous: { self.state.withLock { $0.continuous } }, wall: { self.state.withLock { $0.wall } })
    }
    func advance(_ seconds: TimeInterval) { state.withLock { $0.continuous += seconds; $0.wall += seconds } }
    func setWall(by seconds: TimeInterval) { state.withLock { $0.wall += seconds } }
}

/// The mobile gateway in miniature, with the session rules of NativeSession/mobile_sessions.py: a handle lives an
/// hour, only a live one can be renewed and keeps its sign-in time, a phone has two rows, and a retired row serves
/// its open stream only. The first open gives handle A, the first renewal B, the second open C. `probe` checks every
/// signature; `chat/stream` stays open until `release`.
final class GatewayStub: URLProtocol, @unchecked Sendable {
    struct Probe: Sendable { let handle: String; let valid: Bool }
    struct Row: Sendable { var expires: TimeInterval; let signedIn: TimeInterval; let serial: Int; var retired = false }
    struct State: Sendable {
        var now: @Sendable () -> TimeInterval = { 0 }
        /// Emptied, it is a gateway that restarted.
        var rows: [String: Row] = [:]
        var names: Set<String> = []
        var key = ""
        var opens = 0, challenges = 0, others = 0
        /// Every handle gets a 401.
        var refuseAll = false
        /// One entry per renewal, true when its proof is right.
        var renewals: [Bool] = []
        var probes: [Probe] = []
        var challengeCode = 200, renewCode = 200
        /// Sent in place of the renewal's reply.
        var renewText: String?
        /// Runs when the gateway has answered a renewal and the reply is on its way.
        var onRenew: (@Sendable () -> Void)?

        func alive(_ handle: String) -> Bool {
            guard let row = rows[handle] else { return false }
            return row.expires > now() && now() - row.signedIn < 12 * 3600
        }
        func active(_ handle: String) -> Bool { !refuseAll && alive(handle) && rows[handle]?.retired == false }

        mutating func admit(_ preferred: String, signedIn: TimeInterval) -> String {
            let mine = rows.sorted { $0.value.serial < $1.value.serial }.map(\.key)
            for handle in mine.dropLast() { rows[handle] = nil }
            let end = now() + 3600
            if let last = mine.last {
                rows[last]?.retired = true
                rows[last]?.expires = end
            }
            let number = String(names.count, radix: 16)
            let handle = names.contains(preferred) ? String(repeating: "0", count: 64 - number.count) + number : preferred
            rows[handle] = Row(expires: end, signedIn: signedIn, serial: names.count)
            names.insert(handle)
            return handle
        }
    }
    static let first = String(repeating: "a", count: 64)
    static let renewed = String(repeating: "b", count: 64)
    static let reopened = String(repeating: "c", count: 64)
    static let state = OSAllocatedUnfairLock(initialState: State())
    private static let held = OSAllocatedUnfairLock<GatewayStub?>(initialState: nil)

    static func reset(_ clock: SignInClock) {
        state.withLock { $0 = State(now: clock.continuous) }
        held.withLock { $0 = nil }
    }

    /// Ends the open stream as the gateway does: with its last words while its row is alive, else cut.
    static func release() {
        guard let stream = held.withLock({ $0 }) else { return }
        let handle = stream.request.value(forHTTPHeaderField: "X-TA-Session") ?? ""
        guard state.withLock({ $0.alive(handle) }) else {
            stream.client?.urlProtocol(stream, didFailWithError: URLError(.networkConnectionLost))
            return
        }
        stream.client?.urlProtocol(stream, didLoad: Data("event: chunk\ndata: {\"text\":\" after\"}\n\nevent: done\ndata: {}\n\n".utf8))
        stream.client?.urlProtocolDidFinishLoading(stream)
    }

    override class func canInit(with request: URLRequest) -> Bool { true }
    override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }

    private static func bytes(of request: URLRequest) -> Data {
        if let data = request.httpBody { return data }
        guard let stream = request.httpBodyStream else { return Data() }
        stream.open()
        defer { stream.close() }
        var data = Data()
        var buffer = [UInt8](repeating: 0, count: 4096)
        while true {
            let count = stream.read(&buffer, maxLength: buffer.count)
            guard count > 0 else { return data }
            data.append(buffer, count: count)
        }
    }

    private static func verifies(_ key: String, _ proof: String?, _ lines: [String]) -> Bool {
        guard let keyData = Data(base64Encoded: key), let verifier = try? P256.Signing.PublicKey(x963Representation: keyData),
              let proofData = proof.flatMap({ Data(base64Encoded: $0) }),
              let signature = try? P256.Signing.ECDSASignature(derRepresentation: proofData) else { return false }
        return verifier.isValidSignature(signature, for: Data(lines.joined(separator: "\n").utf8))
    }

    private static func answer(_ request: URLRequest) -> (Int, String) {
        let path = request.url!.path
        let body = bytes(of: request)
        let fields = (try? JSONDecoder().decode([String: String].self, from: body)) ?? [:]
        @Sendable func session(_ handle: String) -> String { #"{"session":"\#(handle)","identity":"offline-test"}"# }
        return state.withLock { state -> (Int, String) in
            switch path {
            case "/mobile/challenge":
                state.challenges += 1
                state.key = fields["key"] ?? ""
                return (state.challengeCode, #"{"challenge":"\#(String(repeating: "d", count: 64))"}"#)
            case "/mobile/session":
                state.opens += 1
                return (200, session(state.admit(state.opens == 1 ? first : reopened, signedIn: state.now())))
            case "/mobile/renew":
                let old = fields["session"] ?? ""
                state.renewals.append(verifies(state.key, fields["proof"], ["ta-mobile-renew-v1", old, fields["challenge"] ?? "", state.key]))
                if state.renewCode != 200 { return (state.renewCode, "{}") }
                if let text = state.renewText { return (200, text) }
                guard state.active(old), let row = state.rows[old] else { return (401, "{}") }
                return (200, session(state.admit(renewed, signedIn: row.signedIn)))
            case "/api/probe":
                let handle = request.value(forHTTPHeaderField: "X-TA-Session") ?? ""
                let digest = SHA256.hash(data: body).map { String(format: "%02x", $0) }.joined()
                let lines = ["ta-request-v1", handle, request.value(forHTTPHeaderField: "X-TA-Nonce") ?? "",
                             request.httpMethod ?? "GET", path, digest]
                state.probes.append(Probe(handle: handle, valid: verifies(state.key, request.value(forHTTPHeaderField: "X-TA-Signature"), lines)))
                return (state.active(handle) ? 200 : 401, "{}")
            default:
                state.others += 1
                return (200, #"{"default":"assistant"}"#)
            }
        }
    }

    /// Sends the head and the first words of a stream, and keeps it open.
    private func startStream() {
        let handle = request.value(forHTTPHeaderField: "X-TA-Session") ?? ""
        let code = Self.state.withLock { $0.active(handle) ? 200 : 401 }
        client?.urlProtocol(self, didReceive: HTTPURLResponse(url: request.url!, statusCode: code, httpVersion: "HTTP/1.1",
                                                              headerFields: ["Content-Type": "text/event-stream"])!, cacheStoragePolicy: .notAllowed)
        guard code == 200 else { client?.urlProtocolDidFinishLoading(self); return }
        Self.held.withLock { $0 = self }
        client?.urlProtocol(self, didLoad: Data("event: chunk\ndata: {\"text\":\"before\"}\n\n".utf8))
    }

    override func startLoading() {
        if request.url!.path.contains("/chat/stream/") { return startStream() }
        let (code, text) = Self.answer(request)
        if request.url!.path == "/mobile/renew" {
            let run = Self.state.withLock { $0.onRenew }
            run?()
        }
        client?.urlProtocol(self, didReceive: HTTPURLResponse(url: request.url!, statusCode: code, httpVersion: nil, headerFields: nil)!,
                            cacheStoragePolicy: .notAllowed)
        client?.urlProtocol(self, didLoad: Data(text.utf8))
        client?.urlProtocolDidFinishLoading(self)
    }
    override func stopLoading() {}
}
