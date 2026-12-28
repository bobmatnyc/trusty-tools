import CryptoKit
import os
import Foundation
@testable import Trusty

/// The chat service's request routes for one stored shortcut on turn `r1`, by the contract of #14459.
final class ShortcutMac: URLProtocol, @unchecked Sendable {
    enum Mode { case normal, offline, old, oldAnswer, lostClaim, lostReceipt, unread, busy, stuckTurn }
    struct State {
        var mode = Mode.normal
        var status = "open", unread = false, answered = 0
        var claim: (device: String, token: String)?
        var values = "{}"
        var name = "Tea timer", text = "green & 5 min"
        var calls: [(path: String, body: [String: Any])] = []
    }
    static let state = OSAllocatedUnfairLock(uncheckedState: State())
    static func posts(_ end: String) -> [[String: Any]] {
        state.withLockUnchecked { $0.calls.filter { $0.path.hasSuffix("/request/" + end) }.map(\.body) }
    }
    static func set(_ change: (inout State) -> Void) { state.withLockUnchecked { change(&$0) } }

    private static func json(_ value: Any) -> String {
        String(decoding: try! JSONSerialization.data(withJSONObject: value, options: .fragmentsAllowed), as: UTF8.self)
    }
    private static func request(_ s: State) -> String {
        let more = (s.status == "open" && s.claim != nil ? #","claimed":true"# : "") + (s.unread ? #","unread":true"# : "")
            + (s.status == "answered" ? #","values":\#(s.values),"answer_turn":"turn_\#(s.answered)""# : "")
        return #"{"id":"run","question":"Start it?","fields":[],"shortcut":{"name":\#(json(s.name)),"text":\#(json(s.text))},"status":"\#(s.status)"\#(more)}"#
    }
    private static let thread = #"{"id":"t","assistant":"sample","name":"Test","project":"Inbox"}"#

    private static func answer(_ path: String, _ body: [String: Any]) -> (Int, String)? {
        state.withLockUnchecked { s in
            s.calls.append((path, body))
            if s.mode == .offline { return nil }
            func no(_ reason: String, _ code: Int = 409) -> (Int, String) { (code, json(["error": reason])) }
            func receipt() -> (Int, String) { (200, #"{"turn_id":"turn_\#(s.answered)","attachments":[],"thread":\#(thread),"request":\#(request(s))}"#) }
            let decided = "request is \(s.status), not open"
            if path.hasSuffix("/request/claim") {
                if s.mode == .old { return (404, "<html></html>") }
                if s.status != "open" { return no(decided) }
                let device = body["device"] as? String ?? ""
                if let claim = s.claim, claim.device != device { return no("request is running on another device") }
                s.claim = s.claim ?? (device, String(repeating: "ab", count: 16))
                if s.mode == .lostClaim { return nil }
                return (200, #"{"token":"\#(s.claim!.token)","request":\#(request(s))}"#)
            }
            if path.hasSuffix("/request/release") {
                guard body["started"] as? Bool == false, body["token"] as? String == s.claim?.token else { return no("no claim") }
                s.claim = nil
                return (200, #"{"request":\#(request(s))}"#)
            }
            if path.hasSuffix("/request/answer") {
                if s.mode == .oldAnswer { return no("unknown field output", 400) }
                if s.mode == .busy { return no("assistant is busy; answer when its turn ends") }
                if s.status != "open" { return no(decided) }
                guard let claim = s.claim, body["token"] as? String == claim.token else { return no("claim the request before its result") }
                s.values = json(body["values"]!)
                s.status = "answered"; s.answered += 1; s.unread = s.mode == .unread
                return s.mode == .lostReceipt ? nil : receipt()
            }
            if path.hasSuffix("/request/resend") {
                guard s.unread else { return no("nothing to resend") }
                s.answered += 1; s.unread = false
                return receipt()
            }
            if path.hasSuffix("/request/dismiss") {
                if s.status != "open" { return no(decided) }
                s.status = "dismissed"
                return (200, #"{"request":\#(request(s)),"thread":\#(thread)}"#)
            }
            if path.contains("/chat/stream/") {
                return s.unread ? (502, "") : (200, "event: chunk\ndata: {\"text\":\"Noted.\"}\n\nevent: done\ndata: {}\n\n")
            }
            if path.hasSuffix("/threads/t") {
                return (200, #"{"turns":[{"turn_id":"r1","text":"Tea","reply":"Shall I?","state":"done","request":\#(request(s))}]}"#)
            }
            return (200, "{}")
        }
    }

    override class func canInit(with request: URLRequest) -> Bool { true }
    override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }
    override func stopLoading() {}
    override func startLoading() {
        var data = Data()
        if let input = request.httpBodyStream {
            input.open()
            defer { input.close() }
            var buffer = [UInt8](repeating: 0, count: 4096)
            while case let n = input.read(&buffer, maxLength: buffer.count), n > 0 { data.append(contentsOf: buffer.prefix(n)) }
        }
        let path = request.url!.path
        guard let (code, text) = Self.answer(path, (try? JSONSerialization.jsonObject(with: data)) as? [String: Any] ?? [:]) else {
            client?.urlProtocol(self, didFailWithError: URLError(.networkConnectionLost))
            return
        }
        if path.hasSuffix("/chat/turn"), Self.state.withLockUnchecked({ $0.mode == .stuckTurn }) { return } // No answer comes.
        let type = path.contains("/chat/stream/") ? "text/event-stream" : "application/json"
        client?.urlProtocol(self, didReceive: HTTPURLResponse(url: request.url!, statusCode: code, httpVersion: "HTTP/1.1",
                                                              headerFields: ["Content-Type": type])!, cacheStoragePolicy: .notAllowed)
        client?.urlProtocol(self, didLoad: Data(text.utf8))
        client?.urlProtocolDidFinishLoading(self)
    }

    static let key = ThreadKey(assistant: "sample", thread: "t")
    static func cache(_ root: URL) -> ConversationCache {
        ConversationCache(identity: "sample", root: root, key: SymmetricKey(size: .bits256), draftRoot: root)
    }
    @MainActor static func store(box: DraftBox? = nil, cache: ConversationCache? = nil) async -> ChatStore {
        let config = URLSessionConfiguration.ephemeral
        config.protocolClasses = [ShortcutMac.self]
        let store = ChatStore(api: ChatAPI(session: NativeSession(key: .simulator(.init()), base: URL(string: "https://fixture.invalid/api")!,
                                                                  challenge: "fixture", configuration: config), streamPauses: []),
                              cache: cache, draftBox: box)
        store.loaded = true
        store.threads = [ThreadItem(id: "t", assistant: "sample", name: "Test", project: "Inbox", needs_user_input: nil, parent: nil)]
        store.selection = key
        await store.load(key)
        return store
    }
}
